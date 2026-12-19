use flate2::{bufread::GzDecoder, Compression, GzBuilder};
use std::{
    hint::black_box,
    io::{BufRead, BufReader, Read, Write},
};

#[global_allocator]
static ALLOC: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;

fn cpu_ns() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) },
        0
    );
    (t.tv_sec * 1_000_000_000 + t.tv_nsec) as u64
}

fn decode<R: BufRead>(r: R) {
    let mut gz = GzDecoder::new(r);
    black_box(gz.header().unwrap());
    let mut out = [0u8; 128];
    assert_eq!(gz.read(&mut out).unwrap(), 64);
    black_box(out);
    assert_eq!(gz.read(&mut out).unwrap(), 0);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let n: usize = args.next().unwrap().parse().unwrap();
    let buffered: bool = args.next().unwrap().parse().unwrap();
    let mut builder = GzBuilder::new();
    if n > 0 {
        builder = builder.filename(vec![b'x'; n]).comment(vec![b'y'; n]);
    }
    let mut enc = builder.write(Vec::new(), Compression::fast());
    enc.write_all(&[0x55; 64]).unwrap();
    let wire = enc.finish().unwrap();
    let run = || {
        let data = black_box(wire.as_slice());
        if buffered {
            decode(BufReader::with_capacity(256, data))
        } else {
            decode(data)
        }
    };
    for _ in 0..1000 {
        run()
    }
    let start = cpu_ns();
    for _ in 0..30_000 {
        run()
    }
    println!("ns_per_member={:.3}", (cpu_ns() - start) as f64 / 30_000.);
}
