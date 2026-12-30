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
    isolated = case != "review"
    task = 2 if isolated else 1
    task_id = str(task)
    other_id = "1" if isolated else "2"
    if not isolated:
        # Shared preparation requires a clean checkout. The executor stages
        # the simulated prior edits after Git has prepared the branch.
        (repo/"outside").unlink()
        (repo/"note.txt").write_text("original\n")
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
        with sp.Popen([sys.argv[2],home,action,task_id,str(run),uid(),uid()],env=env,stdout=sp.PIPE,text=True) as proc:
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
        if case!="deny" and len(sys.argv)>2:
            typed("allow",1 if method=="tasks.start" else 2)
        else:
            peer("approvals.respond",dict(**scope,task_id=task_id,operation_id=uid(),
            run_token=request["run_token"],request_id=request["request_id"],
            expected_revision=request["revision"],allow=case!="deny"))
        def ready():
            runs=json.loads(book.read_bytes())["tasks"][task-1]["runs"]
            return runs[-1]["state"]=="completed"
        owner.until(ready,"completed")
        if method=="tasks.rework":
            def event():
                observed=peer("tasks.get",dict(**scope,task_id=task_id))["attempts"]
                if not peer.last_event or observed!=peer.last_event["results"] or observed[-1]["state"]!="completed":
                    return False
                assert observed[-1]["operation_id"]==cmd["operation_id"]
                assert peer("events.subscribe",scope)["results"]==observed
                assert peer("results.get",dict(**scope,task_id=task_id,run=2))["history"]==observed
                return True
            owner.until(event,"review origin before restart")
        print(method,"completed after disconnect")
        time.sleep(.4)
    try:
        start()
        rpc,project=connect()
        prep=prepare(task)
        rpc("git.prepare",prep)
        assert result(prep)["state"]=="Ready"
        time.sleep(.4)
        args=query(task)
        args.pop("branch")
        q=owner.confirmation_query(rpc,home,args,repo)
        text="unsaved буфер\n"
        source=dict(kind="file",path="sample.txt",text=text,unsaved=True,sha256=hashlib.sha256(text.encode()).hexdigest())
        failure="AssertionError: expected 42, got 41"
        examples=Path(__file__).resolve().parents[1]/"protocol/ferron/git-1.5/shared.jsonl"
        example=json.loads(examples.read_text().splitlines()[2])["params"]["sources"][-1]
        failed=dict(example,text=failure,command="python3 -I -B test.py",sha256=hashlib.sha256(failure.encode()).hexdigest())
        q.update(sources=[source,failed],confirm_method="tasks.start")
        q["target"].update(mode="isolated" if isolated else "shared",base="prepared")
        plan=rpc("tasks.preview",q)
        cwd=Path(plan["context"]["target"]["actual_root"])
        assert (cwd == repo) == (not isolated)
        test(cwd,False)
        cmd=owner.confirmation_body(q,plan)
        answer(cmd,"tasks.start")
        test(cwd,case!="deny")
        stop()
        if case!="deny":
            stored,=(home/"data/agent-hub/task-files").glob("*/check-*.txt")
            original=stored.read_bytes()
            assert original==b"price OK\n"
            stored.write_bytes(b"price KO\n")
        start()
        rpc,project=connect()
        def get(run):
            return rpc("results.get",dict(project_id=project,task_id=task_id,run=run))
        a=get(1)
        if case=="deny":
            assert a["run_delta"]==a["all_changes"]=="unavailable" and not a["attachments"],a
            for scope in ("run_delta","all_changes"):
                patch=rpc("results.diff",dict(project_id=project,task_id=task_id,run=1,snapshot_id=a["snapshot_id"],scope=scope))
                assert patch["state"]=="unavailable" and "недоступен" in patch["text"]
            print("denied through second channel, unavailable after restart OK")
            return
        def address(summary):
            return dict(project_id=project,task_id=task_id,run=summary["run"],snapshot_id=summary["snapshot_id"])
        def target(summary):
            return dict(address(summary),expected_revision=summary["revision"],rules_revision=summary["rules_revision"])
        def diff(summary,scope="run_delta"):
            return rpc("results.diff",dict(address(summary),scope=scope))["text"]
        def unavailable(summary):
            item,=[f for f in summary["attachments"] if f["kind"]=="output"]
            assert item["sha256"]==hashlib.sha256(original).hexdigest(),item
            # The first four bytes still match. Check the entire input before releasing any range.
            rpc("results.file",dict(address(summary),artifact_id=item["id"],offset=0,limit=4),expected="unavailable")
            assert get(1)["attachments"]==summary["attachments"]
            print("stable metadata, unavailable bytes",item["sha256"])
        unavailable(a)
        stored.write_bytes(original)
        detail = dict(project_id=project,task_id=task_id,run=1)
        peer,peer_project=connect(rpc.binding)
        peer("results.get",dict(detail,project_id=peer_project),expected="unavailable")
        rpc("results.get",dict(detail,project_id=uid()),expected="wrong_project")
        rpc("events.subscribe",dict(project_id=project))
        delta=diff(a)
        print(delta,diff(a,"all_changes"))
        assert "-subtotal" in delta and "-sum\n" in diff(a,"all_changes") and "note.txt" not in delta
        assert "note.txt" in diff(a,"all_changes")
        assert rpc("results.checks",address(a))["checks"][-1]["passed"]
        def output(summary):
            item,=[f for f in summary["attachments"] if f["kind"]=="output"]
            assert item["size"]==9 and item["path"] not in [f["path"] for f in summary["files"]]
            chunks=[rpc("results.file",dict(address(summary),artifact_id=item["id"],offset=o,limit=4)) for o in (0,4,8)]
            data=bytes.fromhex("".join(c["hex"] for c in chunks))
            assert data==b"price OK\n" and hashlib.sha256(data).hexdigest()==item["sha256"]
            print("output",item["size"],item["sha256"])
            return item
        report=output(a)
        for changed in [b"price KO\n",None]:
            if changed is None:
                stored.unlink()
            else:
                stored.write_bytes(changed)
            again=get(1)
            assert again["snapshot_id"]==a["snapshot_id"] and again["attachments"]==a["attachments"]
            unavailable(a)
            stored.write_bytes(original)
            assert output(get(1))==report
        for item in a["attachments"]:
            file=dict(address(a),artifact_id=item["id"],offset=0,limit=100)
            assert hashlib.sha256(bytes.fromhex(rpc("results.file",file)["hex"])).hexdigest()==item["sha256"]
        rpc("results.file",dict(file,limit=65537),expected="limit_exceeded")
        rpc("results.file",dict(file,artifact_id="../marker"),expected="stale_result")
        comments=[dict(path="price.txt",side="new",line=1,fragment="42",text="Pad price"),
                  dict(path="label.txt",side="old",line=1,fragment="subtotal",text="Capitalize")]
        preview=dict(target(a),comments=comments)
        before=book.read_bytes()
        def git_state():
            def state(path):
                def git(*args):
                    return sp.check_output(["git","--no-optional-locks",*args],cwd=path,env=env)
                return (git("rev-parse","HEAD"),git("worktree","list","--porcelain"),
                        (path/git("rev-parse","--git-path","index").decode().strip()).read_bytes(),
                        git("diff","--binary"),git("status","--porcelain"))
            return state(repo),state(cwd)
        def accept_preserves_git(summary):
            state=git_state()
            accept=dict(target(summary),operation_id=uid())
            assert rpc("tasks.accept",accept)==rpc("tasks.accept",accept)
            assert state==git_state()
            print("accept_preserves_git OK")
        if isolated:
            assert "review.preview" not in a["allowed_actions"]
            assert "tasks.accept" in a["allowed_actions"]
            rpc("review.preview",preview,expected="unavailable")
            rpc("tasks.rework",dict(preview,operation_id=uid(),preview_id=uid()),expected="stale_result")
            assert book.read_bytes()==before
            accept_preserves_git(a)
            sp.run(["git","worktree","remove","--force",cwd],cwd=repo,env=env,check=True)
            assert not cwd.exists() and diff(get(1))==delta
            assert rpc("results.checks",address(a))["checks"][-1]["passed"]
            assert output(get(1))==report
            test(repo,False)
            print("isolated rework refused, review_after_worktree_removed OK")
            return
        assert "review.preview" in a["allowed_actions"]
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
        stored.unlink()
        start()
        rpc,project=connect()
        cmd.update(project_id=project)
        receipt=rpc("operations.get",lookup(cmd))
        assert rpc("tasks.rework",cmd)==receipt
        rpc("tasks.rework",dict(cmd,comments=comments[:1]),expected="operation_conflict")
        rpc("operations.get",dict(project_id=project,operation_id=uid()),expected="outcome_unknown")
        missing=get(1)
        assert missing["snapshot_id"]==a["snapshot_id"] and missing["attachments"]==a["attachments"]
        unavailable(missing)
        stored.write_bytes(original)
        b=get(2)
        assert output(get(1))==report
        assert output(b)["id"]!=report["id"]
        rpc("results.file",dict(address(b),artifact_id=report["id"],offset=0,limit=4),expected="stale_result")
        assert int(receipt["task"]["revision"])==int(cmd["expected_revision"])+1 and receipt["active"]["run"]==2
        print(b["history"],diff(b))
        assert b["attempt"]["rework_of"]==1 and len(b["history"])==2 and diff(a)==delta
        assert len(list((home/"review").glob("*/*")))==2
        test(cwd,True)
        test(repo,True)
        accept_preserves_git(b)
        assert diff(get(1))==delta and diff(get(2))==diff(b)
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
        test(repo,True)
        assert (home/"B/магазин/marker").read_text()=="B-private-marker\n"
        print("selected block and conflict OK")
        for version,git,review in (("1.5",False,False),("1.5",True,False),("1.6",True,False),("1.6",False,True),("1.6",True,True)):
            stop()
            start()
            rpc,project=owner.write_session(root,home,git=True,prepared=True,review=True,
                review_version=version,review_grant=review,height=1400,grant_git=git)
            scope=dict(project_id=project)
            view=rpc("events.subscribe",scope)
            attempts=rpc("tasks.get",dict(**scope,task_id=task_id))["attempts"]
            assert view["results"]==attempts
            assert attempts[-1].get("operation_id")== (cmd["operation_id"] if git and review else None)
            assert bool(attempts[0].get("operation_id"))==git
            if review:
                assert get(2)["history"]==attempts
            if not (review and git):
                rpc("operations.get",lookup(cmd),expected="access_denied")
            else:
                assert rpc("operations.get",lookup(cmd))==dict(receipt,project_id=project)
            other=rpc("tasks.get",dict(**scope,task_id=other_id))["task"]
            rpc.last_event=None
            rpc("tasks.archive",dict(**scope,task_id=other_id,expected_revision=other["revision"],
                archived=not other["archived"],operation_id=uid()))
            def changed():
                rpc("tasks.get",dict(**scope,task_id=task_id))
                return rpc.last_event and rpc.last_event["results"]==attempts
            owner.until(changed,"scoped event")
            print("origin matrix OK",version,git,review)
        # Simulate a pre-integrity book and a corrupt digest independently.
        manifest=stored.parent.parent/".review-sha256"/stored.parent.name
        trusted=manifest.read_bytes()
        assert trusted==hashlib.sha256(original).digest()
        stop()
        manifest.unlink()
        start()
        rpc,project=connect()
        legacy=get(1)
        unavailable_output,=[x for x in legacy["attachments"] if x["kind"]=="output_unavailable"]
        assert unavailable_output["path"]==report["path"] and unavailable_output["sha256"]==""
        rpc("results.file",dict(address(legacy),artifact_id=unavailable_output["id"],offset=0,limit=9),expected="unavailable")
        assert not manifest.exists() and diff(legacy)==delta
        manifest.write_bytes(hashlib.sha256(b"price KO\n").digest())
        rpc("results.file",dict(address(a),artifact_id=report["id"],offset=0,limit=9),expected="stale_result")
        manifest.write_bytes(trusted)
        assert output(get(1))==report
        print("legacy output unverified, digest replacement invalidates snapshot OK")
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


