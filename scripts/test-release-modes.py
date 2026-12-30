"""Native smoke test for a locally built Hub, with redirected standard streams."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

binary = Path(sys.argv[1]).resolve(strict=True)
version = sys.argv[2]
linux = sys.platform == "linux"


def run(*args, frames=(), success=True):
    data = b"".join(json.dumps(dict(jsonrpc="2.0", **item)).encode() + b"\n" for item in frames)
    p = subprocess.run([binary, *args], input=data, capture_output=True, timeout=15,
                       cwd=root, env=env)
    if success and p.returncode != 0:
        raise RuntimeError(f"unexpected exit {p.returncode} for {args[0]}")
    if not success and (p.returncode != 1 or p.stdout or
                        p.stderr.strip() != b"agent-hub: unsupported IPC mode on this platform"):
        raise RuntimeError(f"unexpected exit {p.returncode} for {args[0]}")
    return p.stdout.decode("utf-8").strip()


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR", "LD_LIBRARY_PATH")
           if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_DATA_HOME",
                "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "TMP", "TEMP", "TMPDIR"):
        env[key] = str(root)
    assert run("--version") == "agent-hub " + version
    pin = os.environ["AGENT_HUB_RELEASE_PUBLIC_KEY"]
    if len(pin) != 64 or not all(c in "0123456789abcdef" for c in pin) or pin == "0" * 64:
        raise RuntimeError("invalid release pin")
    if run("--release-public-key") != pin:
        raise RuntimeError("compiled release pin mismatch")
    cap = json.loads(run("--capabilities-json"))
    assert cap["app_version"] == version
    assert cap["ipc_versions"] == [f"1.{i}" for i in range(10)]
    handshake = dict(id=1, method="initialize", params=dict(protocolVersion="2025-11-25",
                     capabilities={}, clientInfo=dict(name="smoke", version="1")))
    output = run("--memory-mcp", "--project-dir", str(root), "--store-dir",
                 str(root / "memory"), "--read-only", frames=[handshake])
    assert json.loads(output)["result"]["protocolVersion"] == "2025-11-25"
    handshake["params"] = dict(protocolVersion=1, clientCapabilities={})
    acp = json.loads(run("--acp", frames=[handshake]))
    assert acp["id"] == handshake["id"] and acp["result"]["protocolVersion"] == 1
    if not linux:
        for mode in ("--project-rules", "--remote-access", "--stdio-bridge"):
            assert not run(mode, success=False)
    print("PASS", sys.platform, version, "redirected stdio, capabilities and IPC modes")
