"""Run from resident input on one CPU. JSONL contains only aggregate measurements."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

out, wire = map(lambda x: Path(x).resolve(), sys.argv[1:3])
cpu = sys.argv[3]
assert hashlib.sha256(wire.read_bytes()).hexdigest() == "c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997"
versions = ("0.6.8", "0.6.9")
cases = (("native", "mixed"), ("native", "gzip-tx"), ("native", "snap"),
         ("rust", "gzip-tx"), ("native", "plain-tx"),
         ("inflate", "gzip-tx"), ("inflate", "snap"),
         ("deflate", "notifications"))
lock = open(os.environ.get("BENCH_CPU_LOCK", f"/tmp/opencode/cpu{cpu}.lock"), "a")
fcntl.flock(lock, fcntl.LOCK_EX)
# A dependency-independent negative control, using only uncompressed tx frames.
plain = tempfile.NamedTemporaryFile(dir=out)
with wire.open("rb") as f:
    while header := f.read(9):
        tag, n = struct.unpack("<BQ", header)
        data = f.read(n)
        if tag == 4 and data[0] == 0:
            plain.write(header)
            plain.write(data)
plain.flush()

def run(version, case, subset, mode):
    env = os.environ.copy()
    env.pop("RUST_GZIP_ONLY", None)
    if case == "rust":
        env["RUST_GZIP_ONLY"] = "1"
    with tempfile.NamedTemporaryFile() as counters:
        cmd = ["taskset", "-c", cpu]
        if mode == "cpu":
            cmd += ["perf", "stat", "--no-big-num", "-x;", "-o", counters.name,
                    "-e", "instructions:u,cycles:u", "--"]
        if case in ("inflate", "deflate"):
            cmd += [out / f"codec-{version}"]
            if case == "inflate":
                cmd += [wire, subset]
        else:
            source, selection = (plain.name, "mixed") if subset == "plain-tx" else (wire, subset)
            cmd += [out / f"sdk-live-{version}", source, mode, selection]
        data = subprocess.check_output(cmd, env=env, text=True)
        fields = dict(kv.split("=") for kv in data.split())
        if mode == "cpu":
            for line in Path(counters.name).read_text().splitlines():
                p = line.split(";")
                if len(p) >= 3 and p[2] in ("instructions:u", "cycles:u"):
                    fields[p[2]] = int(p[0])
            assert "instructions:u" in fields and "cycles:u" in fields
    return {k: v if k == "hash" else float(v) if k == "cpu_ms_per_1000" else int(v) for k, v in fields.items()}

def emit(**row):
    print(json.dumps(row), flush=True)

digests = {}
for case, subset in cases:
    if case not in ("native", "rust"):
        continue
    for version in versions:
        result = run(version, case, subset, "check")
        assert digests.setdefault(subset, result) == result
        emit(case=case, subset=subset, version=version, mode="check", **result)
assert digests["mixed"]["hash"] == "00002e421381be2baa347aaf2d146269c437aa18aac24904b4af1f01aa346b27"
assert digests["gzip-tx"]["hash"] == "b1fa0ef29b30181f6ac66ff120927648daf5e1b484deff3728580d3425d3fb5c"

controls = {}
for pair in range(int(sys.argv[4]) if len(sys.argv) > 4 else 10):
    for case, subset in cases:
        for version in versions[::1 if pair % 2 == 0 else -1]:
            result = run(version, case, subset, "cpu")
            for key in ("hash", "payload_bytes"):
                if key in result:
                    assert controls.setdefault((case, subset, key), result[key]) == result[key]
            emit(pair=pair, case=case, subset=subset, version=version, mode="cpu", **result)
    for version in versions[::1 if pair % 2 == 0 else -1]:
        result = run(version, "native", "mixed", "burst")
        emit(pair=pair, case="native", subset="mixed", version=version, mode="burst", **result)
