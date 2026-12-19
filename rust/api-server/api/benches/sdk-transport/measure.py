"""Linux loopback TLS experiment; outputs one JSON sample per client process."""
import argparse
import json
import os
from pathlib import Path
import ssl
import struct
import subprocess
import tempfile


def shape(capture):
    snaps, live = [], []
    file_size = capture.stat().st_size
    with capture.open("rb") as f:
        if f.read(8) != b"STDBCAP1":
            raise ValueError("expected STDBCAP1")
        while h := f.read(25):
            _, wire, plain, _ = struct.unpack("<QQQB", h)
            tag = f.read(1)
            if not tag or plain < 1 or plain - 1 > file_size - f.tell():
                raise ValueError("truncated record")
            if tag == b"\x01":
                snaps.append(wire)
            if tag == b"\x04" and len(live) < 2048 and wire >= 16:
                live.append(wire)
            f.seek(plain - 1, 1)
    if not snaps or len(live) != 2048:
        raise ValueError("need snapshots and at least 2048 live updates")
    return snaps, live


def certs():
    def openssl(*args):
        subprocess.run(["openssl", *args], check=True, stdout=subprocess.DEVNULL)

    openssl("req", "-new", "-x509", "-nodes", "-newkey", "ec",
            "-pkeyopt", "ec_paramgen_curve:P-256", "-keyout", "ca.key", "-out", "ca.pem",
            "-days", "1", "-subj", "/CN=Transport Bench CA", "-addext", "basicConstraints=critical,CA:TRUE")
    openssl("req", "-new", "-nodes", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-keyout", "server.key", "-out", "server.csr", "-subj", "/CN=localhost")
    Path("ext").write_text("subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "1", "-extfile", "ext", "-out", "server.pem")
    roots = Path(ssl.get_default_verify_paths().cafile)
    Path("roots.pem").write_bytes(roots.read_bytes() + b"\n" + Path("ca.pem").read_bytes())


def run(binary, mode, server_cpu, client_cpu):
    def command(cpu, role):
        return ["taskset", "-c", cpu, binary, role, mode]

    server = subprocess.Popen(command(server_cpu, "server"), stdout=subprocess.PIPE, text=True)
    try:
        port = str(int(server.stdout.readline()))
        raw = subprocess.check_output(command(client_cpu, "client") + [port], timeout=30,
                                      env={**os.environ, "SSL_CERT_FILE": str(Path("roots.pem").resolve())}, text=True)
        if server.wait(timeout=5):
            raise RuntimeError("sender failed")
        negotiated = dict(field.split("=", 1) for field in server.stdout.read().split())
    finally:
        if server.poll() is None:
            server.kill()
            server.wait()
    # Keep the second (reconnect) config and handshake samples.
    pairs = dict(field.split("=", 1) for line in raw.splitlines()
                 if "prime=true" not in line for field in line.split())
    del pairs["prime"]
    if mode.startswith("ring"):
        assert pairs["kind"] == ("Resumed" if mode == "ring-shared" else "Full"), pairs
        if mode.endswith(("-batch", "-burst")):
            expected = "TLS13_AES_128_GCM_SHA256" if mode == "ring128-burst" else "TLS13_AES_256_GCM_SHA384"
            if negotiated.get("cipher") != expected:
                raise ValueError(f"{mode}: expected {expected}, got {negotiated}")
    return {**negotiated, **{k: v if k == "kind" else float(v) for k, v in pairs.items()}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("server_cpu")
    parser.add_argument("client_cpu")
    parser.add_argument("--tuning", action="store_true", help="compare cipher preference and ready-burst flush policy")
    args = parser.parse_args()
    binary = args.binary.resolve()
    ss, live = shape(args.capture)
    with tempfile.TemporaryDirectory() as tmp:
        previous = Path.cwd()
        try:
            os.chdir(tmp)
            Path("shape").write_text("\n".join(" ".join(map(str, group)) for group in [ss, live]))
            certs()
            modes = ["ws", "ring", "native16", "ring64", "ring-shared"]
            if args.tuning:
                modes = ["ws-burst", "ring-burst", "ring128-burst", "ring-batch", "ws-batch"]
            for block in range(len(modes) * (2 if args.tuning else 1)):
                i = block % len(modes)
                order = modes[i:] + modes[:i]
                for mode in order if block < len(modes) else reversed(order):
                    print(json.dumps(dict(block=block, mode=mode,
                                          **run(binary, mode, args.server_cpu, args.client_cpu))), flush=True)
        finally:
            os.chdir(previous)


if __name__ == "__main__":
    main()
