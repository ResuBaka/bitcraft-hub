"""Rebuild both arms in the same disposable checkout; out is a prepared zlib-rs-0.6.9 replay."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib

here = Path(__file__).resolve().parent
out = Path(sys.argv[1]).resolve()
crate = out / "flate2-headers"
subprocess.run(["git", "clone", "--quiet", sys.argv[2], crate], check=True)
subprocess.run(["git", "checkout", "--quiet", "cd06529164c5447958f309e649ffe6c9d6329865"], cwd=crate, check=True)
driver = out / "header-driver"
shutil.copytree(out / "driver", driver)
shutil.copy(here / "headers.rs", driver)
with (driver / "Cargo.toml").open("a") as f:
    f.write(f'\n[[bin]]\nname="headers"\npath="headers.rs"\n[patch.crates-io]\nflate2={{path="{crate}"}}\n')
for arm in ("base", "candidate"):
    if arm == "candidate":
        patch = sys.argv[3] if len(sys.argv) > 3 else "fields-only.patch"
        subprocess.run(["git", "apply", here / patch], cwd=crate, check=True)
    subprocess.run(["cargo", "build", "--release", "--offline", "--bins"], cwd=driver,
                   env={**os.environ, "CARGO_TARGET_DIR": str(out / "target")}, check=True)
    lock = (driver / "Cargo.lock").read_bytes()
    if arm == "base":
        baseline = lock
        packages = tomllib.loads(lock.decode())["package"]
        assert [p["version"] for p in packages if p["name"] == "zlib-rs"] == ["0.6.9"]
    else:
        assert lock == baseline
    for exe in ("headers", "sdk-live", "codec"):
        shutil.copy2(out / "target/release" / exe, out / f"{exe}-header-{arm}")
