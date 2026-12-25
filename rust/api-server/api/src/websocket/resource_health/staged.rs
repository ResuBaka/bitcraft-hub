//! Complete health snapshots only. Live messages still use the ordered batched writer.
use super::{BATCH, Block, Region};
use sea_orm::{
    DatabaseConnection, DbErr, RuntimeErr,
    sqlx::{self, Acquire, PgConnection},
};
use std::time::Instant;

const HEADER: &[u8] = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0";
const ROW_BYTES: usize = 2 + 3 * 4 + 8 + 2 + 4;

async fn copy_blocks(
    conn: &mut PgConnection,
    region: Region,
    blocks: Vec<Block>,
) -> sqlx::Result<u64> {
    let mut copy = conn
        .copy_in_raw(
            "COPY pg_temp.health_stage (entity_id, region, health) FROM STDIN (FORMAT BINARY)",
        )
        .await?;
    let mut buf = Vec::with_capacity(HEADER.len() + BATCH * ROW_BYTES + 2);
    buf.extend_from_slice(HEADER);
    let mut expected = 0;
    for block in blocks {
        expected += block.ids.len() as u64;
        for row in block.into_rows(region) {
            buf.extend_from_slice(&3_i16.to_be_bytes());
            buf.extend_from_slice(&8_i32.to_be_bytes());
            buf.extend_from_slice(&row.entity_id.to_be_bytes());
            buf.extend_from_slice(&2_i32.to_be_bytes());
            buf.extend_from_slice(&region.to_be_bytes());
            buf.extend_from_slice(&4_i32.to_be_bytes());
            buf.extend_from_slice(&row.health.to_be_bytes());
        }
        copy.send(buf.as_slice()).await?;
        buf.clear();
    }
    // An empty snapshot must still send the header and trailer.
    buf.extend_from_slice(&(-1_i16).to_be_bytes());
    copy.send(buf.as_slice()).await?;
    let copied = copy.finish().await?;
    if copied != expected {
        return Err(sqlx::Error::Protocol(
            "incomplete resource health COPY".into(),
        ));
    }
    Ok(copied)
}

async fn apply(conn: &mut PgConnection, region: Region) -> sqlx::Result<(bool, u64, u64)> {
    // Reject duplicate keys before any target writes; build the index after COPY.
    sqlx::query("CREATE UNIQUE INDEX ON pg_temp.health_stage (entity_id)")
        .execute(&mut *conn)
        .await?;
    sqlx::query("ANALYZE pg_temp.health_stage")
        .execute(&mut *conn)
        .await?;
    // Seek to the first region at or above the target. An equality EXISTS
    // can scan millions of earlier rows when each region is common.
    let cold_merge = sqlx::query_scalar::<_, bool>(
        "SELECT current_setting('server_version_num')::integer >= 150000
            AND (SELECT region FROM resource_health_state
                 WHERE region >= $1 ORDER BY region LIMIT 1) IS DISTINCT FROM $1",
    )
    .bind(region)
    .fetch_one(&mut *conn)
    .await?;

    // One health worker serializes all regions. An empty region has no stale
    // keys to prune, but an incoming key may belong to another region.
    if cold_merge {
        let written = sqlx::query(
            "MERGE INTO resource_health_state dst USING pg_temp.health_stage src
             ON dst.entity_id = src.entity_id
             WHEN MATCHED AND (dst.region, dst.health) IS DISTINCT FROM (src.region, src.health)
                THEN UPDATE SET region = src.region, health = src.health
             WHEN NOT MATCHED THEN INSERT (entity_id, region, health)
                VALUES (src.entity_id, src.region, src.health)",
        )
        .execute(&mut *conn)
        .await?
        .rows_affected();
        return Ok((true, written, 0));
    }

    // On restart almost all nodes are unchanged. Compare both directions in
    // one pass, filtering the saved side *before* the join. Health is NOT NULL
    // on both sides, so NULL in the diff means the node has disappeared.
    sqlx::query(
        "CREATE TEMP TABLE health_diff ON COMMIT DROP AS
         SELECT entity_id, src.health FROM pg_temp.health_stage src
         FULL JOIN (
             SELECT entity_id, health FROM resource_health_state WHERE region = $1
         ) old USING (entity_id)
         WHERE src.health IS DISTINCT FROM old.health",
    )
    .bind(region)
    .execute(&mut *conn)
    .await?;
    // Let PostgreSQL choose indexed deletes for a small diff and a join for
    // a large replacement (including an empty incoming snapshot).
    sqlx::query("ANALYZE pg_temp.health_diff")
        .execute(&mut *conn)
        .await?;
    let written = sqlx::query_scalar::<_, i64>(update_then_insert!(
        "SELECT entity_id, $1::smallint, health FROM pg_temp.health_diff WHERE health IS NOT NULL"
    ))
    .bind(region)
    .fetch_one(&mut *conn)
    .await?;
    // Check once before the join: stale statistics can put the entire
    // region on the outer side even when the diff has no deletions.
    let deleted = sqlx::query(
        "DELETE FROM resource_health_state dst USING pg_temp.health_diff diff
         WHERE diff.health IS NULL AND dst.entity_id = diff.entity_id AND dst.region = $1
           AND EXISTS (SELECT FROM pg_temp.health_diff WHERE health IS NULL)",
    )
    .bind(region)
    .execute(&mut *conn)
    .await?;
    Ok((false, written as u64, deleted.rows_affected()))
}

