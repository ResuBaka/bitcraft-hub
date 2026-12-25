use super::resource_sync::Entry;
use super::resource_updates::Change;
use entity::shared::Region;
use sea_orm::{
    ConnectionTrait, DatabaseTransaction, DbBackend, Statement,
    sqlx::{self, PgConnection},
};
use std::collections::HashMap;

pub(super) const BASE: i32 = 48;
pub(super) const MAX_LEVEL: i32 = 8;
const BATCH: usize = 3_000;
type Bin = (i32, i32, i32); // resource ID, base X, base Z
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Delta {
    count: i32,
    x2: i64,
    z: i64,
}

pub(super) type Deltas = HashMap<Bin, Delta>;

pub(super) async fn rebuild(txn: &mut PgConnection, region: Region) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM atlas_resource_cluster WHERE region = $1")
        .bind(region)
        .execute(&mut *txn)
        .await?;
    sqlx::query(
        "WITH base AS MATERIALIZED (
             SELECT resource_id, x / $2 AS bx, z / $2 AS bz, count(*) AS n,
                    sum(2 * x::bigint + (z & 1)) AS sx2, sum(z) AS sz
             FROM atlas_resource_stage WHERE x >= 0 AND z >= 0
             GROUP BY resource_id, bx, bz
         )
         INSERT INTO atlas_resource_cluster
             (region, level, resource_id, bucket_x, bucket_z, node_count, sum_x2, sum_z)
         SELECT $1, level, resource_id, bx / (1 << level), bz / (1 << level),
                sum(n)::integer, sum(sx2)::bigint, sum(sz)::bigint
         FROM base CROSS JOIN generate_series(0, $3::integer) AS levels(level)
         GROUP BY level, resource_id, bx / (1 << level), bz / (1 << level)",
    )
    .bind(region)
    .bind(BASE)
    .bind(MAX_LEVEL)
    .execute(txn)
    .await?;
    Ok(())
}

fn sample(entry: Entry) -> Option<(Bin, i64, i64)> {
    let (x, z) = (entry.x?, entry.z?);
    // Store double X to retain the staggered hex rows with integer sums.
    (x >= 0 && z >= 0).then_some((
        (entry.resource_id?, x / BASE, z / BASE),
        i64::from(x) * 2 + i64::from(z & 1),
        i64::from(z),
    ))
}

pub(super) fn apply_change(old: Entry, new: Entry, deltas: &mut Deltas, notice: &mut Change) {
    let old = sample(old);
    let new = sample(new);
    if old == new {
        return;
    }
    if let Some((bin, x2, z)) = old {
        let delta = deltas.entry(bin).or_default();
        delta.count -= 1;
        delta.x2 -= x2;
        delta.z -= z;
    }
    if let Some((bin, x2, z)) = new {
        let delta = deltas.entry(bin).or_default();
        delta.count += 1;
        delta.x2 += x2;
        delta.z += z;
    }
    for ((resource, _, _), x2, z) in [old, new].into_iter().flatten() {
        notice.add_point(resource, (x2 / 2) as i32, z as i32);
    }
}

// Both live batches and snapshots supply signed base-bucket contributions.
// Group before the upsert so a move within one parent only adjusts its sums.
macro_rules! apply_deltas_sql {
    ($source:literal) => {
        concat!(
            "WITH deltas(id, x, z, delta, dx2, dz) AS (",
            $source,
            ")
             INSERT INTO atlas_resource_cluster AS dst
                 (region, level, resource_id, bucket_x, bucket_z, node_count, sum_x2, sum_z)
             SELECT $1, level, id, x / (1 << level), z / (1 << level),
                    sum(delta)::integer, sum(dx2)::bigint, sum(dz)::bigint
             FROM deltas CROSS JOIN generate_series(0, $2::integer) AS levels(level)
             GROUP BY level, id, x / (1 << level), z / (1 << level)
             HAVING sum(delta) <> 0 OR sum(dx2) <> 0 OR sum(dz) <> 0
             ON CONFLICT (region, level, resource_id, bucket_x, bucket_z)
             DO UPDATE SET node_count = dst.node_count + EXCLUDED.node_count,
                           sum_x2 = dst.sum_x2 + EXCLUDED.sum_x2, sum_z = dst.sum_z + EXCLUDED.sum_z"
        )
    };
}

