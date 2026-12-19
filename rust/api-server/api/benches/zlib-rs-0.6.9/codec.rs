// Outbound component probe: deterministic notification-shaped JSON, generated before timing.
use sockudo_ws::deflate::{DeflateConfig, DeflateContext};
use std::{hint::black_box, time::Duration};

#[global_allocator]
static ALLOC: mimalloc_safe::MiMalloc = mimalloc_safe::MiMalloc;

fn cpu() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) },
        0
    );
    Duration::new(t.tv_sec as _, t.tv_nsec as _)
}

// Isolate inflate from BSATN parsing/callbacks. Read and validate entire members,
// reusing output capacity so neither file I/O nor plaintext allocation dominates.
fn inflate(path: &str, subset: &str) {
    use flate2::bufread::GzDecoder;
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let bytes = std::fs::read(path).unwrap();
    let mut src = bytes.as_slice();
    let mut frames = Vec::new();
    while !src.is_empty() {
        let n = usize::try_from(u64::from_le_bytes(src[1..9].try_into().unwrap())).unwrap();
        let (wire, rest) = src[9..].split_at(n);
        if wire[0] == 2 && src[0] == (if subset == "gzip-tx" { 4 } else { 1 }) {
            frames.push(&wire[1..]);
        }
        src = rest;
    }
    assert_eq!(frames.len(), if subset == "gzip-tx" { 20521 } else { 6 });
    let mut plain = Vec::new();
    let mut pass = |mut hash: Option<&mut Sha256>| {
        for frame in &frames {
            plain.clear();
            GzDecoder::new(*frame).read_to_end(&mut plain).unwrap();
            if let Some(h) = hash.as_deref_mut() {
                h.update((plain.len() as u64).to_le_bytes());
                h.update(&plain);
            }
            black_box(&plain);
        }
    };
    let mut hash = Sha256::new();
    pass(Some(&mut hash));
    let start = cpu();
    for _ in 0..6 {
        pass(None);
    }
    println!(
        "cpu_ms_per_1000={:.5} hash={:x}",
        (cpu() - start).as_secs_f64() * 1e6 / (frames.len() * 6) as f64,
        hash.finalize()
    );
}

fn main() {
    if let Some(path) = std::env::args().nth(1) {
        return inflate(&path, &std::env::args().nth(2).unwrap());
    }
    let messages: Vec<_> = (0..20_000u64).map(|i| {
        format!(r#"{{"t":"TotalExperience","c":{{"user_id":{},"experience":{},"experience_per_hour":{},"rank":{}}}}}"#,
                12400000000 + i % 127, 1304000 + i * 23, 3100 + i % 579, 100 + i % 67)
    }).collect();
    let config = DeflateConfig {
        compression_level: 1,
        ..Default::default()
    };
    let pass = |check: bool| {
        let mut sender = DeflateContext::server(config.clone());
        let mut receiver = check.then(|| DeflateContext::client(config.clone()));
        let mut size = 0u64;
        for message in &messages {
            if let Some(bytes) = sender.compress(black_box(message.as_bytes())).unwrap() {
                size += bytes.len() as u64;
                if let Some(dec) = receiver.as_mut() {
                    assert_eq!(
                        &dec.decompress(&bytes, 1024).unwrap()[..],
                        message.as_bytes()
                    );
                }
            } else {
                size += message.len() as u64;
            }
        }
        size
    };
    let size = pass(true);
    assert_eq!(pass(false), size);
    let start = cpu();
    for _ in 0..12 {
        assert_eq!(pass(false), size);
    }
    println!(
        "cpu_ms_per_1000={:.5} payload_bytes={size}",
        (cpu() - start).as_secs_f64() * 1e6 / (messages.len() * 12) as f64
    );
}
