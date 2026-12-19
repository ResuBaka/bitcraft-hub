"""Prepare/build the 33b669986 gzip-on A/B. Rebuild both arms at the same paths."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys

here = Path(__file__).resolve().parent
mode = sys.argv[1]
out = Path(sys.argv[2]).resolve()
sdk = out/"sdk"
driver = out/"driver"
if mode == "prepare":
    subprocess.run([sys.executable, here.parent/"sdk-live/prepare.py", sys.argv[3], out,
                    "--revision", "33b669986"], check=True)
    binding = out/"game_module/src/module_bindings/mod.rs"
    assert hashlib.sha256(binding.read_bytes()).hexdigest() == "b68926f6f27e6dcfff16d67294b053af09eb1c3a05cde0303697c1b15cf80bc6"
    manifest = driver/"Cargo.toml"
    manifest.write_text(manifest.read_text().replace(str(here.parent/"sdk-live/main.rs"), "main.rs")
                        .replace('"streaming-decompression"', '"native-small-gzip"') + """
bytes="1"
futures-channel="0.3.34"
[profile.release]
lto=true
debug="line-tables-only"
[[bin]]
name="lifecycle"
path="lifecycle.rs"
""")
    shutil.copy(here.parent/"sdk-owned-initial/lifecycle.rs",driver/"lifecycle.rs")
    template = (here/"main.rs").read_text()
    # Reuse the per-frame owner constructor, counting allocator, length-framed
    # transcript, and live callbacks from the original row-slice experiment.
    helpers = template[:template.index("fn enqueue(")].replace('include!("shared.rs");','')
    old = "    CALLS.set(CALLS.get() + 1);\n    if CHECK"
    assert helpers.count(old) == 1
    (driver/"helpers.rs").write_text(helpers.replace(old,"    if TIME { LAST.set(Some(Instant::now())); }\n"+old))
    source = (here.parent/"sdk-small-gzip-native/main.rs").read_text()
    registrations = source[source.index("type Ctx ="):source.index("fn apply<")]
    start, end = registrations.index("        db.db.$name().on_initial_rows("), registrations.index("    })+} }")
    registrations = registrations[:start] + """
        db.db.$name().on_initial_rows(|_,rows| initial::<CHECK,TIME,_>(4,stringify!($name),rows.len(),rows.iter()));
        db.db.$name().on_initial_owned(|_,rows| initial::<CHECK,TIME,_>(5,stringify!($name),rows.len(),rows.iter()));
""" + registrations[end:]
    (driver/"listeners.rs").write_text(registrations+source[source.index("fn cpu_ns()"):source.index("fn main()")])
    shutil.copy(here/"combined.rs",driver/"main.rs")
    with (sdk/"sdks/rust/src/db_connection.rs").open("a") as f:
        f.write("""
impl<M: SpacetimeModule> DbContextImpl<M> {
    pub fn replay_full(&self, msg: ws::v2::ServerMessage) {
        self.process_message(match msg {
            ws::v2::ServerMessage::InitialConnection(m) => ParsedMessage::IdentityToken(m.identity, m.token, m.connection_id),
            ws::v2::ServerMessage::SubscribeApplied(s) => ParsedMessage::SubscribeApplied {
                query_set_id: s.query_set_id, initial_update: M::DbUpdate::parse_initial_rows(s.rows).unwrap(),
            },
            ws::v2::ServerMessage::TransactionUpdate(t) => ParsedMessage::TransactionUpdate(M::DbUpdate::parse_update(t).unwrap()),
            _ => unreachable!(),
        }).unwrap();
    }
}
""")
    sys.exit()
variant = mode.removesuffix("-count").removesuffix("-setup")
assert variant in ("base","candidate")
if variant == "candidate":
    subprocess.run(["git","apply",here/"combined.patch"],cwd=sdk,check=True)
fallback = "parse_response(bytes)" if variant=="base" else "parse_native_response(bytes, _incoming)"
lib = sdk/"sdks/rust/src/lib.rs"
lib.write_text(lib.read_text().split("// combined replay only")[0] + """
// combined replay only
#[derive(Default)]
pub struct ReplayDecoder(crate::native_small_gzip::SmallGzip);
impl ReplayDecoder {
    pub fn decode<const AUDIT: bool>(&mut self, bytes:&bytes::Bytes,
        _incoming:&futures_channel::mpsc::UnboundedSender<spacetimedb_client_api_messages::websocket::v2::ServerMessage>,
        hits:&mut usize) -> spacetimedb_client_api_messages::websocket::v2::ServerMessage {
        self.0.try_decode(bytes).inspect(|_| { if AUDIT { *hits+=1; } })
            .unwrap_or_else(||crate::websocket::WsConnection::FALLBACK).unwrap()
    }
}
""".replace("FALLBACK",fallback))
if mode.endswith("-setup"):
    sys.exit()
target = Path(os.environ.get("CARGO_TARGET_DIR",out/"target")).resolve()
opts = ["--features","alloc-count"] if mode.endswith("-count") else []
subprocess.run(["cargo","build","--release","--offline","--bin","sdk-live",*opts],cwd=driver,
               env={**os.environ,"CARGO_TARGET_DIR":str(target)}, check=True)
shutil.copy2(target/"release/sdk-live",out/mode)