const DELETE_EMPTY: &str =
    "DELETE FROM atlas_resource_cluster WHERE region = $1 AND node_count = 0";

pub(super) async fn apply_snapshot_diff(
    txn: &mut PgConnection,
    region: Region,
) -> sqlx::Result<()> {
    sqlx::query(apply_deltas_sql!(
        "SELECT id, px / $3, pz / $3, sign, sign * (2 * px::bigint + (pz & 1)), sign * pz::bigint
         FROM atlas_resource_diff d
         CROSS JOIN LATERAL (VALUES
             (d.old_id, d.old_x, d.old_z, -1),
             (d.resource_id, d.x, d.z, 1)
         ) AS nodes(id, px, pz, sign)
         WHERE id IS NOT NULL AND px >= 0 AND pz >= 0"
    ))
    .bind(region)
    .bind(MAX_LEVEL)
    .bind(BASE)
    .execute(&mut *txn)
    .await?;
    sqlx::query(DELETE_EMPTY).bind(region).execute(txn).await?;
    Ok(())
}

pub(super) async fn write(
    txn: &DatabaseTransaction,
    region: Region,
    mut deltas: Deltas,
) -> Result<(), sea_orm::DbErr> {
    deltas.retain(|_, delta| *delta != Delta::default());
    if deltas.is_empty() {
        return Ok(());
    }
    let deltas: Vec<_> = deltas.into_iter().collect();
    for batch in deltas.chunks(BATCH) {
        let mut ids = Vec::new();
        let mut xs = Vec::new();
        let mut zs = Vec::new();
        let mut counts = Vec::new();
        let mut sum_x2 = Vec::new();
        let mut sum_z = Vec::new();
        for &((id, x, z), delta) in batch {
            ids.push(id);
            xs.push(x);
            zs.push(z);
            counts.push(delta.count);
            sum_x2.push(delta.x2);
            sum_z.push(delta.z);
        }
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            apply_deltas_sql!(
                "SELECT * FROM unnest($3::integer[], $4::integer[], $5::integer[], $6::integer[],
                                     $7::bigint[], $8::bigint[])"
            ),
            [
                region.into(),
                MAX_LEVEL.into(),
                ids.into(),
                xs.into(),
                zs.into(),
                counts.into(),
                sum_x2.into(),
                sum_z.into(),
            ],
        ))
        .await?;
    }
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        DELETE_EMPTY,
        [region.into()],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deltas_track_moves_type_changes_and_depletion() {
        let entry = |resource, x, z| Entry {
            resource_id: Some(resource),
            x: Some(x),
            z: Some(z),
            ..Entry::default()
        };
        let mut notice = Change::new(7);
        let mut result = Deltas::new();
        for (old, new) in [
            (entry(7, 47, 96), entry(7, 48, 96)),
            (entry(8, 96, 0), Entry::default()),
            (Entry::default(), entry(6, 1, 1)),
        ] {
            apply_change(old, new, &mut result, &mut notice);
        }
        assert_eq!(
            result,
            HashMap::from([
                (
                    (7, 0, 2),
                    Delta {
                        count: -1,
                        x2: -94,
                        z: -96
                    }
                ),
                (
                    (7, 1, 2),
                    Delta {
                        count: 1,
                        x2: 96,
                        z: 96
                    }
                ),
                (
                    (8, 2, 0),
                    Delta {
                        count: -1,
                        x2: -192,
                        z: 0
                    }
                ),
                (
                    (6, 0, 0),
                    Delta {
                        count: 1,
                        x2: 3,
                        z: 1
                    }
                )
            ])
        );
    }
}
