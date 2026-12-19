"""Build the identical sdk-live callback harness around each native decoder."""
from pathlib import Path
import os
import shutil
import subprocess
import sys

here = Path(__file__).resolve().parent
out = Path(sys.argv[2]).resolve()
variant = sys.argv[1]
sdk = out / "sdk"
driver = out / "driver"
if variant == "prepare":
    subprocess.run([sys.executable, here.parent / "sdk-live/prepare.py", sys.argv[3],
                    out, "--revision", "f22bb3201"], check=True)
    conn = sdk / "sdks/rust/src/db_connection.rs"
    hook = "pub fn replay_tx(&self, update: M::DbUpdate) {\n        "
    old = hook + "self.apply_update(update, |_| Event::Transaction);"
    text = conn.read_text()
    assert text.count(old) == 1
    conn.write_text(text.replace(old, hook + "self.process_message(ParsedMessage::TransactionUpdate(update)).unwrap();"))
    main = (here.parent / "sdk-live/main.rs").read_text()
    # Reuse the regional table registrations and the CPU clock.
    registrations = main[main.index("type Ctx ="):main.index("fn apply(")]
    clock = main[main.index("fn cpu_ns()"):main.index("fn p99(")]
    (driver / "shared.rs").write_text(registrations + clock)
    shutil.copy(here / "main.rs", driver / "main.rs")
    manifest = driver / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace(str(here.parent / "sdk-live/main.rs"), "main.rs") +
        '\nbytes="1"\nfutures-channel="0.3.34"\n[profile.release]\nlto=true\ndebug="line-tables-only"\n'
        '\n[[bin]]\nname="lifecycle"\npath="' + str(here.parent / "sdk-owned-initial/lifecycle.rs") + '"\n')
    sys.exit()
hook_only = variant.endswith("-hook")
variant = variant.removesuffix("-hook")
if variant == "candidate":
    subprocess.run(["git", "apply", here / "candidate.patch"], cwd=sdk, check=True)
lib = sdk / "sdks/rust/src/lib.rs"
lib.write_text(lib.read_text().split("// frame-row bench hook")[0] + """
// frame-row bench hook
use spacetimedb_client_api_messages::websocket::v2::ServerMessage as ReplayMessage;
pub fn replay_frame(wire: &bytes::Bytes, _q: &futures_channel::mpsc::UnboundedSender<ReplayMessage>) -> std::result::Result<ReplayMessage, String> {
    crate::websocket::WsConnection::METHOD.map_err(|e|format!("{e:?}"))
}
""".replace("METHOD", {"base": "parse_response(wire)", "candidate": "parse_native_response(wire, _q)"}[variant]))
if hook_only:
    sys.exit()
env = {**os.environ, "CARGO_TARGET_DIR": str(out / "target")}
for suffix, opts in [("", []), ("-count", ["--features", "alloc-count"])]:
    subprocess.run(["cargo", "build", "--offline", "--release", "--bin", "sdk-live", *opts],
                   cwd=driver, env=env, check=True)
    shutil.copy2(out / "target/release/sdk-live", out / (variant + suffix))
