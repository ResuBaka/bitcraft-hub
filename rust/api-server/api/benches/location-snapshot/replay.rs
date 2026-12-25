//! Offline SDK/handoff experiment. No listener or upstream connection.
use super::*;
use crate::claims::claim_location::{ClaimAtLocation, ClaimLocationSubscriptions};
use game_module::module_bindings::ClaimTileState;
use sea_orm::ConnectionTrait;
use spacetimedb_sdk::__codegen::{self as sdk, __sats::bsatn, __ws as ws};
use std::{
    env, fs,
    hint::black_box,
    io::{BufReader, Read},
    time::Instant,
};
use ws::common::{BsatnRowList, RowListLen};

// Fixed-size owned LocationState has no indirect allocations. This bounds one
// allocation, not the sum of simultaneously retained segments/regions.
const SEGMENT_ROWS: usize = (128 << 10) / size_of::<LocationState>();

struct CompleteSnapshot {
    parts: Vec<Vec<LocationState>>,
}

impl CompleteSnapshot {
    fn decode(
        lists: impl IntoIterator<Item = BsatnRowList>,
    ) -> Result<Option<Self>, bsatn::DecodeError> {
        let mut parts = Vec::new();
        let mut present = false;
        for list in lists {
            present = true;
            // This prototype specializes only the generated fixed-width row:
            // u64, u64, i32, i32, u32. Validate the entire framing before
            // accepting a list. An empty list is present; no list is absent.
            const WIDTH: usize = 28;
            use ws::common::RowSizeHint;
            let (hint, bytes) = list.into_inner();
            let good = bytes.len().is_multiple_of(WIDTH)
                && match hint {
                    RowSizeHint::FixedSize(n) => usize::from(n) == WIDTH,
                    RowSizeHint::RowOffsets(offsets) => {
                        offsets.len() == bytes.len() / WIDTH
                            && offsets
                                .iter()
                                .copied()
                                .eq((0..offsets.len()).map(|i| (i * WIDTH) as u64))
                    }
                };
            if !good {
                return Err(bsatn::DecodeError::Other(
                    "invalid location_state list boundaries".into(),
                ));
            }
            for chunk in bytes.chunks(WIDTH * SEGMENT_ROWS) {
                let mut part = Vec::with_capacity(chunk.len() / WIDTH);
                for bytes in chunk.chunks_exact(WIDTH) {
                    part.push(bsatn::from_slice(bytes)?);
                }
                parts.push(part);
            }
        }
        Ok(present.then_some(Self { parts }))
    }
}

fn rows(tables: Vec<ws::v2::SingleTableRows>) -> impl Iterator<Item = BsatnRowList> {
    tables.into_iter().map(|table| table.rows)
}

// Extract just the relevant QueryRows once, outside timed/profiled processes.
// Read only to the first matching SubscribeApplied, not the whole capture.
#[test]
#[ignore = "requires STDBCAP1 file and a fresh private output path"]
fn extract_fixture() {
    let mut input = BufReader::new(fs::File::open(env::var("LOCATION_CAPTURE").unwrap()).unwrap());
    let mut magic = [0; 8];
    input.read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"STDBCAP1");
    loop {
        let mut header = [0; 25];
        input
            .read_exact(&mut header)
            .expect("no location subscription in capture");
        let mut frame = vec![0; u64::from_le_bytes(header[16..24].try_into().unwrap()) as usize];
        input.read_exact(&mut frame).unwrap();
        if let ws::v2::ServerMessage::SubscribeApplied(sub) =
            bsatn::from_slice::<ws::v2::ServerMessage>(&frame).unwrap()
        {
            let tables: Vec<_> = sub
                .rows
                .tables
                .into_iter()
                .filter(|t| matches!(&t.table[..], "claim_tile_state" | "location_state"))
                .collect();
            if !tables.iter().any(|t| &t.table[..] == "location_state") {
                continue;
            }
            for t in &tables {
                println!("fixture {} {}", &t.table[..], t.rows.len());
            }
            let fixture = ws::v2::QueryRows {
                tables: tables.into(),
            };
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(env::var("LOCATION_FIXTURE").unwrap())
                .unwrap()
                .write_all(&bsatn::to_vec(&fixture).unwrap())
                .unwrap();
            return;
        }
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Merged,
    PerQuery,
    Compact,
}

