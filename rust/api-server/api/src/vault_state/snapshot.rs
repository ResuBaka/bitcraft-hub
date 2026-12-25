//! Each snapshot row is a complete vault, but vaults need not arrive in key order.
use super::bitcraft::collectible_keys_filter;
use crate::websocket::initial_sync::bigint_keys_filter;
use crate::websocket::snapshot_write::vault_collectibles;
use entity::{
    shared::Region,
    vault_state_collectibles::{Column as C, Entity as E, Model},
};
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use futures::{Stream, TryStreamExt};
use game_module::module_bindings::{VaultCollectible, VaultState};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QuerySelect,
    StreamTrait, TransactionTrait,
};

const ENTITIES: usize = 1024;
const COLLECTIBLES: usize = 81_920;
const RECORD_BYTES: usize = 9;

fn packed_vaults(region: Region, entities: Vec<i64>) -> sea_orm::Statement {
    // Collectible IDs are sparse. Aggregate each vault independently using the
    // entity index, with a hard row limit *before* allocating the byte string.
    // OFFSET 0 keeps PostgreSQL from pushing the region predicate into the
    // entity lookup. With stale stats, combining both indexes can read the
    // entire region once per vault. Filter before LIMIT for split-region rows.
    sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "SELECT v.entity_id, p.packed
         FROM unnest($2::bigint[]) AS v(entity_id)
         CROSS JOIN LATERAL (
             SELECT string_agg(int4send(id) || boolsend(activated) || int4send(count), ''::bytea) AS packed
             FROM (
                 SELECT id, activated, count FROM (
                     SELECT id, activated, count, region FROM vault_state_collectibles
                     WHERE entity_id = v.entity_id OFFSET 0
                 ) AS vault
                 WHERE region = $1
                 LIMIT $3
             ) AS items
         ) AS p
         WHERE p.packed IS NOT NULL",
        [region.into(), entities.into(), (COLLECTIBLES as i64).into()],
    )
}

// Incoming ID ranges may contain arbitrarily many database-only keys. Number
// the filtered rows rather than splitting on ID bits: sparse IDs pack just as
// densely as consecutive IDs. Comparison is by key, so page order is irrelevant.
fn packed_pages(
    region: Region,
    entities: Vec<i64>,
    lower: Option<i32>,
    upper: Option<i32>,
) -> sea_orm::Statement {
    sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Postgres,
        "SELECT entity_id, string_agg(int4send(id) || boolsend(activated) || int4send(count), ''::bytea)
         FROM (
             SELECT entity_id, id, activated, count, (row_number() OVER () - 1) / $3 AS page
             FROM vault_state_collectibles
             WHERE region = $1 AND entity_id = ANY($2::bigint[])
               AND ($4::integer IS NULL OR id >= $4)
               AND ($5::integer IS NULL OR id < $5)
         ) AS items
         GROUP BY entity_id, page",
        [region.into(), entities.into(), (COLLECTIBLES as i64).into(), lower.into(), upper.into()],
    )
}

struct Comparison<'a> {
    db: &'a DatabaseConnection,
    region: Region,
    write_limit: usize,
    // Only query vaults known to exist in this region. New/moved keys still upsert.
    fetch: Vec<i64>,
    incoming: HashMap<(i64, i32), (bool, i32)>,
    // Keep at most one write batch of sparse repairs across comparisons.
    // Entity IDs are unique, and oversized vaults use disjoint ID ranges.
    repairs: Vec<Model>,
    stale: Vec<(i64, i32)>,
    reads: usize,
    writes: usize,
}

