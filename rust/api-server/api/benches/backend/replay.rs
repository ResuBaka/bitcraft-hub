//! Compressed and plain region transactions through live workers and real DB writes.
//! Run only against the disposable schema guarded by live_write_replay::schema.
use super::*;
use crate::inventory::bitcraft::InventoryStateWorker;
use crate::websocket::{ListenerRow, worker_channel};
use game_module::module_bindings::{InventoryState, PlayerActionState, StaminaState};
use rustix::time::{ClockId, clock_gettime};
use spacetimedb_sdk::__codegen as sdk;

fn cpu_ns() -> u64 {
    let t = clock_gettime(ClockId::ProcessCPUTime);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[tokio::test]
#[ignore = "private XP_WIRE and disposable XP_WRITE_TEST_URL"]
async fn replay_backend() {
    let (db, schema) = live_write_replay::schema().await;
    if std::env::var_os("XP_LEGACY_TRIGGER").is_none() {
        db.execute_unprepared(include_str!("../../../migration/src/xp_batch_trigger.sql"))
            .await
            .unwrap();
    }
    db.execute_unprepared("CREATE TABLE inventory (entity_id bigint PRIMARY KEY, pockets jsonb NOT NULL,
        inventory_index integer NOT NULL, cargo_index integer NOT NULL, owner_entity_id bigint NOT NULL,
        player_owner_entity_id bigint NOT NULL, region smallint NOT NULL);
        CREATE INDEX inv_owner ON inventory(owner_entity_id);
        CREATE INDEX inv_player_owner ON inventory(player_owner_entity_id);
        CREATE INDEX inv_region ON inventory(region)").await.unwrap();
    let wire = std::fs::read(std::env::var_os("XP_WIRE").unwrap()).unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(db.clone(), tx, Default::default());
    let reference = replay_input(&state);
    state.player_activity.reset(REGION);
    state.player_stats.reset(REGION);
    let delay = Duration::from_secs(60);
    let xp = ExperienceStateWorker::new(state.clone(), 1300, delay);
    let xp_tx = xp.tx();
    xp.start(&state.shutdown);
    let inventory = InventoryStateWorker::new(
        state.clone(),
        250,
        delay,
        crate::config::DatabaseConfig::default().inventory_snapshot_write_bytes,
    );
    let inventory_tx = inventory.tx();
    inventory.start(&state.shutdown);
    let (mobile_tx, mobile_rx) = worker_channel::shutdown_channel(&state.shutdown);
    crate::mobile_entity_state::bitcraft::start_worker_mobile_entity_state(
        state.clone(),
        mobile_rx,
    );
    let mut frames = &wire[..];
    let mut transactions = 0;
    let mut counts = [0usize; 5];
    let mono = || {
        let t = clock_gettime(ClockId::Monotonic);
        t.tv_sec as f64 + (t.tv_nsec as f64 / 1e9)
    };
    let begin = mono();
    let start = Instant::now();
    let cpu = cpu_ns();
    while !frames.is_empty() {
        let len = u64::from_le_bytes(frames[1..9].try_into().unwrap()) as usize;
        let tag = frames[0];
        let (bytes, rest) = frames[9..].split_at(len);
        frames = rest;
        if tag != 4 {
            continue;
        }
        let ServerMessage::TransactionUpdate(tx) = streaming(bytes).unwrap() else {
            continue;
        };
        transactions += 1;
        for table in sdk::transaction_update_iter_table_updates(tx) {
            // Match borrowed updates by primary key within the table. The timing
            // includes pairing; this is a replay adapter, not SDK callback dispatch.
            macro_rules! paired {
                ($ty:ty, $key:ident, $idx:expr, |$old:ident, $new:ident| $body:block) => {{
                    let diff = sdk::TableUpdate::<$ty>::parse_table_update(table).unwrap();
                    let mut deleted: Vec<_> = diff.deletes().iter().map(|d| &d.row).collect();
                    for insert in diff.inserts() {
                        let $new = &insert.row;
                        if let Some(i) = deleted.iter().position(|row| row.$key == $new.$key) {
                            let $old = deleted.remove(i);
                            counts[$idx] += 1;
                            $body
                        }
                    }
                }};
            }
            macro_rules! queue {
                ($ty:ty, $idx:expr, $tx:ident) => {
                    paired!($ty, entity_id, $idx, |old, new| {
                        $tx.send(
                            SpacetimeUpdateMessages::Update {
                                database_name: REGION,
                                event: None,
                                old: ListenerRow::old(old),
                                new: ListenerRow::live(new),
                            }
                            .into(),
                        )
                        .unwrap();
                    })
                };
            }
            match table.table_name.as_ref() {
                "experience_state" => queue!(ExperienceState, 0, xp_tx),
                "inventory_state" => queue!(InventoryState, 1, inventory_tx),
                "mobile_entity_state" => queue!(MobileEntityState, 2, mobile_tx),
                "player_action_state" => paired!(PlayerActionState, auto_id, 3, |_old, row| {
                    state.player_activity.insert(REGION, row.clone());
                }),
                "stamina_state" => paired!(StaminaState, entity_id, 4, |_old, row| {
                    state
                        .player_stats
                        .stamina(REGION, row.entity_id, Some(row.clone()));
                }),
                _ => {}
            }
        }
        if transactions % 32 == 0 {
            tokio::task::yield_now().await;
        }
    }
    state.shutdown.drain().await;
    state.ranking_system.shutdown().await;
    let elapsed = start.elapsed();
    let process_ms = (cpu_ns() - cpu) as f64 / 1e6;
    println!("perf_window={begin:.6},{:.6}", mono());
    let data = db.query_one_raw(Statement::from_string(DbBackend::Postgres,
        "SELECT (SELECT count(*) FROM player_experience_history WHERE location_status IS NOT NULL),
                (SELECT count(*) FROM experience_state), (SELECT count(*) FROM inventory)"))
        .await.unwrap().unwrap();
    let rows = [0, 1, 2].map(|i| data.try_get_by_index::<i64>(i).unwrap());
    let actual = entity::experience_state::Entity::find()
        .all(&db)
        .await
        .unwrap();
    let expected: HashMap<_, _> = reference
        .boards
        .iter()
        .map(|&(player, skill, xp)| ((player, skill as i32), xp as i32))
        .collect();
    // Every flush keeps the latest state per key. A transaction grouping many
    // flushes must still emit the intermediate scores via the state trigger.
    let mut expected_trigger = Vec::new();
    let mut last = HashMap::new();
    for batch in reference.boards.chunks(1300) {
        let changes: HashMap<_, _> = batch
            .iter()
            .map(|&(player, skill, xp)| ((player, skill as i32), xp as i32))
            .collect();
        for (key, xp) in changes {
            if last.insert(key, xp) != Some(xp) {
                expected_trigger.push((key.0, key.1, xp));
            }
        }
    }
    expected_trigger.sort_unstable();
    let mut expected_events: Vec<_> = reference
        .boards
        .iter()
        .map(|&(player, skill, xp)| (player, skill as i32, xp as i32))
        .collect();
    expected_events.sort_unstable();
    let mut trigger = Vec::new();
    let mut observed = Vec::new();
    for row in db
        .query_all_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT player_id, skill_id, experience, location_status IS NULL
         FROM player_experience_history ORDER BY 1,2,3",
        ))
        .await
        .unwrap()
    {
        let dest = if row.try_get_by_index::<bool>(3).unwrap() {
            &mut trigger
        } else {
            &mut observed
        };
        dest.push((
            row.try_get_by_index::<i64>(0).unwrap(),
            row.try_get_by_index::<i32>(1).unwrap(),
            row.try_get_by_index::<i32>(2).unwrap(),
        ));
    }
    live_write_replay::cleanup(&db, &schema).await;
    println!(
        "transactions={transactions} updates={counts:?} rows={rows:?} cpu_ms={process_ms:.2} wall={elapsed:?}"
    );
    assert_eq!(counts[0], reference.updates);
    assert_eq!(rows[0] as usize, reference.boards.len());
    assert!(trigger == expected_trigger, "trigger history diverged");
    assert!(observed == expected_events, "observed history diverged");
    assert_eq!(actual.len(), expected.len());
    assert!(
        actual
            .iter()
            .all(|row| expected.get(&(row.entity_id, row.skill_id)) == Some(&row.experience))
    );
    assert!(rows[1] > 0 && rows[2] > 0);
}
