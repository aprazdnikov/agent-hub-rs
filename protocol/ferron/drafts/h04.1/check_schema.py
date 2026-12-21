"""Check the published request and reply with a Draft 2020-12 validator."""
from copy import deepcopy
import json
from pathlib import Path

from jsonschema import Draft202012Validator

root = Path(__file__).resolve().parent
v1 = root.parents[1] / "v1"
examples = (v1 / "context.jsonl").read_bytes()
assert examples == (root / "preview.jsonl").read_bytes()
_, _, request, reply = map(json.loads, examples.splitlines())
schema = json.loads((v1 / "schemas.json").read_bytes())["methods"]["tasks.preview"]["context"]
for side, frame in (("request", request), ("response", reply)):
    Draft202012Validator.check_schema(schema[side])
    Draft202012Validator(schema[side]).validate(frame)

response = Draft202012Validator(schema["response"])
for bad_id in ("draft-06", "context:", "context: "):
    reply["result"]["preview_id"] = bad_id
    assert not response.is_valid(reply)

validator = Draft202012Validator(schema["request"])
sources = request["params"]["sources"]


def check(items, valid=False):
    frame = deepcopy(request)
    frame["params"]["sources"] = items
    assert validator.is_valid(frame) == valid, items


for case in json.loads((root / "invalid.json").read_bytes()):
    items = deepcopy(sources)
    item = items[case["index"]]
    for key in case.get("remove", []):
        del item[key]
    item.update(case.get("set", {}))
    # Comparing two bounds and recomputing SHA-256 belong to Rust.
    check(items, valid=case == {"index": 1, "set": {"start_line": 7}})
check([dict(sources[0], sha256="0" * 64)], valid=True)
check([])
check([dict(sources[1], start_line=0)])
check([{k: v for k, v in sources[4].items() if k != "exit_code"}])
check([dict(sources[4], exit_code=None)], valid=True)
test = {k: v for k, v in sources[3].items() if k not in ("path", "start_line", "end_line")}
check([test], valid=True)
check([dict(test, path="test.rs")], valid=True)
check([dict(test, start_line=1, end_line=3)])
check([dict(test, path="test.rs", end_line=3)])
check([dict(test, path="test.rs", start_line=1, end_line=3)], valid=True)
print("Published context schemas and structural mutations OK")