impl Comparison<'_> {
    fn add(
        &mut self,
        entity: i64,
        known: bool,
        rows: impl Iterator<Item = VaultCollectible>,
    ) -> Result<(), DbErr> {
        if known {
            self.fetch.push(entity);
        }
        for row in rows {
            if self
                .incoming
                .insert((entity, row.id), (row.activated, row.count))
                .is_some()
            {
                return Err(DbErr::Custom(
                    "duplicate collectible in vault snapshot".into(),
                ));
            }
        }
        Ok(())
    }

    fn compare(&mut self, entity: i64, id: i32, active: bool, count: i32) {
        use std::collections::hash_map::Entry;
        match self.incoming.entry((entity, id)) {
            Entry::Occupied(e) if *e.get() == (active, count) => {
                e.remove();
            }
            Entry::Vacant(_) => self.stale.push((entity, id)),
            _ => {} // changed: keep it in the upsert batch
        }
    }

    async fn compare_vaults(
        &mut self,
        lower: Option<i32>,
        upper: Option<i32>,
    ) -> Result<(), DbErr> {
        // Ordinary vaults take one indexed lookup each. Only oversized input
        // or a possibly truncated result needs the windowed query.
        let mut paged = lower.is_some() || upper.is_some();
        while !self.fetch.is_empty() {
            let entities = std::mem::take(&mut self.fetch);
            let statement = if paged {
                packed_pages(self.region, entities, lower, upper)
            } else {
                packed_vaults(self.region, entities)
            };
            self.reads += 1;
            let mut groups = self.db.stream_raw(statement).await?;
            while let Some(group) = groups.try_next().await? {
                let entity = group.try_get_by_index(0)?;
                let bytes: Vec<u8> = group.try_get_by_index(1)?;
                if !paged && bytes.len() == COLLECTIBLES * RECORD_BYTES {
                    // Do not compare a prefix twice: matching keys are removed
                    // from incoming and would then be mistaken for stale keys.
                    self.fetch.push(entity);
                } else {
                    self.compare_group(entity, &bytes)?;
                }
            }
            paged = true;
        }
        Ok(())
    }

    fn compare_group(&mut self, entity: i64, bytes: &[u8]) -> Result<(), DbErr> {
        // Each record is int4send(id), boolsend(activated), int4send(count).
        // Both integers are signed and big endian. Order within a group is immaterial.
        let (records, tail) = bytes.as_chunks::<RECORD_BYTES>();
        if !tail.is_empty() || records.is_empty() || records.len() > COLLECTIBLES {
            return Err(DbErr::Custom("invalid vault record length".into()));
        }
        for &[a, b, c, d, active, e, f, g, h] in records {
            if active > 1 {
                return Err(DbErr::Custom("invalid vault activation flag".into()));
            }
            self.compare(
                entity,
                i32::from_be_bytes([a, b, c, d]),
                active == 1,
                i32::from_be_bytes([e, f, g, h]),
            );
        }
        Ok(())
    }

    // The optional ID bounds partition *one oversized vault* into complete,
    // disjoint comparisons, including DB-only IDs before/between/after input IDs.
    async fn flush(&mut self, lower: Option<i32>, upper: Option<i32>) -> Result<(), DbErr> {
        let new_vaults = self.fetch.is_empty();
        self.compare_vaults(lower, upper).await?;
        self.writes += self.incoming.len();
        let mut changed = self
            .incoming
            .drain()
            .map(|((entity_id, id), (activated, count))| Model {
                entity_id,
                id,
                activated,
                count,
                region: self.region,
            });
        let defer = !new_vaults;
        let mut batch = if defer {
            std::mem::take(&mut self.repairs)
        } else {
            Vec::new()
        };
        loop {
            batch.extend(changed.by_ref().take(self.write_limit - batch.len()));
            if defer && batch.len() < self.write_limit {
                self.repairs = batch;
                break;
            }
            if batch.is_empty() {
                break;
            }
            batch.sort_unstable_by_key(|row| (row.entity_id, row.id));
            if new_vaults && batch.len() >= 48_000 && !self.db.is_mock_connection() {
                // Unique keys, sorted by primary key. Finish both ranges
                // before processing later batches or removing stale rows.
                let (left, right) = batch.split_at(batch.len() / 2);
                let (a, b) = tokio::join!(insert_new(self.db, left), insert_new(self.db, right));
                a?;
                b?;
            } else if new_vaults && batch.len() >= 1024 && !self.db.is_mock_connection() {
                insert_new(self.db, &batch).await?;
            } else {
                self.db.execute_raw(vault_collectibles(&batch)).await?;
            }
            batch.clear();
        }
        Ok(())
    }
}

async fn insert_new(db: &DatabaseConnection, rows: &[Model]) -> Result<(), DbErr> {
    let inserted = crate::websocket::snapshot_write::copy::BinaryRows::insert(
        db.get_postgres_connection_pool(),
        "COPY vault_state_collectibles
        (entity_id, id, activated, count, region) FROM STDIN (FORMAT BINARY)",
        rows,
        41,
        |buf, row| {
            buf.row([
                &row.entity_id.to_be_bytes(),
                &row.id.to_be_bytes(),
                &[row.activated as u8],
                &row.count.to_be_bytes(),
                &row.region.to_be_bytes(),
            ]);
        },
    )
    .await
    .map_err(|e| DbErr::Exec(sea_orm::RuntimeErr::SqlxError(e.into())))?;
    if inserted.is_none() {
        db.execute_raw(vault_collectibles(rows)).await?;
    }
    Ok(())
}

