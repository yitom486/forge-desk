"""Reproduce the local TurnForge extension on standalone checkouts (Python 3.12+)."""
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import urllib.request

SCRIPTS = Path(__file__).resolve().parent
TARGET = SCRIPTS.parent.parent / "turnforge"


def unpack(tmp, package, version, checksum):
    name = f"{package}-{version}"
    cache = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry/cache"
    archive = next(cache.glob(f"*/{name}.crate"), None)
    if archive:
        data = archive.read_bytes()
    else:
        url = f"https://static.crates.io/crates/{package}/{name}.crate"
        with urllib.request.urlopen(url, timeout=60) as response:
            data = response.read()
    if hashlib.sha256(data).hexdigest() != checksum:
        raise SystemExit(f"Unexpected {package} archive checksum")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as crate:
        crate.extractall(tmp, filter="data")
    root = Path(tmp) / name
    subprocess.run(
        ["git", "apply", str(SCRIPTS / f"{name}.patch")],
        cwd=root, check=True, env={**os.environ, "GIT_CEILING_DIRECTORIES": str(tmp)},
    )
    return root


def prepare():
    if TARGET.exists():
        raise SystemExit(f"Existing checkout left untouched: {TARGET}")
    with tempfile.TemporaryDirectory(dir=TARGET.parent) as tmp:
        client = unpack(tmp, "acp-client", "0.1.4",
                        "579cdac5f5638347000980a0b0fbfa02c8fd42cd965aee1a0e0f308abde0a77c")
        root = unpack(tmp, "turnforge", "0.1.9",
                      "832840b93a86cc6d0c11dd5a623a165856869c7cf0441845fc83831179a4b088")
        (root / "vendor").mkdir(exist_ok=True)
        client.rename(root / "vendor/acp-client")
        root.rename(TARGET)


if __name__ == "__main__":
    prepare()
