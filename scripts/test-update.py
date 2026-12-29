"""Exercise a Windows delta or Linux package via disposable localhost HTTPS and the Rust client."""
import argparse
import functools
import http.server
import os
from pathlib import Path
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import zipfile
import tomllib


def run(*args):
    subprocess.run(args, check=True)


def package_version():
    manifest = Path(__file__).resolve().parents[1] / "Cargo.toml"
    return tomllib.loads(manifest.read_text("utf-8"))["package"]["version"]


def fixture(work):
    """Build a temporary test input without building another desktop binary."""
    root = work / "fixture"
    (root / "DEBIAN").mkdir(parents=True)
    (root / "usr/bin").mkdir(parents=True)
    shutil.copy("/usr/bin/true", root / "usr/bin/forge-desk")
    (root / "DEBIAN/control").write_text(
        f"Package: forge-desk\nVersion: {package_version()}-1\nArchitecture: amd64\n"
        "Maintainer: Test <test@example.invalid>\nDescription: disposable update fixture\n",
        encoding="ascii",
    )
    deb = work / "test.deb"
    run("dpkg-deb", "--build", "--root-owner-group", root, deb)
    return deb


def test(work, base, target, deb):
    key = work / "sign.pem"
    run("openssl", "genpkey", "-algorithm", "ED25519", "-out", key)
    public = subprocess.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])
    output = work / "feed"
    if deb:
        args = ["--deb", deb]
    else:
        if base.suffix.lower() == ".zip":
            with zipfile.ZipFile(base) as archive:
                (work / "base.exe").write_bytes(archive.read("forge-desk.exe"))
        else:
            shutil.copyfile(base, work / "base.exe")
        shutil.copyfile(target, work / "target.exe")
        args = ["--base", work / "base.exe", "--exe", work / "target.exe"]
    run(sys.executable, Path(__file__).with_name("build-update.py"), "--key", key, *args, "--out", output)
    if deb:
        version = package_version()
        shutil.copyfile(deb, next(output.iterdir()) / f"forge-desk_{version}_amd64.deb")
    run("openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
        "-nodes", "-days", "1", "-keyout", work / "ca.key", "-out", work / "ca.pem",
        "-subj", "/CN=ForgeDesk Test", "-addext", "basicConstraints=critical,CA:TRUE")
    run("openssl", "req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
        "-nodes", "-keyout", work / "server.key", "-out", work / "server.csr", "-subj", "/CN=localhost")
    (work / "san").write_text("subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n", encoding="ascii")
    run("openssl", "x509", "-req", "-in", work / "server.csr", "-CA", work / "ca.pem",
        "-CAkey", work / "ca.key", "-CAcreateserial", "-days", "1", "-out", work / "server.pem",
        "-extfile", work / "san")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(work / "server.pem", work / "server.key")
    handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(output))
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            subprocess.run(["cargo", "test", "--offline", "--locked", "--features", "ui-tests,dev-reload",
                            "updates::feed::tests::publisher_round_trip", "--", "--exact"],
                           env=dict(os.environ, FORGEDESK_TEST_FEED=str(work),
                                    FORGEDESK_UPDATE_URL=f"https://127.0.0.1:{server.server_port}/",
                                    FORGEDESK_UPDATE_PUBLIC_KEY=public[-32:].hex()), check=True)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--base", type=Path)
    args.add_argument("--deb", type=Path)
    args.add_argument("--linux-fixture", action="store_true")
    args.add_argument("--exe", type=Path)
    options = args.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        if options.linux_fixture:
            if options.deb or options.base or options.exe:
                args.error("--linux-fixture takes no other arguments")
            options.deb = fixture(work)
        if (options.deb and (options.exe or options.base)) or (not options.deb and not (options.exe and options.base)):
            args.error("specify --deb or both --base and --exe")
        test(work, options.base, options.exe, options.deb)
