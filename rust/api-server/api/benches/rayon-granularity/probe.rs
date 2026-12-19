use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{fs, hint::black_box, time::Instant};

#[global_allocator]
static ALLOC: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;

unsafe extern "C" {
    fn clock_gettime(id: i32, t: *mut [i64; 2]) -> i32;
}
fn cpu() -> u64 {
    let mut t = [0; 2];
    assert_eq!(unsafe { clock_gettime(2, &mut t) }, 0);
    (t[0] * 1_000_000_000 + t[1]) as u64
}
fn measure(mut f: impl FnMut(), n: usize) {
    f();
    let t = Instant::now();
    let c = cpu();
    for _ in 0..n {
        f()
    }
    let cpu_ns = cpu() - c;
    println!(
        "wall_ns={} cpu_ns={} iterations={n}",
        t.elapsed().as_nanos(),
        cpu_ns
    );
}
type Skill = (i32, i32);
struct Pair {
    old: Vec<Skill>,
    new: Vec<Skill>,
}
fn vec_from(p: &mut &[u8]) -> Vec<Skill> {
    let n = u32::from_le_bytes(p[..4].try_into().unwrap()) as usize;
    let v = p[4..4 + 8 * n]
        .chunks_exact(8)
        .map(|s| {
            (
                i32::from_le_bytes(s[..4].try_into().unwrap()),
                i32::from_le_bytes(s[4..].try_into().unwrap()),
            )
        })
        .collect();
    *p = &p[4 + 8 * n..];
    v
}
const MANY: usize = usize::MAX;
fn serial(p: &Pair) -> usize {
    let (a, b) = (&p.old, &p.new);
    if a.len() != b.len() {
        return MANY;
    }
    let Some(i) = a.iter().zip(b).position(|(x, y)| x != y) else {
        return 0;
    };
    if a[i].0 == b[i].0 && a[i + 1..] == b[i + 1..] {
        i + 1
    } else {
        MANY
    }
}
fn inner(p: &Pair) -> usize {
    if p.old.len() != p.new.len() {
        return MANY;
    }
    p.old
        .par_iter()
        .zip(&p.new)
        .enumerate()
        .with_min_len(8)
        .map(|(i, (a, b))| {
            if a == b {
                0
            } else if a.0 == b.0 {
                i + 1
            } else {
                MANY
            }
        })
        .reduce(
            || 0,
            |a, b| {
                if a == 0 {
                    b
                } else if b == 0 {
                    a
                } else {
                    MANY
                }
            },
        )
}
fn xp(case: &str, par: bool) {
    let raw = fs::read(std::env::var_os("XP_PAIRS").unwrap()).unwrap();
    let mut b = raw.as_slice();
    let mut pairs = vec![];
    while !b.is_empty() {
        pairs.push(Pair {
            old: vec_from(&mut b),
            new: vec_from(&mut b),
        })
    }
    assert_eq!(pairs.len(), 37649);
    assert!(pairs.iter().all(|p| p.new.len() == 20));
    let mut out = vec![0; pairs.len()];
    let run = |out: &mut [usize]| {
        if !par {
            for (p, v) in pairs.iter().zip(out.iter_mut()) {
                *v = serial(p)
            }
        } else if case == "xp-inner" {
            for (p, v) in pairs.iter().zip(out.iter_mut()) {
                *v = inner(p)
            }
        } else {
            let batch = if case == "xp-32" { 32 } else { pairs.len() };
            for (ps, os) in pairs.chunks(batch).zip(out.chunks_mut(batch)) {
                ps.par_iter()
                    .zip(os)
                    .with_min_len(8)
                    .for_each(|(p, v)| *v = serial(p));
            }
        }
        black_box(out);
    };
    run(&mut out);
    assert!(pairs.iter().zip(&out).all(|(p, &v)| serial(p) == v));
    measure(|| run(&mut out), if case == "xp-inner" { 1 } else { 10 });
}

