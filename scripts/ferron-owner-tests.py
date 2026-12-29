"""Linux process regressions in a private X server. No interaction with the user's display."""
import fcntl
import importlib.util
import json
import os
from pathlib import Path
import select
import signal
import subprocess as sp
import sys
import tempfile
import time

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("fixture", Path(__file__).with_name("ferron-fixture.py"))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
binary = Path(sys.argv[1]).resolve(strict=True)


def until(test, what):
    end = time.monotonic() + 12
    while time.monotonic() < end:
        if result := test():
            return result
        time.sleep(.05)
    raise AssertionError("timeout " + what)


def x(*args):
    return sp.check_output(["xdotool", *map(str, args)], timeout=4).strip()


def click(a, b):
    x("mousemove", a, b, "click", 1)
    time.sleep(.15)


def gone(pid):
    path = Path("/proc", str(pid), "stat")
    try:
        return path.read_text().rsplit(")", 1)[1].split()[0] in ("Z", "X")
    except (FileNotFoundError, ProcessLookupError):
        return True


def write_session(root, home, decisions=False, context=False, confirm=False, binding=None, git=False, subscribe=True, prepared=False, review=False, height=900, review_version=None, review_grant=True, grant_git=True, data_home=None):
    import socket
    import uuid
    conn = socket.socket(socket.AF_UNIX)
    conn.settimeout(6)
    conn.connect(str((data_home or home / "data") / "agent-hub/run/ferron.sock"))
    stream = conn.makefile("rb")

    def rpc(method, params, drop=False, race=False, expected=None):
        key = str(uuid.uuid4())
        frame = dict(jsonrpc="2.0", method=method, id=key, params=params)
        packet = json.dumps(frame).encode() + b"\n"
        conn.sendall(packet[:-1] if drop == "incomplete" else packet)
        if callable(drop):
            drop()  # Peer must prove acceptance before losing the response.
        if drop:
            stream.close()
            conn.close()
            return
        while True:
            line = stream.readline()
            if not line:
                raise EOFError(method)
            response = json.loads(line)
            if response.get("method") == "events.changed":
                rpc.last_event = response["params"]
                continue
            assert response.get("id") == key, response
            if expected:
                assert response["error"]["data"]["kind"] == expected, response
                return response["error"]["data"]
            if race and "error" in response:
                assert response["error"]["data"]["kind"] == "already_resolved", response
                return None
            assert "result" in response, response
            if method in ("system.hello","access.request","access.status","events.subscribe","tasks.preview"):
                rpc.transcript.append((params,response))
            return response["result"]

    rpc.transcript = []
    rpc.last_event = None
    confirm |= git
    version = (review_version or "1.6") if review else "1.5" if prepared else "1.4" if git else "1.3" if confirm else "1.2" if context else "1.1"
    hello = rpc("system.hello", dict(client="ferron", min_version="1.0", max_version=version))
    rpc.enqueue = "context.enqueue" in hello["capabilities"]
    if prepared:
        assert rpc.enqueue and "git.context" in hello["capabilities"]
    assert not rpc.enqueue or confirm
    assert ("context" in hello["capabilities"]) == (context or confirm)
    assert ("context.confirm" in hello["capabilities"]) == confirm
    assert ("context.snapshot" in hello["capabilities"]) == confirm
    assert hello["version"] == version and "tasks.write" in hello["capabilities"]
    if binding:
        grant = rpc("access.bind", dict(root=str(home / ("A/магазин" if review else "repo")), operation_id=str(uuid.uuid4()), binding_id=binding))
        return rpc, grant["project_id"]
    actions = ["tasks.read", "tasks.write"]
    if decisions:
        assert "interactions" in hello["capabilities"]
        actions += ["messages", "interactions"]
    if git and grant_git:
        assert "git.prepare" in hello["capabilities"]
        actions.append("git.prepare")
    if review and review_grant:
        actions.append("review")
    if review_version=="1.7": actions.extend(["acp","handoff","templates"])
    if review_version=="1.8": actions.append("teams")
    request = rpc("access.request", dict(root=str(home / ("A/магазин" if review else "repo")), operation_id=str(uuid.uuid4()),
                                         actions=actions))
    assert request["state"] == "pending", request
    approve(root,height)
    grant = rpc("access.status", dict(request_id=request["request_id"]))
    assert grant["state"] == "granted" and "tasks.write" in grant["actions"], grant
    assert grant["actions"] == actions
    rpc.binding = grant["binding_id"]
    project = grant["project_id"]
    if subscribe:
        rpc("events.subscribe", dict(project_id=project))
    return rpc, project


def approve(root, height=900):
    x("mousemove", 10, 10)
    time.sleep(.8)
    # The report changes the vertical position. Locate the paired horizontal
    # edges of the wide grant button on the private Xvfb display.
    pixels = (root / "Xvfb_screen0").read_bytes()[-1200 * height * 4:]
    edges = set()
    for y in range(200, height-30):
        row = pixels[y*4800:(y+1)*4800]
        if row[480:1080] == row[600:604] * 150 and row[:4] != row[600:604]:
            edges.add(y)
    # Empty rows near the button can also match. Click inside the shared band.
    tops = sorted(y for y in edges if y + 31 in edges)
    assert tops and tops[-1] - tops[0] < 16, tops
    top = (tops[0] + tops[-1]) // 2
    click(180, top + 16)
    time.sleep(.5)



def lose_ack(root, home, marker="committed"):
    import uuid
    rpc, project = write_session(root, home)
    created = rpc("tasks.create", dict(project_id=project, operation_id=str(uuid.uuid4()),
                                       title="Work", prompt="Offline"))
    task = created["task"]
    params = dict(project_id=project, task_id=task["task_id"], expected_revision=task["revision"])
    plan = rpc("tasks.preview", params)
    start = dict(**params, operation_id=str(uuid.uuid4()), preview_id=plan["preview_id"],
                 rules_revision=plan["rules_revision"])
    rpc("tasks.start", start, drop=True)
    until(lambda: (home / marker).exists(), marker)
    return start


