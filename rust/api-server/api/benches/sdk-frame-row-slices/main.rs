use bytes::{Bytes, BytesMut};
use futures_channel::mpsc::{UnboundedSender, unbounded};
use game_module::module_bindings::*;
use spacetimedb_sdk::{
    __codegen::{
        self as sdk,
        __sats::{Serialize, bsatn},
        __ws::v2::ServerMessage,
    },
    EventTable, Table, TableWithPrimaryKey,
};
use std::{
    cell::{Cell, RefCell},
    env, fs,
    hint::black_box,
    io::{BufWriter, Write},
};
include!("shared.rs");

thread_local! {
    static CALLS: Cell<usize> = const { Cell::new(0) };
    static OUTPUT: RefCell<Option<BufWriter<fs::File>>> = const { RefCell::new(None) };
}
#[cfg(not(feature = "alloc-count"))]
#[global_allocator]
static GLOBAL: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;

#[cfg(feature = "alloc-count")]
mod alloc {
    use mimalloc_safe::MiMalloc;
    use std::{
        alloc::{GlobalAlloc, Layout},
        cell::Cell,
    };
    thread_local! {
        pub static LIVE: Cell<isize> = const { Cell::new(0) };
        pub static CALLS: Cell<u64> = const { Cell::new(0) };
    }
    struct Counter;
    #[global_allocator]
    static GLOBAL: Counter = Counter;
    unsafe impl GlobalAlloc for Counter {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            CALLS.set(CALLS.get() + 1);
            LIVE.set(LIVE.get() + l.size() as isize);
            unsafe { MiMalloc.alloc(l) }
        }
        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
            CALLS.set(CALLS.get() + 1);
            LIVE.set(LIVE.get() + l.size() as isize);
            unsafe { MiMalloc.alloc_zeroed(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            LIVE.set(LIVE.get() - l.size() as isize);
            unsafe { MiMalloc.dealloc(p, l) }
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            CALLS.set(CALLS.get() + 1);
            LIVE.set(LIVE.get() + n as isize - l.size() as isize);
            unsafe { MiMalloc.realloc(p, l, n) }
        }
    }
}
fn field(w: &mut impl Write, s: &[u8]) {
    w.write_all(&(s.len() as u64).to_le_bytes()).unwrap();
    w.write_all(s).unwrap();
}
fn callback<const CHECK: bool, const TIME: bool, R: Serialize>(
    kind: u8,
    table: &str,
    a: &R,
    b: Option<&R>,
) {
    CALLS.set(CALLS.get() + 1);
    if CHECK {
        OUTPUT.with_borrow_mut(|w| {
            let w = w.as_mut().unwrap();
            w.write_all(&[kind]).unwrap();
            field(w, table.as_bytes());
            field(w, &bsatn::to_vec(a).unwrap());
            if let Some(b) = b {
                field(w, &bsatn::to_vec(b).unwrap());
            }
        });
    } else {
        black_box((a, b));
    }
}
// As in tokio-websockets' codec, a split BytesMut is frozen into a payload.
// Each frame has its own allocation, never a view onto the fixture.
fn frame(s: &[u8], capacity: usize) -> Bytes {
    let mut b = BytesMut::with_capacity(s.len().max(capacity));
    b.extend_from_slice(s);
    b.split_to(s.len()).freeze()
}
fn enqueue(s: &[u8], capacity: usize, q: &UnboundedSender<ServerMessage>) {
    let m = spacetimedb_sdk::replay_frame(black_box(&frame(s, capacity)), q).unwrap();
    q.unbounded_send(m).unwrap();
}
fn deliver(c: &Ctx, msg: ServerMessage) {
    let ServerMessage::TransactionUpdate(tx) = msg else {
        panic!("expected tx")
    };
    c.replay_tx(DbUpdate::try_from(tx).unwrap());
}
fn main() {
    let argv: Vec<_> = env::args().collect();
    let bytes = fs::read(&argv[1]).unwrap();
    let mut src = &bytes[..];
    let mut frames = Vec::new();
    while !src.is_empty() {
        let n = u64::from_le_bytes(src[1..9].try_into().unwrap()) as usize;
        let (f, next) = src[9..].split_at(n);
        if argv[2] == "all" || (src[0] == 4 && (argv[2] == "mixed" || f[0] == 0)) {
            frames.push((src[0], f));
        }
        src = next;
    }
    let (tx, mut rx) = unbounded();
    match argv[3].as_str() {
        "dump" => {
            OUTPUT.with_borrow_mut(|w| {
                *w = Some(BufWriter::new(fs::File::create_new(&argv[4]).unwrap()))
            });
            let c = context::<true, false>();
            for &(tag, f) in &frames {
                enqueue(f, 0, &tx);
                let m = rx.try_recv().unwrap();
                OUTPUT.with_borrow_mut(|w| {
                    let w = w.as_mut().unwrap();
                    w.write_all(&[0, tag]).unwrap();
                    field(w, &bsatn::to_vec(&m).unwrap());
                });
                if tag == 4 {
                    deliver(&c, m);
                }
            }
            OUTPUT.with_borrow_mut(|w| w.as_mut().unwrap().flush().unwrap());
            println!("frames={} callbacks={}", frames.len(), CALLS.get());
        }
        "cpu" => {
            let c = context::<false, false>();
            let batch = argv.get(4).map(|a| a.parse().unwrap()).unwrap_or(1);
            let mut run = || {
                for chunk in frames.chunks(batch) {
                    for &(_, f) in chunk {
                        enqueue(f, 0, &tx);
                    }
                    for _ in chunk {
                        deliver(&c, rx.try_recv().unwrap());
                    }
                }
            };
            run();
            #[cfg(feature = "alloc-count")]
            alloc::CALLS.set(0);
            let start = cpu_ns();
            for _ in 0..4 {
                run();
            }
            let elapsed = cpu_ns() - start;
            #[cfg(feature = "alloc-count")]
            println!("allocations={}", alloc::CALLS.get() / 4);
            println!("frames={} cpu_ns_4passes={elapsed}", frames.len());
        }
        #[cfg(feature = "alloc-count")]
        "memory" => {
            let n: usize = argv[4].parse().unwrap();
            let cap = argv[5].parse().unwrap();
            let start = alloc::LIVE.get();
            let mut total_wire = 0usize;
            for &(_, s) in frames.iter().cycle().take(n) {
                enqueue(s, cap, &tx);
                total_wire += s.len();
            }
            let live = alloc::LIVE.get() - start;
            for _ in 0..n {
                black_box(rx.try_recv().unwrap());
            }
            println!(
                "queued={n} wire_bytes={total_wire} backing_min={cap} queued_live_bytes={live} after_drain={}",
                alloc::LIVE.get() - start
            );
        }
        _ => panic!("bad mode"),
    }
}
