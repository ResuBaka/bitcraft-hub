"""Paired release replay. Input stays private; output contains only aggregates."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

out, wire = map(Path, sys.argv[1:3])
cpu = sys.argv[3]
assert hashlib.sha256(wire.read_bytes()).hexdigest() == "c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997"
lock = open(os.environ.get("BENCH_CPU_LOCK", f"/tmp/opencode/cpu{cpu}.lock"), "a")
fcntl.flock(lock, fcntl.LOCK_EX)
def run(arm, exe, *args, rust=False):
    env = os.environ.copy()
    env.pop("RUST_GZIP_ONLY", None)
    if rust:
        env["RUST_GZIP_ONLY"] = "1"
    cmd = ["taskset", "-c", cpu, out / f"{exe}-header-{arm}", *args]
    text = subprocess.check_output(cmd, env=env, text=True)
    return dict(kv.split("=") for kv in text.split())

arms = ("base", "candidate")
for rust, subset in [(False, "mixed"), (True, "gzip-tx")]:
    a, b = [run(arm, "sdk-live", wire, "check", subset, rust=rust) for arm in arms]
    assert a == b
    print(json.dumps(dict(check=subset, **a)), flush=True)

hashes = {}
for pair in range(10):
    for case, exe, args, rust in [
        *[(f"{n}-{buf}", "headers", (str(n), buf), False)
          for n in (0, 24, 256, 4096) for buf in ("false", "true")],
        ("raw-gzip", "codec", (wire, "gzip-tx"), False),
        ("rust-gzip", "sdk-live", (wire, "cpu", "gzip-tx"), True),
        ("mixed", "sdk-live", (wire, "cpu", "mixed"), False),
    ]:
        for arm in arms[::1 if pair % 2 == 0 else -1]:
            result = run(arm, exe, *args, rust=rust)
            if "hash" in result:
                assert hashes.setdefault(case, result["hash"]) == result["hash"]
            print(json.dumps(dict(pair=pair, case=case, arm=arm, **result)), flush=True)
