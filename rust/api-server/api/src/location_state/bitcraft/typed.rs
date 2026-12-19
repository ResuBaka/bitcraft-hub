//! Typed PostgreSQL binds for the location worker. A partial subscription
//! never implies that other entities have disappeared.
use super::WriteSource;
use entity::location_state::Model;
use sea_orm::sqlx::{self, PgPool};

macro_rules! upsert {
    ($select:literal) => {
        concat!(
            "INSERT INTO location_state AS dst (entity_id, chunk_index, x, z, dimension, region)
             SELECT src.* FROM unnest($1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[], $5::bigint[], $6::smallint[])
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
    mut rows: Vec<Model>,
    source: WriteSource,
) -> sqlx::Result<u64> {
    // Keep concurrent writers on disjoint primary-key ranges. All parts
    // complete before the next batch can supersede an entity.
    if matches!(source, WriteSource::Snapshot) && rows.len() >= 1024 {
        rows.sort_unstable_by_key(|row| row.entity_id);
    }
    if matches!(source, WriteSource::Snapshot) && rows.len() >= 96_000 {
        let third = rows.len() / 3;
        let last = rows.split_off(2 * third);
        let middle = rows.split_off(third);
        let (a, b, c) = tokio::join!(
            write_part(pool, rows, source),
            write_part(pool, middle, source),
            write_part(pool, last, source),
        );
        Ok(a? + b? + c?)
    } else if matches!(source, WriteSource::Snapshot) && rows.len() >= 32_000 {
        let rest = rows.split_off(rows.len() / 2);
        let (first, second) = tokio::join!(
            write_part(pool, rows, source),
            write_part(pool, rest, source),
        );
        Ok(first? + second?)
    } else {
        write_part(pool, rows, source).await
    }
}

async fn write_part(pool: &PgPool, rows: Vec<Model>, source: WriteSource) -> sqlx::Result<u64> {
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
        if !overlap && let Some(n) = copy_new(pool, &rows).await? {
            return Ok(n);
        }
    }
    Ok(bind(rows, source).execute(pool).await?.rows_affected())
}

async fn copy_new(pool: &PgPool, rows: &[Model]) -> sqlx::Result<Option<u64>> {
    let mut buf = crate::websocket::snapshot_write::copy::BinaryRows::new(rows.len() * 68);
    for row in rows {
        buf.row([
            &row.entity_id.to_be_bytes(),
            &row.chunk_index.to_be_bytes(),
            &row.x.to_be_bytes(),
            &row.z.to_be_bytes(),
            &row.dimension.to_be_bytes(),
            &row.region.to_be_bytes(),
        ]);
    }
    buf.insert(
        pool,
        "COPY location_state
        (entity_id, chunk_index, x, z, dimension, region) FROM STDIN (FORMAT BINARY)",
    )
    .await
}

pub(super) fn bind(
    rows: Vec<Model>,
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
    let mut entity_ids = Vec::with_capacity(rows.len());
    let mut chunks = Vec::with_capacity(rows.len());
    let mut xs = Vec::with_capacity(rows.len());
    let mut zs = Vec::with_capacity(rows.len());
    let mut dimensions = Vec::with_capacity(rows.len());
    let mut regions = Vec::with_capacity(rows.len());
    for model in rows {
        entity_ids.push(model.entity_id);
        chunks.push(model.chunk_index);
        xs.push(model.x);
        zs.push(model.z);
        dimensions.push(model.dimension);
        regions.push(model.region);
    }
    sqlx::query(sql)
        .bind(entity_ids)
        .bind(chunks)
        .bind(xs)
        .bind(zs)
        .bind(dimensions)
        .bind(regions)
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
    let conflict = [model(5000, 0, 1), model(100, 1, 1)];
    assert_eq!(copy_new(pool, &conflict).await?, None);
    assert_eq!(
        write(pool, vec![conflict[0].clone()], WriteSource::Live).await?,
        1
    );
    Ok(())
}
