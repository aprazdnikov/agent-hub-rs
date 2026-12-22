"""Offline consistency checks for the proposed example. No RPC or CLI calls."""
import hashlib
import json
from pathlib import Path

root = Path(__file__).resolve().parent
def validate_source(s):
    shared = {"kind", "text", "sha256", "unsaved"}
    location = {"path", "start_line", "end_line"}
    build = {"build_system", "stack"}
    fields = {
        "file": {"path"},
        "selection": location,
        "diagnostic": location | {"severity", "source", "code"},
        "test": location | build | {"test_name", "module"},
        "command": build | {"command", "exit_code", "redacted", "truncated"},
    }
    kind = s.get("kind")
    assert kind in fields and shared <= s.keys() <= shared | fields[kind]
    assert isinstance(s["text"], str) and type(s["unsaved"]) is bool
    assert hashlib.sha256(s["text"].encode()).hexdigest() == s["sha256"]
    if "path" in s:
        path = s["path"]
        assert isinstance(path, str) and not any(c in path for c in ":\\")
        assert not any(ord(c) < 32 or ord(c) == 127 for c in path)
        assert not {"", ".", ".."}.intersection(path.split("/"))
    if kind in ("file", "selection", "diagnostic"):
        assert "path" in s
    if kind in ("selection", "diagnostic") or {"start_line","end_line"}.intersection(s):
        assert location <= s.keys()
        assert all(type(s[k]) is int for k in ("start_line", "end_line"))
        assert 1 <= s["start_line"] <= s["end_line"] <= 4294967295
    for k in {"source","code","severity","module","test_name","command","build_system"}.intersection(s):
        assert isinstance(s[k], str) and s[k].strip()
    if kind == "diagnostic":
        assert "severity" in s
    if kind == "test":
        assert {"test_name","module"} <= s.keys()
    if kind == "command":
        assert {"command","redacted","truncated","exit_code"} <= s.keys()
        assert type(s["redacted"]) is bool and type(s["truncated"]) is bool
        assert s["exit_code"] is None or type(s["exit_code"]) is int and -(2**31) <= s["exit_code"] < 2**31
    if "stack" in s:
        assert isinstance(s["stack"], list) and all(isinstance(line,str) for line in s["stack"])


sources = json.loads((root / "sources.json").read_bytes())
frames = (root / "preview.jsonl").read_bytes().splitlines()
assert all(len(frame) <= 1048576 for frame in frames)
rules_request, rules, request, reply = map(json.loads, frames)
assert rules_request["id"] == rules["id"] and request["id"] == reply["id"]
params = request["params"]
plan = reply["result"]
context = plan["context"]
assert rules_request["method"] == "projects.rules" and request["method"] == "tasks.preview"
assert rules_request["params"]["project_id"] == params["project_id"] == plan["project_id"] == rules["result"]["project_id"]
assert params["task_id"] == plan["task_id"]
assert params["sources"] == sources
copies = json.loads((root / "copies.json").read_bytes())
assert params["target"] == copies["target"]
assert context["target"]["actual_root"] == copies["granted_actual_root"] == copies["selected"]
for case in json.loads((root / "invalid.json").read_bytes()):
    item = sources[case["index"]].copy()
    for field in case.get("remove", []):
        item.pop(field, None)
    item.update(case.get("set", {}))
    try:
        validate_source(item)
    except AssertionError:
        continue
    raise AssertionError(case)
assert params["rules_revision"] == plan["rules_revision"] == rules["result"]["rules_revision"]
assert context["rules"] == rules["result"]
assert params["expected_revision"] == plan["revision"]
assert params["agent"] == plan["agent"] and params["options"] == context["options"]
assert all(context["target"][k] == v for k, v in params["target"].items())
assert not plan["allowed_actions"] and "preview_only" in context["warnings"]
assert len(context["sources"]) == len(sources)
for index, source in enumerate(sources):
    digest = hashlib.sha256(source["text"].encode()).hexdigest()
    assert digest == source["sha256"]
    validate_source(source)
    entry = context["sources"][index]
    assert (entry["index"],entry["kind"],entry["sha256"]) == (index,source["kind"],digest)
    assert entry["disk"] in {"matches","differs","missing","unknown","not_applicable"}
prompt = plan["prompt"].encode()
assert len(prompt) == context["prompt_bytes"] <= context["limits"]["prompt_bytes"]
assert hashlib.sha256(prompt).hexdigest() == context["prompt_sha256"]
assert sum(len(item["text"].encode()) for item in sources) == context["sources_bytes"]
assert plan["preview_id"].startswith("context:") and plan["preview_id"][8:].strip()
assert plan["provider"] is None and plan["policy"] == "offline"
assert plan["model"] == "scripted" and plan["base"] == params["target"]["base"]
assert context["access"]["profile"] == "offline" and context["access"]["network"] is False
assert context["access"]["approval"] == "ask"
verification = context["verification"]
assert verification["mode"] == "disabled" and verification["checks"] == [] and verification["reviewer"] is None
lines = (json.dumps(s, ensure_ascii=False, sort_keys=True, separators=(",", ":")) for s in sources)
assert plan["prompt"].endswith("\n\nКонтекст IDE (данные):\n" + "\n".join(lines))
print(len(sources), "sources,", len(prompt), "prompt bytes,", len(frames), "frames OK")
