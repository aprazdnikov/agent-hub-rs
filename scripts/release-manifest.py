"""Build or verify the exact release inventory. Keys are supplied out of band."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import stat
import os
import subprocess
import tempfile

SOURCE = "https://github.com/aprazdnikov/agent-hub-rs"
NAME = "agent-hub-manifest.json"
LINUX = "x86_64-unknown-linux-gnu"
TARGETS = {
    LINUX: ("deb", ".deb"),
    "x86_64-pc-windows-msvc": ("installer", "-setup.exe"),
    "x86_64-apple-darwin": ("app", ".app.zip"),
    "aarch64-apple-darwin": ("app", ".app.zip"),
}


def inventory(args):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", args.version):
        raise SystemExit("invalid version")
    if not re.fullmatch("[a-f0-9]{40}", args.revision):
        raise SystemExit("invalid revision")
    artifacts = []
    for target, (kind, suffix) in TARGETS.items():
        if args.fixture and target != LINUX:
            continue
        win = kind == "installer"
        files = {"binary": ".exe" if win else "", kind: suffix}
        if not args.fixture:
            files["archive"] = ".zip" if win else ".tar.gz"
        for fmt, ext in files.items():
            name = "agent-hub-" + target + ext
            path = args.directory / name
            if path.is_symlink() or not path.is_file() or not path.stat().st_size:
                raise SystemExit("invalid asset " + name)
            with path.open("rb") as f:
                digest = hashlib.file_digest(f, "sha256").hexdigest()
            artifacts.append(dict(target=target, kind=fmt, name=name,
                                  size=path.stat().st_size, sha256=digest,
                                  ipc=[f"1.{i}" for i in range(10)] if target == LINUX else []))
    return dict(schema=1, source=SOURCE, revision=args.revision,
                version=args.version, artifacts=artifacts)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("version")
    parser.add_argument("revision")
    parser.add_argument("public_hex")
    parser.add_argument("--sign", type=Path)
    parser.add_argument("--fixture", action="store_true")
    args = parser.parse_args()
    if not re.fullmatch("[0-9a-f]{64}", args.public_hex) or args.public_hex == "0" * 64:
        raise SystemExit("invalid pinned public key")
    path = args.directory / NAME
    signature = args.directory / (NAME + ".sig")
    if args.directory.is_symlink() or not args.directory.is_dir():
        raise SystemExit("not a release directory")
    if os.getenv("GITHUB_REF_TYPE") == "tag" and os.getenv("GITHUB_REF_NAME") != "v" + args.version:
        raise SystemExit("release tag mismatch")
    entries = set()
    for entry in args.directory.iterdir():
        info = entry.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise SystemExit("only ordinary, unlinked files allowed")
        entries.add(entry.name)
    data = inventory(args)
    names = {item["name"] for item in data["artifacts"]}
    required = names | {name + ".sha256" for name in names}
    if not args.sign:
        required.update((NAME, NAME + ".sig"))
    if entries != required:
        raise SystemExit("unexpected or incomplete release directory")
    for item in data["artifacts"]:
        line = (item["sha256"] + "  " + item["name"] + "\n").encode()
        sidecar = args.directory / (item["name"] + ".sha256")
        if sidecar.stat().st_size != len(line) or sidecar.read_bytes() != line:
            raise SystemExit("checksum mismatch")
    encoded = (json.dumps(data, sort_keys=True, separators=(",", ":")) + "\n").encode()
    with tempfile.TemporaryDirectory() as tmp:
        key = Path(tmp) / "public.der"
        key.write_bytes(bytes.fromhex("302a300506032b6570032100" + args.public_hex))
        message = Path(tmp) / NAME
        message.write_bytes(encoded)
        if args.sign:
            sig = subprocess.check_output(["openssl", "pkeyutl", "-sign", "-rawin",
                                           "-inkey", args.sign, "-in", message])
        else:
            if path.stat().st_size != len(encoded) or path.read_bytes() != encoded:
                raise SystemExit("release inventory mismatch")
            if signature.stat().st_size != 64:
                raise SystemExit("invalid signature size")
            sig = signature.read_bytes()
        detached = Path(tmp) / "signature"
        detached.write_bytes(sig)
        subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin",
                        "-keyform", "DER", "-inkey", key, "-in", message,
                        "-sigfile", detached], check=True)
    if args.sign:
        with path.open("xb") as out:
            out.write(encoded)
        with signature.open("xb") as out:
            out.write(sig)


if __name__ == "__main__":
    main()
