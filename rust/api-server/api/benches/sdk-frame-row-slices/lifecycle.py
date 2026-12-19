"""Use the real socket loop and capture writer in all row-retention modes."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

here = Path(__file__).resolve().parent
out = Path(sys.argv[1]).resolve()
driver = out / "driver"
upstream = here.parent / "sdk-owned-initial"
p = driver / "Cargo.toml"
p.write_text(p.read_text().replace(str(upstream / "lifecycle.rs"), "lifecycle.rs"))
client = (upstream / "lifecycle.rs").read_text().replace(
    '.with_database_name("fixture")',
    '.with_database_name("fixture").with_bsatn_capture('
    'std::path::Path::new(&std::env::var("CAPTURE_DIR").unwrap()).join(if has_initial {"2"} else {"1"}), 65536)')
(driver / "lifecycle.rs").write_text(client)
server = (upstream / "lifecycle.js").read_text()
server = server.replace('let opened = 0;', '''
const expected = [null, [], []];
function emit(ws, payload) {
  expected[ws.data.round].push(Buffer.from(payload));
  ws.send(payload);
}
let opened = 0;''').replace("ws.send(cat(", "emit(ws, cat(")
server = server.replace('if (tag === 0) {', '''if (tag === 0) {
        // Rejected envelopes must never be captured or delivered.
        ws.send(Buffer.from([0,4,1]));
''')
server = server.replace("assert.equal(opened, 2);", '''
  assert.equal(opened, 2);
  for (const round of [1,2]) {
    const data = Buffer.from(await Bun.file(`${process.env.CAPTURE_DIR}/${round}`).arrayBuffer());
    assert.equal(data.subarray(0,8).toString(), "STDBCAP1");
    let pos=8;
    for (const payload of expected[round]) {
      assert.equal(data.readBigUInt64LE(pos+8),BigInt(payload.length));
      assert.equal(data.readBigUInt64LE(pos+16),BigInt(payload.length-1));
      assert.deepEqual(data.subarray(pos+24,pos+24+payload.length),payload);
      pos+=24+payload.length;
    }
    assert.equal(data.length,pos);
  }''')
(driver / "lifecycle.js").write_text(server)
env = {**os.environ, "CARGO_TARGET_DIR": str(out / "target"), "CARGO_PROFILE_DEV_DEBUG": "0"}
for mode in ["", "client-cache", "retain-row-bytes"]:
    flags = ["--features", "spacetimedb-sdk/" + mode] if mode else []
    subprocess.run(["cargo", "build", "--offline", "--bin", "lifecycle", *flags], cwd=driver, env=env, check=True)
    with tempfile.TemporaryDirectory(dir=out) as capture:
        subprocess.run(["taskset", "-c", "2", "bun", driver / "lifecycle.js", out / "target/debug/lifecycle"],
                       env={**env, "CAPTURE_DIR": capture}, check=True)
    print("loopback + capture passed:", mode or "cacheless", flush=True)
