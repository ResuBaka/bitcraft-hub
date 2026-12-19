"""Median values by arm, median paired CPU change and candidate wins."""
from collections import defaultdict
import json
from statistics import median
import sys

groups = defaultdict(dict)
for line in sys.stdin:
    r = json.loads(line)
    if "pair" in r:
        pairs = groups[r["case"]]
        pairs.setdefault(r["pair"], {})[r["arm"]] = float(r.get("ns_per_member") or r["cpu_ms_per_1000"])
for case, pairs in groups.items():
    base, cand = zip(*[(p["base"], p["candidate"]) for p in pairs.values()])
    deltas = [100 * (b / a - 1) for a, b in zip(base, cand)]
    print(f"{case:12s} {median(base):10.3f} {median(cand):10.3f} "
          f"{median(deltas):+7.2f}% {sum(d < 0 for d in deltas)}/{len(pairs)}")
