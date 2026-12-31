"""Check the locked ports and print a reproducible patch against verified crates.io archives."""
import difflib
import hashlib
from pathlib import Path
import sys
import tarfile
import tomllib

archives = {
    "keyring": "2270074a3d26bcac93c1dc5d2845eb4c089e8d761ccf6e0ea266a16004640627",
    "syntect": "656b45c05d95a5704399aeef6bd0ddec7b2b3531b7c9e900abbf7c4d2190c925",
    "teloxide-core": "7f7a34ca8e971fa892e633858c07547fe138ef4a02e4a4eaa1d35e517d6e0bc4",
    "tray-icon": "c764a26ff2bb23f8d05e6079398303f249eeef0ad0277c13cdb02d900798f6c3",
}
packages = tomllib.loads(Path("Cargo.lock").read_text())["package"]
retired = {"bincode", "chrono", "yaml-rust", "zbus_names", "zvariant", "zvariant_derive"}
for package in packages:
    if package["name"] in retired:
        sys.exit(f"Retired package in Cargo.lock: {package['name']}")
if {p["version"].split(".")[0] for p in packages if p["name"] == "zbus"} != {"6"}:
    sys.exit("Expected a single zbus major version (6)")

for name, checksum in archives.items():
    root = Path("ports") / name
    version = tomllib.loads((root / "Cargo.toml").read_text())["package"]["version"]
    if [(p["version"], p.get("source")) for p in packages if p["name"] == name] != [(version, None)]:
        sys.exit(f"Review port before updating {name}")
    if len(sys.argv) == 1:
        continue
    archive = Path(sys.argv[1]) / f"{name}-{version}.crate"
    if hashlib.sha256(archive.read_bytes()).hexdigest() != checksum:
        sys.exit(f"Wrong upstream archive: {archive}")
    local = {file for file in root.rglob("*") if file.is_file()}
    with tarfile.open(archive) as source:
        for member in source:
            relative = Path(member.name).relative_to(f"{name}-{version}")
            if not member.isfile() or str(relative) in {"Cargo.lock", "Cargo.toml.orig", ".cargo_vcs_info.json"}:
                continue
            path = root / relative
            local.remove(path)
            before = source.extractfile(member).read()
            after = path.read_bytes()
            if before != after:
                sys.stdout.writelines(difflib.unified_diff(
                    before.decode().splitlines(True), after.decode().splitlines(True),
                    f"a/{path}", f"b/{path}"))
    if local:
        sys.exit(f"Unexpected additions: {local}")