class Panel:
    def __init__(self, process):
        self.process = process
        self.buffer = []

    def send(self, line):
        self.process.stdin.write((line + "\n").encode())

    def wait(self, name, match=lambda event: True):
        end = time.monotonic() + 12
        while True:
            for index, event in enumerate(self.buffer):
                if event["event"] == name and match(event):
                    return self.buffer.pop(index)
            stream = self.process.stdout
            assert select.select([stream], [], [], max(0, end - time.monotonic()))[0], (name, self.buffer)
            raw = stream.readline()
            assert raw, "fixture stopped"
            if raw.startswith(b"G03 "):
                event = json.loads(raw[4:])
                assert event["event"] != "error", event
                if name == "status" or event["event"] != "status":
                    self.buffer.append(event)
                if event["event"] != "status":
                    print(raw.decode().strip())

    def occupied(self, count):
        def check():
            self.send("status")
            live = self.wait("status")["live"]
            return (live,) if len(live) == count and all(slot["pending"] for slot in live) else None
        live, = until(check, "occupied slots")
        print("occupied", [slot["task"] for slot in live])
        return live


def confirmation_query(rpc, home, target, repo=None):
    examples = Path(__file__).resolve().parents[1] / "protocol/ferron/v1/confirm.jsonl"
    query = json.loads(examples.read_text().splitlines()[4])["params"]
    query.update(target)
    query["target"]["repository_id"] = rpc("projects.resolve", dict(root=str(repo or home / "repo")))["repository_id"]
    return query


