"""Build a signed Windows x64 feed locally. No upload, no key generation."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import time
import tomllib


def describe(path):
    size = path.stat().st_size
    if not 0 < size <= 128 * 1024 * 1024:
        raise ValueError("Object exceeds client size limits")
    with path.open("rb") as f:
        return {"size": size, "sha256": hashlib.file_digest(f, "sha256").hexdigest()}


def executable(path):
    with path.open("rb") as f:
        if f.read(2) != b"MZ":
            raise ValueError("Expected a Windows executable")
        f.seek(0x3C)
        f.seek(struct.unpack("<I", f.read(4))[0])
        if f.read(6) != b"PE\0\0\x64\x86":
            raise ValueError("Expected an x64 executable")
    return describe(path)


def compress(folder, exe, base=None):
    with tempfile.TemporaryDirectory(dir=folder) as work:
        payload = Path(work) / "update.zst"
        patch = ["--patch-from=" + str(base)] if base else []
        subprocess.run(["zstd", "-q", "-6", *patch, str(exe), "-o", str(payload)], check=True)
        obj = describe(payload)
        payload.rename(folder / (obj["sha256"] + ".zst"))
        return obj


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--base", type=Path)
    parser.add_argument("--key", type=Path, required=True, help="External Ed25519 PEM key")
    parser.add_argument("--out", type=Path, required=True, help="New output root")
    args = parser.parse_args()
    manifest = Path(__file__).resolve().parents[1] / "Cargo.toml"
    version = tomllib.loads(manifest.read_text("utf-8"))["package"]["version"]
    channel = "preview" if "-" in version.split("+")[0] else "stable"
    output = args.out.resolve() / channel
    if args.key.resolve().is_relative_to(args.out.resolve()):
        raise ValueError("Signing key must be outside output")
    public = subprocess.check_output(
        ["openssl", "pkey", "-in", str(args.key.resolve()), "-pubout", "-outform", "DER"]
    )
    if len(public) != 44 or public[:12] != bytes.fromhex("302a300506032b6570032100"):
        raise ValueError("Expected an Ed25519 signing key")
    print("Ed25519 public key", public[-32:].hex())
    exe = args.exe.resolve()
    info = executable(exe)
    output.mkdir(parents=True, exist_ok=False)
    release = dict(product="forge-desk", version=version, target="windows-x64",
                   channel=channel, schema=11, expires=int(time.time()) + 30 * 86400,
                   exe=info, full=compress(output, exe))
    if args.base:
        original = args.base.resolve()
        previous = executable(original)
        if previous == info:
            raise ValueError("Base and new executable are identical")
        patch = compress(output, exe, original)
        if patch["size"] < release["full"]["size"]:
            release["delta"] = dict(base=previous["sha256"], patch=patch)
    if executable(exe) != info or (args.base and executable(original) != previous):
        raise ValueError("Executable changed during packaging")
    data = output / "windows-x64.json"
    data.write_bytes(json.dumps(release, separators=(",", ":")).encode())
    signature = output / "windows-x64.sig"
    subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", str(args.key.resolve()),
                    "-in", str(data), "-out", str(signature)], check=True)
    with tempfile.TemporaryDirectory() as work:
        key = Path(work) / "public.der"
        key.write_bytes(public)
        subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                        "-inkey", str(key), "-in", str(data), "-sigfile", str(signature)], check=True)
    print(data, json.dumps(release, indent=2))


if __name__ == "__main__":
    main()
