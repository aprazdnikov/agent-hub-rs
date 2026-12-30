"""Offline release inventory tests using a disposable Ed25519 key."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess as sp
import sys
import tempfile

tool = Path(__file__).with_name("release-manifest.py").resolve()
targets = runpy.run_path(str(tool))["TARGETS"]
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    dist = root / "dist"
    dist.mkdir()
    key = root / "private"
    sp.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", key], check=True)
    public = sp.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])[-32:]
    cmd = [sys.executable, tool, dist, "1.6.0", "a" * 40, public.hex()]
    manifest = dist / "agent-hub-manifest.json"
    sig = dist / (manifest.name + ".sig")
    for target, (kind, suffix) in targets.items():
        win = kind == "installer"
        for ext in (".exe" if win else "", suffix, ".zip" if win else ".tar.gz"):
            name = "agent-hub-" + target + ext
            body = name.encode()
            (dist / name).write_bytes(body)
            side = dist / (name + ".sha256")
            side.write_bytes((hashlib.sha256(body).hexdigest() + "  " + name + "\n").encode())
    assert len(list(dist.iterdir())) == 24

    def check(sign=False, reject=False, tag="v1.6.0"):
        env = dict(os.environ, GITHUB_REF_TYPE="tag", GITHUB_REF_NAME=tag)
        result = sp.run(cmd + (["--sign", key] if sign else []), env=env, capture_output=True)
        assert bool(result.returncode) == reject, result.stderr
        print("PASS", "sign" if sign else "verify", result.stderr.decode().strip() or "accepted")

    for bad in ("00" * 32, "AA" * 32, "+1" * 32):
        cmd[-1] = bad
        check(True, True)
        assert not manifest.exists() and not sig.exists()
    cmd[-1] = "ab" * 32
    check(True, True)
    assert not manifest.exists() and not sig.exists()
    cmd[-1] = public.hex()
    for item in (manifest, sig, dist / "extra.tar.gz"):
        item.touch()
        check(True, True)
        item.unlink()
    real = root / "real"
    side.rename(real)
    check(True, True)
    side.symlink_to(real)
    check(True, True)
    side.unlink()
    side.write_text("invalid")
    check(True, True)
    real.replace(side)
    check(True, True, "v1.6.1")
    assert not manifest.exists() and not sig.exists()
    check(True)
    check()
    artifacts = json.loads(manifest.read_bytes())["artifacts"]
    assert len(artifacts) == 12
    assert all(a["ipc"] == [f"1.{i}" for i in range(10)] for a in artifacts)
    for item in sorted(dist.iterdir()):
        item.rename(real)
        check(reject=True)
        real.replace(item)
    check()
    for item in (manifest, sig, side, dist / name):
        item.rename(real)
        item.symlink_to(real)
        check(reject=True)
        item.unlink()
        item.write_bytes(real.read_bytes() + b"x")
        check(reject=True)
        real.replace(item)
    (dist / "extra.tar.gz").touch()
    check(reject=True)
