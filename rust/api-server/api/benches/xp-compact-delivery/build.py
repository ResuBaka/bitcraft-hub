"""Build only the isolated benchmark executable after running prepare.py."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

out = Path(sys.argv[1]).resolve()
root = Path(__file__).resolve().parents[3]
env = dict(os.environ, CARGO_PROFILE_RELEASE_DEBUG="0", CARGO_PROFILE_RELEASE_LTO="false")
env.setdefault("CARGO_TARGET_DIR", str(root / "target"))
cmd = ["cargo", "test", "--offline", "--release", "-p", "api", "--lib", "--no-run",
       "--features", "tokio-worker-queues,spacetimedb-tokio-websockets-rustls", "--message-format=json"]
res = subprocess.run(cmd, cwd=out, env=env, stdout=subprocess.PIPE, text=True)
for line in res.stdout.splitlines():
    item = json.loads(line)
    if item.get("message", {}).get("level") == "error":
        print(item["message"]["rendered"], file=sys.stderr)
    if item.get("executable") and item["target"]["name"] == "api":
        binary = item["executable"]
res.check_returncode()
# Only the bench-only allocator dependency is allowed to change the package graph.
import tomllib
a,b = (tomllib.loads((p / "Cargo.lock").read_text()) for p in (root,out))
next(p for p in b["package"] if p["name"] == "api")["dependencies"].remove("mimalloc-safe")
assert a == b, "unexpected scratch dependency change"
shutil.copy2(binary, out / "runner")
