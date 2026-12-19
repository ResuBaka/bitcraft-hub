use super::insert;
use entity::craft_activity::{ActiveModel, Column, Entity, Model};
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ConnectOptions, ConnectionTrait, Database,
    DatabaseConnection, EntityTrait, IntoActiveModel, QueryOrder, Set,
};
use std::time::{Duration, Instant};

async fn setup() -> (DatabaseConnection, String) {
    let schema = format!("craft_events_{}", rand::random::<u64>());
    let mut opts = ConnectOptions::new(std::env::var("CRAFT_ACTIVITY_TEST_URL").unwrap());
    opts.max_connections(1).set_schema_search_path(&schema);
    let db = Database::connect(opts).await.unwrap();
    let name: String = sea_orm::sqlx::query_scalar("SELECT current_database()")
        .fetch_one(db.get_postgres_connection_pool())
        .await
        .unwrap();
    assert_eq!(
        name, "craft_event_replay",
        "requires dedicated disposable database"
    );
    db.execute_unprepared(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    db.execute_unprepared(r#"CREATE TABLE craft_activity (
        id bigserial PRIMARY KEY, region smallint NOT NULL, timestamp timestamptz NOT NULL,
        event_type smallint NOT NULL, actor_entity_id bigint NOT NULL,
        progressive_action_entity_id bigint NOT NULL, building_entity_id bigint, claim_entity_id bigint,
        recipe_id integer, craft_count integer, progress integer, is_crit boolean);
        CREATE INDEX ON craft_activity(building_entity_id, region, timestamp, id);
        CREATE INDEX ON craft_activity(claim_entity_id, region, timestamp, id);
        CREATE INDEX ON craft_activity(progressive_action_entity_id, region, timestamp, id)"#)
        .await.unwrap();
    (db, schema)
}

async fn reset(db: &DatabaseConnection) {
    db.execute_unprepared("TRUNCATE craft_activity RESTART IDENTITY")
        .await
        .unwrap();
}

async fn stored(db: &DatabaseConnection) -> Vec<Model> {
    Entity::find()
        .order_by_asc(Column::Id)
        .all(db)
        .await
        .unwrap()
}

fn active(row: &Model) -> ActiveModel {
    let mut am = row.clone().into_active_model().reset_all();
    am.id = NotSet;
    am
}

fn cpu_ns() -> u64 {
    use rustix::time::{ClockId, clock_gettime};
    let t = clock_gettime(ClockId::ThreadCPUTime);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[tokio::test]
#[ignore = "private live batches; requires disposable PostgreSQL"]
async fn compare_craft_activity_inserts() {
    let capture: Vec<Vec<Model>> = serde_json::from_reader(std::io::BufReader::new(
        std::fs::File::open(std::env::var("CRAFT_ACTIVITY_FIXTURE").unwrap()).unwrap(),
    ))
    .unwrap();
    let batches: Vec<Vec<_>> = capture
        .iter()
        .map(|b| b.iter().map(active).collect())
        .collect();
    let expected: Vec<_> = capture.into_iter().flatten().collect();
    assert!(
        expected
            .windows(2)
            .all(|r| r[0].id.checked_add(1) == Some(r[1].id)),
        "fixture spans a gap in the source sequence"
    );
    println!(
        "\nmix {}",
        serde_json::json!({"seed":0, "sizes":batches.iter().map(Vec::len).collect::<Vec<_>>(),
        "inserts":expected.len(), "conflicts":0})
    );
    let (db, schema) = setup().await;
    // Match the live sequence start, then generate every ID independently.
    db.execute_unprepared(&format!(
        "ALTER SEQUENCE craft_activity_id_seq START WITH {}",
        expected[0].id
    ))
    .await
    .unwrap();
    for block in 0..=10 {
        for fixed in [block % 2 != 0, block % 2 == 0] {
            reset(&db).await;
            let mut ns = Vec::new();
            let mut cpu = 0;
            for batch in &batches {
                let cpu_start = cpu_ns();
                let start = Instant::now();
                let timeout = Duration::from_secs(30);
                if fixed {
                    tokio::time::timeout(timeout, insert::write(&db, batch))
                        .await
                        .unwrap()
                        .unwrap();
                } else {
                    tokio::time::timeout(
                        timeout,
                        Entity::insert_many(batch.clone()).exec_without_returning(&db),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                }
                let elapsed = start.elapsed().as_nanos() as u64;
                cpu += cpu_ns() - cpu_start;
                ns.push(elapsed);
            }
            assert_eq!(stored(&db).await, expected);
            if block > 0 {
                println!(
                    "sample {}",
                    serde_json::json!({
                        "block":block, "writer":if fixed {"unnest"} else {"values"}, "ns":ns, "cpu_ns":cpu
                    })
                );
            }
        }
    }
    db.execute_unprepared(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn craft_activity_insert_edge_cases() {
    let (db, schema) = setup().await;
    let mut batch: Vec<_> = (0..500)
        .map(|i| {
            active(&Model {
                id: 0,
                region: (i % 9) as i16,
                timestamp: chrono::DateTime::from_timestamp_micros(123456 - i)
                    .unwrap()
                    .into(),
                event_type: (i % 2) as i16,
                actor_entity_id: i64::MAX - i,
                progressive_action_entity_id: -i,
                building_entity_id: (i % 3 != 0).then_some(0),
                claim_entity_id: (i % 4 != 0).then_some(i64::MIN),
                recipe_id: (i % 5 != 0).then_some(i32::MIN),
                craft_count: (i % 6 != 0).then_some(0),
                progress: (i % 2 == 0).then_some(i32::MAX),
                is_crit: (i % 2 == 0).then_some(i % 4 == 0),
            })
        })
        .collect();
    batch[1] = batch[0].clone(); // Two identical events must both be appended.
    Entity::insert_many(batch.clone()).exec(&db).await.unwrap();
    let expected = stored(&db).await;
    reset(&db).await;
    // No uncertain commit here: hold the only connection so the timed-out
    // attempt cannot reach PostgreSQL. Retry the very same borrowed events.
    let held = db.get_postgres_connection_pool().acquire().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), insert::write(&db, &batch))
            .await
            .is_err()
    );
    drop(held);
    assert!(stored(&db).await.is_empty());
    insert::write(&db, &batch).await.unwrap();
    assert_eq!(stored(&db).await, expected);

    reset(&db).await;
    db.execute_unprepared("ALTER TABLE craft_activity ADD CHECK (event_type >= 0)")
        .await
        .unwrap();
    batch[499].event_type = Set(-1);
    assert!(insert::write(&db, &batch).await.is_err());
    assert!(stored(&db).await.is_empty()); // a late error rolls back all preceding rows
    batch[499].event_type = Set(1);
    insert::write(&db, &batch).await.unwrap();
    let rows = stored(&db).await;
    assert_eq!(rows.len(), expected.len());
    for (r, mut want) in rows.into_iter().zip(expected) {
        assert!(r.id > want.id); // sequence values from a failed INSERT are not reused
        want.id = r.id;
        assert_eq!(r, want);
    }

    reset(&db).await;
    db.execute_unprepared("ALTER TABLE craft_activity ALTER COLUMN claim_entity_id SET DEFAULT 42")
        .await
        .unwrap();
    for row in &mut batch {
        row.claim_entity_id = NotSet;
    }
    insert::write(&db, &batch).await.unwrap();
    assert!(
        stored(&db)
            .await
            .iter()
            .all(|r| r.claim_entity_id == Some(42))
    );
    reset(&db).await;
    for (i, row) in batch.iter_mut().enumerate() {
        row.claim_entity_id = Set(None);
        row.id = Set(1000 + i as i64);
    }
    insert::write(&db, &batch).await.unwrap();
    let rows = stored(&db).await;
    assert_eq!((rows[0].id, rows[499].id), (1000, 1499));
    assert!(rows.iter().all(|r| r.claim_entity_id.is_none()));
    insert::write(&db, &[]).await.unwrap();
    assert_eq!(stored(&db).await, rows);
    db.execute_unprepared(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}
