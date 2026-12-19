import json
from random import Random
from statistics import median
import sys

rows=[json.loads(s) for s in sys.stdin]
rng=Random(33)
for test,group,batch in [("cpu","all",1),("cpu","all",32),("cpu","tx",1),("cpu","plain",1),
                        ("cpu","gzip",1),("latency","all",32)]:
    s={(r["pair"],r["variant"]):r for r in rows if (r["test"],r.get("group"),r.get("batch"))==(test,group,batch)}
    for key,scale in ([("ns_4passes",4e6),("instructions",1e9),("cycles",1e9)] if test=="cpu"
                      else [("burst_p99_ns",1000),("frame_to_callback_p99_ns",1000)]):
        a,b=([s[i,v][key]/scale for i in range(len(s)//2)] for v in ("base","candidate"))
        ratios=[100*(y/x-1) for x,y in zip(a,b)]
        # Resample two-pair blocks (one AB + one BA) to keep the balanced order.
        blocks=list(zip(ratios[::2],ratios[1::2]))
        bs=sorted(median(x for p in rng.choices(blocks,k=len(blocks)) for x in p) for _ in range(5000))
        print(f"{test} {group}/{batch} {key}: {median(a):.3f} -> {median(b):.3f}; "
              f"paired {median(ratios):+.2f}% [{bs[125]:+.2f}, {bs[4874]:+.2f}]; "
              f"wins {sum(x<0 for x in ratios)}/{len(ratios)}; orders {median(ratios[::2]):+.2f}/{median(ratios[1::2]):+.2f}")
    if test=="cpu":
        print("allocations:",[r["allocations"] for r in rows if (r["test"],r.get("group"),r.get("batch"))==("alloc",group,batch)])
