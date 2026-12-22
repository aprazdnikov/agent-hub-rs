"""Check the exact file set, schema coverage and request/reply correlation."""
import argparse
import hashlib
import json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--update", action="store_true")
parser.add_argument("--validate", action="store_true", help="also use Python jsonschema")
args = parser.parse_args()
root = Path(__file__).resolve().parents[1] / "protocol/ferron/v1"
index = json.loads((root / "schemas.json").read_bytes())
manifest = root / "SHA256SUMS"
seen = set()


def validate(schema, obj):
    if args.validate:
        from jsonschema import Draft202012Validator, FormatChecker
        Draft202012Validator(schema, format_checker=FormatChecker()).validate(obj)


for path in sorted(root.glob("*.jsonl")):
    pending = None
    for line in path.read_bytes().split(b"\n")[:-1]:
        obj = json.loads(line.decode())
        if len(line) > 1048576 or obj["jsonrpc"] != "2.0":
            raise ValueError(path)
        if obj.get("method") == "events.changed":
            if pending or "id" in obj:
                raise ValueError(path)
            validate(index["events.changed"], obj)
        elif "method" in obj:
            if pending:
                raise ValueError(path)
            method = obj["method"]
            pending = obj["id"]
            spec = index["methods"][method]
            if (method == "tasks.preview" and obj["params"].get("confirm_method") == "queue.enqueue") or (method == "queue.enqueue" and "prompt_sha256" in obj["params"]):
                spec = spec["enqueue"]
            elif method in ("tasks.start", "tasks.preview") and ("confirm_method" in obj["params"] or "prompt_sha256" in obj["params"]):
                spec = spec["confirm"]
            elif method == "tasks.preview" and "sources" in obj["params"]:
                spec = spec["context"]
            validate(spec["request"], obj)
        else:
            if path.name != "errors.jsonl" and pending != obj["id"]:
                raise ValueError(path)
            if "error" in obj:
                validate(index["error"], obj)
            else:
                validate(spec["response"], obj)
                seen.add(method)
            pending = None
    if pending or not path.read_bytes().endswith(b"\n"):
        raise ValueError(path)
if seen != index["methods"].keys():
    raise ValueError("missing successful exchange")
contents = "".join(
    f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.relative_to(root).as_posix()}\n"
    for p in sorted(root.rglob("*")) if p.is_file() and p != manifest
).encode()
if args.update:
    manifest.write_bytes(contents)
elif not manifest.exists() or manifest.read_bytes() != contents:
    raise SystemExit("stale Ferron manifest")
print(hashlib.sha256(contents).hexdigest(), " SHA256SUMS")