fn checksum(rows: impl IntoIterator<Item = impl std::borrow::Borrow<LocationState>>) -> u64 {
    rows.into_iter().fold(0u64, |h, row| {
        let r = row.borrow();
        h.rotate_left(7)
            ^ r.entity_id.wrapping_mul(0x9e3779b97f4a7c15)
            ^ r.chunk_index.rotate_left(19)
            ^ u64::from(r.dimension)
            ^ (u64::from(r.x as u32) << 32 | u64::from(r.z as u32))
    })
}

struct Sample {
    decode: Duration,
    ready: Duration,
    borrowed_hash: u64,
    owned: CompleteSnapshot,
}

fn handoff(
    mode: Mode,
    locations: Vec<ws::v2::SingleTableRows>,
    index: &ClaimLocationSubscriptions,
) -> Sample {
    let start = Instant::now();
    // Both callbacks get every row in wire order. Never call locations_initial
    // per segment: it sets locations_initial_received, including on empty input.
    let borrowed = |rows: &mut dyn Iterator<Item = &LocationState>| {
        index.locations_initial(14, rows);
        index.finish_initial(14);
    };
    match mode {
        Mode::Merged | Mode::PerQuery => {
            let mut updates = Vec::<sdk::TableUpdate<LocationState>>::new();
            for list in rows(locations) {
                let part = sdk::parse_row_list_as_inserts(list).unwrap();
                match (mode, updates.last_mut()) {
                    (Mode::Merged, Some(merged)) => merged.append(part),
                    _ => updates.push(part),
                }
            }
            let decode = start.elapsed();
            // Cacheless initial inserts build the same (&[u8], &Row) event
            // list as into_event_diff. Hold it through borrowed dispatch.
            let diffs = updates
                .iter()
                .map(|u| u.into_event_diff())
                .collect::<Vec<_>>();
            black_box(&diffs);
            let iter = || {
                updates
                    .iter()
                    .flat_map(|u| u.inserts().iter().map(|r| &r.row))
            };
            let borrowed_hash = checksum(iter());
            borrowed(&mut iter());
            drop(diffs);
            let ready = start.elapsed();
            // SDK accessors now borrow rows; copying into the owned fixture is outside ready timing.
            let parts = updates
                .into_iter()
                .map(|u| u.inserts().iter().map(|r| r.row.clone()).collect())
                .collect();
            Sample {
                decode,
                ready,
                borrowed_hash,
                owned: CompleteSnapshot { parts },
            }
        }
        Mode::Compact => {
            let owned = CompleteSnapshot::decode(rows(locations)).unwrap().unwrap();
            let decode = start.elapsed();
            let borrowed_hash = checksum(owned.parts.iter().flatten());
            borrowed(&mut owned.parts.iter().flatten());
            Sample {
                decode,
                ready: start.elapsed(),
                borrowed_hash,
                owned,
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires private location snapshot fixture"]
async fn run() {
    let mode_name = env::var("LOCATION_MODE").unwrap();
    let mode = match mode_name.as_str() {
        "merged" => Mode::Merged,
        "per-query" => Mode::PerQuery,
        "compact" => Mode::Compact,
        _ => panic!("unknown mode"),
    };
    let fixture = fs::read(env::var("LOCATION_FIXTURE").unwrap()).unwrap();
    let query: ws::v2::QueryRows = bsatn::from_slice(&fixture).unwrap();
    drop(fixture);
    let (claims, locations): (Vec<_>, _) = query
        .tables
        .into_iter()
        .partition(|t| &t.table[..] == "claim_tile_state");
    assert!(!claims.is_empty() && !locations.is_empty());
    let count: usize = locations.iter().map(|t| t.rows.len()).sum();
    let index = ClaimLocationSubscriptions::default();
    index.reset(14);
    let claims: Vec<ClaimTileState> = rows(claims)
        .flat_map(|list| {
            sdk::parse_row_list_as_inserts::<ClaimTileState>(list)
                .unwrap()
                .inserts()
                .iter()
                .map(|r| r.row.clone())
                .collect::<Vec<_>>()
        })
        .collect();
    index.claims_initial(14, &claims);
    drop(claims);

    // Use the real key coalescing, snapshot batch limit, bounded DB queue and SQL
    // array builder. Optional PostgreSQL execution uses one connection and a
    // session-private table. Errors must abort the benchmark.
    let db = if let Ok(url) = env::var("LOCATION_TEST_URL") {
        let mut options = sea_orm::ConnectOptions::new(url);
        options
            .max_connections(1)
            .min_connections(1)
            .set_schema_search_path("pg_temp");
        let db = sea_orm::Database::connect(options).await.unwrap();
        db.execute_unprepared("CREATE TEMP TABLE location_state (entity_id bigint PRIMARY KEY, chunk_index bigint NOT NULL, x bigint NOT NULL, z bigint NOT NULL, dimension bigint NOT NULL, region smallint NOT NULL)").await.unwrap();
        db.execute_unprepared("INSERT INTO location_state VALUES (-1,0,0,0,1,14)")
            .await
            .unwrap();
        Some(db)
    } else {
        None
    };
    let (mut worker, mut ops) = super::tests::worker();
    worker.batch_size = 3000;
    let (sender, receiver) = tokio::sync::oneshot::channel::<CompleteSnapshot>();
    let writer = tokio::spawn(async move {
        let snap = receiver.await.unwrap();
        let writer_hash = checksum(snap.parts.iter().flatten());
        worker
            .handle_initial_rows(snap.parts.into_iter().flatten(), count, 14)
            .await;
        writer_hash
    });
    let drain = tokio::spawn(async move {
        let (mut writes, mut submitted, mut affected, mut queued_max) = (0, 0, 0, 0);
        while let Some(operation) = ops.recv().await {
            queued_max = queued_max.max(ops.len());
            let LocationStateDbOperation::Upsert(batch, WriteSource::Snapshot) = operation else {
                panic!("snapshot issued delete")
            };
            writes += 1;
            submitted += batch.len();
            let query = typed::bind(&batch, WriteSource::Snapshot);
            if let Some(ref db) = db {
                affected += query
                    .execute(db.get_postgres_connection_pool())
                    .await
                    .unwrap()
                    .rows_affected();
            } else {
                drop(black_box(query));
            }
        }
        (writes, submitted, affected, queued_max, db)
    });
    let t = Instant::now();
    let sample = handoff(mode, locations, &index);
    assert_ne!(index.lookup(14, 1, 0, 0), ClaimAtLocation::Unknown);
    let parts = sample.owned.parts.len();
    let largest = sample
        .owned
        .parts
        .iter()
        .map(Vec::capacity)
        .max()
        .unwrap_or(0);
    assert_eq!(
        sample.owned.parts.iter().map(Vec::len).sum::<usize>(),
        count
    );
    let handoff_time = t.elapsed();
    assert!(sender.send(sample.owned).is_ok());
    assert_eq!(writer.await.unwrap(), sample.borrowed_hash);
    let (writes, submitted, affected, queued_max, db) = drain.await.unwrap();
    let total = t.elapsed();
    if let Some(db) = db {
        let state = db.query_one_raw(sea_orm::Statement::from_string(sea_orm::DbBackend::Postgres,
            "SELECT count(*) FILTER (WHERE entity_id<>-1) AS n, bool_or(entity_id=-1 AND region=14) AS sentinel, sum(hashtextextended(row(entity_id,chunk_index,x,z,dimension,region)::text,0))::text AS hash FROM pg_temp.location_state"))
            .await.unwrap().unwrap();
        assert!(state.try_get::<bool>("", "sentinel").unwrap());
        println!(
            "db_rows={} db_writes={affected} db_hash={}",
            state.try_get::<i64>("", "n").unwrap(),
            state.try_get::<String>("", "hash").unwrap()
        );
    }
    println!(
        "location_replay mode={mode_name} rows={count} parts={parts} largest_capacity_rows={largest} decode_ms={:.3} ready_ms={:.3} handoff_ms={:.3} drain_ms={:.3} writes={writes} submitted={submitted} max_waiting_at_receive={queued_max} hash={:x}",
        sample.decode.as_secs_f64() * 1000.,
        sample.ready.as_secs_f64() * 1000.,
        handoff_time.as_secs_f64() * 1000.,
        total.as_secs_f64() * 1000.,
        sample.borrowed_hash
    );
}

#[test]
fn malformed_late_segment_cannot_publish_a_complete_snapshot() {
    use ws::common::RowSizeHint;
    let valid = BsatnRowList::new(
        RowSizeHint::FixedSize(28),
        vec![0; 28 * (SEGMENT_ROWS + 1)].into(),
    );
    let invalid = BsatnRowList::new(RowSizeHint::FixedSize(1), vec![0].into());
    assert!(CompleteSnapshot::decode([valid, invalid]).is_err());
    assert!(CompleteSnapshot::decode([]).unwrap().is_none());
    assert!(
        CompleteSnapshot::decode([BsatnRowList::default()])
            .unwrap()
            .unwrap()
            .parts
            .is_empty()
    );
}

#[tokio::test]
async fn interrupted_then_reconnected_snapshot_reaches_both_consumers_in_order() {
    use ws::common::RowSizeHint;
    let index = ClaimLocationSubscriptions::default();
    let (mut writer, mut ops) = super::tests::worker();
    let location = |x| LocationState {
        entity_id: 4,
        chunk_index: 1,
        dimension: 1,
        x,
        z: 0,
    };
    let list = |x| {
        BsatnRowList::new(
            RowSizeHint::FixedSize(28),
            bsatn::to_vec(&location(x)).unwrap().into(),
        )
    };
    let invalid = BsatnRowList::new(RowSizeHint::FixedSize(28), vec![0; 27].into());
    for (attempt, last) in [invalid, list(0)].into_iter().enumerate() {
        index.reset(14);
        index.claims_initial(
            14,
            &[ClaimTileState {
                entity_id: 4,
                claim_id: 19,
            }],
        );
        let result = CompleteSnapshot::decode([list(1), last]);
        if attempt == 0 {
            assert!(result.is_err());
            index.invalidate(14);
            assert_eq!(index.lookup(14, 1, 0, 0), ClaimAtLocation::Unknown);
            assert!(ops.try_recv().is_err());
            continue;
        }
        let snapshot = result.unwrap().unwrap();
        index.locations_initial(14, snapshot.parts.iter().flatten());
        index.finish_initial(14);
        assert_eq!(index.lookup(14, 1, 0, 0), ClaimAtLocation::Claim(19));
        let count = snapshot.parts.iter().map(Vec::len).sum();
        writer
            .handle_initial_rows(snapshot.parts.into_iter().flatten(), count, 14)
            .await;
        writer.handle_update(location(5), 14).await;
        writer.flush().await;
        for x in [0, 5] {
            let LocationStateDbOperation::Upsert(rows, _) = ops.try_recv().unwrap() else {
                panic!("unexpected delete")
            };
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].x, x);
        }
        assert!(ops.try_recv().is_err());
    }
}
