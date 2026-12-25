"""Replay region 14, optionally adding synthetic health and atlas snapshots."""

import base64
import concurrent.futures
import datetime
import gzip
import hashlib
import json
import os
import pathlib
import re
import signal
import socket
import struct
import subprocess as sp
import sys
import tempfile
import threading
import time
import urllib.request

os.umask(0o077)


def docker(*args):
    return sp.check_output(["docker", *args], text=True).strip()


exe = os.path.abspath(sys.argv[1])
wire = pathlib.Path(os.environ["XP_WIRE"]).resolve()
startup_regions = int(os.getenv("STARTUP_REGIONS", "0"))
resource_rows = int(os.getenv("RESOURCE_ROWS", "300000"))
tile_rows = int(os.getenv("REPLAY_TILE_ROWS", "0"))
if not 0 <= tile_rows <= 500_000 or (tile_rows and startup_regions < 2):
    raise ValueError("use 0–500000 REPLAY_TILE_ROWS with at least two regions")
if not 0 <= startup_regions <= 9 or not 1 <= resource_rows <= 2_000_000:
    raise ValueError("use 0–9 STARTUP_REGIONS and 1–2000000 RESOURCE_ROWS")
health_updates = int(os.getenv("REPLAY_HEALTH_UPDATES", "0"))
health_rate = int(os.getenv("REPLAY_HEALTH_RATE", "0"))
if not 0 <= health_updates <= min(300_000, resource_rows - 1) or (
    health_updates and not startup_regions
):
    raise ValueError(
        "REPLAY_HEALTH_UPDATES requires regions, fewer updates than nodes and at most 300000"
    )
if health_rate < 0 or (health_rate and not health_updates):
    raise ValueError("use a nonnegative REPLAY_HEALTH_RATE with REPLAY_HEALTH_UPDATES")
delay_ms = int(os.getenv("REPLAY_DELAY_MS", "0"))
if not 0 <= delay_ms <= 1_000:
    raise ValueError("use 0–1000 REPLAY_DELAY_MS")
preset_delay_ms = int(os.getenv("REPLAY_PRESET_DELAY_MS", "0"))
if not 0 <= preset_delay_ms <= 10_000:
    raise ValueError("use 0–10000 REPLAY_PRESET_DELAY_MS")
# Leave the server defaults in effect unless the comparison overrides them.
regional_settings = {}
for setting in ("handshake_slots", "startup_slots"):
    key = f"REPLAY_{setting.upper()}"
    if key in os.environ:
        slots = int(os.environ[key])
        if not 1 <= slots <= 65535:
            raise ValueError(f"{key} must be a positive u16")
        regional_settings[setting] = slots
if "REPLAY_WAIT_FOR_RESOURCE_HEALTH" in os.environ:
    wait = os.environ["REPLAY_WAIT_FOR_RESOURCE_HEALTH"]
    if wait not in ("0", "1"):
        raise ValueError("REPLAY_WAIT_FOR_RESOURCE_HEALTH must be 0 or 1")
    regional_settings["wait_for_resource_health"] = wait == "1"
online = os.environ.get("ONLINE") == "1"
snapshots_only = startup_regions > 0 and not online
player = None if snapshots_only else int(os.environ["XP_SUBSCRIBER"])
passes = int(os.environ.get("LIVE_PASSES", "1"))
heap_dir = os.getenv("REPLAY_HEAPTRACK_DIR")
if heap_dir and (not online or sys.argv[1] == "--series"):
    raise ValueError("use ONLINE=1 and a single system-allocator binary for Heaptrack")
live_rate = int(os.getenv("LIVE_RATE", "0"))
settle_seconds = int(os.getenv("REPLAY_SETTLE_SECONDS", "0"))
if not 0 <= settle_seconds <= 600 or (settle_seconds and not online):
    raise ValueError("use 0–600 REPLAY_SETTLE_SECONDS with ONLINE=1")
if live_rate < 0:
    raise ValueError("LIVE_RATE must be nonnegative")
profile = os.environ.get("REPLAY_PROFILE", "default")
if profile not in ("default", "throughput", "throughput-smt"):
    raise ValueError(f"Unknown REPLAY_PROFILE: {profile}")
throughput = profile != "default"
smt = profile == "throughput-smt"
memory_db = os.environ.get("REPLAY_TMPFS") == "1"
api_cpus = os.getenv("API_CPUS", "0-7" if throughput else "2-9")
db_cpus = os.getenv(
    "DB_CPUS", "8-15,24-31" if smt else "8-15" if throughput else "12-15"
)
if passes < 1:
    raise ValueError("LIVE_PASSES must be positive")
