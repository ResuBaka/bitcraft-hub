"""Run a private region-14 replay against a real server and disposable TimescaleDB."""

import base64
import concurrent.futures
import gzip
import hashlib
import json
import os
import pathlib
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
player = int(os.environ["XP_SUBSCRIBER"])
passes = int(os.environ.get("LIVE_PASSES", "1"))
profile = os.environ.get("REPLAY_PROFILE", "default")
if profile not in ("default", "throughput", "throughput-smt"):
    raise ValueError(f"Unknown REPLAY_PROFILE: {profile}")
throughput = profile != "default"
smt = profile == "throughput-smt"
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
            for attempt in range(120):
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
                        env={**os.environ, "REPLAY_TEMPLATE": template},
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


server = listener()
http = listener()
httpport = http.getsockname()[1]
http.close()
conf = root / "config.toml"
conf.write_text(f'''host="127.0.0.1"
port={httpport}
live_updates_ws=true
[database]
url="postgres://postgres:{secret}@{port}/{dbname}"
[spacetimedb]
domain="127.0.0.1"
protocol="http://"
base_port={server.getsockname()[1] - 14}
databases=["replay-14"]
[world_map]
resource_sync_enabled=false
directory="{root}/tiles"
''')
env = {"PATH": os.environ["PATH"], "HOME": work}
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
        if t[0] == 4:
            frames.append(ws(b))
        if t[0] == 1:
            data = gzip.decompress(b[1:])
            snap[struct.unpack_from("<I", data, 5)[0]] = adapt(data[9:])
payload = b"".join(frames)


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
start = time.monotonic()


def report(*x):
    print(round(time.monotonic() - start, 3), *x, flush=True)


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


def requests():
    total = 0
    lat = []
    for i in range(30 * passes):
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
    sock.settimeout(15)
    while True:
        op, data = recv(file)
        if op == 1 and json.loads(data)["t"] == "ExperienceHistoryChanged":
            report("postcommit WS")
            return


def profile_db():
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
        deadline = time.monotonic() + 90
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
            quiet = 2.3 if os.environ.get("ONLINE") == "1" else 0.35
            if int(active) == 0 and float(age) > quiet:
                last = round(time.monotonic() - start - float(age), 3)
                q.stdin.write(
                    "select (select count(*) from location_state),(select count(*) from vault_state_collectibles),(select count(*) from craft_activity),(select count(*) from inventory),(select count(*) from experience_state),(select count(*) from player_experience_history where location_status is not null);\n"
                )
                q.stdin.flush()
                counts = q.stdout.readline().strip()
                factor = passes * (1 if mode == "cold" else 2)
                expected = (
                    f"442812|222928|{24327 * factor}|10717|28100|{37649 * factor}"
                )
                if counts != expected:
                    if os.environ.get("ONLINE") != "1":
                        raise ValueError(f"expected {expected}, got {counts}")
                    time.sleep(0.2)
                    continue
                report("DB quiet; last statement at", last)
                print(counts, flush=True)
                stat = pathlib.Path(f"/proc/{p.pid}/stat").read_text().split()
                report(
                    "API CPU seconds",
                    (int(stat[13]) + int(stat[14])) / os.sysconf("SC_CLK_TCK"),
                )
                print("I/O after", io_breakdown())
                return
            time.sleep(0.075)
        raise RuntimeError("API exited before database activity could be verified")
    finally:
        q.stdin.close()
        q.wait()


def run():
    c, _ = server.accept()
    f = c.makefile("rb")
    headers = {}
    f.readline()
    while line := f.readline().strip():
        k, v = line.split(b":", 1)
        headers[k.lower()] = v.strip()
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
    while True:
        op, d = recv(f)
        if op == 9:
            c.sendall(ws(d, 10))
            continue
        if op != 2:
            raise ValueError(op)
        req, qid, count = struct.unpack_from("<III", d, 1)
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
        report("subscription", req, qid, count, i)
        rows = snap[i] if i else bytes(4)
        if i == 7:
            rows = (
                struct.pack("<I", struct.unpack_from("<I", rows)[0] + 3)
                + rows[4:]
                + snap[5][4:]
                + snap[6][4:]
            )
        c.sendall(ws(b"\0\x01" + struct.pack("<II", req, qid) + rows))
        if i == 7:
            break
    c.settimeout(None)
    threading.Thread(target=reader, args=(f, c), daemon=True).start()
    report("snapshots delivered")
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
    clients = [client(), client()]
    report("websocket subscribed")
    (root / "start.metrics").write_bytes(get("/metrics"))
    pool = concurrent.futures.ThreadPoolExecutor(6)
    deliveries = [pool.submit(receive_history, connection) for connection in clients]
    responses = [pool.submit(requests) for _ in range(2)]
    pages = (
        [pool.submit(frontend_requests) for _ in range(2)]
        if os.environ.get("FRONTEND") == "1"
        else []
    )
    for _ in range(passes):
        c.sendall(payload)
    report("transactions delivered", len(frames) * passes)
    target = time.monotonic() + 12 * passes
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
        if data >= 37649 * passes:
            break
        if time.monotonic() > target:
            raise TimeoutError(("transactions", data))
        time.sleep(0.04)
    report("updates received", data)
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
    if os.environ.get("ONLINE") == "1":
        profile_db()
    for wc, wf in clients:
        wf.close()
        wc.close()
    (root / "end.metrics").write_bytes(metrics)
    p.send_signal(signal.SIGTERM)
    if os.environ.get("ONLINE") != "1":
        profile_db()
    p.wait(timeout=90)
    report("drained", p.returncode)
    assert p.returncode == 0
    syncs, millis = (after - before for after, before in zip(wal_stats(), wal_start))
    print("WAL syncs", int(syncs), "mean ms", round(millis / max(syncs, 1), 3))
    for table in (
        "location_state",
        "vault_state_collectibles",
        "experience_state",
        "inventory",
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
    p = sp.Popen(
        ["taskset", "-c", api_cpus, exe, "-c", str(conf), "serve"],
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
