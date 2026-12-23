"""Receive one offline fixture input on an isolated Git stand, without writing the prompt."""
import json
from pathlib import Path
import socket
import sys

home = Path(sys.argv[1]).resolve(strict=True)
if not (home / "git-stand").is_file() or home.stat().st_mode & 0o077:
    raise SystemExit("Expected a private Git stand")
address = home / "git-input.sock"
with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
    receiver.bind(str(address))
    try:
        print("Waiting for one fixture input", file=sys.stderr, flush=True)
        receiver.settimeout(600)
        print(json.dumps(json.loads(receiver.recv(131072)), ensure_ascii=False))
    finally:
        address.unlink(missing_ok=True)
