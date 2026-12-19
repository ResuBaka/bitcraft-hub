//! Linux receive-path probe. The Python driver supplies a private loopback CA and
//! message sizes. Only the transport sees these synthetic (already-sized) payloads.
use anyhow::{Result, ensure};
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use rustls_platform_verifier::BuilderVerifierExt;
use std::{
    env, fs,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ClientConfig, ServerConfig, crypto::ring, pki_types::pem::PemObject},
};
use tokio_websockets::{
    ClientBuilder, Connector, Limits, MaybeTlsStream, Message, ServerBuilder, WebSocketStream,
};

fn clock(id: libc::clockid_t) -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(unsafe { libc::clock_gettime(id, &mut ts) }, 0);
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

struct Shape {
    snaps: Vec<usize>,
    live: Vec<usize>,
    group: usize,
    batch_flush: bool,
}

impl Shape {
    fn snapshot_passes(&self) -> usize {
        if self.group == 1 { 16 } else { 64 }
    }
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(tcp: S, shape: &Shape, prime: bool) -> Result<()> {
    let (_, mut ws) = ServerBuilder::new().accept(tcp).await?;
    let frames: Vec<_> = shape
        .snaps
        .iter()
        .enumerate()
        .map(|(i, n)| Bytes::from(vec![i as u8; *n]))
        .collect();
    ws.send(Message::binary("ready")).await?;
    if prime {
        return Ok(());
    }
    ensure!(&ws.next().await.unwrap()?.as_payload()[..] == b"go");
    for _ in 0..shape.snapshot_passes() {
        for f in &frames {
            ws.send(Message::binary(f.clone())).await?;
        }
    }
    ensure!(&ws.next().await.unwrap()?.as_payload()[..] == b"live");
    for (group, sizes) in shape.live.chunks(shape.group).enumerate() {
        std::thread::sleep(Duration::from_micros(500));
        let pending: Vec<_> = sizes
            .iter()
            .enumerate()
            .map(|(j, &n)| {
                let mut b = vec![0; n];
                b[8..16].copy_from_slice(&((group * shape.group + j) as u64).to_le_bytes());
                b
            })
            .collect();
        let ready = clock(libc::CLOCK_MONOTONIC).to_le_bytes();
        for mut b in pending {
            b[..8].copy_from_slice(&ready);
            ws.feed(Message::binary(b)).await?;
            if !shape.batch_flush {
                ws.flush().await?;
            }
        }
        if shape.batch_flush {
            ws.flush().await?;
        }
    }
    Ok(())
}

async fn server(mode: &str, shape: &Shape) -> Result<()> {
    let tcp = TcpListener::bind("127.0.0.1:0").await?;
    let cfg = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![tokio_rustls::rustls::pki_types::CertificateDer::from_pem_file("server.pem")?],
            tokio_rustls::rustls::pki_types::PrivateKeyDer::from_pem_file("server.key")?,
        )?;
    let accept = TlsAcceptor::from(Arc::new(cfg));
    println!("{}", tcp.local_addr()?.port());
    for prime in [true, false] {
        let (s, _) = tcp.accept().await?;
        s.set_nodelay(true)?;
        if mode.starts_with("ws") {
            send(s, shape, prime).await?
        } else {
            let tls = accept.accept(s).await?;
            if !prime {
                let session = tls.get_ref().1;
                println!(
                    "version={:?} cipher={:?}",
                    session.protocol_version().unwrap(),
                    session.negotiated_cipher_suite().unwrap().suite()
                );
            }
            send(tls, shape, prime).await?
        }
    }
    Ok(())
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    mut ws: WebSocketStream<S>,
    shape: &Shape,
) -> Result<()> {
    let cpu = clock(libc::CLOCK_THREAD_CPUTIME_ID);
    let start = Instant::now();
    ws.send(Message::binary("go")).await?;
    for _ in 0..shape.snapshot_passes() {
        for (i, &len) in shape.snaps.iter().enumerate() {
            let m = ws.next().await.unwrap()?;
            let b = m.as_payload();
            ensure!(m.is_binary() && b.len() == len && b[0] == i as u8 && b[len - 1] == i as u8);
        }
    }
    let elapsed = start.elapsed();
    let mib = (shape.snapshot_passes() * shape.snaps.iter().sum::<usize>()) as f64 / 1048576.;
    let cpu_ms_mib = (clock(libc::CLOCK_THREAD_CPUTIME_ID) - cpu) as f64 / 1e6 / mib;
    let mut lat = Vec::with_capacity(shape.live.len());
    let start_cpu = clock(libc::CLOCK_THREAD_CPUTIME_ID);
    ws.send(Message::binary("live")).await?;
    for (i, &n) in shape.live.iter().enumerate() {
        let m = ws.next().await.unwrap()?;
        let now = clock(libc::CLOCK_MONOTONIC);
        let b = m.as_payload();
        ensure!(
            m.is_binary() && b.len() == n && u64::from_le_bytes(b[8..16].try_into()?) == i as u64
        );
        lat.push(now - u64::from_le_bytes(b[..8].try_into()?));
    }
    let live_cpu_us =
        (clock(libc::CLOCK_THREAD_CPUTIME_ID) - start_cpu) as f64 / 1000. / lat.len() as f64;
    lat.sort_unstable();
    println!(
        "cpu_ms_mib={cpu_ms_mib:.4} mib_sec={:.1} live_cpu_us_msg={live_cpu_us:.3} live_p99_us={:.1}",
        mib / elapsed.as_secs_f64(),
        lat[(lat.len() * 99).div_ceil(100) - 1] as f64 / 1000.
    );
    Ok(())
}

