"""Offline cross-frame verifier for the closed set of Linux draft scenarios."""
import json
import re
from pathlib import Path, PurePosixPath
from uuid import UUID

CASES = ("shared", "isolated", "busy", "conflict", "fetch_failed", "stale_base",
         "dirty_shared", "root_changed", "lost_ack", "partial_add", "upstream",
         "branch_busy", "dirty_changed", "root_late", "dirty_late", "branch_late", "head_late", "base_late",
         "branch_changed", "head_changed", "base_busy", "status-restart")


def require(ok, label):
    if not ok:
        raise ValueError(label)


def equal(got, expected):
    # JSON serialization distinguishes false from 0, and 0.0 from 0.
    require(json.dumps(got, sort_keys=True) == json.dumps(expected, sort_keys=True),
            f"expected {expected!r}, got {got!r}")


def fields(obj, names):
    require(type(obj) is dict and set(obj) == set(names.split()), names)


def text(value):
    require(type(value) is str and value.strip() and "\0" not in value, "nonempty string")
    value.encode("utf-8")
    return value


def sha(value):
    require(re.fullmatch(r"[a-f0-9]{40}(?:[a-f0-9]{24})?", text(value)), "SHA")
    return value


def counter(value):
    require(re.fullmatch(r"0|[1-9][0-9]*", text(value)) and int(value) < 2**64, "counter")
    return int(value)


def branch(value):
    # hub_core::tasks::git::valid_branch, including component-wise .lock.
    require(re.fullmatch(r"[a-zA-Z0-9_./-]{1,160}", text(value))
            and value != "HEAD" and not value.startswith(("-", "/"))
            and not value.endswith((".", "/")) and ".." not in value and "//" not in value
            and all(not part.startswith(".") and not part.lower().endswith(".lock")
                    for part in value.split("/")), "branch")


def listing(data):
    fields(data, "total sample oversized partial")
    total, sample, skipped = data["total"], data["sample"], data["oversized"]
    require(type(total) is int and 0 <= total < 2**64, "total")
    require(type(skipped) is int and 0 <= skipped <= min(total, 32), "oversized")
    require(type(sample) is list and len(sample) + skipped == min(total, 32), "sample")
    for item in sample:
        require(type(item) is str and "\0" not in item and 0 < len(item.encode("utf-8")) <= 512,
                "path bytes")
    equal(data["partial"], len(sample) < total)


def unique(items):
    result = dict(items)
    require(len(items) == len(result), "duplicate key")
    return result


def read(name):
    lines = Path(__file__).with_name(name + ".jsonl").read_text(encoding="utf-8")
    return [json.loads(line, object_pairs_hook=unique) for line in lines.splitlines()]


def check_restart(rows):
    # This fixture starts with a failed fetch and a new preview on the same task.
    a = "00000000-0000-4000-8000-000000000003"
    b = "00000000-0000-4000-8000-000000000004"
    steps = [(a, "Preparing", 3), (a, "Failed", 4), (a, None, None),
             (b, "Preparing", 5), (a, None, None), (b, "Ready", 6),
             (a, "receipt", 3), (a, None, None), (b, None, None)]
    equal(len(rows), len(steps) * 2)
    for index, (operation, state, rev) in enumerate(steps):
        frame = dict(jsonrpc="2.0", id=str(index+1))
        query = dict(project_id="p1", operation_id=operation)
        method = "operations.get" if state == "receipt" else "git.status"
        equal(rows[2*index], dict(frame, method=method, params=query))
        if state is None:
            data = dict(kind="outcome_unknown", reason="result_evicted")
            frame["error"] = dict(code=-32000, message="Result unavailable", data=data)
        elif state == "receipt":
            frame["result"] = read("lost_ack")[4]["result"]
        else:
            frame["result"] = dict(query, task_id="1", revision=str(rev), state=state,
                                   reason="fetch_failed" if state == "Failed" else None,
                                   prepared_sha="a"*40 if state == "Ready" else None,
                                   fetched_sha="a"*40 if state == "Ready" else None)
        equal(rows[2*index+1], frame)


