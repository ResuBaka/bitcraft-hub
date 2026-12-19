"""Build the same capture replay at both API lock versions, at identical paths."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib

here = Path(__file__).resolve().parent
out = Path(sys.argv[1]).resolve()
sdk_repo = sys.argv[2]
subprocess.run([sys.executable, here.parent / "sdk-live/prepare.py", sdk_repo, out,
                "--revision", "33b669986", "--bindings-revision", "f133c34a"], check=True)
driver = out / "driver"
sdk = out / "sdk/sdks/rust/src"
with (sdk / "lib.rs").open("a") as f:
    f.write((here / "decoder.rs").read_text())
with (sdk / "db_connection.rs").open("a") as f:
    f.write("""
impl<M: SpacetimeModule> DbContextImpl<M> {
    pub fn replay_message(&self, msg: ws::v2::ServerMessage) {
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
source = (here.parent / "sdk-small-gzip-native/main.rs").read_text()
(driver / "replay.rs").write_text(source.replace("unstable::streaming_decompression::ReplayDecoder", "ReplayDecoder")
                                  .replace('if select == "mixed"', 'if (select == "snap" && tag == 1) || select == "mixed"'))
manifest = driver / "Cargo.toml"
manifest.write_text(manifest.read_text().replace(str(here.parent / "sdk-live/main.rs"), "replay.rs")
                    .replace('"streaming-decompression"', '"native-small-gzip"') + """
sha2="0.10"
flate2={version="=1.1.11",default-features=false,features=["zlib-rs"]}
sockudo-ws={version="=3.1.1",default-features=false,features=["permessage-deflate"]}
[[bin]]
name="codec"
path="codec.rs"
[profile.release]
lto=true
debug="line-tables-only"
""")
shutil.copy(here / "codec.rs", driver / "codec.rs")
env = {**os.environ, "CARGO_TARGET_DIR": str(out / "target")}
def cargo(*args):
    subprocess.run(["cargo", *args, "--offline"], cwd=driver, env=env, check=True)

def other_packages(lock):
    return [p for p in tomllib.loads(lock)["package"] if p["name"] != "zlib-rs"]

locks = []
for version in ("0.6.8", "0.6.9"):
    cargo("update", "-p", "zlib-rs", "--precise", version)
    lock = (driver / "Cargo.lock").read_text()
    assert [p["version"] for p in tomllib.loads(lock)["package"] if p["name"] == "zlib-rs"] == [version]
    locks.append(lock)
    assert other_packages(locks[0]) == other_packages(lock)
    cargo("build", "--locked", "--release", "--bins")
    for binary in ("sdk-live", "codec"):
        shutil.copy2(out / "target/release" / binary, out / f"{binary}-{version}")
