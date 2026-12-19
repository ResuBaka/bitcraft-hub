"""Usage: measure.py BIN_DIR REGION14_QUERY STDBCAP1 WIRE14 CPU; Linux, taskset."""
import itertools
import json
from pathlib import Path
import re
import statistics
import subprocess
import sys

out, query, capture, wire, cpu = sys.argv[1:]
out = Path(out)
modes = ("base", "segmented", "compact")
cases = [
    ("snapshot", query, 8), ("insert", "-", 250000), ("pair", "-", 250000),
    ("mixed", capture, 2), ("stream", wire, 1),
]
records = []
for block, order in enumerate(itertools.permutations(modes)):
    for name, source, rounds in cases:
        for mode in order:
            line = subprocess.check_output(
                ["taskset", "-c", cpu, out / mode, name, source, str(rounds)], text=True
            ).strip()
            result = dict(re.findall(r"(\w+)=(\S+)", line))
            assert result["case"] == name
            records.append(dict(result, mode=mode, block=block))
    (out / "sdk-speed.json").write_text(json.dumps(records, indent=2))
for case, _, _ in cases:
    samples = [r for r in records if r["case"] == case]
    for k in ("frames", "calls", "hash"):
        assert len({r.get(k) for r in samples}) == 1, (case, k)
    for mode in modes:
        subset = [r for r in samples if r["mode"] == mode]
        print(case, mode, {
            k: statistics.median(int(r[k]) for r in subset)
            for k in ("parse_ns", "apply_ns", "total_ns") if k in subset[0]
        })