pub(super) async fn reconcile(
    db: &DatabaseConnection,
    region: Region,
    blocks: Vec<Block>,
) -> Result<(), DbErr> {
    run(db, region, blocks)
        .await
        .map_err(|e| DbErr::Exec(RuntimeErr::SqlxError(e.into())))
}

async fn run(db: &DatabaseConnection, region: Region, blocks: Vec<Block>) -> sqlx::Result<()> {
    let started = Instant::now();
    // Cancellation during COPY can leave a partial protocol frame. Only return
    // this connection to the pool after the transaction finishes cleanly.
    let mut conn = scopeguard::guard(
        db.get_postgres_connection_pool().acquire().await?,
        |mut conn| conn.close_on_drop(),
    );
    let mut tx = conn.begin().await?;
    sqlx::query(
        "CREATE TEMP TABLE health_stage (
        entity_id bigint NOT NULL, region smallint NOT NULL, health integer NOT NULL
    ) ON COMMIT DROP",
    )
    .execute(&mut *tx)
    .await?;
    let copied = copy_blocks(&mut tx, region, blocks).await?;
    let (cold_merge, written, deleted) = apply(&mut tx, region).await?;
    tx.commit().await?;
    drop(scopeguard::ScopeGuard::into_inner(conn));

    // Large snapshot queues have just drained. glibc can retain their freed
    // pages in multiple arenas indefinitely under small, steady live writes.
    // Ask once per large reconciliation, off the async executor and after COMMIT.
    #[cfg(all(feature = "system-allocator", target_os = "linux", target_env = "gnu"))]
    if copied >= 100_000 {
        let _ = tokio::task::spawn_blocking(|| {
            // SAFETY: malloc_trim is thread-safe and takes only a padding size.
            unsafe { libc::malloc_trim(0) }
        })
        .await;
    }
    tracing::info!(
        region,
        cold_merge,
        copied,
        written,
        deleted,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "Reconciled staged resource health snapshot"
    );
    Ok(())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires RESOURCE_HEALTH_TEST_URL; uses PostgreSQL temporary tables"]
