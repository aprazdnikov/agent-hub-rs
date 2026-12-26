"""Private Linux Git IPC acceptance. Local files and private Xvfb only."""
import shutil
import hashlib
import importlib.util
import json
import os
from pathlib import Path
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
    sp.run(["bash",Path(__file__).with_name("ferron-review-stand.sh"),home],check=True)
    env=owner.fixture.environment(home,"run")
    del env["AGENT_HUB_FIXTURE"]
    env["GIT_ALLOW_PROTOCOL"]="file"
    repo=home/"A/магазин"
    book=home/"data/agent-hub/topics.tasks.json"
    def test(path,ok):
        p=sp.run(["python3","-I","-B","test.py"],env=env,cwd=path,capture_output=True)
        assert (p.returncode==0)==ok and (ok or b"got 41" in p.stderr)
    test(repo,False)
    gui = pid = None

    def start():
        nonlocal gui, pid
        pid = int(sp.check_output([owner.binary, "--start-service"], cwd=home, env=env, timeout=10))
        gui = sp.Popen([owner.binary], cwd=home, env=env)
        owner.until(lambda: sp.run(["xdotool", "search", "--onlyvisible", "--name", f"isolated {pid}$"],
                                   capture_output=True).returncode == 0, "desktop")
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

    def connect(binding=None):
        return owner.write_session(root,home,git=True,prepared=True,decisions=True,review=True,binding=binding,height=1400)
    def typed(action,run):
        with sp.Popen([sys.argv[2],home,action,"2",str(run),uid(),uid()],env=env,stdout=sp.PIPE,text=True) as proc:
            assert proc.stdout.readline().strip()=="pending"
            if action=="allow":
                window=owner.x("search","--onlyvisible","--name",f"isolated {pid}$").splitlines()[0].decode()
                owner.x("windowsize",window,1100,1320)
                owner.approve(root,1400)
            else:
                owner.approve(root,1400)
            output,_=proc.communicate(timeout=14)
            assert proc.returncode==0,output
            print(output.strip())
    def answer(cmd,method):
        peer,p=connect(rpc.binding)
        scope=dict(project_id=p)
        peer("events.subscribe",scope)
        rpc(method,cmd,drop=lambda:owner.until(lambda:cmd["operation_id"] in book.read_text(),"committed"))
        request=owner.until(lambda:next(iter(peer("approvals.list",scope)["pending"]),None),"approval")
        if len(sys.argv)>2:
            typed("allow",1 if method=="tasks.start" else 2)
        else:
            peer("approvals.respond",dict(**scope,task_id="2",operation_id=uid(),
            run_token=request["run_token"],request_id=request["request_id"],
            expected_revision=request["revision"],allow=True))
        def ready():
            runs=json.loads(book.read_bytes())["tasks"][1]["runs"]
            return runs[-1]["state"]=="completed"
        owner.until(ready,"completed")
        print(method,"completed after disconnect")
        time.sleep(.4)
    try:
        start()
        rpc,project=connect()
        prep=prepare(2)
        rpc("git.prepare",prep)
        assert result(prep)["state"]=="Ready"
        time.sleep(.4)
        args=query(2)
        args.pop("branch")
        q=owner.confirmation_query(rpc,home,args,repo)
        text="unsaved буфер\n"
        source=dict(kind="file",path="sample.txt",text=text,unsaved=True,sha256=hashlib.sha256(text.encode()).hexdigest())
        failure="AssertionError: expected 42, got 41"
        examples=Path(__file__).resolve().parents[1]/"protocol/ferron/git-1.5/shared.jsonl"
        example=json.loads(examples.read_text().splitlines()[2])["params"]["sources"][-1]
        failed=dict(example,text=failure,command="python3 -I -B test.py",sha256=hashlib.sha256(failure.encode()).hexdigest())
        q.update(sources=[source,failed],confirm_method="tasks.start")
        q["target"].update(mode="isolated",base="prepared")
        plan=rpc("tasks.preview",q)
        cwd=Path(plan["context"]["target"]["actual_root"])
        test(cwd,False)
        cmd=owner.confirmation_body(q,plan)
        answer(cmd,"tasks.start")
        test(cwd,True)
        stop()
        start()
        rpc,project=connect()
        def get(run):
            return rpc("results.get",dict(project_id=project,task_id="2",run=run))
        a=get(1)
        def address(summary):
            return dict(project_id=project,task_id="2",run=summary["run"],snapshot_id=summary["snapshot_id"])
        def target(summary):
            return dict(address(summary),expected_revision=summary["revision"],rules_revision=summary["rules_revision"])
        def diff(summary,scope="run_delta"):
            return rpc("results.diff",dict(address(summary),scope=scope))["text"]
        detail = dict(project_id=project,task_id="2",run=1)
        peer,peer_project=connect(rpc.binding)
        peer("results.get",dict(detail,project_id=peer_project),expected="unavailable")
        rpc("results.get",dict(detail,project_id=uid()),expected="wrong_project")
        rpc("events.subscribe",dict(project_id=project))
        delta=diff(a)
        print(delta,diff(a,"all_changes"))
        assert "-subtotal" in delta and "-sum\n" in diff(a,"all_changes") and "note.txt" not in delta
        assert "note.txt" in diff(a,"all_changes")
        assert rpc("results.checks",address(a))["checks"][-1]["passed"]
        for item in a["attachments"]:
            file=dict(address(a),artifact_id=item["id"],offset=0,limit=100)
            assert hashlib.sha256(bytes.fromhex(rpc("results.file",file)["hex"])).hexdigest()==item["sha256"]
        rpc("results.file",dict(file,limit=65537),expected="limit_exceeded")
        rpc("results.file",dict(file,artifact_id="../marker"),expected="stale_result")
        comments=[dict(path="price.txt",side="new",line=1,fragment="42",text="Pad price"),
                  dict(path="label.txt",side="old",line=1,fragment="subtotal",text="Capitalize")]
        preview=dict(target(a),comments=comments)
        before=book.read_bytes()
        for change in (dict(fragment="sum"),dict(line=2)):
            bad=dict(preview,comments=[comments[0],dict(comments[1],**change)])
            rpc("review.preview",bad,expected="stale_result")
            plan=rpc("review.preview",preview)
            rpc("tasks.rework",dict(bad,operation_id=uid(),preview_id=plan["preview_id"]),expected="stale_result")
        assert book.read_bytes()==before
        def confirm():
            plan=rpc("review.preview",preview)
            return dict(preview,operation_id=uid(),preview_id=plan["preview_id"])
        cmd=confirm()
        note=cwd/"note.txt"
        prior=note.read_bytes()
        note.write_text("external")
        rpc("tasks.rework",cmd,expected="stale_result")
        note.write_bytes(prior)
        rpc("events.subscribe",dict(project_id=project))
        rpc("tasks.rework",cmd,expected="stale_result")
        rpc("operations.get",lookup(cmd),expected="outcome_unknown")
        assert before==book.read_bytes()
        cmd=confirm()
        answer(cmd,"tasks.rework")
        stop()
        start()
        rpc,project=connect()
        cmd.update(project_id=project)
        receipt=rpc("operations.get",lookup(cmd))
        assert rpc("tasks.rework",cmd)==receipt
        rpc("tasks.rework",dict(cmd,comments=comments[:1]),expected="operation_conflict")
        rpc("operations.get",dict(project_id=project,operation_id=uid()),expected="outcome_unknown")
        b=get(2)
        print(b["history"],diff(b))
        assert b["attempt"]["rework_of"]==1 and len(b["history"])==2 and diff(a)==delta
        assert len(list((home/"review").glob("*/*")))==2
        test(cwd,True)
        test(repo,False)
        def git_state():
            def state(path):
                def git(*args):
                    return sp.check_output(["git","--no-optional-locks",*args],cwd=path,env=env)
                return (git("rev-parse","HEAD"),git("worktree","list","--porcelain"),
                        (path/git("rev-parse","--git-path","index").decode().strip()).read_bytes(),
                        git("diff","--binary"),git("status","--porcelain"))
            return state(repo),state(cwd)
        def accept_preserves_git():
            state=git_state()
            accept=dict(target(b),operation_id=uid())
            assert rpc("tasks.accept",accept)==rpc("tasks.accept",accept)
            assert state==git_state()
            print("accept_preserves_git OK")
        accept_preserves_git()
        def review_after_worktree_removed():
            sp.run(["git","worktree","remove","--force",cwd],cwd=repo,env=env,check=True)
            assert diff(get(1))==delta and diff(get(2))==diff(b)
            assert rpc("results.checks",address(a))["checks"][-1]["passed"]
            print("review_after_worktree_removed OK")
        review_after_worktree_removed()
        rpc("access.revoke",dict(project_id=project,operation_id=uid(),binding_id=rpc.binding))
        rpc("results.get",dict(detail,project_id=project),expected="access_denied")
        rpc("operations.get",lookup(cmd),expected="access_denied")
        if len(sys.argv)>2:
            stop()
            start()
            typed("read",1)
        # A separate consumer selects one block, never an accept side effect.
        transfer=root/"transfer"
        sp.run(["git","clone","-q",home/"origin.git",transfer],check=True,env=env)
        sp.run(["git","switch","-qc","selected"],cwd=transfer,check=True,env=env)
        def apply(patch):
            return sp.run(["git","apply","-"],input=patch.encode(),cwd=transfer,env=env,capture_output=True)
        suffix="diff --git a/price.txt"
        price=suffix+delta.split(suffix,1)[1]
        (transfer/"label.txt").write_text("subtotal\n")
        (transfer/"price.txt").write_text("conflict\n")
        assert apply(delta).returncode and (transfer/"label.txt").read_text()=="subtotal\n"
        (transfer/"price.txt").write_text("41\n")
        assert not apply(price).returncode
        test(transfer,True)
        assert (transfer/"label.txt").read_text()=="subtotal\n"
        test(repo,False)
        assert (home/"B/магазин/marker").read_text()=="B-private-marker\n"
        print("selected block and conflict OK")
        if os.getenv("REVIEW_BOOK"):
            shutil.copyfile(book,os.environ["REVIEW_BOOK"])
    finally:
        stop()

def patch_cases():
    import runpy
    compare = runpy.run_path(str(Path(__file__).with_name("ferron-review-cli.py")))["compare"]
    assert compare({}, {})["state"] == "empty"
    binary = compare({}, {"image": b"\0abc"})
    assert binary["files"][0]["binary"] and not binary["lines"]
    moved = compare({"old": b"text"}, {"new": b"text"})
    assert moved["files"][0]["status"] == "renamed" and moved["files"][0]["old_path"] == "old"
    assert compare({}, {"large": b"x"*100000})["state"] == "truncated"
    print("empty, binary, rename, truncated OK")


patch_cases()
owner.isolated("review", run, 1400)