pub(super) async fn reconcile(
    db: &DatabaseConnection,
    region: Region,
    write_limit: usize,
    incoming: impl Stream<Item = Result<VaultState, DbErr>>,
) -> Result<(), DbErr> {
    let mut remaining: HashSet<i64> = E::find()
        .select_only()
        .column(C::EntityId)
        .distinct()
        .filter(C::Region.eq(region))
        .into_tuple::<i64>()
        .stream(db)
        .await?
        .try_collect()
        .await?;
    let mut seen = HashSet::new();
    let mut batch = Comparison {
        db,
        region,
        write_limit: write_limit.clamp(1, COLLECTIBLES),
        fetch: Vec::new(),
        incoming: HashMap::new(),
        repairs: Vec::new(),
        stale: Vec::new(),
        reads: 0,
        writes: 0,
    };
    let mut entities = 0;
    futures::pin_mut!(incoming);
    while let Some(vault) = incoming.try_next().await? {
        let entity = vault.entity_id as i64;
        if !seen.insert(entity) {
            return Err(DbErr::Custom("duplicate entity in vault snapshot".into()));
        }
        let mut rows = vault.collectibles;
        if rows.is_empty() {
            continue;
        } // empty and absent vaults both delete all regional rows at EOF
        let known = remaining.remove(&entity);
        if entities == ENTITIES || rows.len() > COLLECTIBLES - batch.incoming.len() {
            batch.flush(None, None).await?;
            entities = 0;
        }
        if rows.len() <= COLLECTIBLES {
            batch.add(entity, known, rows.into_iter())?;
            entities += 1;
        } else {
            rows.sort_unstable_by_key(|r| r.id);
            if rows.windows(2).any(|w| w[0].id == w[1].id) {
                return Err(DbErr::Custom(
                    "duplicate collectible in vault snapshot".into(),
                ));
            }
            let mut rows = rows.into_iter().peekable();
            let mut lower = None;
            while rows.peek().is_some() {
                batch.add(entity, known, rows.by_ref().take(COLLECTIBLES))?;
                let upper = rows.peek().map(|r| r.id);
                batch.flush(lower, upper).await?;
                lower = upper;
            }
        }
    }
    batch.flush(None, None).await?;
    let absent = remaining.len();
    // At EOF the remaining repairs and stale keys are disjoint. Commit a
    // small tail together; large purges retain their bounded transactions.
    if !batch.repairs.is_empty()
        && (!batch.stale.is_empty() || absent != 0)
        && batch.stale.len() <= 1000
        && absent <= 1000
    {
        let tx = db.begin().await?;
        finish(&tx, &mut batch, remaining).await?;
        tx.commit().await?;
    } else {
        finish(db, &mut batch, remaining).await?;
    }
    tracing::debug!(
        region,
        vaults = seen.len(),
        comparison_selects = batch.reads,
        upserted_rows = batch.writes,
        stale_keys = batch.stale.len(),
        absent_or_empty = absent,
        "Vault snapshot reconciled"
    );
    Ok(())
}

async fn finish(
    db: &impl ConnectionTrait,
    batch: &mut Comparison<'_>,
    remaining: HashSet<i64>,
) -> Result<(), DbErr> {
    let region = batch.region;
    if !batch.repairs.is_empty() {
        batch
            .repairs
            .sort_unstable_by_key(|row| (row.entity_id, row.id));
        db.execute_raw(vault_collectibles(&batch.repairs)).await?;
    }
    // Only reachable after the explicit Complete marker (or complete owned
    // vector) and all comparisons/upserts. Never delete a row now in another region.
    for keys in batch.stale.chunks(1000) {
        E::delete_many()
            .filter(C::Region.eq(region))
            .filter(collectible_keys_filter(keys))
            .exec(db)
            .await?;
    }
    let mut ids = remaining.into_iter();
    loop {
        let keys: Vec<_> = ids.by_ref().take(1000).collect();
        if keys.is_empty() {
            break;
        }
        E::delete_many()
            .filter(C::Region.eq(region))
            .filter(bigint_keys_filter(C::EntityId, &keys))
            .exec(db)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
