//! Standalone driver, compiled against each SDK and the same generated bindings.
use game_module::module_bindings::{
    DbConnection, DbUpdate, LocationState, LocationStateTableAccess, RemoteModule,
};
use spacetimedb_sdk::{
    __codegen::{
        self as sdk,
        __sats::bsatn,
        __ws::{common, v2},
        DbUpdate as _,
    },
    Table, TableWithPrimaryKey,
};
use std::{
    fs,
    hint::black_box,
    io::{BufReader, Read},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

fn digest<'a>(rows: impl Iterator<Item = &'a LocationState>) -> u64 {
    rows.fold(0u64, |a, r| {
        a.rotate_left(7)
            ^ r.entity_id
            ^ r.chunk_index
            ^ ((r.x as u32 as u64) << 32)
            ^ r.z as u32 as u64
            ^ r.dimension as u64
    })
}

fn snapshots(imp: &sdk::DbContextImpl<RemoteModule>, fixture: &str, rounds: usize) {
    let query: v2::QueryRows = bsatn::from_slice(&fs::read(fixture).unwrap()).unwrap();
    let tables: Vec<_> = query
        .tables
        .into_iter()
        .filter(|t| &t.table[..] == "location_state")
        .collect();
    assert_eq!(tables.len(), 3);
    let db: DbConnection = sdk::DbConnection::new(imp.clone());
    let borrowed = Arc::new(AtomicU64::new(0));
    let owned = Arc::new(AtomicU64::new(0));
    let b = borrowed.clone();
    db.db.location_state().on_initial_rows(move |_, rows| {
        b.fetch_add(digest(rows.iter()), Relaxed);
    });
    let o = owned.clone();
    db.db.location_state().on_initial_owned(move |_, rows| {
        o.fetch_add(digest(rows.iter()), Relaxed);
    });
    imp.offline_speed_register();
    let mut parse = Duration::ZERO;
    let mut apply = Duration::ZERO;
    for n in 0..=rounds {
        let q = v2::QueryRows {
            tables: tables
                .iter()
                .map(|t| v2::SingleTableRows {
                    table: t.table.clone(),
                    rows: t.rows.clone(),
                })
                .collect(),
        };
        let t = Instant::now();
        let update = DbUpdate::parse_initial_rows(black_box(q)).unwrap();
        let parsed = t.elapsed();
        let t = Instant::now();
        imp.offline_speed_apply(update, true);
        let applied = t.elapsed();
        if n != 0 {
            parse += parsed;
            apply += applied;
        }
    }
    assert_eq!(owned.load(Relaxed), borrowed.load(Relaxed));
    assert_ne!(owned.load(Relaxed), 0);
    println!(
        "case=snapshot parse_ns={} apply_ns={} total_ns={} hash={}",
        parse.as_nanos() / rounds as u128,
        apply.as_nanos() / rounds as u128,
        (parse + apply).as_nanos() / rounds as u128,
        owned.load(Relaxed)
    );
}

fn synthetic(pair: bool) -> Vec<u8> {
    let list = |x| {
        common::BsatnRowList::new(
            common::RowSizeHint::FixedSize(28),
            bsatn::to_vec(&LocationState {
                entity_id: 1,
                chunk_index: 7,
                x,
                z: 2,
                dimension: 1,
            })
            .unwrap()
            .into(),
        )
    };
    bsatn::to_vec(&v2::TransactionUpdate {
        query_sets: vec![v2::QuerySetUpdate {
            query_set_id: common::QuerySetId::new(1),
            tables: vec![v2::TableUpdate {
                table_name: "location_state".into(),
                rows: vec![v2::TableUpdateRows::PersistentTable(
                    v2::PersistentTableRows {
                        inserts: list(4),
                        deletes: if pair { list(3) } else { Default::default() },
                    },
                )]
                .into(),
            }]
            .into(),
        }]
        .into(),
    })
    .unwrap()
}

fn recorded(file: &str) -> Vec<Vec<u8>> {
    let mut f = BufReader::new(fs::File::open(file).unwrap());
    let mut magic = [0; 8];
    f.read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"STDBCAP1");
    let mut txs = Vec::new();
    loop {
        let mut h = [0; 25];
        if f.read(&mut h[..1]).unwrap() == 0 {
            break;
        }
        f.read_exact(&mut h[1..]).unwrap();
        let n = usize::try_from(u64::from_le_bytes(h[16..24].try_into().unwrap())).unwrap();
        let mut bytes = vec![0; n];
        f.read_exact(&mut bytes).unwrap();
        if bytes[0] == 4 {
            txs.push(bytes[1..].to_owned());
        } // ServerMessage::TransactionUpdate
    }
    assert!(!txs.is_empty());
    txs
}