async fn client_stream<S: AsyncRead + AsyncWrite + Unpin>(
    connector: &Connector,
    s: S,
    port: u16,
    mode: &str,
    shape: &Shape,
    prime: bool,
) -> Result<()> {
    let start = Instant::now();
    let tls = connector.wrap("localhost", s).await?;
    let handshake = start.elapsed();
    let kind = match &tls {
        MaybeTlsStream::Rustls(s) => format!("{:?}", s.get_ref().1.handshake_kind().unwrap()),
        _ => "unknown".into(),
    };
    let scheme = if mode.starts_with("ws") { "ws" } else { "wss" };
    let (mut ws, _) = ClientBuilder::from_uri(format!("{scheme}://localhost:{port}/").parse()?)
        .limits(Limits::unlimited())
        .connect_on(tls)
        .await?;
    ensure!(&ws.next().await.unwrap()?.as_payload()[..] == b"ready");
    println!("prime={prime} kind={kind} tls_us={}", handshake.as_micros());
    if !prime {
        receive(ws, shape).await?;
    }
    Ok(())
}

fn connector(mode: &str) -> Result<Connector> {
    Ok(match mode {
        "ws" | "ws-burst" | "ws-batch" => Connector::Plain,
        "native16" => Connector::NativeTls(native_tls::TlsConnector::new()?.into()),
        "ring" | "ring64" | "ring-shared" | "ring-burst" | "ring-batch" | "ring128-burst" => {
            let mut provider = ring::default_provider();
            if mode == "ring128-burst" {
                // Prefer a supported suite; keep the rest in order as fallbacks.
                let preferred = ring::cipher_suite::TLS13_AES_128_GCM_SHA256.suite();
                provider
                    .cipher_suites
                    .sort_by_key(|s| s.suite() != preferred);
            }
            Connector::Rustls(
                Arc::new(
                    ClientConfig::builder_with_provider(Arc::new(provider))
                        .with_safe_default_protocol_versions()?
                        .with_platform_verifier()?
                        .with_no_client_auth(),
                )
                .into(),
            )
        }
        _ => anyhow::bail!("unknown mode {mode}"),
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    let mode = &args[2];
    let sizes = fs::read_to_string("shape")?;
    let mut lines = sizes
        .lines()
        .map(|l| l.split_whitespace().map(|s| s.parse().unwrap()).collect());
    let burst = mode.ends_with("-batch") || mode.ends_with("-burst");
    let snaps = lines.next().unwrap();
    let live: Vec<usize> = lines.next().unwrap();
    let shape = Shape {
        snaps,
        live: if burst { live.repeat(4) } else { live },
        group: if burst { 8 } else { 1 },
        batch_flush: mode.ends_with("-batch"),
    };
    if args[1] == "server" {
        return server(mode, &shape).await;
    }
    let port: u16 = args[3].parse()?;
    let mut cached = None;
    for prime in [true, false] {
        let s = TcpStream::connect(("127.0.0.1", port)).await?;
        let start = Instant::now();
        if cached.is_none() || mode != "ring-shared" {
            cached = Some(connector(mode)?);
        }
        println!("prime={prime} config_us={}", start.elapsed().as_micros());
        let c = cached.as_ref().unwrap();
        match mode.as_str() {
            "native16" | "ring64" => {
                client_stream(
                    c,
                    BufReader::with_capacity(if mode == "ring64" { 65536 } else { 16384 }, s),
                    port,
                    mode,
                    &shape,
                    prime,
                )
                .await?
            }
            _ => client_stream(c, s, port, mode, &shape, prime).await?,
        }
    }
    Ok(())
}