if len(sys.argv) == 2 or sys.argv[1] == "--series":
    binaries = sys.argv[2:] if sys.argv[1] == "--series" else [exe]
    if not binaries:
        raise ValueError("supply the server binaries in run order")
    sync_modes = os.getenv("SYNC_THREADS", "shared").split(",")
    if len(sync_modes) == 1:
        sync_modes *= len(binaries)
    if len(sync_modes) != len(binaries) or any(
        mode != "shared" and (not mode.isdecimal() or not 1 <= int(mode) <= 65535)
        for mode in sync_modes
    ):
        raise ValueError("SYNC_THREADS needs shared or a positive count per binary")
    # Identify exactly what was timed even if a later build reuses the path.
    for binary in dict.fromkeys(binaries):
        with open(binary, "rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        print("binary", pathlib.Path(binary).name, digest, flush=True)
    if (
        hashlib.sha256(wire.read_bytes()).hexdigest()
        != "c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997"
    ):
        raise ValueError("This fixture adapter requires the region-14 capture")
    with tempfile.TemporaryDirectory() as work:
        container = docker(
            "run",
            "--rm",
            "-d",
            "--cpuset-cpus",
            db_cpus,
            *(["--tmpfs", "/var/lib/postgresql:rw,size=4g"] if memory_db else []),
            "-p",
            "127.0.0.1::5432",
            "-e",
            "POSTGRES_DB=service_replay",
            "-e",
            "POSTGRES_PASSWORD=" + os.urandom(18).hex(),
            *(
                ["-e", f"POSTGRES_INITDB_ARGS=--wal-segsize={256 if smt else 128}"]
                if throughput
                else []
            ),
            "timescale/timescaledb:2.32.1-pg18",
            "-c",
            "shared_preload_libraries=timescaledb,pg_stat_statements",
            "-c",
            "pg_stat_statements.track=all",
            "-c",
            "track_io_timing=on",
            "-c",
            "track_wal_io_timing=on",
            *(
                [
                    "-c",
                    "wal_buffers=192MB" if smt else "wal_buffers=64MB",
                    "-c",
                    "shared_buffers=512MB",
                    "-c",
                    "wal_init_zero=off",
                    "-c",
                    "wal_writer_delay=40ms",
                    *(["-c", "wal_sync_method=fdatasync"] if smt else []),
                ]
                if throughput
                else []
            ),
        )
        try:
            for attempt in range(360):
                if (
                    sp.run(
                        [
                            "docker",
                            "exec",
                            container,
                            "pg_isready",
                            "-h",
                            "127.0.0.1",
                            "-U",
                            "postgres",
                            "-d",
                            "service_replay",
                        ],
                        stdout=sp.DEVNULL,
                        check=False,
                    ).returncode
                    == 0
                ):
                    break
                time.sleep(0.25)
            else:
                raise TimeoutError("database startup")
            for index, binary in enumerate(binaries):
                print("run", index, pathlib.Path(binary).name, flush=True)
                template = f"replay_{index}"
                docker("exec", container, "createdb", "-U", "postgres", template)
                for stage in ["init", "cold", "warm"]:
                    print(stage, flush=True)
                    sp.run(
                        [sys.executable, __file__, binary, stage, container, work],
                        check=True,
                        env={
                            **os.environ,
                            "REPLAY_TEMPLATE": template,
                            "REPLAY_SYNC": sync_modes[index],
                        },
                    )
                for database in [template + "_run", template]:
                    docker("exec", container, "dropdb", "-U", "postgres", database)
        finally:
            docker("stop", container)
    sys.exit(0)
mode, name, work = sys.argv[2:]
root = pathlib.Path(work)
template = os.environ.get("REPLAY_TEMPLATE", "service_replay")
if not template.isascii() or not template.replace("_", "").isalnum():
    raise ValueError("invalid template name")


def db(sql, dbname=template):
    return docker(
        "exec",
        name,
        "psql",
        "-X",
        "-v",
        "ON_ERROR_STOP=1",
        "-U",
        "postgres",
        "-d",
        dbname,
        "-Atc",
        sql,
    )


port = docker("port", name, "5432")
assert port.startswith("127.0.0.1:")
secret = docker("exec", name, "printenv", "POSTGRES_PASSWORD")
dbname = template if mode == "init" else template + "_run"
if mode == "cold":
    db(f"CREATE DATABASE {dbname} TEMPLATE {template}", "postgres")


def listener():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    s.listen()
    s.settimeout(45)
    return s


regions = list(range(14, 14 + (startup_regions or 1)))
extra_locations = tile_rows * (len(regions) - 1)
server = listener()
if startup_regions:
    server.settimeout(180)
http = listener()
httpport = http.getsockname()[1]
http.close()
conf = root / "config.toml"
sync = os.getenv("REPLAY_SYNC", "shared")
sync_setting = "" if sync == "shared" else f"sync_threads={int(sync)}"
regional_config = "\n".join(
    f"{k}={json.dumps(v)}" for k, v in regional_settings.items()
)
log_type = "json" if startup_regions else "Default"
conf.write_text(f'''host="127.0.0.1"
port={httpport}
live_updates_ws=true
log_type="{log_type}"
[database]
url="postgres://postgres:{secret}@{port}/{dbname}"
[spacetimedb]
{sync_setting}
{regional_config}
domain="127.0.0.1:{server.getsockname()[1]}"
protocol="http://"
databases={json.dumps([f"replay-{region}" for region in regions])}
[world_map]
resource_sync_enabled={str(bool(startup_regions)).lower()}
directory="{root}/tiles"
''')
env = {"PATH": os.environ["PATH"], "HOME": work}
if os.getenv("REPLAY_DOCKER_ALLOCATOR") == "1":
    # Match the API image explicitly. Keep historical runs reproducible and
    # avoid passing the caller's environment (including credentials) through.
    env.update(MIMALLOC_ALLOW_THP="0", MIMALLOC_PURGE_DELAY="0")
    print("Docker allocator settings", "MIMALLOC_ALLOW_THP=0 MIMALLOC_PURGE_DELAY=0")
if "REPLAY_GENERIC_COLLECT" in os.environ:
    interval = int(os.environ["REPLAY_GENERIC_COLLECT"])
    if not 1000 <= interval <= 1_000_000:
        raise ValueError("use 1000–1000000 REPLAY_GENERIC_COLLECT")
    env["MIMALLOC_GENERIC_COLLECT"] = str(interval)
    print("MIMALLOC_GENERIC_COLLECT", interval)
log = root / (mode + ".log")
if mode == "init":
    with log.open("wb") as out:
        r = sp.run(
            [exe, "-c", str(conf), "migrate", "up"],
            cwd=root,
            stdout=out,
            stderr=out,
            env=env,
            check=True,
        )
    print("migrations", r.returncode, db("select count(*) from seaql_migrations"))
    db("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
    sys.exit(r.returncode)

profiler = []
if heap_dir:
    # Preload only the API. Keeping its PID allows the existing SIGTERM,
    # /proc and exit checks to exercise the real shutdown path.
    trace_dir = pathlib.Path(heap_dir).resolve()
    trace_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    raw = trace_dir / f"{mode}.raw"
    marks = trace_dir / f"{mode}.marks"
    raw.touch(exist_ok=False)
    marks.touch(exist_ok=False)
    profiler = [
        "env",
        "LD_PRELOAD=/usr/lib/heaptrack/libheaptrack_preload.so",
        f"DUMP_HEAPTRACK_OUTPUT={raw}",
    ]


def heap_mark(stage):
    # Anchor samples to the trace itself. Heaptrack buffers some writes, so
    # sample during quiet windows and keep the preceding complete timestamp.
    size = raw.stat().st_size
    if not size:
        raise RuntimeError("no Heaptrack data; check preload library path")
    with marks.open("a") as out:
        print(stage, size, file=out)
    report_threads(stage)


def ws(data, opcode=2):
    n = len(data)
    a = bytes([128 + opcode])
    return (
        a
        + (
            bytes([n])
            if n < 126
            else b"\x7e" + struct.pack("!H", n)
            if n < 65536
            else b"\x7f" + struct.pack("!Q", n)
        )
        + data
    )


def recv(f):
    def exact(n):
        x = f.read(n)
        if len(x) != n:
            raise EOFError
        return x

    a, b = exact(2)
    n = b & 127
    if n >= 126:
        n = int.from_bytes(exact(2 if n == 126 else 8), "big")
    mask = exact(4) if b & 128 else None
    x = exact(n)
    return a & 15, bytes(v ^ mask[i % 4] for i, v in enumerate(x)) if mask else x


local_http = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def get(path):
    with local_http.open(f"http://127.0.0.1:{httpport}" + path, timeout=10) as res:
        return res.read()


def adapt(data):
    """Append defaults for description fields added after the recording."""
    u32 = lambda n: struct.pack("<I", n)

    def num(i):
        return struct.unpack_from("<I", data, i)[0]

    parts = []
    pos = 4
    for _ in range(num(0)):
        start = pos
        size = num(pos)
        pos += 4
        table = data[pos : pos + size].decode()
        pos += size
        flag = data[pos]
        pos += 1
        if flag == 0:
            pos += 2
        elif flag == 1:
            count = num(pos)
            pos += 4
            offsets = struct.unpack_from(f"<{count}Q", data, pos)
            pos += count * 8
        else:
            raise ValueError((table, flag))
        total = num(pos)
        pos += 4
        end = pos + total
        # Simulate an absent initial callback, distinct from an explicit
        # empty table. Keep the locations and subsequent live edits.
        if table == "claim_tile_state" and os.getenv("REPLAY_OMIT_CLAIM_TILES") == "1":
            pos = end
            continue
        suffix = {
            "item_desc": b"\0",
            "cargo_desc": b"\0",
            "building_desc": bytes(4) + b"\1" + bytes(8) + b"\1" + bytes(4),
            "claim_tech_desc": struct.pack("<f", 1.0),
            "extraction_recipe_desc": b"\1",
            "placeable_placement_desc": b"\1\0\1\1",
        }.get(table)
        if suffix:
            assert flag == 1
            values = data[pos:end]
            rows = b"".join(
                values[i:j] + suffix for i, j in zip(offsets, offsets[1:] + (total,))
            )
            parts.append(
                data[start : start + size + 5]
                + u32(count)
                + b"".join(
                    struct.pack("<Q", v + k * len(suffix))
                    for k, v in enumerate(offsets)
                )
                + u32(len(rows))
                + rows
            )
        else:
            parts.append(data[start:end])
        pos = end
    assert pos == len(data)
    return u32(len(parts)) + b"".join(parts)


frames = []
snap = {}
with wire.open("rb") as f:
    while t := f.read(1):
        n = int.from_bytes(f.read(8), "little")
        b = f.read(n)
        if t[0] == 4 and not snapshots_only:
            frames.append(ws(b))
        if t[0] == 1:
            data = gzip.decompress(b[1:])
            snap[struct.unpack_from("<I", data, 5)[0]] = adapt(data[9:])
payload = b"".join(frames)


def fixed_table(table, fmt, rows):
    row = struct.Struct("<" + fmt)
    data = b"".join(row.pack(*values) for values in rows)
    return (
        struct.pack("<I", len(table))
        + table.encode()
        + struct.pack("<BHI", 0, row.size, len(data))
        + data
    )


def snapshots(region):
    # Disjoint synthetic IDs. Change one HP and move one node on restart.
    ids = range(region << 52, (region << 52) + resource_rows)
    delta = int(mode == "warm")
    health = fixed_table(
        "resource_health_state",
        "Qi",
        ((i, 100 - delta * (i == ids.start)) for i in ids),
    )
    resources = fixed_table("resource_state", "Qii", ((i, 12, 0) for i in ids))
    locations = fixed_table(
        "location_state",
        "QQiiI",
        ((i, 0, j % 1024 + delta * (j == 0), j // 1024, 1) for j, i in enumerate(ids)),
    )
    if region == 14:
        count = struct.unpack_from("<I", snap[7])[0] + 4
        main = (
            struct.pack("<I", count) + snap[7][4:] + snap[5][4:] + snap[6][4:] + health
        )
    elif tile_rows:
        # Exercise the long-lived claim and road indexes outside the recorded
        # region. The same location can be both claimed and paved. Keep IDs
        # separate from the atlas resource feed and other regions.
        base = (region << 52) + (1 << 40)
        tiles = range(base, base + tile_rows)
        claims = fixed_table(
            "claim_tile_state",
            "QQ",
            ((i, base + (1 << 32) + j // 500) for j, i in enumerate(tiles)),
        )
        paving = fixed_table(
            "paved_tile_state", "QiQ", ((i, 1 + i % 4, 0) for i in tiles)
        )
        cells = fixed_table(
            "location_state",
            "QQiiI",
            ((i, 0, j % 1024, j // 1024, 1) for j, i in enumerate(tiles)),
        )
        main = struct.pack("<I", 4) + health + cells + claims + paving
    else:
        main = struct.pack("<I", 1) + health
    return main, struct.pack("<I", 2) + resources + locations


def health_burst(region):
    # Leave the first node for the warm snapshot's own change. Send genuine
    # delete/insert pairs so the SDK emits one update per primary key.
    table = b"resource_health_state"
    header = struct.pack("<II", 1, len(table)) + table + struct.pack("<IB", 1, 0)

    def rows(ids, hp):
        return struct.pack("<BHI", 0, 12, 12 * len(ids)) + b"".join(
            struct.pack("<Qi", (region << 52) + i, hp) for i in ids
        )

    for start_id in range(1, health_updates + 1, 1024):
        ids = range(start_id, min(start_id + 1024, health_updates + 1))
        yield (
            len(ids),
            header + rows(ids, 98 if mode == "cold" else 97) + rows(ids, 100),
        )


if startup_regions:
    startup_frames = {region: snapshots(region) for region in regions}
    health_frames = {region: list(health_burst(region)) for region in regions}
    health_qids = {}
if live_rate:
    # Pre-frame the same ordered transactions into ~5 ms bursts. Avoid
    # allocating/encoding the fixture in the timed part of the replay.
    burst = max(1, live_rate // 200)
    paced = [b"".join(frames[i : i + burst]) for i in range(0, len(frames), burst)]


def wal_stats():
    return tuple(
        map(
            float,
            db(
                "SELECT sum(fsyncs),sum(fsync_time) FROM pg_stat_io WHERE object='wal'",
                dbname,
            ).split("|"),
        )
    )


def io_breakdown():
    return db(
        "SELECT backend_type,object,context,sum(fsyncs),round(sum(fsync_time)::numeric,1) "
        "FROM pg_stat_io WHERE fsyncs>0 GROUP BY 1,2,3 ORDER BY 1,2,3",
        dbname,
    )


print("CPU affinity", api_cpus, db_cpus)
print("Database storage", "tmpfs (non-durable)" if memory_db else "Docker volume")
if startup_regions:
    print("Resource snapshots", len(regions), "regions,", resource_rows, "nodes each")
    if tile_rows:
        print("Additional claimed and paved tiles", extra_locations)
if not snapshots_only:
    print("Live rate", live_rate or "unlimited")
print("Sync workers", sync)
if regional_settings or delay_ms:
    print("Regional overrides", regional_settings, "upstream delay ms", delay_ms)
print(
    "PostgreSQL",
    db(
        "SELECT name,setting,unit FROM pg_settings WHERE name IN "
        "('fsync','synchronous_commit','wal_buffers','shared_buffers','wal_segment_size',"
        "'wal_writer_delay','wal_sync_method','wal_init_zero') ORDER BY name",
        dbname,
    ),
)
print("I/O before", io_breakdown())
wal_start = wal_stats()


def report(*x):
    print(round(time.monotonic() - start, 3), *x, flush=True)


def report_threads(label):
    """Approximate totals for threads still alive at the sampling point."""
    proc = pathlib.Path(f"/proc/{p.pid}")
    switches = preemptions = count = 0
    cpu = {}
    for task in (proc / "task").iterdir():
        try:
            status = dict(
                line.split(":", 1)
                for line in (task / "status").read_text().splitlines()
            )
            # Some kernels omit schedstat. The process-level sample below
            # remains the reference for total CPU, including exited threads.
            try:
                ran_ns = int((task / "schedstat").read_text().split()[0])
            except FileNotFoundError:
                ran_ns = 0
        except (ProcessLookupError, FileNotFoundError):
            continue
        name = status["Name"].strip()
        cpu[name] = cpu.get(name, 0) + ran_ns
        switches += int(status["voluntary_ctxt_switches"])
        preemptions += int(status["nonvoluntary_ctxt_switches"])
        count += 1
    memory = {
        line.split(":")[0]: int(line.split()[1])
        for line in (proc / "status").read_text().splitlines()
        if line.startswith(("VmHWM:", "VmRSS:", "RssAnon:"))
    }
    report(
        label,
        "threads",
        count,
        "switches",
        switches,
        "preemptions",
        preemptions,
        "peak KiB",
        memory["VmHWM"],
        "RSS KiB",
        memory["VmRSS"],
        "anonymous KiB",
        memory.get("RssAnon"),
        "CPU ms",
        {k: round(v / 1e6, 2) for k, v in sorted(cpu.items())},
    )
    if sync != "shared" and "bitcraft-sync" not in cpu:
        raise RuntimeError("no dedicated sync runtime detected")


def report_resident(label):
    """Compare the exported gauge with a fresh Linux process sample."""
    metrics = get("/metrics")
    gauges = {}
    for line in metrics.splitlines():
        if line.startswith(
            (
                b"process_resident_memory_bytes ",
                b"database_connection_pool_total ",
                b"atlas_road_index_rows ",
                b"atlas_road_page_capacity_bytes ",
            )
        ):
            key, value = line.split()[:2]
            gauges[key] = float(value)
    status = pathlib.Path(f"/proc/{p.pid}/status").read_text()
    components = {
        line.split(":")[0]: int(line.split()[1]) * 1024
        for line in status.splitlines()
        if line.startswith(("VmRSS:", "RssAnon:", "RssFile:", "RssShmem:"))
    }
    report(
        label,
        "process_resident_memory_bytes",
        gauges.get(b"process_resident_memory_bytes"),
        "pool",
        gauges.get(b"database_connection_pool_total"),
        "paved",
        gauges.get(b"atlas_road_index_rows"),
        "page bytes",
        gauges.get(b"atlas_road_page_capacity_bytes"),
        "proc bytes",
        components,
    )
    report_queues(label, metrics)


def report_queues(label, metrics):
    """Approximate total queue depth; excludes in-flight work and DB writers."""

    def total(counter):
        return sum(
            float(line.split()[-1])
            for line in metrics.splitlines()
            if line.startswith(counter + b"{")
        )

    sent = total(b"worker_queue_sent_total")
    received = total(b"worker_queue_received_total")
    errors = total(b"worker_queue_send_errors_total")
    report(label, "queued~", sent - received - errors, "sent", sent, "errors", errors)
    if label == "quiet":
        report(
            "leaderboards",
            "buffer_bytes",
            int(total(b"leaderboard_buffer_capacity_bytes")),
            "active",
            int(total(b"leaderboard_active_players")),
            "slots",
            int(total(b"leaderboard_score_slots")),
            "pending",
            int(total(b"leaderboard_pending_changes")),
        )
    if (
        startup_regions
        and label == "quiet"
        and (not sent or errors or sent != received)
    ):
        raise RuntimeError("snapshot delivery failed or worker queues have not drained")


def reader(f, c):
    try:
        while True:
            op, d = recv(f)
            if op == 9:
                c.sendall(ws(d, 10))
            if op == 8:
                c.sendall(ws(d, 8))
                c.shutdown(socket.SHUT_RDWR)
                return
    except (OSError, EOFError):
        return


def client():
    c = socket.create_connection(("127.0.0.1", httpport), timeout=10)
    f = c.makefile("rb")
    c.sendall(
        f"GET /websocket HTTP/1.1\r\nHost: 127.0.0.1:{httpport}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: {base64.b64encode(os.urandom(16)).decode()}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode()
    )
    assert b"101" in f.readline()
    while f.readline().strip():
        pass
    subscribe = json.dumps(
        {
            "t": "Subscribe",
            "c": {"topics": ["region_status", f"experience_history.{player}"]},
        }
    ).encode()
    for msg in [subscribe, b'{"t":"ListSubscribedTopics"}']:
        mask = os.urandom(4)
        c.sendall(
            bytes([129, 128 + len(msg)])
            + mask
            + bytes(v ^ mask[i % 4] for i, v in enumerate(msg))
        )
    replies = []
    while True:
        op, d = recv(f)
        if op == 1:
            replies.append(json.loads(d)["t"])
            if replies[-1] == "SubscribedTopics":
                return c, f


def percentiles(sorted_times):
    return [sorted_times[(len(sorted_times) * p + 99) // 100 - 1] for p in (50, 95, 99)]


def requests(rounds=passes):
    total = 0
    lat = []
    for i in range(30 * rounds):
        begin = time.monotonic()
        total += len(
            get(
                [
                    "/items?per_page=24",
                    "/desc/buildings?per_page=24",
                    "/api/bitcraft/region-status",
                ][i % 3]
            )
        )
        lat.append(round(1000 * (time.monotonic() - begin), 3))
    return total, lat


def frontend_requests():
    # One catalog read for each player, item, and market page. Interleave
    # these with the smaller paginated queries on a separate connection.
    paths = [
        "/api/bitcraft/itemsAndCargo/all",
        "/recipes/get_all",
        "/market/item_cargo_desc",
    ]
    lat = []
    total = 0
    for i in range(30 * passes):
        req = urllib.request.Request(
            f"http://127.0.0.1:{httpport}" + paths[i % len(paths)],
            headers={
                "Accept": "application/vnd.msgpack",
                "Accept-Encoding": "gzip, deflate, br, zstd",
            },
        )
        begin = time.monotonic()
        with local_http.open(req, timeout=30) as res:
            data = res.read()
            if not data or res.status != 200:
                raise ValueError("invalid catalog response")
            total += len(data)
        lat.append(round(1000 * (time.monotonic() - begin), 3))
    return total, lat


def receive_history(client):
    sock, file = client
    sock.settimeout(
        180 if heap_dir else 15 + (len(frames) / live_rate if live_rate else 0)
    )
    while True:
        op, data = recv(file)
        if op == 1 and json.loads(data)["t"] == "ExperienceHistoryChanged":
            report("postcommit WS")
            return


def profile_db(completed=None):
    q = sp.Popen(
        [
            "docker",
            "exec",
            "-i",
            name,
            "psql",
            "-X",
            "-U",
            "postgres",
            "-d",
            dbname,
            "-Atq",
        ],
        stdin=sp.PIPE,
        stdout=sp.PIPE,
        text=True,
    )
    try:
        deadline = time.monotonic() + (300 if heap_dir else 90)
        while p.poll() is None:
            if time.monotonic() > deadline:
                raise TimeoutError("database still busy")
            q.stdin.write(
                "SELECT coalesce(extract(epoch from clock_timestamp()-max(state_change)),0),count(*) filter(where state!='idle') FROM pg_stat_activity WHERE datname=current_database() and pid!=pg_backend_pid() and backend_type='client backend';\n"
            )
            q.stdin.flush()
            age, active = q.stdout.readline().strip().split("|")
            # Cover even the original two-second worker timer on the online
            # workload. Subtract the entire idle period from the timestamp.
            quiet = 2.3 if startup_regions or online else 0.35
            if int(active) == 0 and float(age) > quiet:
                last = round(time.monotonic() - start - float(age), 3)
                if snapshots_only:
                    report("DB quiet; last active-session timestamp", last)
                    report_threads("quiet")
                    return last
                q.stdin.write(
                    "select (select count(*) from location_state),(select count(*) from vault_state_collectibles),(select count(*) from craft_activity),(select count(*) from inventory),(select count(*) from experience_state),(select count(*) from player_experience_history where location_status is not null);\n"
                )
                q.stdin.flush()
                counts = q.stdout.readline().strip()
                factor = (passes if completed is None else completed) + (
                    passes if mode == "warm" else 0
                )
                # The location snapshot is a partial upsert. One extra
                # location from the live pass remains on a warm restart.
                locations = (442811 if mode == "cold" else 442812) + extra_locations
                expected = (
                    f"{locations}|223331|{24327 * factor}|10733|28140|{37649 * factor}"
                    if completed == 0
                    else f"{442812 + extra_locations}|222928|{24327 * factor}|10717|28100|{37649 * factor}"
                )
                if counts != expected:
                    if not online:
                        raise ValueError(f"expected {expected}, got {counts}")
                    time.sleep(0.2)
                    continue
                report("DB quiet; last statement at", last)
                report_threads("quiet")
                print(counts, flush=True)
                stat = pathlib.Path(f"/proc/{p.pid}/stat").read_text().split()
                report(
                    "API CPU seconds",
                    (int(stat[13]) + int(stat[14])) / os.sysconf("SC_CLK_TCK"),
                )
                print("I/O after", io_breakdown())
                return last
            time.sleep(0.075)
        raise RuntimeError("API exited before database activity could be verified")
    finally:
        q.stdin.close()
        q.wait()


def upstream():
    c, _ = server.accept()
    f = c.makefile("rb")
    headers = {}
    request = f.readline()
    region = int(re.search(rb"/replay-(\d+)/", request)[1])
    while line := f.readline().strip():
        k, v = line.split(b":", 1)
        headers[k.lower()] = v.strip()
    if delay_ms:
        time.sleep(delay_ms / 1000)
    key = base64.b64encode(
        hashlib.sha1(
            headers[b"sec-websocket-key"] + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
        ).digest()
    )
    c.sendall(
        b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: "
        + key
        + b"\r\nSec-WebSocket-Protocol: "
        + headers[b"sec-websocket-protocol"].split(b",")[0]
        + b"\r\n\r\n"
    )
    # Local synthetic identity and token. Never transmit the capture's credentials.
    c.sendall(ws(b"\0\0" + b"\x01" * 48 + struct.pack("<I", 4) + b"test"))
    c.settimeout(30)
    groups = set()
    held = None
    while True:
        op, d = recv(f)
        if op == 9:
            c.sendall(ws(d, 10))
            continue
        if op != 2:
            raise ValueError(op)
        req, qid, count = struct.unpack_from("<III", d, 1)
        # Model one wait for the pipelined requests on this connection.
        if not groups and delay_ms:
            time.sleep(delay_ms / 1000)
        i = (
            7
            if count > 10
            else 2
            if b"player_action_state" in d
            else 3
            if b"health_state" in d
            else 4
            if b"character_stats_state" in d
            else 0
        )
        atlas = count == 2 and b"resource_state" in d
        report("subscription", req, qid, count, i, "region", region, "atlas", atlas)
        rows = snap[i] if i and region == 14 else bytes(4)
        if startup_regions and (atlas or i == 7):
            rows = startup_frames[region][int(atlas)]
            if not atlas:
                health_qids[region] = qid
        elif i == 7:
            rows = (
                struct.pack("<I", struct.unpack_from("<I", rows)[0] + 3)
                + rows[4:]
                + snap[5][4:]
                + snap[6][4:]
            )
        frame = ws(b"\0\x01" + struct.pack("<II", req, qid) + rows)
        if (
            preset_delay_ms
            and region == 14
            and count == 1
            and b"equipment_preset_state" in d
        ):
            held = frame
        else:
            c.sendall(frame)
        # Older builds request the main subscription last; newer builds
        # request it first. Answer all four optional groups in either case.
        groups.add(i)
        if atlas or (i == 7 and len(groups) > 1) or groups == {0, 2, 3, 4, 7}:
            break
    if held:
        time.sleep(preset_delay_ms / 1000)
        report("sending delayed equipment presets", region)
        c.sendall(held)
    c.settimeout(None)
    threading.Thread(target=reader, args=(f, c), daemon=True).start()
    return region, atlas, c


def feeds():
    if not startup_regions:
        yield upstream()
        return
    # Atlas has its own admission gate. Serve it in parallel so live
    # traffic can start as soon as the regional callbacks finish.
    n = 2 * len(regions)
    with concurrent.futures.ThreadPoolExecutor(n) as pool:
        tasks = [pool.submit(upstream) for _ in range(n)]
        for task in concurrent.futures.as_completed(tasks):
            yield task.result()


def wait_ready():
    report("regional snapshots delivered" if startup_regions else "snapshots delivered")
    deadline = time.monotonic() + 80
    while True:
        if p.poll() is not None:
            raise RuntimeError("server exited")
        status = json.loads(get("/api/bitcraft/region-status"))
        if status["disconnected"]:
            raise RuntimeError("disconnected")
        if not status["syncing"]:
            break
        if time.monotonic() > deadline:
            raise TimeoutError("sync")
        time.sleep(0.025)
    report("ready", status)


def check_snapshots(finished):
    # Atlas closes its COPY connection after commit, so its last write can
    # disappear from pg_stat_activity. Include the post-commit log times.
    # Check before shutdown: a drain can mask a worker still holding a batch.
    events = [
        json.loads(line)
        for line in log.read_text().splitlines()
        if line.startswith("{")
    ]

    def since_launch(ev):
        return datetime.datetime.fromisoformat(ev["timestamp"]).timestamp() - started_at

    for ev in events:
        if ev["level"] == "ERROR":
            raise RuntimeError(f"server error at {ev['target']}:{ev['line_number']}")
        if ev.get("message") in (
            "Starting up server",
            "Database migrations complete; initializing app state",
            "App state ready",
        ):
            print(round(since_launch(ev), 3), ev["message"])
    expected_writes = resource_rows if mode == "cold" else 1
    for message, writes in (
        ("Regional subscription ready", None),
        ("Reconciled staged resource health snapshot", "written"),
        ("Loaded atlas resource subscription snapshot", "merged_rows"),
    ):
        matches = [ev for ev in events if ev.get("message") == message]
        for ev in matches:
            at = since_launch(ev)
            finished = max(finished, at)
            print(
                round(at, 3),
                message,
                ev["region"],
                ev.get("elapsed_ms", ev.get("total_ms")),
            )
            expected = expected_writes
            if writes == "written" and mode == "warm":
                expected += health_updates
            if writes and ev[writes] != expected:
                raise RuntimeError(f"unexpected number of writes: {message}")
        if (
            sorted(int(str(ev["region"]).removeprefix("replay-")) for ev in matches)
            != regions
        ):
            raise RuntimeError(f"missing or repeated completion: {message}")
        if writes == "merged_rows":
            # Only database phase durations are serialized. Receiving and
            # waiting for the writer overlap the previous transaction.
            totals = {
                key: sum(int(ev[key]) for ev in matches)
                for key in matches[0]
                if key.endswith("_ms")
            }
            print("Atlas phase sums (ms)", totals)
    counts = {
        "resource_health_state": startup_regions * resource_rows,
        "atlas_resource_entry": startup_regions * resource_rows,
        "atlas_resource_cluster": None,
    }
    if os.getenv("REPLAY_CHECK_DESCRIPTIONS") == "1":
        counts.update(
            building_desc=None,
            crafting_recipe=None,
            item_desc=None,
            item_list_desc=None,
            collectible_desc=None,
            resource_desc=None,
        )
    if snapshots_only:
        counts.update(
            location_state=442811 + extra_locations,
            vault_state_collectibles=223331,
            experience_state=28140,
            inventory=10733,
        )
    for table, count in counts.items():
        result = db(
            f"select count(*),sum(hashtextextended(t::text,0)) from {table} t", dbname
        )
        print(table, result)
        if count is not None and int(result.split("|")[0]) != count:
            raise RuntimeError(f"expected {count} rows in {table}")
    print("Replay elapsed seconds", round(finished, 3), flush=True)
    if health_updates:
        hp = 98 if mode == "cold" else 97
        wrong = db(
            "SELECT count(*) FROM resource_health_state WHERE region <> (entity_id >> 52) "
            "OR health <> CASE WHEN entity_id = (region::bigint << 52) THEN "
            f"{100 - int(mode == 'warm')} WHEN entity_id <= (region::bigint << 52) + "
            f"{health_updates} THEN {hp} ELSE 100 END",
            dbname,
        )
        if wrong != "0":
            raise RuntimeError(f"incorrect health after live burst: {wrong} nodes")
    if tile_rows:
        width = min(tile_rows, 128)
        expected = [[x, x, 0, 1 + x % 4] for x in range(width)]
        for region in regions[1:]:
            bounds = f"minX=0&maxX={width - 1}&minZ=0&maxZ=0&regions={region}"
            roads = json.loads(get("/world-map/roads?" + bounds))
            if roads["runs"] != expected or roads["truncated"]:
                raise RuntimeError(f"incorrect paving for region {region}")
            details = json.loads(get("/world-map/claim-details?borders=true&" + bounds))
            if not details["borders"]:
                raise RuntimeError(f"missing claims for region {region}")


def run_live(c, iteration_offset=0):
    batch = 1 if heap_dir else passes
    clients = [client(), client()]
    report("websocket subscribed")
    initial = get("/metrics")
    (root / "start.metrics").write_bytes(initial)
    report_queues("subscribed", initial)
    report_threads("subscribed")
    pool = concurrent.futures.ThreadPoolExecutor(6)
    deliveries = [pool.submit(receive_history, connection) for connection in clients]
    responses = [pool.submit(requests, batch) for _ in range(2)]
    pages = (
        [pool.submit(frontend_requests) for _ in range(2)]
        if os.environ.get("FRONTEND") == "1"
        else []
    )
    if live_rate:
        begin = time.monotonic()
        for iteration in range(batch):
            for index, chunk in enumerate(paced):
                offset = (iteration * len(frames) + index * burst) / live_rate
                remaining = begin + offset - time.monotonic()
                if remaining > 0:
                    time.sleep(remaining)
                c.sendall(chunk)
            if passes > 1:
                report_threads(f"paced pass {iteration_offset + iteration + 1}")
                if settle_seconds:
                    report_resident(f"pass{iteration_offset + iteration + 1}")
    else:
        for _ in range(batch):
            c.sendall(payload)
    report("transactions delivered", len(frames) * batch)
    target = time.monotonic() + (180 if heap_dir else 12 * passes)
    while True:
        metrics = get("/metrics")
        if json.loads(get("/api/bitcraft/region-status"))["disconnected"]:
            raise RuntimeError("live disconnected")
        data = sum(
            float(s.split()[-1])
            for s in metrics.splitlines()
            if s.startswith(b"game_message_events")
            and b'table="experience_state"' in s
            and b'type="update"' in s
        )
        if data >= 37649 * (batch + iteration_offset):
            break
        if time.monotonic() > target:
            raise TimeoutError(("transactions", data))
        time.sleep(0.04)
    report("updates received", data)
    report_queues("updates", metrics)
    results = [r.result() for r in responses]
    lat = sorted(t for _, times in results for t in times)
    report(
        "HTTP requests",
        len(lat),
        sum(n for n, _ in results),
        "ms",
        *percentiles(lat),
    )
    for delivery in deliveries:
        delivery.result()
    if pages:
        page_results = [r.result() for r in pages]
        times = sorted(t for _, ticks in page_results for t in ticks)
        report(
            "Frontend requests",
            len(times),
            sum(n for n, _ in page_results),
            "ms",
            *percentiles(times),
        )
    pool.shutdown()
    (root / "end.metrics").write_bytes(metrics)
    return clients


def check_app_state():
    # Do this after the quiet sample so that building a large response does
    # not contaminate the startup RSS and CPU measurements.
    def digest(value):
        body = json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
        return hashlib.sha256(body).hexdigest()

    start_read = time.monotonic()
    body = get("/recipes/get_all")
    elapsed = time.monotonic() - start_read
    report_threads("catalog")
    catalog = json.loads(body)
    if len(catalog["recipes"]) != 7921 or len(catalog["item_list_desc"]) != 2538:
        raise ValueError("incomplete recipe catalog")
    report("recipe JSON ms", round(elapsed * 1000, 3), "digest", digest(catalog))

    # Buff lifetimes and activity server time depend on the wall clock.
    prefix = f"/api/bitcraft/players/{player}/"
    stats = json.loads(get(prefix + "stats"))
    activity = json.loads(get(prefix + "activity"))
    activity.pop("server_time_ms")
    profile = [
        {
            k: stats[k]
            for k in ("available", "health", "stamina", "max_health", "max_stamina")
        },
        json.loads(get(prefix + "character-stats")),
        json.loads(get(prefix + "equipment")),
        activity,
    ]
    report("profile digest", digest(profile))

    if os.getenv("REPLAY_STEADY_HTTP") == "1":
        # Repeat the same HTTP mix after the writers drain. With 60 requests
        # during startup, p99 is one observation and includes database delays.
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            results = list(pool.map(requests, [20, 20]))
        times = sorted(t for _, samples in results for t in samples)
        report(
            "Steady HTTP",
            len(times),
            sum(size for size, _ in results),
            "ms",
            *percentiles(times),
        )


def profile_retention(c):
    profile_db(0)
    heap_mark("startup")
    for i in range(passes):
        for wc, wf in run_live(c, i):
            wf.close()
            wc.close()
        profile_db(i + 1)
        report_queues("idle", get("/metrics"))
        time.sleep(0.5)
        heap_mark(f"pass{i + 1}")
    # Reuse the same routes and subscription keys. Distinguish lazy
    # initialization from growth across repeated connect/disconnect cycles.
    for i in range(3):
        for _ in range(20):
            wc, wf = client()
            wf.close()
            wc.close()
        for path in (
            "/recipes/get_all",
            "/api/bitcraft/itemsAndCargo/all",
            "/market/item_cargo_desc",
        ):
            get(path)
        time.sleep(1)
        heap_mark(f"clients{i + 1}")
    time.sleep(15)
    heap_mark("idle")


def send_health_burst(sockets):
    # As in the Grafana worker panel, this excludes in-flight SQL. Keep the
    # later DB quiet check and verify every saved HP before shutdown.
    expected = len(regions) * (health_updates + 1)

    def sample():
        counters = {
            line.split(b"{")[0]: int(float(line.split()[-1]))
            for line in get("/metrics").splitlines()
            if line.startswith(b"worker_queue_")
            and b'worker="resource_health_state"' in line
        }
        sent = counters.get(b"worker_queue_sent_total", 0)
        received = counters.get(b"worker_queue_received_total", 0)
        if counters.get(b"worker_queue_send_errors_total", 0) or sent > expected:
            raise RuntimeError("unexpected health worker sends")
        return received, max(0, sent - received)

    begin = time.monotonic()
    peak = 0
    next_sample = begin + 0.2
    sent = 0
    for batch in zip(*(health_frames[r] for r in regions), strict=True):
        for region, (count, rows) in zip(regions, batch, strict=True):
            if health_rate:
                delay = begin + sent / health_rate - time.monotonic()
                if delay > 0:
                    time.sleep(delay)
                if snapshots_only and time.monotonic() >= next_sample:
                    peak = max(peak, sample()[1])
                    next_sample = time.monotonic() + 0.2
            header = struct.pack("<BBII", 0, 4, 1, health_qids[region])
            sockets[region, False].sendall(ws(header + rows))
            sent += count
    report("health updates sent", sent)
    if snapshots_only:
        deadline = time.monotonic() + 90
        while True:
            received, queued = sample()
            peak = max(peak, queued)
            if received == expected:
                report("health worker received all; sampled peak", peak)
                break
            if time.monotonic() > deadline:
                raise TimeoutError("health worker still behind")
            time.sleep(0.2)


def run():
    sockets = {}
    clients = []
    for region, atlas, sock in feeds():
        if (region, atlas) in sockets:
            raise RuntimeError("unexpected upstream reconnect")
        sockets[region, atlas] = sock
        if not atlas and all((r, False) in sockets for r in regions):
            wait_ready()
            if health_updates:
                send_health_burst(sockets)
            if not snapshots_only and not heap_dir:
                clients = run_live(sockets[14, False])
    if heap_dir:
        profile_retention(sockets[14, False])
    if online or startup_regions:
        finished = profile_db()
        report_queues("quiet", get("/metrics"))
        if startup_regions:
            check_snapshots(finished)
        if online and os.getenv("REPLAY_CHECK_APP_STATE") == "1":
            check_app_state()
        if settle_seconds:
            report_resident("settle0")
            for elapsed in range(0, settle_seconds, 5):
                interval = min(5, settle_seconds - elapsed)
                time.sleep(interval)
                report_resident(f"settle{elapsed + interval}")
    for wc, wf in clients:
        wf.close()
        wc.close()
    if heap_dir:
        heap_mark("stop")
    stop_requested = time.monotonic()
    p.send_signal(signal.SIGTERM)
    if not online and not startup_regions:
        profile_db()
    p.wait(timeout=90)
    report("drained", p.returncode)
    if online or startup_regions:
        print("SIGTERM to exit seconds", round(time.monotonic() - stop_requested, 3))
    if p.returncode:
        raise RuntimeError("shutdown failed")
    for sock in sockets.values():
        sock.close()
    if snapshots_only:
        return
    syncs, millis = (after - before for after, before in zip(wal_stats(), wal_start))
    print("WAL syncs", int(syncs), "mean ms", round(millis / max(syncs, 1), 3))
    for table in (
        "location_state",
        "vault_state_collectibles",
        "experience_state",
        "inventory",
        "passive_craft_state",
        "player_state",
        "deployable_state",
        "traveler_task_state",
        "item_desc",
        "item_list_desc",
        "cargo_desc",
        "crafting_recipe",
        "collectible_desc",
        "building_desc",
        "resource_desc",
        "traveler_task_desc",
    ):
        print(
            table,
            db(
                f"select count(*),sum(hashtextextended(t::text,0)) from {table} t",
                dbname,
            ),
        )
    # Event IDs and observation times are assigned by the running service.
    # Compare payloads as multisets, retaining repeated events.
    for table, fields, predicate in [
        (
            "craft_activity",
            (
                "region,event_type,actor_entity_id,progressive_action_entity_id,"
                "building_entity_id,claim_entity_id,recipe_id,craft_count,progress,is_crit"
            ),
            "true",
        ),
        (
            "player_experience_history",
            "player_id,skill_id,previous_experience,experience,region",
            "location_status IS NOT NULL",
        ),
    ]:
        print(
            table,
            db(
                f"SELECT count(*),sum(hashtextextended(ROW({fields})::text,0)) "
                f"FROM {table} WHERE {predicate}",
                dbname,
            ),
        )
    # Mobile and XP workers advance independently. Report attribution separately
    # so scheduling differences cannot hide a missing or incorrect XP delta.
    print(
        "XP attribution",
        db(
            "SELECT location_status,count(*),sum(hashtextextended(ROW(player_id,skill_id,experience,claim_id)::text,0)) "
            "FROM player_experience_history WHERE location_status IS NOT NULL GROUP BY 1 ORDER BY 1",
            dbname,
        ),
    )
    print(
        db(
            "select (select count(*) from experience_state),(select count(*) from inventory),(select count(*) from player_experience_history where location_status is not null)",
            dbname,
        )
    )


with log.open("wb") as out:
    start = time.monotonic()
    started_at = time.time()
    p = sp.Popen(
        ["taskset", "-c", api_cpus, *profiler, exe, "-c", str(conf), "serve"],
        stdout=out,
        stderr=out,
        cwd=root,
        env=env,
    )
    try:
        run()
    finally:
        if p.poll() is None:
            p.terminate()
            try:
                p.wait(timeout=15)
            except sp.TimeoutExpired:
                p.kill()
                p.wait()
        conf.unlink(missing_ok=True)
