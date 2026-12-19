"""Pinned, paired release replay; write aggregates only. No captured data in stdout."""
import filecmp
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile

out, wire = map(lambda p: Path(p).resolve(), sys.argv[1:3])
variants = ["base", "candidate"]

def log(**fields):
    print(json.dumps(fields, separators=(",", ":")), flush=True)

def run(binary, source, *argv, perf=False):
    cmd = ["taskset", "-c", "2", out / binary, source, *map(str, argv)]
    if perf:
        cmd = ["perf", "stat", "-x,", "-e", "cycles:u,instructions:u", "--", *cmd]
    p = subprocess.run(cmd, capture_output=True, check=True, text=True)
    result = {k: int(v) for k, v in re.findall(r"(\w+)=(-?\d+)", p.stdout)}
    for k in ["cycles", "instructions"] if perf else []:
        result[k] = int(re.search(r"(\d+),," + k + ":u,", p.stderr).group(1))
    return result

def synthetic(size):
    # A valid event-table transaction with one one-byte row, padded with legal
    # trailing bytes. Padding isolates frame retention from live decoded data.
    u32 = lambda n: struct.pack("<I", n)
    frame = b"\x00\x04" + u32(1) + u32(1) + u32(1) + u32(1) + b"x" + u32(1)
    frame += b"\x01\x00\x01\x00" + u32(1) + b"x"
    frame = frame.ljust(size, b"\0")
    return struct.pack("<BQ", 4, len(frame)) + frame

def large_transactions(path):
    # Concatenate complete v2 query sets, never rows or offsets. Fuse the
    # short tail with the last group so every frame exercises the fallback.
    groups = []
    body = bytearray()
    count = 0
    with wire.open("rb") as f:
        while header := f.read(9):
            tag, size = struct.unpack("<BQ", header)
            payload = f.read(size)
            if tag != 4 or payload[0] != 0:
                continue
            assert payload[1] == 4
            count += struct.unpack_from("<I", payload, 2)[0]
            body.extend(payload[6:])
            if len(body) >= 8192:
                groups.append((count, body))
                count, body = 0, bytearray()
    n, last = groups.pop()
    last.extend(body)
    groups.append((n+count, last))
    with path.open("wb") as f:
        for count, body in groups:
            f.write(struct.pack("<BQBBI", 4, len(body)+6, 0, 4, count))
            f.write(body)

def parity(source, temp, name):
    results = []
    for variant in variants:
        results.append(run(variant, source, "all", "dump", temp / variant))
    assert results[0] == results[1] and filecmp.cmp(temp / "base", temp / "candidate", shallow=False)
    path = temp / "base"
    with path.open("rb") as f:
        digest = hashlib.file_digest(f, "sha256").hexdigest()
    log(test="ordered_parity", group=name, bytes=path.stat().st_size, sha256=digest, **results[0])
    for v in variants:
        (temp / v).unlink()

def measure(source, group, batch):
    selection = "mixed" if group == "mixed" else "plain"
    for v in variants:
        log(test="alloc", group=group,batch=batch,variant=v,**run(v+"-count",source,selection,"cpu",batch))
    for pair in range(10):
        for v in variants[::1 if pair%2==0 else -1]:
            log(test="cpu",group=group,batch=batch,pair=pair,variant=v,
                **run(v,source,selection,"cpu",batch,perf=True))

os.umask(0o077)
with tempfile.TemporaryDirectory(dir=out) as temp:
    temp = Path(temp)
    large = temp / "large.wire"
    large_transactions(large)
    parity(wire, temp, "all")
    parity(large, temp, "large")
    for size in [4096, 4097, 1024*1024]:
        (temp / str(size)).write_bytes(synthetic(size))
    for scenario, source, n, cap in [
        ("capture-tight", wire, 16384, 0),
        ("capture-sparse-8k", wire, 16384, 8192),
        ("large-query-sets", large, 1024, 0),
        ("1-byte-row-4096", temp / "4096", 4096, 0),
        ("1-byte-row-sparse-1MiB", temp / "4096", 128, 1024*1024),
        ("1-byte-row-4097", temp / "4097", 4096, 0),
        ("1-byte-row-1MiB", temp / str(1024*1024), 128, 0),
    ]:
        for v in variants:
            log(test="memory", scenario=scenario, variant=v, **run(v+"-count",source,"plain","memory",n,cap))
    for group, batch in [("plain", 1), ("mixed", 1), ("plain", 32), ("large", 1)]:
        measure(large if group == "large" else wire, group, batch)
