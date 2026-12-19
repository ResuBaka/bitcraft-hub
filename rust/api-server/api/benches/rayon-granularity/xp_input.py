"""Extract private XP skill-vector pairs from region14.wire; never write entity IDs."""
from collections import defaultdict, deque
import gzip
import os
import struct
import sys

os.umask(0o077)
count = 0
with open(sys.argv[1], "rb") as wire, open(sys.argv[2], "xb") as out:
    while header := wire.read(9):
        tag, size = struct.unpack("<BQ", header)
        frame = wire.read(size)
        if tag != 4:
            continue
        assert frame[0] in (0, 2)
        buf = memoryview(frame[1:] if frame[0] == 0 else gzip.decompress(frame[1:]))
        assert buf[0] == tag
        pos = 1

        def read(n):
            global pos
            start = pos
            pos += n
            assert pos <= len(buf)
            return buf[start:pos]

        def num(n):
            return int.from_bytes(read(n), "little")

        def rows(keep):
            kind = num(1)
            if kind == 0:
                width = num(2)
            else:
                assert kind == 1
                n = num(4)
                offsets = read(n * 8)
            data = read(num(4))
            if not keep or not data:
                return ()
            bounds = range(0, len(data) + 1, width) if kind == 0 else (
                *struct.unpack(f"<{n}Q", offsets), len(data))
            return [data[a:b] for a, b in zip(bounds, bounds[1:])]

        deletes = defaultdict(deque)
        inserts = []
        for _ in range(num(4)):
            read(4)
            for _ in range(num(4)):
                xp = bytes(read(num(4))) == b"experience_state"
                for _ in range(num(4)):
                    kind = num(1)
                    assert kind in (0, 1)
                    inserts.extend(rows(xp))
                    if kind == 0:
                        for row in rows(xp):
                            deletes[bytes(row[:8])].append(row)
        assert pos == len(buf)
        for row in inserts:
            old = deletes[bytes(row[:8])]
            if old:
                out.write(old.popleft()[8:])
                out.write(row[8:])
                count += 1
assert count == 37649
