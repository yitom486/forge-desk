"""Build a signed Windows or Debian x64 feed locally. No upload, no key generation."""
import argparse
import hashlib
import json
import os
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


def debian_binary(path, version):
    def field(name):
        return subprocess.check_output(["dpkg-deb", "-f", path, name], text=True).strip()
    if field("Package") != "forge-desk" or field("Architecture") != "amd64":
        raise ValueError("Expected ForgeDesk amd64 package")
    deb_version = field("Version")
    upstream = version.replace("-", "~", 1)
    if deb_version not in {upstream, upstream + "-1", version, version + "-1"}:
        raise ValueError("Debian package and release versions differ")
    with tempfile.TemporaryDirectory() as work:
        subprocess.run(["dpkg-deb", "-x", path, work], check=True)
        binary = Path(work) / "usr/bin/forge-desk"
        if binary.is_symlink() or not os.access(binary, os.X_OK):
            raise ValueError("Expected an executable in /usr/bin")
        with binary.open("rb") as f:
            header = f.read(20)
        if header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\x3e\x00":
            raise ValueError("Expected an x86-64 ELF binary")
        return describe(binary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--exe", type=Path)
    source.add_argument("--deb", type=Path)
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
    expected = os.getenv("PUBLIC_KEY_HEX")
    if expected and public[-32:].hex() != expected.strip().lower():
        raise ValueError("Signing key does not match the embedded public key")
    output.mkdir(parents=True, exist_ok=False)
    if args.deb:
        if args.base:
            raise ValueError("Debian packages only support full updates")
        target = "linux-x64"
        exe = args.deb.resolve()
        full = describe(exe)
        info = debian_binary(exe, version)
        if describe(exe) != full:
            raise ValueError("Package changed during signing")
    else:
        target = "windows-x64"
        exe = args.exe.resolve()
        info = executable(exe)
        full = compress(output, exe)
    release = dict(product="forge-desk", version=version, target=target,
                   channel=channel, schema=11, expires=int(time.time()) + 30 * 86400,
                   exe=info, full=full)
    if args.base:
        original = args.base.resolve()
        previous = executable(original)
        if previous == info:
            raise ValueError("Base and new executable are identical")
        patch = compress(output, exe, original)
        if patch["size"] < release["full"]["size"]:
            release["delta"] = dict(base=previous["sha256"], patch=patch)
    if (args.exe and executable(exe) != info) or (args.base and executable(original) != previous):
        raise ValueError("Executable changed during packaging")
    data = output / f"{target}.json"
    data.write_bytes(json.dumps(release, separators=(",", ":")).encode())
    signature = output / f"{target}.sig"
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
