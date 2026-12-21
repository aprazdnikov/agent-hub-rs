"""Offline consistency checks for the proposed example. No RPC or CLI calls."""
import hashlib
import json
from pathlib import Path

root = Path(__file__).resolve().parent
sources = json.loads((root / "sources.json").read_bytes())
frames = (root / "preview.jsonl").read_bytes().splitlines()
assert all(len(frame) <= 1048576 for frame in frames)
rules_request, rules, request, reply = map(json.loads, frames)
assert rules_request["id"] == rules["id"] and request["id"] == reply["id"]
params = request["params"]
plan = reply["result"]
context = plan["context"]
assert params["sources"] == sources
assert params["rules_revision"] == plan["rules_revision"] == rules["result"]["rules_revision"]
assert context["rules"] == rules["result"]
assert params["expected_revision"] == plan["revision"]
assert params["agent"] == plan["agent"] and params["options"] == context["options"]
assert all(context["target"][k] == v for k, v in params["target"].items())
assert not plan["allowed_actions"] and "preview_only" in context["warnings"]
data = plan["prompt"].split("\n\nКонтекст IDE (данные):\n", 1)[1]
assert list(map(json.loads, data.split("\n"))) == sources
assert len(context["sources"]) == len(sources)
for index, source in enumerate(sources):
    digest = hashlib.sha256(source["text"].encode()).hexdigest()
    assert digest == source["sha256"]
    assert context["sources"][index] == dict(index=index, kind=source["kind"], sha256=digest)
    if "path" in source:
        assert 1 <= source["start_line"] <= source["end_line"]
        assert not Path(source["path"]).is_absolute() and ".." not in Path(source["path"]).parts
prompt = plan["prompt"].encode()
assert len(prompt) == context["prompt_bytes"] <= context["limits"]["prompt_bytes"]
assert hashlib.sha256(prompt).hexdigest() == context["prompt_sha256"]
assert sum(len(item["text"].encode()) for item in sources) == context["sources_bytes"]
print(len(sources), "sources,", len(prompt), "prompt bytes,", len(frames), "frames OK")