async fn cold_and_warm_snapshots_move_ids_prune_only_their_region_and_reject_duplicates()
-> anyhow::Result<()> {
    use super::ResourceHealthState;
    use sea_orm::{ConnectOptions, ConnectionTrait, Database};

    let mut opts = ConnectOptions::new(std::env::var("RESOURCE_HEALTH_TEST_URL")?);
    opts.max_connections(1).set_schema_search_path("pg_temp");
    let db = Database::connect(opts).await?;
    db.execute_unprepared(
        "CREATE TEMP TABLE resource_health_state (
        entity_id bigint PRIMARY KEY, region smallint NOT NULL, health integer NOT NULL);
        CREATE INDEX ON resource_health_state (region);
        INSERT INTO resource_health_state VALUES (-1, 8, 3), (-2, 8, 4), (-3, 8, 5)",
    )
    .await?;
    let hp = |entity_id, health| ResourceHealthState { entity_id, health };
    let mut rows: Vec<_> = (0..BATCH as u64).map(|id| hp(id, 1)).collect();
    rows.push(hp(u64::MAX, i32::MIN));
    reconcile(&db, 7, Block::pack(rows)).await?;
    let pool = db.get_postgres_connection_pool();
    let read = || {
        sqlx::query_as::<_, (i64, i16, i32)>(
            "SELECT entity_id,region,health FROM resource_health_state ORDER BY entity_id",
        )
        .fetch_all(pool)
    };
    let got = read().await?;
    assert_eq!(got.len(), BATCH + 3);
    assert_eq!(got[2], (-1, 7, i32::MIN));
    reconcile(
        &db,
        7,
        Block::pack(vec![hp(0, 1), hp(u64::MAX, i32::MAX), hp(u64::MAX - 1, 0)]),
    )
    .await?;
    let expected = vec![(-3, 8, 5), (-2, 7, 0), (-1, 7, i32::MAX), (0, 7, 1)];
    assert_eq!(read().await?, expected);
    // An absent region past the end of the index and an update-only
    // snapshot must both leave all other keys intact.
    reconcile(&db, 9, Vec::new()).await?;
    for (health, expected_updates) in [(1, 0), (2, 1), (1, 1)] {
        let mut tx = pool.begin().await?;
        sqlx::query("CREATE TEMP TABLE health_stage (LIKE resource_health_state) ON COMMIT DROP")
            .execute(&mut *tx)
            .await?;
        copy_blocks(
            &mut tx,
            7,
            Block::pack(vec![
                hp(0, health),
                hp(u64::MAX, i32::MAX),
                hp(u64::MAX - 1, 0),
            ]),
        )
        .await?;
        let (_, updated, deleted) = apply(&mut tx, 7).await?;
        assert_eq!((updated, deleted), (expected_updates, 0));
        tx.commit().await?;
    }
    assert_eq!(read().await?, expected);
    // Both sides contain the same HP for distinct IDs. The new ID must
    // still be inserted, and only the missing ID in this region pruned.
    {
        let mut tx = pool.begin().await?;
        sqlx::query("CREATE TEMP TABLE health_stage (LIKE resource_health_state) ON COMMIT DROP")
            .execute(&mut *tx)
            .await?;
        copy_blocks(
            &mut tx,
            7,
            Block::pack(vec![hp(4, 1), hp(u64::MAX, i32::MAX), hp(u64::MAX - 1, 0)]),
        )
        .await?;
        assert_eq!(apply(&mut tx, 7).await?, (false, 1, 1));
        tx.commit().await?;
    }
    let expected = vec![(-3, 8, 5), (-2, 7, 0), (-1, 7, i32::MAX), (4, 7, 1)];
    assert_eq!(read().await?, expected);

    // Check failure inside a caller-owned transaction so we can inspect the
    // session-local table after rollback, even when COPY or indexing fails.
    {
        let mut tx = pool.begin().await?;
        sqlx::query("CREATE TEMP TABLE health_stage (LIKE resource_health_state) ON COMMIT DROP")
            .execute(&mut *tx)
            .await?;
        copy_blocks(&mut tx, 7, Block::pack(vec![hp(0, 2), hp(0, 3)])).await?;
        assert!(apply(&mut tx, 7).await.is_err());
        tx.rollback().await?;
    }
    assert_eq!(read().await?, expected);
    reconcile(&db, 7, Vec::new()).await?;
    assert_eq!(read().await?, [(-3, 8, 5)]);

    // The production path must not publish a snapshot invalidation on failure.
    // Do this last: a failed COPY transaction discards the pooled connection.
    let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
    let state = crate::AppState::new(db, out, Default::default());
    let _watcher = state
        .subscribe_test_client(&[("resource_health", None)])
        .await;
    let duplicate = super::Msg::Initial {
        database_name: 7,
        data: vec![hp(1, 2), hp(1, 3)],
        batches: None,
    };
    assert!(
        super::persist(&state, &mut super::Pending::new(), duplicate.into())
            .await
            .is_err()
    );
    assert!(events.try_recv().is_err());
    Ok(())
}
