use super::*;
use futures::stream;
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DbBackend, MockDatabase, QueryOrder, Statement,
};
use std::collections::BTreeMap;

fn vault(entity_id: u64, ids: impl IntoIterator<Item = i32>) -> VaultState {
    VaultState {
        entity_id,
        collectibles: ids
            .into_iter()
            .map(|id| VaultCollectible {
                id,
                activated: true,
                count: 3,
            })
            .collect(),
    }
}

#[tokio::test]
#[ignore = "requires VAULT_TEST_DATABASE_URL; only uses temporary tables"]
async fn new_vault_copy_retries_a_moved_key_without_losing_other_rows() {
    let db = temp_db().await;
    exec(
        &db,
        "INSERT INTO vault_state_collectibles VALUES (1, 1500, false, 1, 8)",
    )
    .await;
    let input = stream::iter([Ok(vault(1, 0..2048))]);
    reconcile(&db, 7, 3000, input).await.unwrap();
    let rows = E::find().all(&db).await.unwrap();
    assert_eq!(rows.len(), 2048);
    assert!(
        rows.iter()
            .all(|r| r.region == 7 && r.count == 3 && r.activated)
    );
}

#[tokio::test]
async fn incomplete_snapshot_or_failed_upsert_never_removes_stale_keys() {
    for interrupted in [true, false] {
        let key = |id: i64| BTreeMap::from([("0".to_owned(), sea_orm::Value::from(id))]);
        let existing = |id: i32| {
            let bytes = [id.to_be_bytes().as_slice(), &[1], &3_i32.to_be_bytes()].concat();
            BTreeMap::from([
                ("0".to_owned(), sea_orm::Value::from(1_i64)),
                ("1".to_owned(), bytes.into()),
            ])
        };
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![key(1), key(999)]])
            .append_query_results([vec![existing(7), existing(9)]]);
        // One full batch (including stale key (1,9)), then one more entity.
        let mut input: Vec<_> = (1..=ENTITIES as u64 + 1)
            .map(|id| Ok(vault(id, [7])))
            .collect();
        let db = if interrupted {
            db.append_exec_results([sea_orm::MockExecResult {
                last_insert_id: 0,
                rows_affected: ENTITIES as u64 - 1,
            }])
        } else {
            db.append_exec_errors([DbErr::Custom("upsert failed".into())])
        }
        .into_connection();
        if interrupted {
            input.push(Err(DbErr::Custom("incomplete".into())));
        }
        // Fill a repair batch before the interruption or failed write.
        let result = reconcile(&db, 7, ENTITIES - 1, stream::iter(input)).await;
        assert!(result.is_err());
        let log = format!("{:?}", db.into_transaction_log());
        assert!(log.contains("INSERT INTO"));
        assert!(!log.contains("DELETE FROM"));
    }
}

async fn temp_db() -> DatabaseConnection {
    let mut opt = ConnectOptions::new(std::env::var("VAULT_TEST_DATABASE_URL").unwrap());
    // All statements (including the production reconciler's) resolve only
    // session-local tables; a reconnect cannot fall through to a real table.
    opt.max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .set_schema_search_path("pg_temp");
    let db = Database::connect(opt).await.unwrap();
    exec(&db,"CREATE TEMP TABLE vault_state_collectibles (entity_id bigint NOT NULL, id integer NOT NULL, activated boolean NOT NULL, count integer NOT NULL, region smallint NOT NULL, PRIMARY KEY(entity_id,id))").await;
    exec(&db, "CREATE INDEX ON vault_state_collectibles (region)").await;
    db
}
async fn exec(db: &DatabaseConnection, sql: &str) {
    db.execute_raw(Statement::from_string(DbBackend::Postgres, sql.to_owned()))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires VAULT_TEST_DATABASE_URL; only uses temporary tables"]
async fn postgres_entity_snapshot_rolls_back_sparse_repairs_on_delete_failure() {
    let db = temp_db().await;
    exec(
        &db,
        "INSERT INTO vault_state_collectibles VALUES (1,1,false,1,7),(1,2,true,3,7),(2,1,true,3,7)",
    )
    .await;
    exec(&db, "CREATE TEMP TABLE protected_key (entity_id bigint, id integer, FOREIGN KEY (entity_id,id) REFERENCES vault_state_collectibles)").await;
    exec(&db, "INSERT INTO protected_key VALUES (2,1)").await;
    let result = reconcile(&db, 7, 3000, stream::iter([Ok(vault(1, [1]))])).await;
    assert!(result.is_err());
    let rows = E::find()
        .order_by_asc(C::EntityId)
        .order_by_asc(C::Id)
        .all(&db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].count, 1);
    assert!(!rows[0].activated);
}

