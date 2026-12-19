"""Summarize paired CPU, retired instructions and (for mixed SDK) burst latency."""
from collections import defaultdict
import json
from statistics import median
import sys

groups = defaultdict(dict)
for line in sys.stdin:
    row = json.loads(line)
    if row["mode"] == "check":
        continue
    for metric in ("cpu_ms_per_1000", "instructions:u", "service_p99_ns", "burst_p99_ns"):
        if metric in row:
            groups[row["case"], row["subset"], metric].setdefault(row["pair"], {})[row["version"]] = row[metric]

for (case, subset, metric), pairs in groups.items():
    old, new = zip(*[(p["0.6.8"], p["0.6.9"]) for p in pairs.values()])
    changes = [100 * (b/a - 1) for a, b in zip(old, new)]
    print(f"{case:8s} {subset:14s} {metric:16s} {median(old):14.5f} {median(new):14.5f} "
          f"{median(changes):+6.2f}%  lower {sum(x < 0 for x in changes)}/{len(pairs)}")
