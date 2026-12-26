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
            spec = (index["review"] if path.name=="review.jsonl" else index)["methods"][method]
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
                if path.name != "review.jsonl":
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

# The base manifest pins each opt-in protocol, including its negative examples.
import subprocess
import sys
extensions = json.loads((root / "extensions.json").read_bytes())
if not {"git-1.4", "git-1.5"} <= extensions.keys():
    raise ValueError("missing Git extension")
for name, digest in extensions.items():
    directory = root.parent / name
    if directory.parent != root.parent or not name.startswith("git-1."):
        raise ValueError(name)
    hashes = (directory / "SHA256SUMS").read_bytes()
    if hashlib.sha256(hashes).hexdigest() != digest:
        raise ValueError("extension digest mismatch " + name)
    expected = "".join(
        f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
        for p in sorted(directory.iterdir()) if p.is_file() and p.name != "SHA256SUMS"
    ).encode()
    if expected != hashes:
        raise ValueError("extension files mismatch " + name)
    if args.validate:
        subprocess.run([sys.executable, "-I", "check.py"], cwd=directory, check=True)

if args.validate:
    import copy
    from jsonschema import ValidationError
    frames = list(map(json.loads, (root / "review.jsonl").read_text().splitlines()))
    methods = index["review"]["methods"]
    if {r["method"] for r in frames[::2]} != methods.keys():
        raise ValueError("review methods")
    from uuid import UUID

    def successor(request, reply):
        cmd = request["params"]
        r = reply["result"]
        active = r.get("active") or {}
        run, following = cmd["run"], active.get("run")
        revisions = cmd["expected_revision"], r["task"]["revision"]
        if not all(isinstance(v, str) and v.isascii() and v.isdecimal() for v in revisions):
            return False
        before, after = map(int, revisions)
        return (cmd["project_id"] != "" and cmd["project_id"] == r["project_id"] and
                UUID(cmd["operation_id"]) == UUID(r["operation_id"]) and
                cmd["task_id"] == r["task"]["task_id"] == active.get("task_id") and
                type(run) is int and type(following) is int and
                0 < run and run + 1 == following < 2**32 and
                before + 1 == after < 2**64)

    for request, reply in zip(frames[::2], frames[1::2]):
        if request["method"] == "tasks.rework" and not successor(request, reply):
            raise ValueError("invalid rework receipt")
    for case in json.loads((root / "review-negative.json").read_bytes()):
        frame = copy.deepcopy(frames[case["index"]])
        target = frame["result" if case["index"]==11 else "params"]
        *path, last = case["field"].split(".")
        for part in path:
            target = target[int(part) if isinstance(target, list) else part]
        target[last] = case["value"]
        if case["index"] == 11:
            if successor(frames[case["index"] - 1], frame):
                raise ValueError(case)
            continue
        try:
            validate(methods[frame["method"]]["request"], frame)
        except ValidationError:
            continue
        raise ValueError(case)
