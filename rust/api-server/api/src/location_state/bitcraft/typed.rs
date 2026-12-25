//! Typed PostgreSQL binds for the location worker. A partial subscription
//! never implies that other entities have disappeared.
use super::{PendingLocation, WriteSource};
use sea_orm::sqlx::{
    self, Arguments, PgPool,
    postgres::{PgArguments, PgBindIterExt},
};

macro_rules! upsert {
    ($select:literal) => {
        concat!(
            "INSERT INTO location_state AS dst (entity_id, chunk_index, x, z, dimension, region)
             SELECT src.* FROM unnest($1::bigint[], $2::bigint[], $3::integer[], $4::integer[], $5::bigint[], $6::smallint[])
             AS src(entity_id, chunk_index, x, z, dimension, region) ",
            $select,
            " ON CONFLICT (entity_id) DO UPDATE SET
                 chunk_index = EXCLUDED.chunk_index, x = EXCLUDED.x, z = EXCLUDED.z,
                 dimension = EXCLUDED.dimension, region = EXCLUDED.region
              WHERE (dst.chunk_index, dst.x, dst.z, dst.dimension, dst.region)
                 IS DISTINCT FROM
                    (EXCLUDED.chunk_index, EXCLUDED.x, EXCLUDED.z, EXCLUDED.dimension, EXCLUDED.region)"
        )
    };
}

pub(super) async fn write(
    pool: &PgPool,
    mut rows: Vec<PendingLocation>,
    source: WriteSource,
) -> sqlx::Result<u64> {
    // Keep concurrent writers on disjoint primary-key ranges. All parts
    // complete before the next batch can supersede an entity.
    if matches!(source, WriteSource::Snapshot) && rows.len() >= 1024 {
        rows.sort_unstable_by_key(|row| row.entity_id);
    }
    if matches!(source, WriteSource::Snapshot) && rows.len() >= 96_000 {
        let third = rows.len() / 3;
        // Each writer borrows its key range until the join completes. Splitting
        // the Vec copied two thirds of the rows while retaining its full capacity.
        let (first, rest) = rows.split_at(third);
        let (middle, last) = rest.split_at(third);
        let (a, b, c) = tokio::join!(
            write_part(pool, first, source),
            write_part(pool, middle, source),
            write_part(pool, last, source),
        );
        Ok(a? + b? + c?)
    } else if matches!(source, WriteSource::Snapshot) && rows.len() >= 32_000 {
        let (first, rest) = rows.split_at(rows.len() / 2);
        let (first, second) = tokio::join!(
            write_part(pool, first, source),
            write_part(pool, rest, source),
        );
        Ok(first? + second?)
    } else {
        write_part(pool, &rows, source).await
    }
}

async fn write_part(
    pool: &PgPool,
    rows: &[PendingLocation],
    source: WriteSource,
) -> sqlx::Result<u64> {
    if matches!(source, WriteSource::Snapshot) && rows.len() >= 1024 {
        // Avoid both the join and conflict probes on a fresh database. An
        // overlapping key (including a concurrent insert) aborts the entire
        // COPY statement; replay that batch through the usual upsert.
        // A sample is only a cost hint. COPY still checks every key.
        let ids = rows
            .iter()
            .step_by(rows.len() / 32)
            .map(|r| r.entity_id)
            .collect::<Vec<_>>();
        let overlap = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM location_state WHERE entity_id = ANY($1::bigint[]))",
        )
        .bind(ids)
        .fetch_one(pool)
        .await?;
        if !overlap && let Some(n) = copy_new(pool, rows).await? {
            return Ok(n);
        }
    }
    Ok(bind(rows, source).execute(pool).await?.rows_affected())
}

async fn copy_new(pool: &PgPool, rows: &[PendingLocation]) -> sqlx::Result<Option<u64>> {
    crate::websocket::snapshot_write::copy::BinaryRows::insert(
        pool,
        "COPY location_state
        (entity_id, chunk_index, x, z, dimension, region) FROM STDIN (FORMAT BINARY)",
        rows,
        68,
        |buf, row| {
            buf.row([
                &row.entity_id.to_be_bytes(),
                &row.chunk_index.to_be_bytes(),
                &i64::from(row.x).to_be_bytes(),
                &i64::from(row.z).to_be_bytes(),
                &i64::from(row.dimension).to_be_bytes(),
                &row.region.to_be_bytes(),
            ]);
        },
    )
    .await
}

