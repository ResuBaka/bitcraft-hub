"""Summarize paired CPU samples; all values are per capture unless noted."""
import json
from statistics import median
import sys

rows = [json.loads(s) for s in sys.stdin]
for group, batch in [("plain", 1), ("mixed", 1), ("plain", 32), ("large", 1)]:
    samples = {(r["pair"], r["variant"]): r for r in rows if r["test"] == "cpu" and
               (r["group"], r["batch"]) == (group, batch)}
    for field in ("cpu_ns_4passes", "instructions", "cycles"):
        a, b = ([samples[i, v][field] for i in range(len(samples)//2)] for v in ["base", "candidate"])
        scale = 4e6 if field == "cpu_ns_4passes" else 1e9
        changes = [100 * (y/x - 1) for x, y in zip(a, b)]
        print(group, batch, field, f"{median(a)/scale:.3f} -> {median(b)/scale:.3f}; "
              f"paired {median(changes):+.2f}%, lower {sum(d<0 for d in changes)}/{len(changes)}")
    print("allocations", [r["allocations"] for r in rows if r["test"] == "alloc" and
                          (r["group"], r["batch"]) == (group, batch)])
for r in rows:
    if r["test"] in ("ordered_parity", "memory"):
        print(r)