fn live(imp: &sdk::DbContextImpl<RemoteModule>, name: &str, capture: &str, rounds: usize) {
    let txs = match name {
        "mixed" => recorded(capture),
        "insert" | "pair" => vec![synthetic(name == "pair")],
        _ => panic!(),
    };
    let db: DbConnection = sdk::DbConnection::new(imp.clone());
    let calls = Arc::new(AtomicU64::new(0));
    let i = calls.clone();
    db.db.location_state().on_insert(move |_, r| {
        black_box(r);
        i.fetch_add(1, Relaxed);
    });
    let u = calls.clone();
    db.db.location_state().on_update(move |_, a, b| {
        black_box((a, b));
        u.fetch_add(1, Relaxed);
    });
    let d = calls.clone();
    db.db.location_state().on_delete(move |_, r| {
        black_box(r);
        d.fetch_add(1, Relaxed);
    });
    imp.offline_speed_register();
    let pass = || {
        for tx in &txs {
            let msg: v2::TransactionUpdate = bsatn::from_slice(black_box(tx)).unwrap();
            imp.offline_speed_apply(DbUpdate::try_from(msg).unwrap(), false);
        }
    };
    pass();
    let t = Instant::now();
    for _ in 0..rounds {
        pass();
    }
    let total = t.elapsed().as_nanos();
    if name != "mixed" {
        assert_eq!(calls.load(Relaxed), rounds as u64 + 1);
    }
    println!(
        "case={name} total_ns={} frames={} calls={}",
        total / (rounds * txs.len()) as u128,
        txs.len(),
        calls.load(Relaxed)
    );
}

// wire14 format: repeated (message tag, u64 LE length, compression tag + frame).
// STDBCAP1 stores plaintext, so this uses the previous replay's reframed gzip
// members, identical for every SDK build, not network or disk throughput.
fn stream(imp: &sdk::DbContextImpl<RemoteModule>, filename: &str, rounds: usize) {
    let wire = fs::read(filename).unwrap();
    let mut input = &wire[..];
    let mut frames = Vec::new();
    while !input.is_empty() {
        let len = usize::try_from(u64::from_le_bytes(input[1..9].try_into().unwrap())).unwrap();
        let (frame, rest) = input[9..].split_at(len);
        frames.push(frame);
        input = rest;
    }
    let db: DbConnection = sdk::DbConnection::new(imp.clone());
    let borrowed = Arc::new(AtomicU64::new(0));
    let owned = Arc::new(AtomicU64::new(0));
    let b = borrowed.clone();
    db.db.location_state().on_initial_rows(move |_, rows| {
        b.fetch_add(digest(rows.iter()), Relaxed);
    });
    let o = owned.clone();
    db.db.location_state().on_initial_owned(move |_, rows| {
        o.fetch_add(digest(rows.iter()), Relaxed);
    });
    let calls = Arc::new(AtomicU64::new(0));
    let u = calls.clone();
    db.db.location_state().on_update(move |_, old, new| {
        black_box((old, new));
        u.fetch_add(1, Relaxed);
    });
    imp.offline_speed_register();
    let pass = || {
        for frame in &frames {
            match spacetimedb_sdk::unstable::streaming_decompression::streaming(black_box(frame))
                .unwrap()
            {
                v2::ServerMessage::SubscribeApplied(sub) => {
                    imp.offline_speed_apply(DbUpdate::parse_initial_rows(sub.rows).unwrap(), true)
                }
                v2::ServerMessage::TransactionUpdate(tx) => {
                    imp.offline_speed_apply(DbUpdate::try_from(tx).unwrap(), false)
                }
                msg => {
                    drop(black_box(msg));
                }
            }
        }
    };
    pass();
    let t = Instant::now();
    for _ in 0..rounds {
        pass();
    }
    let elapsed = t.elapsed().as_nanos();
    assert_ne!(owned.load(Relaxed), 0);
    assert_eq!(owned.load(Relaxed), borrowed.load(Relaxed));
    println!(
        "case=stream total_ns={} frames={} hash={} calls={}",
        elapsed / rounds as u128,
        frames.len(),
        owned.load(Relaxed),
        calls.load(Relaxed)
    );
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let imp = sdk::DbContextImpl::<RemoteModule>::offline_speed_context();
    let rounds = args[3].parse().unwrap();
    if args[1] == "snapshot" {
        snapshots(&imp, &args[2], rounds);
    } else if args[1] == "stream" {
        stream(&imp, &args[2], rounds);
    } else {
        live(&imp, &args[1], &args[2], rounds);
    }
}
