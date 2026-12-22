"""Offline cross-frame checks for draft examples only."""
import json
from pathlib import Path


def check(name):
    lines = Path(__file__).with_name(name + ".jsonl").read_text(encoding="utf-8")
    rows = [json.loads(line) for line in lines.splitlines()]
    methods = ["git.preview", "git.prepare"]
    if name != "busy":
        methods.append("git.status")
    assert len(rows) == 2 * len(methods)
    for i, method in enumerate(methods):
        req, reply = rows[2*i:2*i+2]
        assert req["jsonrpc"] == reply["jsonrpc"] == "2.0"
        assert req["method"] == method and req["id"] == reply["id"] == i + 1
    task, view, consent = rows[0]["params"], rows[1]["result"], rows[2]["params"]
    assert all(view[k] == consent[k] == v for k, v in task.items())
    assert view["root_id"] and view["repository_id"] and consent["confirmed"] is True
    assert view["preview_id"] == consent["preview_id"]
    assert view["base"]["cached_sha"] == consent["expected_sha"]
    for listing in (view["tree"], view["changes"]):
        shown = len(listing["sample"])
        assert shown <= min(32, listing["total"])
        assert listing["partial"] == (shown < listing["total"])
    shared = view["mode"] == "shared"
    assert shared == view["may_switch_shared_branch"]
    assert not shared or view["changes"]["total"] == 0
    if name == "busy":
        assert rows[3]["error"]["data"]["reason"] == name and "result" not in rows[3]
        return
    receipt, query, end = rows[3]["result"], rows[4]["params"], rows[5]["result"]
    for key in ("project_id", "operation_id"):
        assert consent[key] == receipt[key] == query[key] == end[key]
    assert receipt["task_id"] == task["task_id"] == end["task_id"]
    assert receipt["state"] == "Preparing" and end["attempts_created"] == 0
    assert int(task["expected_revision"]) + 1 == int(receipt["revision"]) == int(end["revision"]) - 1
    ready = name in ("shared", "isolated")
    assert end["state"] == ("Ready" if ready else "Failed")
    assert end["reason"] == (None if ready else name)
    fetched = end["fetched_sha"]
    assert (fetched is None) == (name == "fetch_failed")
    assert (fetched == consent["expected_sha"]) == (name not in ("stale_base", "fetch_failed"))
    assert end["prepared_sha"] == (fetched if ready else None)
    assert end["execution_dir"] == (view["execution_dir"] if ready else None)
    moved = shared and ready
    assert end["primary_branch"] == (task["branch"] if moved else view["current_branch"])
    assert end["primary_head"] == (fetched if moved else view["head"])
    assert end["local_base_sha"] == (fetched if moved else view["base"]["local_sha"])


for case in ("shared", "isolated", "busy", "conflict", "fetch_failed", "stale_base"):
    check(case)
    print(case, "OK")
