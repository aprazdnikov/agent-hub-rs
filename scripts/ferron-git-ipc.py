"""Private Linux Git IPC acceptance. Local files and private Xvfb only."""
import shutil
import hashlib
import socket
import importlib.util
import json
import os
from pathlib import Path
import select
import signal
import subprocess as sp
import sys
import time
import uuid

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("owner", Path(__file__).with_name("ferron-owner-tests.py"))
owner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(owner)


def uid():
    return str(uuid.uuid4())


def run(root, case):
    home = root / "fixture"
    repo = home / "repo"
    remote = root / "origin.git"
    owner.fixture.prepare(home, "run")
    env = owner.fixture.environment(home, "run")
    del env["AGENT_HUB_FIXTURE"]
    (home / "git-stand").touch()
    book = home / "data/agent-hub/topics.tasks.json"

    def git(*args):
        return sp.check_output(["git", *args], cwd=repo, env=env, text=True, timeout=6).strip()

    git("branch", "-M", "main")
    git("clone", "--bare", "-q", ".", remote)
    git("remote", "add", "origin", remote)
    git("fetch", "-q", "origin")
    head = git("rev-parse", "HEAD")
    gui = pid = None

    def start():
        nonlocal gui, pid
        pid = int(sp.check_output([owner.binary, "--start-service"], cwd=home, env=env, timeout=10))
        gui = sp.Popen([owner.binary], cwd=home, env=env)
        owner.until(lambda: sp.run(["xdotool", "search", "--onlyvisible", "--name", f"isolated {pid}$"],
                                   capture_output=True).returncode == 0, "desktop")
        # After restart four cards and the interaction grant can clip the
        # lower button edge. Keep both edges visible for owner.approve.
        window, = owner.x("search", "--onlyvisible", "--name", f"isolated {pid}$").splitlines()
        owner.x("windowsize", "--sync", window.decode(), 1100, 850)
        time.sleep(.6)

    def stop():
        if gui and gui.poll() is None:
            gui.terminate()
            gui.wait(timeout=5)
        if pid and not owner.gone(pid):
            os.kill(pid, signal.SIGKILL)
            owner.until(lambda: owner.gone(pid), "owner exit")

    def query(task=1):
        row = json.loads(book.read_bytes())["tasks"][task-1]
        assert not row.get("runs")
        return dict(project_id=project, task_id=str(task), expected_revision=str(row["revision"]),
                    rules_revision="1", branch=f"review/task-{task}")

    def cards(state, task=1):
        scope = dict(project_id=project)
        view = rpc("events.subscribe", scope)
        assert not view["active"], view
        for card in view["tasks"]:
            args = dict(scope, task_id=card["task_id"])
            assert rpc("tasks.get", args)["task"] == card
            actions = card["allowed_actions"]
            assert not set(actions).difference({"git.preview", "tasks.archive"}), card
            if state == "Preparing":
                assert not actions
            else:
                assert "git.preview" in actions
                query_args = dict(args, expected_revision=card["revision"])
                rpc("tasks.preview", dict(query_args, action="start"), expected="unsupported")
                rpc("tasks.edit", dict(query_args, prompt="no", operation_id=uid()), expected="unsupported")
        print(state, task, "cards", view["tasks"])

    def prepare(task=1):
        q = query(task)
        view = rpc("git.preview", q)
        assert view["allowed_actions"] == ["git.prepare"], view
        return dict(q, preview_id=view["preview_id"], expected_sha=view["base"]["cached_sha"],
                    confirmed=True, operation_id=uid())

    def lookup(q):
        return dict(project_id=project, operation_id=q["operation_id"])

    def result(q):
        def terminal():
            status = rpc("git.status", lookup(q))
            return status if status["state"] != "Preparing" else None
        status = owner.until(terminal, "git.status")
        print(status)
        return status

    try:
        start()
        typed = Path(sys.argv[2]).resolve()
        socket_root = str(home)
        if case == "typed-create":
            with sp.Popen([typed, socket_root, "create", uid(), uid(), uid()], env=env,
                          stdout=sp.PIPE, text=True) as proc:
                assert select.select([proc.stdout], [], [], 10)[0]
                assert proc.stdout.readline().strip() == "pending"
                owner.approve(root)
                output, _ = proc.communicate(timeout=15)
                assert proc.returncode == 0 and output.splitlines() == ["3 1", "4 2"], output
                print("typed create, lookup and replay OK")
            return
        if case == "policy":
            for changes in [dict(isolate_new_tasks=True), dict(enabled=True, text="approved"),
                            dict(workflow=dict(command="cargo test")),
                            dict(git=dict(remote="origin", base="other"))]:
                stop()
                data = json.loads(book.read_bytes())
                data["project_rules"][0]["rules"] = dict(
                    revision=2, enabled=False, text="", git=dict(remote="origin", base="main")) | changes
                book.write_text(json.dumps(data))
                start()
                rpc, project = owner.write_session(root, home, git=True, prepared=True)
                before = book.read_bytes()
                for mode in ("shared", "isolated"):
                    cmd = dict(project_id=project, operation_id=uid(), prompt="Test", title="Policy",
                               git_mode=mode, rules_revision="2")
                    rpc("tasks.create", dict(cmd, rules_revision="1"), expected="stale_rules")
                    rpc("tasks.create", cmd, expected="unsupported")
                    rpc("operations.get", lookup(cmd), expected="outcome_unknown")
                    rpc("events.subscribe", dict(project_id=project))
                assert before == book.read_bytes()
                print("unsupported before commit", changes)
            return
        if case == "rights":
            rpc, project = owner.write_session(root, home, confirm=True, prepared=True)
            rpc("tasks.create", dict(project_id=project, operation_id=uid(), git_mode="shared",
                                     rules_revision="1", prompt="Test", title="Test"), expected="access_denied")
            rpc("git.preview", query(), expected="access_denied")
            assert all("git.preview" not in t["allowed_actions"]
                       for t in rpc("events.subscribe", dict(project_id=project))["tasks"])
            assert len(json.loads(book.read_bytes())["tasks"]) == 2
            print("rights OK")
            return
        held = ("slot", "inherited", "rule13", "rule14", "rule15", "source", "revoked")
        if case in ("create", "start", "queue", "replace", "reject", "busy", *held):
            rpc, project = owner.write_session(root, home, git=True, decisions=case in ("replace","start","queue"), prepared=True)
            scope = dict(project_id=project)
            rpc("tasks.create", dict(**scope, operation_id=uid(), git_mode="shared", prompt="Test", title="Test"), expected="unsupported")
            ids = []
            for mode in ("shared", "isolated"):
                create = dict(**scope, operation_id=uid(), title="From IDE", prompt="Test", git_mode=mode, rules_revision="1")
                if case == "create":
                    rpc("tasks.create", create, drop=lambda: owner.until(
                        lambda: create["operation_id"] in book.read_text(), "create committed"))
                    stop()
                    start()
                    rpc, project = owner.write_session(root, home, git=True, prepared=True)
                    scope.update(project_id=project)
                    create.update(scope)
                    saved = rpc("operations.get", lookup(create))
                    assert saved["task"]["revision"] == ("1" if mode == "shared" else "2")
                else:
                    saved = rpc("tasks.create", create)
                print("created", mode, saved)
                assert rpc("tasks.create", create) == saved
                rpc("tasks.create", dict(create, rules_revision="2"), expected="operation_conflict")
                rpc("tasks.create", dict(create, git_mode="isolated" if mode == "shared" else "shared"), expected="operation_conflict")
                ids.append(int(saved["task"]["task_id"]))
            assert ids == [3, 4]
            if case == "create":
                print("create loss, lookup and restart OK")
                return
            method = "queue.enqueue" if case in ("queue", *held) else "tasks.start"
            with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
                receiver.bind(str(home / "git-input.sock"))
                receiver.settimeout(10)
                for task, mode in zip(ids, ("shared", "isolated")):
                    if mode == "isolated":
                        (repo / "sample.txt").write_text("IDE disk\n")
                    def primary():
                        return git("rev-parse", "HEAD"), git("branch", "--show-current"), git("write-tree"), (repo / "sample.txt").read_text()

                    before = primary()
                    initial = query(task)
                    initial.pop("branch")
                    draft = owner.confirmation_query(rpc, home, initial)
                    draft["target"].update(mode=mode, base="prepared")
                    rpc("tasks.preview", draft, expected="unsupported")
                    prep = prepare(task)
                    rpc("git.prepare", prep)
                    assert result(prep)["state"] == "Ready"
                    time.sleep(.4)
                    args = query(task)
                    branch = args.pop("branch")
                    text = "unsaved буфер\n"
                    source = dict(kind="file", path="sample.txt", text=text, unsaved=True,
                                  sha256=hashlib.sha256(text.encode()).hexdigest())
                    q = owner.confirmation_query(rpc, home, args)
                    examples = Path(__file__).resolve().parents[1] / "protocol/ferron/git-1.5/shared.jsonl"
                    sources = json.loads(examples.read_text().splitlines()[2])["params"]["sources"]
                    sources[0] = source
                    build = dict(sources[-1], text="build failed", command="touch should-not-exist",
                                 sha256=hashlib.sha256(b"build failed").hexdigest())
                    q.update(sources=[*sources, build], confirm_method=method)
                    q["target"].update(mode=mode, base="prepared")
                    plan = rpc("tasks.preview", q)
                    ctx = plan["context"]
                    target = ctx["target"]
                    cwd = Path(target["actual_root"])
                    assert target["branch"] == branch and target["sha"] == head
                    assert (cwd == repo) == (mode == "shared")
                    print("preview", target, ctx["warnings"])
                    assert "unsaved_context" in ctx["warnings"] and text.rstrip() in plan["prompt"]
                    assert ctx["sources"][0]["disk"] == "differs"
                    if mode == "isolated":
                        assert (cwd / "sample.txt").read_bytes() != (repo / "sample.txt").read_bytes()
                    if mode == "isolated" and case == "reject":
                        saved = cwd.with_name("saved")
                        cwd.rename(saved)
                        shutil.copytree(saved, cwd, symlinks=True)
                        rejected = owner.confirmation_body(q, plan)
                        rpc(method, rejected, expected="stale_result")
                        rpc("operations.get", lookup(rejected), expected="outcome_unknown")
                        shutil.rmtree(cwd)
                        saved.rename(cwd)
                        plan = rpc("tasks.preview", q)
                    command = owner.confirmation_body(q, plan)
                    if case == "busy":
                        rpc.last_event = None
                        rpc(method, command)
                        receiver.recv(65536)

                        def check_cards(busy):
                            def changed():
                                rpc("tasks.list", scope)
                                event = rpc.last_event
                                return event if event and bool(event["active"]) == busy else None
                            event = owner.until(changed, "shared activity")
                            view = rpc("events.subscribe", scope)
                            for number in (1, 2):
                                card = rpc("tasks.get", dict(scope, task_id=str(number)))["task"]
                                for snapshot in (event, view):
                                    assert card == next(t for t in snapshot["tasks"] if t["task_id"] == str(number))
                                blocked = number == 1 and busy
                                assert ("git.preview" in card["allowed_actions"]) != blocked, card
                                rpc("git.preview", query(number), expected="unsupported" if blocked else None)
                            return view

                        active, = check_cards(True)["active"]
                        rpc("tasks.stop", dict(scope, operation_id=uid(), task_id=str(task), expected_revision=str(json.loads(book.read_bytes())["tasks"][task-1]["revision"]), run_token=active["run_token"]))
                        check_cards(False)
                        print("shared busy and release OK")
                        return
                    if case == "reject":
                        git("-C", cwd, "switch", "-qc", f"changed-{task}")
                        rpc(method, command, expected="stale_result")
                        rpc("operations.get", lookup(command), expected="outcome_unknown")
                        query(task)
                        continue
                    hold = home / "hold-slot"
                    if case in held:
                        hold.touch()
                        receipt = rpc(method, command)
                        print("accepted", receipt)
                        assert rpc(method, command) == receipt
                        assert "unsaved буфер" not in book.read_text()
                        if directory := os.getenv("H043_SNAPSHOT_DIR"):
                            (Path(directory) / f"queue-{mode}.json").write_bytes(book.read_bytes())
                        if case == "slot":
                            git("-C", cwd, "-c", "user.name=Stand", "-c", "user.email=stand@example.invalid", "commit", "-q", "--allow-empty", "-m", "external")
                        elif case == "source":
                            (repo / "sample.txt").write_text("external")
                        elif case == "revoked":
                            rpc("access.revoke", dict(project_id=project, operation_id=uid(), binding_id=rpc.binding))
                            rpc, project = owner.write_session(root, home, git=True, prepared=True)
                        else:
                            stop()
                            if case.startswith("rule"):
                                state = json.loads(book.read_bytes())
                                state["project_rules"][0]["rules"].update(enabled=True, text="external", revision=2)
                                book.write_text(json.dumps(state))
                            start()
                            rpc, project = owner.write_session(root, home, confirm=True, git=case != "rule13",
                                                               prepared=case in ("rule15", "inherited"))
                            if case == "inherited":
                                command.update(project_id=project)
                                assert rpc(method, command) == dict(receipt, project_id=project)
                        hold.unlink()

                        def paused():
                            rows = rpc("queue.list", dict(project_id=project))["queue"]
                            return next((row for row in rows if row["state"] == "paused"), None)

                        row = owner.until(paused, "stale queue")
                        print(case, mode, row)
                        assert row["reason"] == ("access_denied" if case == "revoked" else "stale_result")
                        query(task)
                        remove = dict(project_id=project, operation_id=uid(), task_id=str(task),
                                      expected_revision=query(task)["expected_revision"])
                        view = rpc("events.subscribe", dict(project_id=project))
                        card = rpc("tasks.get", dict(project_id=project, task_id=str(task)))["task"]
                        assert not any(a["task_id"] == str(task) for a in view["results"])
                        assert not rpc("tasks.get", dict(project_id=project, task_id=str(task))).get("attempts")
                        assert card in view["tasks"] and "queue.dequeue" in card["allowed_actions"], card
                        rpc("queue.dequeue", dict(remove, expected_revision="1"), expected="stale_revision")
                        rpc("events.subscribe", dict(project_id=project))
                        assert rpc("queue.dequeue", remove) == rpc("queue.dequeue", remove)
                        if case.startswith("rule") or case == "source":
                            break
                        continue
                    peer, peer_id = owner.write_session(root, home, git=True, binding=rpc.binding, prepared=True)
                    peer("events.subscribe", dict(project_id=peer_id))
                    assert peer_id == project
                    scope = dict(project_id=project)
                    detail = dict(scope, task_id=str(task))
                    cancelled = None
                    if case == "replace":
                        hold.touch()
                        draft = dict(q, confirm_method="queue.enqueue")
                        first = owner.confirmation_body(draft, rpc("tasks.preview", draft))
                        cancelled = rpc("queue.enqueue", first)
                        assert cancelled["active"] is None
                        peer("queue.dequeue", dict(detail, operation_id=uid(),
                                                   expected_revision=query(task)["expected_revision"]))
                        hold.unlink()
                        assert not peer("tasks.get", detail).get("attempts")
                        q.update(expected_revision=query(task)["expected_revision"])
                        plan = peer("tasks.preview", q)
                        command = owner.confirmation_body(q, plan)
                        rpc, peer = peer, rpc
                    observed = []
                    rpc(method, command, drop=lambda: observed.append(json.loads(receiver.recv(65536))))
                    trace, = observed
                    print(method, mode, trace)
                    assert all(item["text"].splitlines()[0] in trace["prompt"] for item in q["sources"])
                    assert not (cwd / "should-not-exist").exists()
                    assert trace == dict(cwd=str(cwd), branch=branch, sha=head, prompt=plan["prompt"])
                    def origin(client, state, event=False):
                        attempts = client("tasks.get", dict(project_id=project, task_id=str(task))).get("attempts", [])
                        if not attempts or attempts[0]["state"] != state:
                            return False
                        view = client.last_event if event else client("events.subscribe", dict(project_id=project))
                        if not view or attempts != [a for a in view["results"] if a["task_id"] == str(task)]:
                            return False
                        attempt, = attempts
                        assert attempt["operation_id"] == command["operation_id"] and attempt["run"] == 1
                        assert "run_token" not in attempt
                        if cancelled:
                            assert attempt["operation_id"] != cancelled["operation_id"]
                        return True
                    owner.until(lambda: origin(peer, "running", True), "running event")
                    admitted = peer("operations.get", lookup(command))
                    if method == "queue.enqueue":
                        assert admitted["active"] is None
                    request = owner.until(lambda: next(iter(peer("approvals.list", scope)["pending"]), None), "approval")
                    peer("approvals.respond", dict(detail, operation_id=uid(), run_token=request["run_token"],
                         request_id=request["request_id"], expected_revision=request["revision"], allow=True))
                    owner.until(lambda: origin(peer, "completed", True), "completed event")
                    assert origin(peer, "completed")
                    assert peer("operations.get", lookup(command)) == admitted
                    if directory := os.getenv("H043_SNAPSHOT_DIR"):
                        (Path(directory) / f"{case}-{mode}.json").write_bytes(book.read_bytes())
                    stop()
                    start()
                    with sp.Popen([typed, socket_root, "origin", str(task), uid(), command["operation_id"]],
                                  env=env, stdout=sp.PIPE, text=True) as proc:
                        assert proc.stdout.readline().strip() == "pending"
                        owner.approve(root)
                        output, _ = proc.communicate(timeout=15)
                        assert proc.returncode == 0 and output.strip() == "typed origin OK", output
                        print(output.strip())
                    stop()
                    start()
                    rpc, project = owner.write_session(root, home, git=True, decisions=case in ("replace","start","queue"), prepared=True)
                    assert origin(rpc, "completed")
                    rpc("tasks.get", dict(detail, project_id=uid()), expected="wrong_project")
                    rpc("events.subscribe", dict(project_id=project))
                    receipt = rpc("operations.get", lookup(command))
                    assert receipt == dict(admitted, project_id=project)
                    if cancelled:
                        assert rpc("operations.get", lookup(cancelled)) == dict(cancelled, project_id=project)
                        print("cancelled A", cancelled["operation_id"], "completed B", command["operation_id"])
                    assert rpc(method, dict(command, project_id=project)) == receipt
                    rpc(method, dict(command, project_id=project, snapshot_sha256="0"*64), expected="operation_conflict")
                    print("lost ack + restart, attempts=1", mode, "primary", before, primary())
                    if mode == "isolated":
                        assert before == primary()
                    assert len(json.loads(book.read_bytes())["tasks"][task-1]["runs"]) == 1
                assert not select.select([receiver], [], [], .4)[0]
                if case == "replace":
                    rpc("access.revoke", dict(project_id=project, operation_id=uid(), binding_id=rpc.binding))
                    try:
                        rpc("tasks.get", dict(project_id=project, task_id=str(task)), expected="access_denied")
                    except (EOFError, ConnectionError):
                        pass
                    stop()
                    state = json.loads(book.read_bytes())
                    state["operations"] = [e for e in state["operations"] if not e["key"]["id"].startswith("run:")]
                    book.write_text(json.dumps(state))
                    start()
                    rpc, project = owner.write_session(root, home, git=True, prepared=True)
                    legacy = rpc("events.subscribe", dict(project_id=project))["results"]
                    assert len(legacy) == 2 and all("operation_id" not in a for a in legacy)
                    print("revoked and legacy unlinked OK")
            print(case, "OK")
            return
        if case == "typed":
            before = (head, git("write-tree"), (repo / "sample.txt").read_bytes())
            with sp.Popen([typed, socket_root, uid(), uid(), uid()], env=env, stdin=sp.PIPE,
                          stdout=sp.PIPE, text=True) as proc:
                assert select.select([proc.stdout], [], [], 10)[0]
                assert proc.stdout.readline().strip() == "pending"
                owner.approve(root)
                assert select.select([proc.stdout], [], [], 10)[0]
                view = json.loads(proc.stdout.readline())
                assert view["head"] == head and view["mode"] == "isolated"
                remote.rename(root / "hidden")
                proc.stdin.write("prepare\n")
                proc.stdin.flush()
                assert select.select([proc.stdout], [], [], 12)[0]
                assert proc.stdout.readline().strip() == "failed"
                (root / "hidden").rename(remote)
                proc.stdin.write("preview\n")
                proc.stdin.flush()
                assert select.select([proc.stdout], [], [], 12)[0]
                view = json.loads(proc.stdout.readline())
                output, _ = proc.communicate("prepare\n", timeout=15)
                print(output)
                assert proc.returncode == 0
            assert git("-C", view["execution_dir"], "rev-parse", "HEAD") == head
            assert before == (git("rev-parse", "HEAD"), git("write-tree"), (repo / "sample.txt").read_bytes())
            assert git("branch", "--show-current") == "main"
            assert not json.loads(book.read_bytes())["tasks"][1].get("runs")
            return
        rpc, project = owner.write_session(root, home, git=True, prepared=case == "reserve15", subscribe=False)
        assert "git.preview" not in rpc("tasks.get", dict(project_id=project, task_id="1"))["task"]["allowed_actions"]
        rpc("git.preview", query(), expected="unavailable")
        cards("Draft")
        rpc("events.subscribe", dict(project_id=project))
        rpc("git.preview", dict(query(), project_id=uid()), expected="wrong_project")
        rpc("git.preview", dict(query(), rules_revision="2"), expected="stale_rules")
        rpc("git.preview", dict(query(), expected_revision="8"), expected="stale_revision")
        git("symbolic-ref", "HEAD", "refs/heads/unborn")
        assert rpc("git.preview", query(), expected="unavailable")["reason"] == "missing_head"
        git("symbolic-ref", "HEAD", "refs/heads/main")
        git("update-ref", "-d", "refs/remotes/origin/main")
        assert rpc("git.preview", query(), expected="unavailable")["reason"] == "missing_base"
        git("fetch", "-q", "origin")
        git("branch", "collision")
        rpc("git.preview", dict(query(), branch="collision"), expected="stale_result")
        (repo / "dirty").touch()
        assert not rpc("git.preview", query())["allowed_actions"]
        (repo / "dirty").unlink()
        for task in (1, 2):
            q = prepare(task)
            rpc("git.prepare", dict(q, expected_sha="a"*40), expected="stale_result")
            rpc("git.prepare", q, expected="stale_result")
            rpc("git.status", lookup(q), expected="outcome_unknown")
        assert not (repo / ".agent-hub-worktrees").exists()
        print("scope, subscription, revisions, dirty, HEAD, base, conflict, one-use OK")
        a = prepare()
        remote.rename(root / "hidden")
        receipt = rpc("git.prepare", a)
        assert result(a)["reason"] == "fetch_failed"
        (root / "hidden").rename(remote)
        time.sleep(.4)
        cards("Failed")
        marker = root / "fetch"
        release = root / "release"
        delay = root / "delay"
        delay.write_text(f'''#!/bin/sh
echo fetch >>{marker}
for i in $(seq 1 200); do test -e {release} && break; sleep .05; done
exec git-upload-pack "$@"
''')
        delay.chmod(0o700)
        git("config", "remote.origin.uploadpack", delay)
        if case in ("reserve14", "reserve15"):
            peer, peer_id = owner.write_session(root, home, git=True, prepared=case == "reserve15",
                                                 binding=rpc.binding)
            assert peer_id == project
            scope = dict(project_id=project)
            target = dict(scope, task_id="2")

            def visible(snapshot):
                return next(t for t in snapshot["tasks"] if t["task_id"] == "2")

            def check_event(available):
                def changed():
                    current = rpc("tasks.get", target)["task"]
                    if rpc.last_event and current == visible(rpc.last_event):
                        return ("git.preview" in current["allowed_actions"]) == available
                    return False
                owner.until(changed, "isolated Git capability event")
                for client in (rpc, peer):
                    snapshot = client("events.subscribe", scope)
                    card = client("tasks.get", target)["task"]
                    assert card == visible(snapshot)
                    assert ("git.preview" in card["allowed_actions"]) == available

            for client in (rpc, peer):
                assert "git.preview" in visible(client("events.subscribe", scope))["allowed_actions"]
            prior = prepare(2)
            shared = query()
            preview = peer("git.preview", shared)
            command = dict(shared, confirmed=True, preview_id=preview["preview_id"],
                           expected_sha=preview["base"]["cached_sha"], operation_id=uid())
            rpc.last_event = None
            assert peer("git.prepare", command)["git_state"] == "Preparing"
            owner.until(marker.exists, "shared fetch")
            check_event(False)
            before = book.read_bytes()
            rpc("git.prepare", prior, expected="busy")
            for client in (rpc, peer):
                client("git.preview", query(2), expected="busy")
                client("git.prepare", dict(prior, operation_id=uid()), expected="stale_result")
            assert book.read_bytes() == before and marker.read_text().splitlines() == ["fetch"]
            assert rpc("git.status", lookup(command))["state"] == "Preparing"
            rpc.last_event = None
            release.touch()
            assert result(command)["state"] == "Ready"
            check_event(True)
            fresh = prepare(2)
            assert rpc("git.prepare", fresh)["git_state"] == "Preparing"
            assert result(fresh)["state"] == "Ready"
            assert marker.read_text().splitlines() == ["fetch", "fetch"]
            assert not any(t.get("runs") for t in json.loads(book.read_bytes())["tasks"])
            print(case, "busy without ticket, release event, fresh isolated Ready, two fetches, zero runs")
            return
        if case == "local":
            git("switch", "-qc", "feature")
            git("-c", "user.name=Test", "-c", "user.email=t@example.invalid",
                "commit", "--allow-empty", "-qm", "second")
            git("push", "-q", "origin", "HEAD:main")
            second = git("rev-parse", "HEAD")
            original = (git("write-tree"), (repo / "sample.txt").read_bytes())
            for late in (False, True):
                for before, after in ((second, None), (None, second), (second, head)):
                    def base(value):
                        if value:
                            git("update-ref", "refs/heads/main", value)
                        else:
                            git("update-ref", "-d", "refs/heads/main")
                    base(before)
                    q = prepare()
                    if late:
                        accepted = rpc("git.prepare", q)
                        owner.until(marker.exists, "upload-pack")
                    base(after)
                    if late:
                        release.touch()
                        assert result(q)["reason"] == "local_base_changed"
                        assert rpc("git.prepare", q) == accepted
                        assert marker.read_text().splitlines() == ["fetch"]
                        marker.unlink()
                        release.unlink()
                    else:
                        assert rpc("git.prepare", q, expected="stale_result")["reason"] == "local_base_changed"
                        rpc("git.prepare", q, expected="stale_result")
                        rpc("operations.get", lookup(q), expected="outcome_unknown")
                        assert not marker.exists()
                    assert git("branch", "--show-current") == "feature"
                    assert git("rev-parse", "HEAD") == second
                    assert git("for-each-ref", "--format=%(objectname)", "refs/heads/main") == (after or "")
                    assert not git("branch", "--list", q["branch"])
                    assert original == (git("write-tree"), (repo / "sample.txt").read_bytes())
            release.touch()
            q = prepare()
            rpc("git.prepare", q)
            assert result(q)["prepared_sha"] == second
            assert git("rev-parse", "main") == second
            print("local base deletion, appearance, rewind, before and during fetch, control OK")
            return
        if case == "races":
            original = (git("write-tree"), (repo / "sample.txt").read_bytes())
            for task in (1, 2):
                q = prepare(task)
                rpc("git.prepare", q)
                owner.until(marker.exists, "upload-pack")
                git("switch", "-q", "collision")
                release.touch()
                status = result(q)
                assert status["reason"] == "branch_changed"
                assert git("branch", "--show-current") == "collision"
                assert git("rev-parse", "main") == head
                assert not git("branch", "--list", q["branch"])
                assert not (repo / ".agent-hub-worktrees/2").exists()
                git("switch", "-q", "main")
                marker.unlink()
                release.unlink()
            git("config", "--unset", "remote.origin.uploadpack")
            q = prepare()
            fresh = git("-C", remote, "-c", "user.name=Test", "-c", "user.email=t@example.invalid",
                        "commit-tree", "HEAD^{tree}", "-p", head, "-m", "remote")
            git("-C", remote, "update-ref", "refs/heads/main", fresh)
            rpc("git.prepare", q)
            stale = result(q)
            assert stale["reason"] == "stale_base" and stale["fetched_sha"] == fresh
            assert git("rev-parse", "main") == head
            assert not git("branch", "--list", q["branch"])
            assert original == (git("write-tree"), (repo / "sample.txt").read_bytes())
            assert not any(t.get("runs") for t in json.loads(book.read_bytes())["tasks"])
            print("shared and isolated branch race, stale_base, unchanged index and files OK")
            return
        if case in ("early", "incomplete"):
            other, other_id = owner.write_session(root, home, git=True, binding=rpc.binding)
            other("events.subscribe", dict(project_id=other_id))
            q = prepare()
            rpc("git.prepare", q, drop="incomplete" if case == "incomplete" else True)
            rpc, project = other, other_id
            release.touch()
            time.sleep(.8)
            stop()
            start()
            rpc, project = owner.write_session(root, home, git=True)
            if marker.exists():
                assert case != "incomplete"
                assert rpc("operations.get", lookup(q))["git_state"] == "Preparing"
                assert len(marker.read_text().splitlines()) == 1
            else:
                rpc("operations.get", lookup(q), expected="outcome_unknown")
                assert query()["expected_revision"] == "3"
            print(case, "accepted", marker.exists(), "no automatic replay")
            return
        other = prepare(2)
        peer, peer_id = owner.write_session(root, home, git=True, binding=rpc.binding)
        peer("events.subscribe", dict(project_id=peer_id))
        rpc, peer = peer, rpc
        b = prepare()
        rpc("git.prepare", b, drop=lambda: owner.until(marker.exists, "accepted before loss"))
        owner.until(marker.exists, "fetch")
        rpc, project = peer, peer_id
        assert rpc("git.status", lookup(b))["state"] == "Preparing"
        cards("Preparing")
        rpc("git.prepare", other, expected="busy")
        assert rpc("git.status", lookup(a), expected="outcome_unknown")["reason"] == "result_evicted"
        assert rpc("operations.get", lookup(a)) == dict(receipt,project_id=project)
        assert rpc("git.prepare", b)["git_state"] == "Preparing"
        rpc("git.prepare", dict(b, branch="other"), expected="operation_conflict")
        release.touch()
        assert result(b)["prepared_sha"] == head
        assert git("branch", "--show-current") == b["branch"]
        assert git("rev-parse", "main") == head
        assert marker.read_text().splitlines() == ["fetch"]
        stop()
        start()
        old, old_id = owner.write_session(root, home, confirm=True)
        old("operations.get", dict(lookup(b), project_id=old_id), expected="access_denied")
        old("git.status", dict(lookup(b), project_id=old_id), expected="unsupported")
        limited, limited_id = owner.write_session(root, home, git=True, binding=old.binding)
        limited("events.subscribe", dict(project_id=limited_id))
        for method in ("git.status", "operations.get"):
            limited(method, dict(lookup(b), project_id=limited_id), expected="access_denied")
        limited("git.preview", dict(query(), project_id=limited_id), expected="access_denied")
        old("access.revoke", dict(project_id=old_id, operation_id=uid(), binding_id=old.binding))
        time.sleep(.5)
        rpc, project = owner.write_session(root, home, git=True)
        assert rpc("git.status", lookup(a), expected="outcome_unknown")["reason"] == "result_evicted"
        assert result(b)["state"] == "Ready"
        cards("Ready")
        for item in (a, b):
            assert rpc("git.prepare", dict(item, project_id=project)) == rpc("operations.get", lookup(item))
        assert marker.read_text().splitlines() == ["fetch"]
        print("A/B, loss, rebind, old writer, replay, conflict, restart OK")
        marker.unlink()
        release.unlink()
        c = prepare(2)
        rpc("git.prepare", c)
        owner.until(marker.exists, "fetch")
        stop()
        release.touch()
        start()
        rpc, project = owner.write_session(root, home, git=True)
        assert result(c)["state"] == "Interrupted"
        cards("Interrupted", 2)
        assert rpc("git.prepare", dict(c, project_id=project))["git_state"] == "Preparing"
        assert marker.read_text().splitlines() == ["fetch"]
        assert not (repo / ".agent-hub-worktrees/2").exists()
        rpc("access.revoke", dict(project_id=project, operation_id=uid(), binding_id=rpc.binding))
        rpc("git.status", lookup(b), expected="access_denied")
        rpc, project = owner.write_session(root, home, git=True)
        repo.rename(root / "saved")
        repo.mkdir()
        try:
            rpc("git.status", lookup(b), expected="access_denied")
        except (BrokenPipeError, ConnectionResetError, EOFError):
            pass  # The subscription can close before the next request.
        assert not any(t.get("runs") for t in json.loads(book.read_bytes())["tasks"])
        print("interrupted, revoke, replacement OK, no runs")
    finally:
        stop()


for scenario in sys.argv[3:] or ["typed", "reserve14", "local", "races", "incomplete", "early", "git"]:
    owner.isolated(scenario, run)