def check(name, rows):
    if name == "status-restart":
        return check_restart(rows)
    frames = iter(rows)

    def frame(number, kind, method=None):
        row = next(frames)
        fields(row, "jsonrpc id " + kind + (" method" if method else ""))
        equal(row["jsonrpc"], "2.0")
        equal(row["id"], str(number))
        if method:
            equal(row["method"], method)
        return row[kind]

    task = frame(1, "params", "git.preview")
    keys = "project_id task_id expected_revision rules_revision branch"
    fields(task, keys)
    rev = counter(task["expected_revision"])
    counter(task["rules_revision"])
    require(counter(task["task_id"]) > 0, "task")
    text(task["project_id"])
    branch(task["branch"])
    v = frame(1, "result")
    fields(v, keys + " preview_id repository_id git_dir_id root_id actual_root execution_dir "
           "mode current_branch head base tree changes may_switch_shared_branch allowed_actions")
    equal({k: v[k] for k in task}, task)
    for k in ("preview_id", "repository_id", "git_dir_id", "root_id", "current_branch"):
        text(v[k])
    base = v["base"]
    fields(base, "remote branch local_sha cached_sha")
    require(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,79}", text(base["remote"])), "remote")
    branch(base["branch"])
    require(task["branch"] != base["branch"], "target equals base")
    if base["local_sha"] is not None:
        require(len(sha(base["local_sha"])) == len(sha(base["cached_sha"])), "local format")
    expected = sha(base["cached_sha"])
    require(len(sha(v["head"])) == len(expected), "object format")
    if v["current_branch"] == base["branch"]:
        equal(base["local_sha"], v["head"])
    for key in ("tree", "changes"):
        listing(v[key])
    isolated = name in ("branch_busy", "isolated", "conflict", "lost_ack", "partial_add", "upstream")
    equal(v["mode"], "isolated" if isolated else "shared")
    equal(v["may_switch_shared_branch"], not isolated)
    root = PurePosixPath(text(v["actual_root"]))
    require(root.anchor == "/" and ".." not in root.parts and str(root) == v["actual_root"], "root")
    dest = root / ".agent-hub-worktrees" / task["task_id"] if isolated else root
    equal(v["execution_dir"], str(dest))
    blocked = not isolated and v["changes"]["total"] > 0
    equal(blocked, name == "dirty_shared")
    equal(v["allowed_actions"], [] if blocked else ["git.prepare"])
    if blocked:
        equal(list(frames), [])
        return

    require(rev + 2 < 2**64, "no room for Preparing and completion")
    consent = frame(2, "params", "git.prepare")
    op = text(consent["operation_id"])
    equal(str(UUID(op)), op)
    equal(consent, dict(task, operation_id=op, preview_id=v["preview_id"],
                        expected_sha=expected, confirmed=True))
    errors = {"busy": -32001, "root_changed": -32002, "branch_busy": -32003, "dirty_changed": -32004,
              "branch_changed": -32005, "head_changed": -32006, "base_busy": -32007}
    if name in errors:
        error = frame(2, "error")
        equal(error, dict(code=errors[name],
                          message=text(error["message"]), data=dict(reason=name)))
        equal(list(frames), [])
        return

    query = dict(operation_id=op, project_id=task["project_id"])
    lost = name == "lost_ack"
    if lost:
        equal(frame(3, "params", "operations.get"), query)
    receipt = frame(3 if lost else 2, "result")
    counter(receipt["task"]["revision"])
    card = dict(task_id=task["task_id"], title=text(receipt["task"]["title"]),
                revision=str(rev + 1), status="planned", archived=False, allowed_actions=[])
    equal(receipt, dict(query, task=card, active=None, git_state="Preparing"))
    number = 4 if lost else 3
    equal(frame(number, "params", "git.status"), query)
    end = frame(number, "result")
    equal(list(frames), [])
    counter(end["revision"])
    ready = name in ("shared", "isolated", "lost_ack", "upstream")
    moved = ready and not isolated
    fetched = None if name in ("fetch_failed", "root_late", "dirty_late", "branch_late", "head_late", "base_late") else expected
    if name == "stale_base":
        fetched = sha(end["fetched_sha"])
        require(fetched != expected and len(fetched) == len(expected), "stale base")
    extra = {}
    if name == "partial_add":
        extra["observed"] = dict(branch_present=True, registered=False, directory_present=False)
    reason = {"root_late":"root_changed", "dirty_late":"dirty_shared",
              "branch_late":"branch_changed", "head_late":"head_changed", "base_late":"base_busy"}.get(name, name)
    primary = task["branch"] if moved else v["current_branch"]
    head = fetched if moved else v["head"]
    local = fetched if moved else base["local_sha"]
    if name == "head_late":
        head = local = sha(end["primary_head"])
        require(head != v["head"] and len(head) == len(expected), "new HEAD")
        equal(v["current_branch"], base["branch"])
    if name == "branch_late":
        primary = text(end["primary_branch"])
        require(primary != v["current_branch"], "new branch")
    if name == "base_late":
        require(primary != base["branch"], "base already checked out")
    equal(end, dict(query, task_id=task["task_id"], revision=str(rev + 2),
                    state="Ready" if ready else "Failed", reason=None if ready else reason,
                    fetched_sha=fetched, primary_branch=primary,
                    primary_head=head,
                    local_base_sha=local,
                    execution_dir=str(dest) if ready else None,
                    prepared_sha=fetched if ready else None, attempts_created=0, **extra))


if __name__ == "__main__":
    for case in CASES:
        check(case, read(case))
        print(case, "OK")
