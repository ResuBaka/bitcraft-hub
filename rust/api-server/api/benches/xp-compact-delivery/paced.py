"""Open-loop latency (or XP_PACED_CPU_ONLY=1): ten paired disjoint slices."""
import json
import os
from pathlib import Path
import subprocess
import sys

exe, wire = (Path(p).resolve() for p in sys.argv[1:])
env = dict(os.environ, XP_WIRE=str(wire))
env.setdefault("XP_PRODUCER_CPU","4")
env.setdefault("XP_WORKER_CPU","6")
for k in ["XP_PARITY","XP_EDGES","XP_REVERSE"]:
    env.pop(k,None)
total=0
for pair in range(10):
    expected=None
    for arm in (["base","compact"] if pair%2==0 else ["compact","base"]):
        p=subprocess.run([exe,"compact_delivery","--ignored","--nocapture"],cwd=exe.parent,
                         env=dict(env,XP_ARM=arm,XP_PACED_SLICE=str(pair)),text=True,capture_output=True)
        if p.returncode:
            raise RuntimeError(p.stdout+p.stderr)
        gs,=[json.loads(l.split("XP_GROUPS ")[1]) for l in p.stdout.splitlines() if "XP_GROUPS " in l]
        warm,r=[json.loads(l.split("XP_DELIVERY ")[1]) for l in p.stdout.splitlines() if "XP_DELIVERY " in l]
        assert r["burst"]==0 and r["latency"]==("XP_PACED_CPU_ONLY" not in env) and r["n"]==r["history_count"]==warm["n"] and r["history"]==warm["history"]
        identity=(gs,r["n"],r["history"])
        if expected is not None:
            assert expected==identity
            total+=r["n"]
        expected=identity
        # Pacer syscalls are included in producer thread CPU, sleep wall time is not.
        r["total"]=r["producer"]+r["worker"]
        print(json.dumps(dict(case="paced",pair=pair,arm=arm,groups=gs,**r)),flush=True)
assert total==37649
