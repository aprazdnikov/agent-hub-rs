#!/usr/bin/python3
"""Local G06 quota probe. Never forwards commands or touches credentials."""
import json
import sys
import time
from pathlib import Path

def emit(**frame):
    print(json.dumps(dict(jsonrpc="2.0", **frame)), flush=True)

if "app-server" not in sys.argv:
    print("codex-cli 0.1.0")
    sys.exit()

for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg["method"]
    result = {
        "account/read": {"account":{"type":"chatgpt"}, "requiresOpenaiAuth":True},
        "thread/start": {"thread":{"id":"t-1"}},
        "thread/resume": {"thread":{"id":"t-1"}},
        "turn/start": {"turn":{"id":"u-1"}},
    }.get(method, {})
    emit(id=msg["id"], result=result)
    if method == "turn/start":
        marker = Path.home() / "codex-turns"
        first = not marker.exists()
        with marker.open("a") as out:
            print("turn", file=out)
        emit(method="account/rateLimits/updated", params={"rateLimits":{"primary":{
            "usedPercent":99.9 if first else 100,"resetsAt":int(time.time())+50}}})
        emit(method="item/completed", params={"item":{"type":"agentMessage","text":"quota_exhausted"}})
        emit(method="turn/completed", params={"turn":{"id":"u-1","status":"completed"}})
