"""Run on Linux; XP_PAIRS and INVENTORY_JSON point to private fixture files."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from itertools import permutations

here = Path(__file__).resolve().parent
out = Path(sys.argv[1]).resolve()
out.mkdir(parents=True, exist_ok=False)
shutil.copyfile(here / "probe.rs", out / "probe.rs")
shutil.copyfile(here.parents[2] / "Cargo.lock", out / "Cargo.lock")
(out / "Cargo.toml").write_text("""[package]
name="rayon-granularity"
version="0.1.0"
edition="2024"
[[bin]]
name="probe"
path="probe.rs"
[dependencies]
rayon="=1.12.0"
serde={version="1",features=["derive"]}
serde_json="=1.0.151"
mimalloc-safe={version="0.1.67",features=["v3"]}
""")
subprocess.run(["cargo", "build", "--offline", "--release"], cwd=out, check=True)
orders = list(permutations((0,2,4)))  # serial, two Rayon workers, four Rayon workers
for block, order in enumerate(orders):
    for case in (sys.argv[2:] or ["xp-inner","xp-32","xp-ready","inventory","claims","inventory-4","inventory-16","inventory-32"]):
        for threads in order:
            cmd=["taskset","-c",os.environ.get("RAYON_BENCH_CORES","4-7"),out/"target/release/probe",case,str(threads)]
            data=subprocess.check_output(cmd,cwd=out,text=True)
            fields={k:int(v) for k,v in (s.split("=") for s in data.split())}
            print(json.dumps(dict(block=block,case=case,threads=threads,**fields)),flush=True)