def preserve_edits(root,case):
    home=root/"fixture"
    sp.run(["bash",Path(__file__).with_name("ferron-review-stand.sh"),home],check=True)
    repo=home/"A/магазин"
    for name in ("note.txt","label.txt"):
        (repo/name).write_text("private change\n")
    sp.run(["python3","-I","-B",Path(__file__).resolve().with_name("ferron-review-cli.py"),"run"],
           cwd=repo,env=owner.fixture.environment(home,"run"),input=b"test",stdout=sp.PIPE,check=True)
    assert all((repo/name).read_bytes()==b"private change\n" for name in ("note.txt","label.txt"))
    # A user may already have the exact bytes that the setup would have staged.
    (repo/"price.txt").write_text("41\n")
    (repo/"label.txt").write_text("subtotal\n")
    sp.run(["python3","-I","-B",Path(__file__).resolve().with_name("ferron-review-cli.py"),"run"],
           cwd=repo,env=owner.fixture.environment(home,"run"),input=b"test",stdout=sp.PIPE,check=True)
    assert (repo/"label.txt").read_bytes()==b"subtotal\n"
    print("prior edits preserved")


patch_cases()
owner.isolated("preserve",preserve_edits)
owner.isolated("deny",run,1400)
owner.isolated("isolated",run,1400)
owner.isolated("review", run, 1400)
