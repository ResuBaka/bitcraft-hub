"""Summarize one closed-loop file plus the two open-loop files. Values in ns."""
import json
from pathlib import Path
from statistics import median
import sys

rows = [json.loads(line) for file in sys.argv[1:] for line in Path(file).read_text().splitlines()]
for burst in [1,32,0]:
    print(f"\n{burst=}" if burst else "\nopen-loop, 675/s")
    for metric in ["producer","worker","total","callback_p50","callback_p95","callback_p99",
                   "end_to_end_p50","end_to_end_p95","end_to_end_p99"]:
        records = [r for r in rows if r.get("burst")==burst and r["latency"]==("_p" in metric)]
        if not records:
            continue
        values={(r["pair"],r["arm"]):r[metric] for r in records}
        assert len(values)==len(records)
        pairs=sorted({i for i,_ in values})
        base=[values[i,"base"] for i in pairs]
        cand=[values[i,"compact"] for i in pairs]
        changes=[100*(b/a-1) for a,b in zip(base,cand)]
        print(f"{metric}: {median(base):.2f} -> {median(cand):.2f}; "
              f"{median(changes):+.2f}% paired, {sum(d<0 for d in changes)}/{len(pairs)} lower")
