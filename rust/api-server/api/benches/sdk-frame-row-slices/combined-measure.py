"""Gzip on in both arms. CPU 2, balanced adjacent pairs, private exact transcripts."""
import fcntl
import filecmp
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

cpu, counts, wire = map(lambda p:Path(p).resolve(),sys.argv[1:])
expected_digest="d20dd2e29071f258f8f439712d7e54cd217cf98111fa2e92a100037509ee36f6"
variants=["base","candidate"]
def log(**kw): print(json.dumps(kw,separators=(",",":")),flush=True)
def run(v,group,mode,batch,*rest,counter=False,perf=False):
    exe=counts/(v+"-count") if counter else cpu/v
    cmd=["taskset","-c","2",exe,wire,group,mode,str(batch),*rest]
    if perf: cmd=["perf","stat","-x,","-e","instructions:u,cycles:u","--",*cmd]
    p=subprocess.run(cmd,text=True,capture_output=True,check=True)
    row={k:int(i) for k,i in re.findall(r"(\w+)=(\d+)",p.stdout)}
    if perf:
        for k in ("instructions","cycles"):
            row[k]=int(re.search(r"(\d+),,"+k+r":u,",p.stderr)[1])
    return row

os.umask(0o077)
with wire.open("rb") as f:
    assert hashlib.file_digest(f,"sha256").hexdigest()=="c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997"
with open("/tmp/opencode/cpu2.lock","a") as lock, tempfile.TemporaryDirectory(dir=cpu) as tmp:
    fcntl.flock(lock,fcntl.LOCK_EX)
    tmp=Path(tmp)
    for batch in (1,32):
        for v in variants:
            data=run(v,"all","dump",batch,tmp/v)
            assert (data["frames"],data["calls"],data["gzip_hits"])==(124644,384352,19982),data
            if v=="base": assert data["aliased_frames"]==0
            elif batch==1: assert data["aliased_frames"]==104116
            else: assert 0<data["aliased_frames"]<4000
            with (tmp/v).open("rb") as f: digest=hashlib.file_digest(f,"sha256").hexdigest()
            assert digest==expected_digest,digest
            log(test="parity",variant=v,batch=batch,bytes=(tmp/v).stat().st_size,sha256=digest,**data)
        assert filecmp.cmp(tmp/"base",tmp/"candidate",shallow=False)
        for v in variants: (tmp/v).unlink()
    for group,batch,pairs in [("all",1,40),("all",32,16),("tx",1,16),("plain",1,16),("gzip",1,12)]:
        for v in variants:
            log(test="alloc",group=group,batch=batch,variant=v,**run(v,group,"cpu",batch,counter=True))
        for pair in range(pairs):
            for v in variants[::1 if pair%2==0 else -1]:
                log(test="cpu",group=group,batch=batch,pair=pair,variant=v,**run(v,group,"cpu",batch,perf=True))
    for pair in range(12):
        for v in variants[::1 if pair%2==0 else -1]:
            log(test="latency",group="all",batch=32,pair=pair,variant=v,**run(v,"all","latency",32))