#[derive(Serialize, Deserialize)]
struct Pocket {
    volume: i32,
    contents: Option<Stack>,
    locked: bool,
}
#[derive(Serialize, Deserialize)]
struct Stack {
    item_id: i32,
    quantity: i32,
    item_type: Kind,
    durability: Option<i32>,
}
#[derive(Serialize, Deserialize)]
enum Kind {
    Item,
    Cargo,
}
#[derive(Deserialize)]
struct Fixture {
    steps: Vec<Step>,
}
#[derive(Deserialize)]
struct Step {
    rows: Vec<Row>,
}
#[derive(Deserialize)]
struct Row {
    pockets: Vec<Pocket>,
}
fn inventory(par: bool, split: Option<usize>) {
    let f: Fixture =
        serde_json::from_slice(&fs::read(std::env::var_os("INVENTORY_JSON").unwrap()).unwrap())
            .unwrap();
    let encode = |r: &Row| serde_json::to_string(&r.pockets).unwrap();
    let run = |rows: &[Row]| -> Vec<String> {
        if par {
            rows.par_iter()
                .with_min_len(if split.is_some() { 1 } else { 8 })
                .map(encode)
                .collect()
        } else {
            rows.iter().map(encode).collect()
        }
    };
    assert!(!f.steps.is_empty() && f.steps.iter().all(|s| !s.rows.is_empty()));
    let batches: Vec<_> = f
        .steps
        .iter()
        .flat_map(|s| s.rows.chunks(split.unwrap_or(usize::MAX)))
        .collect();
    for rows in &batches {
        assert!(run(rows).into_iter().eq(rows.iter().map(encode)));
    }
    measure(
        || {
            for rows in &batches {
                black_box(run(rows));
            }
        },
        8,
    );
}
fn claims(par: bool) {
    // Same narrow tile distribution as the claim-location fixture, scaled to ~one region.
    let count = 365_667u32;
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut tiles: Vec<_> = (0..u64::from(count))
        .map(|i| {
            let x = (((next() >> 32) % 2048) as i32 - 1024) as u16;
            let z = (((next() >> 48) % 2048) as i32 - 1024) as u16;
            (
                i.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                (i / 32)
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407),
                (u32::from(x) << 16) | u32::from(z),
            )
        })
        .collect();
    tiles.sort_unstable_by_key(|x| x.0); // build() receives rows in ID order
    let run = || {
        let mut narrow = tiles.clone();
        if par {
            narrow.par_sort_unstable_by_key(|x| x.2)
        } else {
            narrow.sort_unstable_by_key(|x| x.2)
        }
        let ids: Vec<_> = narrow.iter().map(|x| x.0).collect();
        let mut by_id: Vec<_> = (0..count).collect();
        if par {
            by_id.par_sort_unstable_by_key(|&pos| ids[pos as usize])
        } else {
            by_id.sort_unstable_by_key(|&pos| ids[pos as usize])
        }
        (narrow, by_id)
    };
    let (n, p) = run();
    assert!(n.windows(2).all(|w| w[0].2 <= w[1].2));
    assert!(p.iter().map(|&i| n[i as usize]).eq(tiles.iter().copied()));
    drop((n, p));
    measure(
        || {
            black_box(run());
        },
        3,
    );
}
fn main() {
    let case = std::env::args().nth(1).unwrap();
    let t: usize = std::env::args().nth(2).unwrap().parse().unwrap();
    if t > 0 {
        rayon::ThreadPoolBuilder::new()
            .num_threads(t)
            .build_global()
            .unwrap();
    }
    match case.as_str() {
        "xp-inner" | "xp-32" | "xp-ready" => xp(&case, t > 0),
        "inventory" => inventory(t > 0, None),
        c if c.starts_with("inventory-") => inventory(t > 0, Some(c[10..].parse().unwrap())),
        "claims" => claims(t > 0),
        _ => unreachable!(),
    }
}