def confirmation_body(q, plan):
    import hashlib
    import uuid
    ctx = plan["context"]
    digest = hashlib.sha256(plan["prompt"].encode()).hexdigest()
    assert digest == ctx["prompt_sha256"]
    assert ctx["confirmation"]["method"] == q["confirm_method"]
    binding = ["hub.snapshot.v1", plan["preview_id"], q["confirm_method"], q["project_id"], q["task_id"],
               q["expected_revision"], q["rules_revision"], q["action"], q["agent"],
               *[q["options"].get(k) for k in ("model", "mode", "effort")],
               *[q["target"][k] for k in ("repository_id", "mode", "base")],
               ctx["target"]["actual_root"], digest,
               [[s[k] for k in ("index", "kind", "sha256", "disk")] for s in ctx["sources"]]]
    if q["target"]["base"] == "prepared":
        binding.extend([ctx["target"]["branch"], ctx["target"]["sha"]])
    if plan.get("policy")=="configured":
        binding[9]=plan["model"]
        binding.append({**{k:ctx[k] for k in ("access","verification","rules","options")},
                        **{k:plan[k] for k in ("policy","model","provider")}})
    snapshot = hashlib.sha256(json.dumps(binding, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()
    assert snapshot == ctx["confirmation"]["snapshot_sha256"]
    return dict(project_id=q["project_id"], task_id=q["task_id"], expected_revision=q["expected_revision"],
                rules_revision=q["rules_revision"], preview_id=plan["preview_id"],
                operation_id=str(uuid.uuid4()), prompt_sha256=digest, snapshot_sha256=snapshot)


def exercise_panel(panel, rpc, project, home):
    import uuid
    scope = dict(project_id=project)

    def enqueue(reason, owner=None, stale=False):
        saved = rpc("tasks.create", dict(**scope, operation_id=str(uuid.uuid4()), title="G03", prompt="Offline"))
        task = saved["task"]["task_id"]
        target = dict(**scope, task_id=task, expected_revision=saved["task"]["revision"])
        direct = rpc("tasks.preview", target)
        query = confirmation_query(rpc, home, target)
        if stale:
            ready = rpc("tasks.preview", query)
            assert direct["allowed_actions"] == ["tasks.start"] and not direct["wait_reason"]
            panel.send("fill 1")
            panel.occupied(5)
            rejected = confirmation_body(query, ready)
            rpc("tasks.start", rejected, expected="busy")
            rpc("operations.get", dict(**scope, operation_id=rejected["operation_id"]), expected="outcome_unknown")
            old = dict(**target, operation_id=str(uuid.uuid4()),
                       preview_id=direct["preview_id"], rules_revision=direct["rules_revision"])
            rpc("tasks.start", old, expected="busy")
            rpc("operations.get", dict(**scope, operation_id=old["operation_id"]), expected="outcome_unknown")
            direct = rpc("tasks.preview", target)
            print("old plan rejected without receipt")
        rpc("tasks.preview", query, expected="busy")
        print("confirm preview busy", reason)
        plan = rpc("tasks.preview", dict(**target, action="queue.enqueue"))
        for item in [direct, plan]:
            assert item["wait_reason"] == reason and item["occupied_by"] == owner, item
        assert direct["allowed_actions"] == [] and plan["allowed_actions"] == ["queue.enqueue"]
        command = dict(**target, operation_id=str(uuid.uuid4()),
                       preview_id=plan["preview_id"], rules_revision=plan["rules_revision"])
        assert rpc("queue.enqueue", command) == rpc("queue.enqueue", command)
        return task

    def snapshot():
        return rpc("events.subscribe", scope)

    def waiting(task, reason, owner=None):
        def changed():
            rpc("queue.list", scope)
            event = rpc.last_event
            if event and any(q["task_id"] == task and q["reason"] == reason
                             for q in event["queue"]):
                return event
        event = until(changed, "queue subscription")
        view = snapshot()
        assert event["queue"] == view["queue"]
        assert [row["task_id"] for row in view["queue"]] == [task], view
        assert not any(row["task_id"] == task for row in view["results"])
        row = view["queue"][0]
        assert row["state"] == "waiting" and row["reason"] == reason and row.get("occupied_by") == owner, row
        assert rpc("queue.list", scope)["queue"] == view["queue"] == snapshot()["queue"]
        print("waiting", view["queue"])

    def card(task):
        request = until(lambda: next((row for row in snapshot()["pending"] if row["task_id"] == task), None), "request")
        panel.send("follow " + task)
        button = "te:a:" + uuid.UUID(request["request_id"]).hex
        message = panel.wait("card", lambda event: button in event["buttons"])
        return request, message["id"], f'press {message["id"]} {button}'

    panel.send("fill 5")
    panel.occupied(5)
    first = enqueue("slots_full")
    waiting(first, "slots_full")
    panel.send("release")
    req, message, press = card(first)
    panel.occupied(5)
    second = enqueue("workspace_busy", first)
    waiting(second, "workspace_busy", first)
    panel.send("release")
    panel.occupied(4)
    waiting(second, "workspace_busy", first)
    panel.send("fill 1")
    panel.occupied(5)
    waiting(second, "workspace_busy", first)
    panel.send(press)
    assert panel.wait("callback")["text"] == "Ответ принят"
    panel.wait("closed", lambda event: event["id"] == message)
    until(lambda: not any(row["request_id"] == req["request_id"] for row in snapshot()["pending"]), "IPC closure")
    panel.send(press)
    assert panel.wait("callback")["text"] != "Ответ принят"
    req, message, press = card(second)
    operation = str(uuid.uuid4())
    body = dict(**scope, operation_id=operation, task_id=second, request_id=req["request_id"],
                run_token=req["run_token"], expected_revision=req["revision"], allow=False)
    assert rpc("approvals.respond", body) == rpc("approvals.respond", body)
    panel.wait("closed", lambda event: event["id"] == message)
    panel.send(press)
    assert panel.wait("callback")["text"] != "Ответ принят"
    until(lambda: not snapshot()["active"], "IPC idle")
    third = enqueue("slots_full", stale=True)
    waiting(third, "slots_full")
    panel.send("release")
    req, message, press = card(third)
    body = dict(**scope, operation_id=str(uuid.uuid4()), task_id=third, request_id=req["request_id"],
                run_token=req["run_token"], expected_revision=req["revision"], allow=False)
    panel.send(press)
    accepted = rpc("approvals.respond", body, race=True) is not None
    telegram = panel.wait("callback")["text"] == "Ответ принят"
    assert telegram != accepted
    print("race", req["request_id"], "telegram", telegram, "ipc", accepted)
    panel.wait("closed", lambda event: event["id"] == message)
    until(lambda: not snapshot()["active"] and not snapshot()["pending"], "race closed")
    for _ in range(4):
        panel.send("release")
    panel.occupied(0)
    return operation


def exercise_context(root, home, book):
    import hashlib
    import uuid
    rpc, project = write_session(root, home, context=True)
    repo = home / "repo"
    scope = dict(project_id=project)
    resolved = rpc("projects.resolve", dict(root=str(repo)))
    prompt = "Исправь обработку нуля. Сохрани сигнатуру функции."
    saved = rpc("tasks.create", dict(**scope, operation_id=str(uuid.uuid4()), title="Preview", prompt=prompt))
    examples = Path(__file__).resolve().parents[1] / "protocol/ferron/v1/context.jsonl"
    frames = list(map(json.loads, examples.read_text().splitlines()))
    query = frames[2]["params"]
    query.update(**scope, task_id=saved["task"]["task_id"], expected_revision=saved["task"]["revision"])
    query["target"]["repository_id"] = resolved["repository_id"]

    def capture():
        return book.read_bytes(), {p.relative_to(repo): p.read_bytes() for p in repo.rglob("*") if p.is_file()}

    before = capture()
    rules = rpc("projects.rules", scope)
    plan = rpc("tasks.preview", query)
    assert plan["context"]["rules"] == rules
    assert plan["prompt"] == frames[3]["result"]["prompt"]
    data = plan["prompt"].encode()
    assert len(data) == plan["context"]["prompt_bytes"]
    assert hashlib.sha256(data).hexdigest() == plan["context"]["prompt_sha256"]
    assert "preview_only" in plan["context"]["warnings"] and plan["allowed_actions"] == []
    for method in ["tasks.start", "queue.enqueue"]:
        rpc(method, dict(**scope, operation_id=str(uuid.uuid4()), task_id=query["task_id"],
                         expected_revision=query["expected_revision"], rules_revision=rules["rules_revision"],
                         preview_id=plan["preview_id"]), expected="stale_result")
    view = rpc("events.subscribe", scope)
    assert not any(view[k] for k in ("active", "queue", "results", "pending"))
    assert capture() == before and not list(home.glob("invocation-*"))
    print("IPC 1.2 context", len(query["sources"]), "sources", len(data), "bytes")
    print("preview_only, start and enqueue rejected, no run, task book, files and Git unchanged")


def run(root, case):
    global binary
    home = root / "fixture"
    cancel = case.endswith("-cancel")
    mode = "run" if case in ("crash", "cancel", "scope", "hidden-stop", "archive-rollback", "decisions", "g03", "context", "confirm", "enqueue") else case.removesuffix("-cancel")
    if case in ("swap-committed", "swap-started"):
        mode = "before-cli"
    if case == "swap-check":
        mode = "check"
    crash = case == "crash" or mode in ("worker", "check", "timeout", "timeout-check")
    outside = root / "sample.txt"
    outside.write_bytes(b"untouched")
    fixture.prepare(home, mode)
    env = fixture.environment(home, mode)
    if case in ("scope", "hidden-stop", "archive-rollback", "decisions", "g03", "context", "confirm", "enqueue"):
        del env["AGENT_HUB_FIXTURE"]
    book = home / "data/agent-hub/topics.tasks.json"

    def invocations():
        return sorted(p.name.split("-")[1] for p in home.glob("invocation-*"))

    def hub(arg):
        return sp.check_output([binary, arg], env=env, cwd=home, timeout=10).strip()

    def owner():
        return int(hub("--start-service"))

    def task():
        return json.loads(book.read_bytes())["tasks"][0]

    def attempt():
        [run] = task()["runs"]
        return run

    def open_gui():
        nonlocal gui
        if not binary.samefile(f"/proc/{pid}/exe"):
            raise AssertionError("Desktop executable changed while owner was running")
        gui = sp.Popen([binary], env=env, cwd=home)
        def window():
            assert gui.poll() is None
            result = sp.run(["xdotool", "search", "--onlyvisible", "--name", f"isolated {pid}$"],
                            capture_output=True, timeout=3)
            return result.stdout.strip()
        wid = until(window, "owner identity in Desktop title")
        assert int(x("getwindowpid", wid.decode())) == gui.pid
        x("windowsize", wid.decode(), 960, 880, "windowfocus", wid.decode())
        time.sleep(.85)

    def close_gui():
        click(680, 24)
        assert gui.wait(timeout=6) == 0

    def report():
        # A fresh Desktop must render the same report, not only reopen a window.
        x("mousemove", 1100, 800)
        time.sleep(.8)
        pixels = (root / "Xvfb_screen0").read_bytes()[-1200 * 900 * 4:]
        return b"".join(pixels[y*4800:y*4800+3800] for y in range(238, 412))

    gui = None
    if case == "g03":
        stand = sp.Popen([binary, "--service"], env=dict(env, AGENT_HUB_G03="console"),
                         cwd=home, stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
        pid = stand.pid
    else:
        pid = owner()
    try:
        if case == "g03":
            panel = Panel(stand)
            panel.wait("ready")
        open_gui()
        if case == "enqueue":
            import uuid
            rpc, project = write_session(root, home, decisions=True, confirm=True)
            assert rpc.enqueue
            scope = dict(project_id=project)

            def draft(title):
                saved = rpc("tasks.create", dict(**scope, operation_id=str(uuid.uuid4()), title=title, prompt="Original"))
                return dict(**scope, task_id=saved["task"]["task_id"], expected_revision=saved["task"]["revision"])

            first = draft("Blocker")
            plan = rpc("tasks.preview", first)
            rpc("tasks.start", dict(**first, operation_id=str(uuid.uuid4()), preview_id=plan["preview_id"],
                                    rules_revision=plan["rules_revision"]))
            until(lambda: rpc("approvals.list", scope)["pending"], "slot occupied")
            second = draft("Queued")
            q = confirmation_query(rpc, home, second)
            q["sources"][-1]["command"] = "touch QUEUED_PRIVATE_MARKER"
            rpc("tasks.preview", q, expected="busy")
            assert not rpc("queue.list", scope)["queue"]
            q["confirm_method"] = "queue.enqueue"
            plan = rpc("tasks.preview", q)
            assert plan["allowed_actions"] == ["queue.enqueue"] and plan["wait_reason"] == "workspace_busy"
            body = confirmation_body(q, plan)
            rpc("queue.enqueue", body, drop=True)

            def queued():
                return next(t for t in json.loads(book.read_bytes())["tasks"] if str(t["id"]) == second["task_id"])

            until(lambda: queued().get("queue"), "durable queue")
            assert not queued()["runs"] and b"QUEUED_PRIVATE_MARKER" not in book.read_bytes()
            old = pid
            close_gui()
            os.kill(old, signal.SIGKILL)
            until(lambda: gone(old), "owner exit")
            pid = owner()
            open_gui()
            rpc, project = write_session(root, home, confirm=True)
            assert project != body["project_id"]
            body["project_id"] = project
            scope = dict(project_id=project)
            receipt = rpc("operations.get", dict(**scope, operation_id=body["operation_id"]))
            assert receipt["active"] is None and receipt == rpc("queue.enqueue", body)
            rpc("queue.enqueue", dict(body, snapshot_sha256="0"*64), expected="operation_conflict")
            row, = rpc("queue.list", scope)["queue"]
            assert row["state"] == "paused" and row["reason"] == "stale_result"
            target = dict(**scope, task_id=second["task_id"], expected_revision=receipt["task"]["revision"])
            rpc("tasks.preview", dict(**target, action="queue.resume"), expected="busy")
            remove = dict(**target, operation_id=str(uuid.uuid4()))
            assert rpc("queue.dequeue", remove) == rpc("queue.dequeue", remove)
            assert rpc("queue.enqueue", body) == receipt and not rpc("queue.list", scope)["queue"]
            assert not queued()["runs"] and b"QUEUED_PRIVATE_MARKER" not in book.read_bytes()
            assert not (home / "repo/QUEUED_PRIVATE_MARKER").exists()
            close_gui()
            print("context.enqueue lost ack, owner SIGKILL, receipt replay, stale pause, removal, zero attempts")
            return
        if case == "confirm":
            import hashlib
            import uuid
            rpc, project = write_session(root, home, decisions=True, confirm=True)
            scope = dict(project_id=project)
            saved = rpc("tasks.create", dict(**scope, operation_id=str(uuid.uuid4()), title="IDE", prompt="Original"))
            target = dict(**scope, task_id=saved["task"]["task_id"], expected_revision=saved["task"]["revision"])
            q = confirmation_query(rpc, home, target)
            q["sources"][-1]["command"] = "touch PRIVATE_CONTEXT_MARKER"
            path = home / "repo/src/lib.rs"
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(q["sources"][0]["text"].encode())
            first = rpc("tasks.preview", q)
            path.write_bytes(b"modified")
            second = rpc("tasks.preview", q)
            assert first["prompt"] == second["prompt"]
            assert first["context"]["sources"][0]["disk"] == "matches"
            assert second["context"]["sources"][0]["disk"] == "differs"
            original = book.read_bytes()
            for shown, swapped in [(first, second), (second, first)]:
                bad = confirmation_body(q, shown)
                bad["preview_id"] = swapped["preview_id"]
                rpc("tasks.start", bad, expected="stale_result")
                rpc("operations.get", dict(**scope, operation_id=bad["operation_id"]), expected="outcome_unknown")
            assert book.read_bytes() == original and not task()["runs"]
            print("equal prompt, both swapped snapshots rejected, no effect")
            # A failed confirmation can consume its ticket. Never reuse these for R6.
            transfers = [(q, "queue.enqueue")]
            if rpc.enqueue:
                transfers.append((dict(q, confirm_method="queue.enqueue"), "tasks.start"))
            for query, wrong in transfers:
                rejected = confirmation_body(query, rpc("tasks.preview", query))
                rpc(wrong, rejected, expected="stale_result")
                rpc("operations.get", dict(**scope, operation_id=rejected["operation_id"]), expected="outcome_unknown")
                assert original == book.read_bytes() and not task()["runs"]
                print(query["confirm_method"], "rejected as", wrong)
            plan = rpc("tasks.preview", q)
            assert plan["allowed_actions"] == ["tasks.start"] and not plan["context"]["rules"]["enabled"]
            body = confirmation_body(q, plan)
            peer, bound = write_session(root, home, confirm=True, binding=rpc.binding)
            assert bound == project
            for _ in range(16):
                peer("tasks.preview", q, expected="unavailable")
            peer("tasks.start", body, expected="unavailable")
            readonly = dict(q)
            del readonly["confirm_method"]
            assert peer("tasks.preview", readonly)["allowed_actions"] == []
            assert original == book.read_bytes() and not task()["runs"]
            print("16 unsubscribed previews refused, original ticket retained")
            rpc("tasks.start", body, drop=True)
            until(lambda: task()["runs"], "confirmed admission")
            rpc, project = write_session(root, home, decisions=True, confirm=True)
            receipt = rpc("operations.get", dict(project_id=project, operation_id=body["operation_id"]))
            assert receipt == rpc("tasks.start", body)
            request = until(lambda: next(iter(rpc("approvals.list", scope)["pending"]), None), "approval")
            rpc("approvals.respond", dict(**scope, task_id=q["task_id"], operation_id=str(uuid.uuid4()),
                run_token=request["run_token"], request_id=request["request_id"],
                expected_revision=request["revision"], allow=True))
            until(lambda: attempt()["state"] == "completed", "completed")
            assert task()["prompt"] == "Original" and b"PRIVATE_CONTEXT_MARKER" not in book.read_bytes()
            assert "PRIVATE_CONTEXT_MARKER" not in json.dumps(rpc("events.subscribe", scope))
            assert not (home / "repo/PRIVATE_CONTEXT_MARKER").exists()
            close_gui()
            hub("--stop-idle-service")
            pid = owner()
            open_gui()
            rpc, project = write_session(root, home, confirm=True)
            assert project != body["project_id"]
            body["project_id"] = project
            assert rpc("operations.get", dict(project_id=project, operation_id=body["operation_id"])) == dict(receipt, project_id=project)
            assert rpc("tasks.start", body) == dict(receipt, project_id=project)
            assert len(task()["runs"]) == 1
            close_gui()
            print("IPC 1.3 confirmed, lost ack, restart, one attempt, no source persisted")
            return
        if case == "context":
            exercise_context(root, home, book)
            close_gui()
            return
        if case == "g03":
            rpc, project = write_session(root, home, decisions=True, confirm=True)
            operation = exercise_panel(panel, rpc, project, home)
            close_gui()
            hub("--stop-idle-service")
            assert stand.wait(timeout=10) == 0
            original = book.read_bytes()
            pid = owner()
            open_gui()
            rpc, project = write_session(root, home, decisions=True)
            view = rpc("events.subscribe", dict(project_id=project))
            assert not view["pending"] and not view["active"] and not view["queue"]
            assert len(view["results"]) == 3 and book.read_bytes() == original
            assert rpc("operations.get", dict(project_id=project, operation_id=operation))["operation_id"] == operation
            print("restart: three attempts, no request reissued, decision receipt recovered")
            close_gui()
            return
        if case == "decisions":
            import uuid
            rpc, project = write_session(root, home, decisions=True)
            scope = dict(project_id=project)

            def command(method, **params):
                body = dict(**scope, operation_id=str(uuid.uuid4()), **params)
                receipt = rpc(method, body)
                assert receipt == rpc(method, body)
                return receipt

            def launch(number, queued):
                saved = command("tasks.create", title="Offline", prompt="Test")
                assert saved["task"]["task_id"] == number
                target = dict(task_id=number, expected_revision=saved["task"]["revision"])
                action = dict(action="queue.enqueue") if queued else {}
                plan = rpc("tasks.preview", dict(**scope, **target, **action))
                command("queue.enqueue" if queued else "tasks.start", **target,
                        preview_id=plan["preview_id"], rules_revision=plan["rules_revision"])

            def prompt(number):
                return until(lambda: next((row for row in rpc("events.subscribe", scope)["pending"]
                                           if row["task_id"] == number), None), "interaction")

            def decide(request, method, **body):
                receipt = command(method, task_id=request["task_id"], run_token=request["run_token"],
                                  expected_revision=request["revision"], request_id=request["request_id"],
                                  **body)
                print(json.dumps([request, receipt], ensure_ascii=False))

            launch("1", False)
            permission = prompt("1")
            assert permission["cwd"] == str(home / "repo"), permission
            assert rpc("approvals.list", scope)["pending"] == [permission]
            (home / "repo/.fixture-questions").touch()
            launch("2", True)
            queue = rpc("queue.list", scope)
            assert queue["queue"][0]["task_id"] == "2"
            print(json.dumps(queue))
            decide(permission, "approvals.respond", allow=True)
            questions = prompt("2")
            assert questions["cwd"] == str(home / "repo"), questions
            assert len(questions["questions"]) == 2
            decide(questions, "questions.respond", answer=["Debug", "Sample"])
            until(lambda: not rpc("events.subscribe", scope)["active"], "end")
            assert len(rpc("events.subscribe", scope)["results"]) == 2
            close_gui()
            return
        if case == "archive-rollback":
            import uuid
            candidate = binary
            old = Path(os.environ["HUB_PRE_ARCHIVE"]).resolve(strict=True)
            operation = str(uuid.uuid4())
            for stage, program in enumerate((candidate, old, candidate)):
                if stage:
                    binary = program
                    pid = owner()
                    open_gui()
                rpc, project = write_session(root, home)
                target = dict(project_id=project, task_id="1")
                if not stage:
                    rpc("tasks.create", dict(project_id=project, operation_id=str(uuid.uuid4()),
                                             title="Archive", prompt="Offline"))
                    saved = rpc("tasks.archive", dict(**target, expected_revision="1",
                                                       archived=True, operation_id=operation))["task"]
                    assert saved["archived"] and saved["revision"] == "2"
                    original = book.read_bytes()
                card = rpc("tasks.get", target)["task"]
                receipt = rpc("operations.get", dict(project_id=project, operation_id=operation))["task"]
                assert card["archived"] and card["revision"] == receipt["revision"] == "2"
                if stage == 1:
                    assert receipt["archived"] is False  # Known 3fa8363 projection defect
                else:
                    assert receipt == saved
                close_gui()
                hub("--stop-idle-service")
                until(lambda: gone(pid), "archive owner exit")
                assert book.read_bytes() == original
                print(stage, "archive task", card["archived"], "receipt", receipt["archived"])
            return
        if case == "hidden-stop":
            import uuid
            rpc, project = write_session(root, home)
            rpc("tasks.create", dict(project_id=project, operation_id=str(uuid.uuid4()),
                                     title="Private", prompt="Offline"))
            params = dict(project_id=project, task_id="1", expected_revision="1")
            plan = rpc("tasks.preview", params)
            rpc("tasks.start", dict(**params, operation_id=str(uuid.uuid4()),
                                    preview_id=plan["preview_id"], rules_revision=plan["rules_revision"]))
            until(lambda: rpc("events.subscribe", dict(project_id=project))["pending"], "permission")
            time.sleep(.8)
            click(432, 96)  # Stop service
            click(585, 184)  # Cancel
            assert not gone(pid) and attempt()["state"] == "running"
            click(432, 96)
            repo = home / "repo"
            saved = home / "original"
            repo.rename(saved)
            sp.run(["git", "init", "-q", "--template=", repo], env=env, check=True)
            time.sleep(1)
            click(432, 96)
            click(466, 140)  # Old empty confirmation would finish the owner.
            time.sleep(.8)
            assert not gone(pid) and attempt()["state"] == "running"
            close_gui()
            refused = sp.run([binary, "--stop-idle-service"], env=env, cwd=home,
                             capture_output=True, timeout=10)
            assert refused.returncode != 0 and not gone(pid) and attempt()["state"] == "running"
            repo.rename(home / "other")
            saved.rename(repo)
            open_gui()
            click(432, 96)
            click(466, 184)
            until(lambda: gone(pid), "confirmed shutdown")
            assert attempt()["state"] == "interrupted"
            print("hidden-stop cancellation, hidden attempt, GUI close, idle refusal and explicit shutdown passed")
            return
        if case == "scope":
            import uuid
            rpc, project = write_session(root, home)
            op = str(uuid.uuid4())
            rpc("tasks.create", dict(project_id=project, operation_id=op,
                                     title="Private", prompt="Secret"))
            original = book.read_bytes()
            repo = home / "repo"
            saved = home / "original"
            repo.rename(saved)
            sp.run(["git", "init", "-q", "--template=", repo], env=env, check=True)
            for restart in (False, True):
                if restart:
                    close_gui()
                    hub("--stop-idle-service")
                    pid = owner()
                    open_gui()
                rpc, other = write_session(root, home)
                assert other != project
                for method in ("tasks.list", "events.subscribe"):
                    view = rpc(method, dict(project_id=other))
                    assert not view["tasks"] and "Private" not in str(view), view
                assert book.read_bytes() == original
            repo.rename(home / "replacement")
            saved.rename(repo)
            rpc, restored = write_session(root, home)
            receipt = rpc("operations.get", dict(project_id=restored, operation_id=op))
            assert receipt["task"]["title"] == "Private"
            assert book.read_bytes() == original
            print("scope replacement hidden live and after restart, original receipt restored")
            close_gui()
            return
        if case in ("swap-committed", "swap-started", "swap-check"):
            import shutil
            checking = case == "swap-check"
            start = lose_ack(root, home, "started" if checking else "committed")
            repo = home / "repo"
            saved = home / "original"
            late = case != "swap-committed"
            if checking:
                (home / "release").touch()
                until(lambda: (home / "checking").exists(), "workflow in A")
            elif late:
                (home / "launch").touch()
                until(lambda: (home / "started").exists(), "CLI running in A")
            repo.rename(saved)
            shutil.copytree(saved, repo)
            (repo / "sample.txt").write_bytes(b"before\n")
            (repo / "foreign.txt").write_text("only-project-B\n")
            if not late:
                (home / "launch").touch()
            (home / ("check-release" if checking else "release")).touch()
            until(lambda: attempt()["state"] != "running", "lost physical project")
            print(case, attempt()["state"], invocations(), "foreign diff",
                  "only-project-B" in str(attempt()), "B", (repo / "sample.txt").read_text().strip())
            assert (repo / "sample.txt").read_bytes() == b"before\n"
            assert "only-project-B" not in str(attempt())
            assert not (repo / "check-output").exists()
            if checking:
                assert (saved / "check-output").exists()
            assert attempt()["state"] == "interrupted"
            assert invocations() == (["implement"] if late else [])
            close_gui()
            hub("--stop-idle-service")
            repo.rename(home / "replacement")
            saved.rename(repo)
            pid = owner()
            open_gui()
            rpc, project = write_session(root, home)
            start["project_id"] = project
            receipt = rpc("operations.get", dict(project_id=project, operation_id=start["operation_id"]))
            assert rpc("tasks.start", start) == receipt
            assert receipt["active"]["run"] == 1 and attempt()["state"] == "interrupted"
            assert invocations() == (["implement"] if late else [])
            close_gui()
            return
        if case == "before-cli":
            start = lose_ack(root, home)
            assert attempt()["state"] == "running" and not invocations()
            original = attempt()
            old = pid
            os.kill(old, signal.SIGKILL)
            until(lambda: gone(old), "owner exit")
            pid = owner()
            assert old != pid
            gui.kill()
            gui.wait(timeout=5)
            open_gui()
            assert attempt()["state"] == "interrupted" and not attempt()["result"]
            recovered = book.read_bytes()
            rpc, project = write_session(root, home)
            assert start["project_id"] != project
            start["project_id"] = project
            lookup = dict(project_id=project, operation_id=start["operation_id"])
            receipt = rpc("operations.get", lookup)
            assert receipt["active"]["run"] == original["id"] == 1
            assert rpc("tasks.start", start) == receipt
            (home / "launch").touch()
            time.sleep(.5)
            assert not invocations() and not (home / "started").exists()
            assert book.read_bytes() == recovered
            assert (home / "repo/sample.txt").read_bytes() == b"before\n"
            print("before-cli interrupted once, receipt restored, no execution after replay")
            close_gui()
            return
        click(70, 137)
        x("type", "Work")
        click(250, 137)
        x("type", "offline")
        click(438, 139)
        until(lambda: book.exists() and json.loads(book.read_bytes())["tasks"], "create")
        time.sleep(.65)
        if mode == "team":
            def error_pixels():
                # Dashboard renders the owner's refusal in error_fg_color
                # between the heading and the draft fields (Xvfb BGRX).
                pixels = (root / "Xvfb_screen0").read_bytes()[-1200 * 900 * 4:]
                row = pixels[108*4800:155*4800]
                return sum(r > 140 and r > g + 55 and r > b + 40
                           for b, g, r in zip(row[::4], row[1::4], row[2::4]))
            before = error_pixels()
            saved = task()
        click(402 if crash else 302, 183)
        started = home / "started"
        if mode == "team":
            # A multi-role launch needs multiple writable copies. The owner
            # must refuse before claim, even with working single-copy isolation.
            def untouched():
                draft = task()
                assert draft == saved
                assert draft["isolated"] and not draft["runs"] and not draft.get("queue")
                assert not invocations() and not started.exists() and not (home / "planned").exists()
                assert (home / "repo/sample.txt").read_bytes() == b"before\n"
            until(lambda: error_pixels() > before + 50, "visible refusal of isolated team")
            untouched()
            close_gui()
            open_gui()
            assert owner() == pid
            untouched()
            print("team isolated refused, draft unchanged after GUI reopen")
            return
        until(lambda: started.exists() and started.stat().st_size, "external CLI")
        child, folder = started.read_text().strip().split(" ", 1)
        child = int(child)
        assert int(Path(f"/proc/{child}/stat").read_text().split()[3]) == pid
        assert attempt()["state"] == "running" and not task().get("queue")
        assert invocations() == ["implement"]
        original = attempt()
        assert original["id"] == 1
        if case == "cancel":
            time.sleep(.8)
            click(286, 139)
            until(lambda: attempt()["state"] == "interrupted", "Desktop cancellation")
            until(lambda: gone(child), "cancelled writer")
            (home / "release").touch(exist_ok=False)
            assert Path(folder, "sample.txt").read_bytes() == b"before\n"
            assert not (home / "finished").exists() and owner() == pid
            assert invocations() == ["implement"]
            close_gui()
            print("cancel: writer stopped, same owner, one interrupted attempt")
            return
        if crash:
            sample = Path(folder, "sample.txt")
            checking = mode in ("check", "timeout-check")
            writers = [child]
            assert (home / f"invocation-implement-{child}").exists()
            if checking:
                (home / "release").touch(exist_ok=False)
            if mode != "run":
                marker = home / ("checking" if checking else "worker")
                until(lambda: marker.exists() and marker.stat().st_size, marker.name)
                worker, cwd = marker.read_text().strip().split(" ", 1)
                assert cwd == folder
                worker = int(worker)
                def parent(node):
                    return int(Path(f"/proc/{node}/stat").read_text().rsplit(")", 1)[1].split()[1])
                group = parent(worker)
                nested = mode.startswith("timeout")
                leader = parent(group) if nested else group
                if checking:
                    assert parent(leader) == pid
                else:
                    assert leader == child
                writers = [leader, group, worker] if nested else [leader, worker]
                assert os.getpgid(worker) == group == os.getpgid(group)
                assert os.getpgid(leader) == leader and (group != leader) == nested
                assert all(os.getsid(node) == leader for node in writers)
                assert os.getsid(pid) != leader
            poll = select.poll()
            handles = [os.pidfd_open(writer) for writer in writers]
            for handle in handles:
                poll.register(handle, select.POLLIN)
            assert not poll.poll(0)
            directory = os.open(book.parent, os.O_DIRECTORY)
            try:
                fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                raise AssertionError("missing foreground lease")
            finally:
                os.close(directory)
            before = sample.read_bytes()
            assert before == (b"after\n" if checking else b"before\n")
            assert attempt()["state"] == "running"
            print(case, "owner", pid, "writers (pid, pgid, sid)",
                  [(node, os.getpgid(node), os.getsid(node)) for node in writers])
            revision = task()["revision"]
            previous_pid = pid
            if cancel:
                time.sleep(.8)
                x("mousemove", 286, 364 if checking else 139, "click", 1)
                until(lambda: attempt()["state"] == "interrupted", "Desktop cancellation")
            else:
                os.kill(pid, signal.SIGKILL)
                until(lambda: gone(pid), "owner exit")
                pid = owner()
            exited = {fd for fd, _ in poll.poll(0)}
            intact = sample.read_bytes() == before
            (home / ("check-release" if checking else "release")).touch(exist_ok=False)
            print("exited at cancellation" if cancel else "exited at recovery", len(exited), "of", len(handles))
            until(lambda: all(gone(writer) for writer in writers), "old writers after release")
            for handle in handles:
                os.close(handle)
            if cancel:
                assert owner() == previous_pid
            else:
                assert pid != previous_pid and task()["revision"] == revision + 1
            assert attempt()["started_at"] == original["started_at"]
            assert attempt()["state"] == "interrupted"
            assert cancel or attempt()["diagnostic"]
            assert not attempt()["result"]
            if cancel and checking:
                report_data = attempt()["workflow_report"]
                [check] = report_data["checks"]
                assert not check["passed"] and not report_data["review"]
            else:
                assert not attempt().get("workflow_report")
            recovered = book.read_bytes()
            assert intact and sample.read_bytes() == before
            assert not sample.with_name("check-output").exists()
            assert exited == set(handles) and owner() == pid
            close_gui()
            hub("--stop-idle-service")
            pid = owner()
            open_gui()
            assert (home / "finished").exists() == checking
            assert not (home / "reviewed").exists() and not sample.with_name("check-output").exists()
            assert sample.read_bytes() == before
            assert book.read_bytes() == recovered and not task().get("queue")
            assert invocations() == ["implement"] and outside.read_bytes() == b"untouched"
            print(case, "no writer, interrupted once, identical book after second cold start")
            return

        time.sleep(.75)
        close_gui()
        assert owner() == pid and not gone(child)
        assert not (home / "finished").exists()
        open_gui()
        assert not gone(child) and attempt()["state"] == "running"
        if case == "permission":
            assert not (home / "allowed").exists()
            click(438, 139)
            until(lambda: (home / "allowed").exists(), "restored permission")
        close_gui()
        (home / "release").touch(exist_ok=False)
        until(lambda: attempt()["state"] != "running", "run completion without GUI")
        final = attempt()
        assert final["state"] == "completed", final
        assert (final["id"], final["started_at"]) == (original["id"], original["started_at"])
        assert (home / "finished").exists() and (home / "reviewed").exists()
        assert gone(child) and Path(folder, "sample.txt").read_text() == "after\n"
        assert final["activity"] and "sample.txt" in final["diff"]
        def stages(run):
            return [step.get("label") for step in run.get("activity", []) if "label" in step]
        assert stages(final)[:len(stages(original))] == stages(original)
        assert invocations() == ["implement", "review"]
        assert outside.read_bytes() == b"untouched"
        assert sp.check_output(["git", "diff", "--name-only"], cwd=folder, env=env) == b"sample.txt\n"
        assert "-before\n+after" in final["attempt_diff"]
        flow = final["workflow_report"]
        [check] = flow["checks"]
        assert check["passed"] and "after" in check["output"]
        assert "fixture review passed" == flow["review"]
        open_gui()
        first = report()
        assert sum(v > 130 for v in first[::4]) > 1200
        close_gui()
        open_gui()
        assert first == report() and final == attempt() and owner() == pid
        print(case, "one attempt, history, check, review and diff restored")
    finally:
        if gui and gui.poll() is None:
            gui.terminate()
            gui.wait(timeout=4)
        if not gone(pid):
            failing = sys.exc_info()[0] is not None
            try:
                hub("--stop-idle-service")
            except sp.SubprocessError:
                if not gone(pid):
                    os.kill(pid, signal.SIGKILL)
                if not failing:
                    raise


def isolated(case, scenario_runner=run, height=900):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        r, w = os.pipe()
        server = sp.Popen(["Xvfb", "-noreset", "-displayfd", str(w), "-nolisten", "tcp", "-screen", "0",
                           f"1200x{height}x24", "-fbdir", temp], pass_fds=(w,))
        os.close(w)
        try:
            with os.fdopen(r) as display:
                number = display.readline().strip()
            assert number.isdecimal()
            os.environ["DISPLAY"] = ":" + number
            scenario_runner(root, case)
        except Exception:
            path = root / "fixture/data/agent-hub/topics.tasks.json"
            if path.exists():
                print(path.read_text()[:4000], file=sys.stderr)
            raise
        finally:
            server.terminate()
            server.wait(timeout=4)


if __name__ == "__main__":
    for scenario in sys.argv[2:]:
        isolated(scenario)
