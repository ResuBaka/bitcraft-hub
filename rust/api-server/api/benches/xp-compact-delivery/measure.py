"""Use separate fresh processes per arm; alternate order within each pair."""
import json
import os
from pathlib import Path
import subprocess
import sys

exe, wire = (Path(arg).resolve() for arg in sys.argv[1:3])
size = int(sys.argv[3]) if len(sys.argv) > 3 else 16
env = dict(os.environ, XP_WIRE=str(wire))
env.setdefault("XP_PRODUCER_CPU", "4")
env.setdefault("XP_WORKER_CPU", "6")
assert env["XP_PRODUCER_CPU"] != env["XP_WORKER_CPU"]
for flag in ["XP_PARITY", "XP_EDGES", "XP_REVERSE", "XP_PACED_SLICE", "XP_PACED_CPU_ONLY"]:
    env.pop(flag, None)

def run(arm, **flags):
    p = subprocess.run([exe, "compact_delivery", "--ignored", "--nocapture"],
                       cwd=exe.parent, env=dict(env, XP_ARM=arm, **flags),
                       capture_output=True, text=True)
    if p.returncode:
        raise RuntimeError(p.stdout + p.stderr)
    return [json.loads(l.split("XP_DELIVERY ", 1)[1]) for l in p.stdout.splitlines() if "XP_DELIVERY " in l]

def emit(**r):
    print(json.dumps(r), flush=True)

for extra in [False,True]:
    expect = None
    for arm in ["base","compact"]:
        row, = run(arm, XP_PARITY="1", **({"XP_EDGES":"1"} if extra else {}))
        keys = ["n","history","history_count","scores","notices","payloads","pending"]
        actual = {k: row[k] for k in keys}
        if not extra:
            assert [row[k] for k in keys[:-1]] == [37649,"b7e623ea527650bd",37649,"947a974b0863ea79",113012,"6d5c24a6925b78e7"], actual
        if expect is not None:
            assert actual == expect, (actual,expect)
        expect = actual
        emit(case="parity_edges" if extra else "parity", arm=arm, **actual)

for pair in range(size):
    for arm in (["base","compact"] if pair%2==0 else ["compact","base"]):
        rows = run(arm, **({"XP_REVERSE":"1"} if (pair//2)%2 else {}))
        assert len(rows)==5
        for r in rows:
            assert r["n"]==r["history_count"]==37649 and r["history"]=="b7e623ea527650bd"
        assert {(r["burst"],r["latency"]) for r in rows[1:]} == {(b,l) for b in (1,32) for l in (True,False)}
        for r in rows[1:]:  # discard warmup
            r["total"] = r["producer"] + r["worker"]
            emit(case="timed", pair=pair, arm=arm, **r)