pub(super) fn bind(
    rows: &[PendingLocation],
    source: WriteSource,
) -> sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments> {
    // One DB worker serializes all location writes. Filter high-overlap
    // snapshots before ON CONFLICT locks unchanged rows. Live changes avoid
    // the extra join but still skip redundant updates under the row lock.
    let sql = match source {
        // The PK is unique. An indexed lateral lookup avoids building a
        // hash table over every region for each large snapshot batch.
        WriteSource::Snapshot => upsert!(
            "LEFT JOIN LATERAL (SELECT * FROM location_state l
                WHERE l.entity_id = src.entity_id LIMIT 1) old ON true
             WHERE old.entity_id IS NULL OR
               (old.chunk_index, old.x, old.z, old.dimension, old.region)
                 IS DISTINCT FROM
               (src.chunk_index, src.x, src.z, src.dimension, src.region)"
        ),
        WriteSource::Live => upsert!(""),
    };
    // Per row: three int8, two int4 and one int2, each with a 4-byte
    // length. PostgreSQL widens the signed coordinates. Unsigned dimensions
    // need int8 already on the wire. Each array has a length + 20-byte header.
    let mut args = PgArguments::default();
    args.reserve(6, 6 * 24 + rows.len() * 58);
    sqlx::query_with(sql, args)
        .bind(rows.iter().map(|r| r.entity_id).bind_iter())
        .bind(rows.iter().map(|r| r.chunk_index).bind_iter())
        .bind(rows.iter().map(|r| r.x).bind_iter())
        .bind(rows.iter().map(|r| r.z).bind_iter())
        .bind(rows.iter().map(|r| i64::from(r.dimension)).bind_iter())
        .bind(rows.iter().map(|r| r.region).bind_iter())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires FIXED_SHAPE_TEST_DATABASE_URL; uses a temporary table"]
async fn snapshots_skip_unchanged_rows_but_apply_moves_and_preserve_unrelated_rows()
-> anyhow::Result<()> {
    use super::tests::model;
    use sea_orm::{ConnectOptions, ConnectionTrait, Database};

    let mut opts = ConnectOptions::new(std::env::var("FIXED_SHAPE_TEST_DATABASE_URL")?);
    opts.max_connections(1).set_schema_search_path("pg_temp");
    let db = Database::connect(opts).await?;
    db.execute_unprepared(
        "CREATE TEMP TABLE location_state (
        entity_id bigint PRIMARY KEY, chunk_index bigint NOT NULL, x bigint NOT NULL,
        z bigint NOT NULL, dimension bigint NOT NULL, region smallint NOT NULL)",
    )
    .await?;
    let pool = db.get_postgres_connection_pool();
    let mut extreme = model(u64::MAX - 1, i32::MIN, 7);
    extreme.z = i32::MAX;
    extreme.chunk_index = u64::MAX as i64;
    extreme.dimension = u32::MAX;
    assert_eq!(
        copy_new(pool, std::slice::from_ref(&extreme)).await?,
        Some(1)
    );
    assert_eq!(write(pool, vec![extreme], WriteSource::Snapshot).await?, 0);
    let saved = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        "DELETE FROM location_state WHERE entity_id = -2 RETURNING chunk_index, x, z, dimension",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(
        saved,
        (-1, i32::MIN.into(), i32::MAX.into(), u32::MAX.into())
    );
    let rows = || vec![model(1, 10, 7), model(2, 20, 7), model(3, 30, 7)];
    assert_eq!(write(pool, rows(), WriteSource::Snapshot).await?, 3);
    assert_eq!(write(pool, rows(), WriteSource::Snapshot).await?, 0);
    let mut changed = rows();
    changed[0].region = 8;
    changed[1].dimension = 2;
    changed.pop();
    changed.push(model(u64::MAX, i32::MIN, 9));
    assert_eq!(write(pool, changed, WriteSource::Snapshot).await?, 3);
    let live = || vec![model(1, 12, 8)];
    assert_eq!(write(pool, live(), WriteSource::Live).await?, 1);
    assert_eq!(write(pool, live(), WriteSource::Live).await?, 0);
    let saved = sqlx::query_as::<_, (i64, i64, i64, i16)>(
        "SELECT entity_id,x,dimension,region FROM location_state ORDER BY entity_id",
    )
    .fetch_all(pool)
    .await?;
    assert_eq!(
        saved,
        [
            (-1, i64::from(i32::MIN), 1, 9),
            (1, 12, 1, 8),
            (2, 20, 2, 7),
            (3, 30, 1, 7)
        ]
    );
    let large = || (100..2148).map(|id| model(id, -123, 14)).collect();
    assert_eq!(write(pool, large(), WriteSource::Snapshot).await?, 2048);
    assert_eq!(write(pool, large(), WriteSource::Snapshot).await?, 0);
    // A one-connection pool must still make progress with both halves queued.
    let split = || (10_000..42_001).map(|id| model(id, -1, 14)).collect();
    assert_eq!(write(pool, split(), WriteSource::Snapshot).await?, 32_001);
    assert_eq!(write(pool, split(), WriteSource::Snapshot).await?, 0);
    // A conflict after a full COPY chunk rolls back the earlier chunk too.
    let mut conflict: Vec<_> = (5000..9500).map(|id| model(id, 0, 1)).collect();
    conflict.push(model(100, 1, 1));
    assert_eq!(copy_new(pool, &conflict).await?, None);
    let partial = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM location_state WHERE entity_id BETWEEN 5000 AND 9499",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(partial, 0);
    assert_eq!(
        write(pool, vec![conflict[0].clone()], WriteSource::Live).await?,
        1
    );
    Ok(())
}
