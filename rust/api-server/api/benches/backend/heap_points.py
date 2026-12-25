"""Replay Heaptrack v3 raw files from service.py at marked idle boundaries.

Usage: python heap_points.py /path/to/cold.raw [cold.zst]
Writes cold.points.csv with per-stack live bytes and allocation counts.
Trace IDs correspond to the one-based `t` records in heaptrack_interpret output.
Optionally write cold.sites.csv from the matching interpreted trace.
Run on trusted local profiles only. Raw files contain process addresses.
"""

import csv
import pathlib
import subprocess
import sys
from collections import defaultdict


def source_lookup(interpreted):
    # Heaptrack numbers strings, instruction pointers and traces from 1.
    # An IP can include multiple inlined (function, file, line) triples.
    strings = [""]
    frames = [[]]
    traces = [(0, 0)]
    with subprocess.Popen(
        ["zstd", "-dcq", "--", interpreted], stdout=subprocess.PIPE
    ) as reader:
        for line in reader.stdout:
            if line.startswith(b"s "):
                path = line.rstrip(b"\n").split(b" ", 2)[-1].decode(errors="replace")
                path = path.split("/rust/api-server/")[-1]
                if "/.cargo/registry/src/" in path:
                    path = path.split("/.cargo/registry/src/")[-1].partition("/")[2]
                strings.append(path)
            elif line.startswith(b"i "):
                fields = line.split()
                frames.append(
                    [
                        f"{strings[int(fields[i], 16)]}:{int(fields[i + 1], 16)}"
                        for i in range(4, len(fields) - 1, 3)
                        if fields[i] != b"0"
                    ]
                )
            elif line.startswith(b"t "):
                _, ip, parent = line.split()
                traces.append((int(ip, 16), int(parent, 16)))
        if reader.wait():
            raise ValueError("could not decompress interpreted trace")

    def lookup(trace):
        sites = []
        while trace:
            ip, trace = traces[trace]
            for site in frames[ip]:
                if "/library/" not in site and not site.startswith(
                    ("core/src/", "std/src/", "alloc/src/")
                ):
                    sites.append(site)
        return " > ".join(sites)

    return lookup


def replay(raw, marks, snapshot):
    # Keep addresses to tell a surviving allocation from a replacement of
    # exactly the same size at the same stack. Ignore frees for allocations
    # made before the preload library started, like heaptrack_interpret.
    live = {}
    ambiguous = []
    total = calls = current = high = peak_offset = offset = clock = phase = 0
    with raw.open("rb") as stream:
        if stream.readline().split()[-1] != b"3":
            raise ValueError("expected Heaptrack raw format 3")
        offset = stream.tell()
        for line in stream:
            offset += len(line)
            while phase < len(marks) and offset > marks[phase][1]:
                snapshot(marks[phase][0], clock, live, ambiguous, current, calls, total)
                phase += 1
            kind = line[0]
            if kind == 43:  # +
                _, size, trace, address = line.split()
                n = int(size, 16)
                if address in live:
                    # heaptrack_interpret replaces the address mapping, so
                    # only the newer allocation can be matched to a free.
                    # Report the older one separately; its lifetime is unknown.
                    ambiguous.append(live[address])
                live[address] = (trace, phase, n)
                current += n
                calls += 1
                total += n
                if current > high:
                    peak_offset, high = offset, current
            elif kind == 45:  # -
                address = line.split()[1]
                freed = live.pop(address, None)
                if freed:
                    current -= freed[2]
            elif kind == 99:  # c: elapsed milliseconds
                clock = int(line.split()[1], 16)
            elif kind not in b"RmtxXIvs#":
                raise ValueError(f"unsupported raw record {chr(kind)}")
    for label, stop in marks[phase:]:
        if stop != offset:
            raise ValueError("mark past end of trace")
        snapshot(label, clock, live, ambiguous, current, calls, total)
    return peak_offset


def main(raw, interpreted=None):
    marks = []
    for line in raw.with_suffix(".marks").read_text().splitlines():
        label, size = line.split()
        marks.append((label, int(size)))
    end = raw.stat().st_size
    if not marks or marks[-1][0] != "stop" or marks[-1][1] >= end:
        raise ValueError("incomplete trace; wait for service.py to drain and exit")
    # First locate the simultaneous peak. Replaying a second time avoids
    # copying every live allocation each time a high-water mark is set.
    peak = replay(raw, [], lambda *_: None)
    marks.append(("peak", peak))
    marks.append(("exit", end))
    marks.sort(key=lambda m: m[1])
    with raw.with_suffix(".points.csv").open("w", newline="") as output:
        writer = csv.writer(output)
        writer.writerow(
            ["stage", "trace", "allocated_by", "ambiguous", "bytes", "count", "largest"]
        )
        used = set()

        def snapshot(stage, ms, live, ambiguous, current, calls, total):
            stacks = defaultdict(lambda: [0, 0, 0])
            for uncertain, allocations in [(False, live.values()), (True, ambiguous)]:
                for trace, phase, size in allocations:
                    row = stacks[trace, phase, uncertain]
                    row[0] += size
                    row[1] += 1
                    row[2] = max(row[2], size)
            assert current == sum(v[0] for v in stacks.values())
            print(
                stage,
                ms,
                current,
                len(live) + len(ambiguous),
                calls,
                total,
                sum(a[2] for a in ambiguous),
                flush=True,
            )
            for (trace, phase, uncertain), row in stacks.items():
                index = int(trace, 16)
                used.add(index)
                writer.writerow([stage, index, marks[phase][0], uncertain, *row])

        print(
            "stage elapsed_ms live_bytes live_allocations calls requested_bytes ambiguous_bytes"
        )
        replay(raw, marks, snapshot)
        if raw.stat().st_size != end:
            raise ValueError("trace changed during replay; rerun after shutdown")
    if interpreted:
        lookup = source_lookup(interpreted)
        with raw.with_suffix(".sites.csv").open("w", newline="") as output:
            writer = csv.writer(output)
            writer.writerow(["trace", "sites"])
            for index in sorted(used):
                writer.writerow([index, lookup(index)])


if __name__ == "__main__":
    main(*map(pathlib.Path, sys.argv[1:]))