#[tokio::test]
#[ignore = "requires VAULT_TEST_DATABASE_URL; only uses temporary tables"]
async fn postgres_entity_snapshot_handles_moves_empty_removed_and_oversized_vaults() {
    let db = temp_db().await;
    exec(
        &db,
        "INSERT INTO vault_state_collectibles VALUES
        (1,8,false,1,7),(1,9,true,3,7),(1,10,true,3,7),(1,42,true,3,8),
        (2,1,true,3,7),(3,1,true,3,7),(4,5,false,1,8),
        (5,-200,true,3,7),(5,1,true,3,7),(5,65537,true,3,7),(5,100000,true,3,7)",
    )
    .await;
    let n = COLLECTIBLES as i32 + 2;
    let input = [
        vault(4, [5]),
        vault(2, []),
        vault(5, (0..n).rev().map(|n| n * 2)),
        vault(1, [9, 8]),
    ];
    reconcile(&db, 7, 3000, stream::iter(input.into_iter().map(Ok)))
        .await
        .unwrap();
    let got = E::find()
        .order_by_asc(C::EntityId)
        .order_by_asc(C::Id)
        .all(&db)
        .await
        .unwrap();
    let mut expected = vec![(1, 8, 7), (1, 9, 7), (1, 42, 8), (4, 5, 7)];
    expected.extend((0..n).map(|n| (5, n * 2, 7)));
    assert!(
        got.iter()
            .map(|m| (m.entity_id, m.id, m.region))
            .eq(expected)
    );
    assert!(got.iter().all(|m| m.activated && m.count == 3));
    // A complete empty snapshot deletes only this region.
    reconcile(&db, 7, 3000, stream::empty()).await.unwrap();
    let rest = E::find().all(&db).await.unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].region, 8);
}

#[tokio::test]
async fn packed_records_preserve_signed_values_and_reject_corrupt_groups() {
    let key = BTreeMap::from([("0".to_owned(), sea_orm::Value::from(1_i64))]);
    let record = [
        i32::MIN.to_be_bytes().as_slice(),
        &[0],
        &i32::MAX.to_be_bytes(),
    ]
    .concat();
    let mut invalid = record.clone();
    invalid[4] = 2;
    for (bytes, valid) in [
        (record.clone(), true),
        (record[..8].to_vec(), false),
        (invalid, false),
    ] {
        let group = BTreeMap::from([
            ("0".to_owned(), sea_orm::Value::from(1_i64)),
            ("1".to_owned(), bytes.into()),
        ]);
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![key.clone()]])
            .append_query_results([vec![group]])
            .into_connection();
        let mut row = vault(1, [i32::MIN]);
        row.collectibles[0].activated = false;
        row.collectibles[0].count = i32::MAX;
        let result = reconcile(&db, 7, 3000, stream::iter([Ok(row)])).await;
        assert_eq!(result.is_ok(), valid);
        assert_eq!(db.into_transaction_log().len(), 2);
    }
}

#[tokio::test]
#[ignore = "requires VAULT_TEST_DATABASE_URL; only uses temporary tables"]
async fn postgres_packed_vaults_group_sparse_ids_and_page_large_saved_vaults() {
    let db = temp_db().await;
    let limit = COLLECTIBLES as i32;
    // A row in another region sorts before this large vault. It must
    // neither consume space under the per-vault limit nor be pruned.
    exec(
        &db,
        "INSERT INTO vault_state_collectibles VALUES (1,-1,true,3,8)",
    )
    .await;
    exec(
        &db,
        &format!(
            "INSERT INTO vault_state_collectibles
         SELECT 1, id, true, 3, 7 FROM generate_series(0, {limit}) id"
        ),
    )
    .await;
    exec(
        &db,
        "INSERT INTO vault_state_collectibles VALUES
        (2,-2147483648,false,-1,7),(2,0,true,3,7),(2,2147483647,true,3,7),(2,7,true,3,8)",
    )
    .await;

    let groups = db
        .query_all_raw(packed_vaults(7, vec![1, 2]))
        .await
        .unwrap();
    let lengths: BTreeMap<_, _> = groups
        .into_iter()
        .map(|row| {
            (
                row.try_get_by_index::<i64>(0).unwrap(),
                row.try_get_by_index::<Vec<u8>>(1).unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        lengths,
        BTreeMap::from([(1, COLLECTIBLES * RECORD_BYTES), (2, 3 * RECORD_BYTES)])
    );

    // The oversized query must cover every saved key exactly once, without
    // turning the final record into an unbounded page.
    let pages = db
        .query_all_raw(packed_pages(7, vec![1], Some(0), Some(limit + 1)))
        .await
        .unwrap();
    let mut sizes: Vec<_> = pages
        .iter()
        .map(|r| r.try_get_by_index::<Vec<u8>>(1).unwrap().len())
        .collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [RECORD_BYTES, COLLECTIBLES * RECORD_BYTES]);

    // Keep both ends of a vault larger on disk than in the incoming snapshot.
    // Comparing a partial group twice would incorrectly mark matching keys stale.
    let rows = [vault(1, [0, limit]), vault(2, [i32::MIN, i32::MAX])];
    reconcile(&db, 7, 3000, stream::iter(rows.into_iter().map(Ok)))
        .await
        .unwrap();
    let saved = E::find()
        .order_by_asc(C::EntityId)
        .order_by_asc(C::Id)
        .all(&db)
        .await
        .unwrap();
    assert!(saved.iter().all(|row| row.activated && row.count == 3));
    assert!(saved.iter().map(|r| (r.entity_id, r.id, r.region)).eq([
        (1, -1, 8),
        (1, 0, 7),
        (1, limit, 7),
        (2, i32::MIN, 7),
        (2, 7, 8),
        (2, i32::MAX, 7)
    ]));
}
