"""Disposable dpkg root for the offline H12 Desktop scenario."""
import filecmp
import hashlib
import json
import shutil
import sys
import os
from pathlib import Path
import subprocess as sp


class Packages:
    def __init__(self, root, old, new):
        self.root = root
        self.old = Path(old)
        self.bin = root / "usr/bin/agent-hub"
        self.status = root / "var/lib/dpkg/status"
        self.status.parent.mkdir(parents=True)
        # Seed only dependency records from this test host, never its dpkg database.
        deps = sp.check_output(["dpkg-deb", "-f", str(new)+".deb", "Depends"], text=True)
        names = [entry.strip().split()[0] for entry in deps.split(",")]
        self.records = sp.check_output(["dpkg-query", "-W",
            "-f=Package: ${Package}\nStatus: ${Status}\nArchitecture: ${Architecture}\nVersion: ${Version}\nMaintainer: Test <test@example.invalid>\nDescription: fixture\n\n",
            *names])
        self.status.write_bytes(self.records)

    def dependency_recovery(self):
        # Only the disposable database lacks python3. Do not ignore Depends.
        parts = self.records.split(b"\n\n")
        omitted = next(part for part in parts if part.startswith(b"Package: python3\n"))
        self.status.write_bytes(self.records.replace(omitted + b"\n\n", b""))
        result = self.dpkg("-i", str(self.old)+".deb")
        assert result.returncode and b"depends on python3" in result.stderr, result
        assert b"Status: install ok unpacked" in self.status.read_bytes()
        with self.status.open("ab") as status:
            status.write(omitted + b"\n\n")
        result = self.dpkg("--configure", "agent-hub")
        assert not result.returncode, result
        print("PASS dependency refused, restored and configured")

    def dpkg(self, *args):
        return sp.run(["dpkg", "--log="+str(self.root/"dpkg.log"), "--root="+str(self.root),
                       "--force-script-chrootless", *args], capture_output=True, timeout=45,
                      env=dict(PATH="/usr/sbin:/usr/bin:/sbin:/bin", LC_ALL="C", HOME=os.environ["HOME"]))

    def apply(self, binary=None, busy=False):
        args = ["-i", str(binary)+".deb"] if binary else ["--purge", "agent-hub"]
        before = self.bin.stat().st_ino if busy else None
        result = self.dpkg(*args)
        entries = [part for part in self.status.read_text().split("\n\n")
                   if part.startswith("Package: agent-hub\n")]
        if busy:
            assert len(entries) == 1 and " ok installed" in entries[0], entries
            print(next(line for line in entries[0].splitlines() if line.startswith("Status:")))
            assert result.returncode and b"update deferred" in result.stderr, result
            assert self.bin.stat().st_ino == before
            assert filecmp.cmp(self.old, self.bin, shallow=False)
        else:
            assert not result.returncode, result
            if binary:
                assert filecmp.cmp(binary, self.bin, shallow=False)
                assert len(entries) == 1 and "Status: install ok installed" in entries[0]
                assert "Version: " + binary.parent.name in entries[0].splitlines()
            else:
                assert not entries and not self.bin.exists()
        print("PASS dpkg", args, "deferred" if busy else "applied")


def verify(directory, version, pin):

    revision = "68f42e596c37ee15258fcae0c38a5e9008c0841a"
    target = "x86_64-unknown-linux-gnu"
    stage = Path("/tmp") / version
    # Mutations and dpkg operate on a private copy only.
    for entry in directory.iterdir():
        assert not entry.is_symlink() and entry.is_file() and entry.stat().st_nlink == 1
    shutil.copytree(directory, stage)
    binary = stage / ("agent-hub-" + target)
    package = binary.with_suffix(".deb")
    manifest = stage / "agent-hub-manifest.json"
    signature = stage / "agent-hub-manifest.json.sig"

    def check(key, accepted):
        result = sp.run([sys.executable, "-IB", "/scripts/release-manifest.py",
                         stage, version, revision, key, "--fixture"], capture_output=True)
        assert (result.returncode == 0) == accepted, result

    check(pin, True)
    check(f"{int(pin, 16) ^ 1:064x}", False)
    for path in (manifest, signature, binary, package):
        with path.open("r+b", buffering=0) as stream:
            first = stream.read(1)
            stream.seek(0)
            stream.write(bytes([first[0] ^ 1]))
            check(pin, False)
            stream.seek(0)
            stream.write(first)
    check(pin, True)
    data = json.loads(manifest.read_bytes())
    assert data["schema"] == 1 and data["version"] == version
    assert data["source"] == "https://github.com/aprazdnikov/agent-hub-rs"
    assert data["revision"] == revision
    for item, path, kind in zip(data["artifacts"], (binary, package), ("binary", "deb"), strict=True):
        assert (item["name"], item["target"], item["kind"]) == (path.name, target, kind)
        assert item["size"] == path.stat().st_size
        with path.open("rb") as stream:
            assert item["sha256"] == hashlib.file_digest(stream, "sha256").hexdigest()
        assert item["ipc"] == [f"1.{i}" for i in range(10)]
    for field, value in (("Package", "agent-hub"), ("Architecture", "amd64"), ("Version", version)):
        assert sp.check_output(["dpkg-deb", "-f", package, field], text=True).strip() == value
    header = sp.check_output(["readelf", "-h", binary], text=True)
    assert "ELF64" in header and "Advanced Micro Devices X86-64" in header
    assert sp.check_output([binary, "--version"], text=True).strip() == "agent-hub " + version
    caps = json.loads(sp.check_output([binary, "--capabilities-json"]))
    assert caps["app_version"] == version and caps["ipc_versions"] == data["artifacts"][0]["ipc"]
    print("PASS signed pair member, wrong key and four tamper refusals", version)
    return binary


if __name__ == "__main__":

    if not __debug__ or os.getuid() != 0 or not Path("/old").is_dir():
        sys.exit("Use test-h12-deb.sh")
    previous = verify(Path("/old"), "1.5.99", sys.argv[1])
    candidate = verify(Path("/new"), "1.6.0", sys.argv[1])
    probe = Packages(Path("/tmp/broken"), previous, candidate)
    probe.dependency_recovery()
    probe.apply()
    os.environ.update(H10_UPGRADE_FROM=str(previous), H12_DEB="1")
    os.execv(sys.executable, [sys.executable, "-IBu", "/scripts/ferron-working.py",
                              str(candidate), "workspace/tasks.start"])
