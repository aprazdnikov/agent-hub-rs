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
import tempfile
import time
import uuid

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("owner", Path(__file__).with_name("ferron-owner-tests.py"))
owner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(owner)


# Exercise the ordinary owner with an offline ACP process on a private PATH.
def uid():
    return str(uuid.uuid4())

def replace_cli_during_final_stamp(pid, cli):
    """Linux-only barrier on this temporary owner's rework capture subprocess."""
    deadline = time.monotonic() + 15
    before = False
    while time.monotonic() < deadline:
        for thread in Path(f"/proc/{pid}/task").iterdir():
            try:
                children = (thread/"children").read_text().split()
            except FileNotFoundError:
                continue
            for child in children:
                try:
                    argv = Path(f"/proc/{child}/cmdline").read_bytes().split(b"\0")
                    if argv[:4] != [b"/usr/bin/python3", b"-I", b"-B", b"-c"]:
                        continue
                    if argv[-2] == b"before":
                        before = True
                    elif before and argv[-2] == b"stamp":
                        with os.fdopen(os.pidfd_open(int(child)), "rb") as handle:
                            signal.pidfd_send_signal(handle.fileno(), signal.SIGSTOP)
                            try:
                                replacement = cli.with_suffix(".replacement")
                                shutil.copy2(cli, replacement)
                                replacement.replace(cli)
                            finally:
                                signal.pidfd_send_signal(handle.fileno(), signal.SIGCONT)
                        return
                except (FileNotFoundError, ProcessLookupError):
                    continue
        time.sleep(.002)
    raise AssertionError("final stamp barrier missed")


def check_managed_chat(home,env,rpc,root,task,mode):
    import select
    proc=None
    def send(method=None,params=None,key=None,result=None):
        msg=dict(jsonrpc="2.0",id=key or uid())
        msg.update(dict(method=method,params=params) if method else dict(result=result))
        proc.stdin.write(json.dumps(msg).encode()+b"\n")
        proc.stdin.flush()
        return msg["id"]
    def read(expected=None):
        assert select.select([proc.stdout],[],[],15)[0],"read timeout"
        line=proc.stdout.readline()
        print("ACP",line[:440])
        frame=json.loads(line)
        if expected:assert frame["error"]["data"]["kind"]==expected,frame
        else:assert not frame.get("error"),frame
        return frame
    def open_session(session=None):
        nonlocal proc
        proc=sp.Popen([owner.binary,"--acp"],env=env,cwd=home,stdin=sp.PIPE,stdout=sp.PIPE,bufsize=0)
        send("initialize",dict(protocolVersion=1,clientCapabilities={}))
        assert read()["result"]["agentCapabilities"]["loadSession"]
        body=dict(cwd=str(root),mcpServers=[],_meta=dict(hub=dict(binding_id=rpc.binding,task_id=task["task_id"])))
        send("session/load" if session else "session/new",dict(body,sessionId=session) if session else body)
        return read()["result"]["sessionId"]
    def allow(frame):
        send(key=frame["id"],result=dict(outcome=dict(outcome="selected",optionId="allow_once")))
    session=open_session()
    try:
        turn=send("session/prompt",dict(sessionId=session,prompt=[dict(type="text",text="Next step")],_meta=dict(hub=dict(operation_id=uid()))))
        plan=read()
        assert plan["params"]["_meta"]["hub"]["execution"]["workspace"]==mode
        allow(plan)
        while read().get("id")!=turn: pass
    finally:
        proc.stdin.close()
        proc.wait(timeout=5)

def run(root,case):
    upgrade=os.getenv("H10_UPGRADE_FROM")
    current=owner.binary
    if upgrade:
        assert case=="workspace/tasks.start" and os.getenv("ASK")
        owner.binary=root/"sysroot/usr/bin/agent-hub"
        owner.binary.parent.mkdir(parents=True)
        packages = None
        if os.getenv("H12_DEB"):
            spec12 = importlib.util.spec_from_file_location("deb", Path(__file__).with_name("h12_deb.py"))
            deb = importlib.util.module_from_spec(spec12)
            spec12.loader.exec_module(deb)
            packages = deb.Packages(root/"sysroot", upgrade, current)
            packages.apply(packages.old)
        else:
            shutil.copy2(upgrade,owner.binary)
        def preinstall():
            hook=Path(__file__).resolve().parents[1]/"packaging/linux/check-idle"
            return sp.run(["/bin/sh",hook,"upgrade"],env=dict(env,DPKG_ROOT=str(root/"sysroot")),capture_output=True,timeout=5)
    home=root/"profile"
    home.mkdir(mode=0o700)
    repo=home/"A/магазин"
    repo.mkdir(parents=True)
    env=dict(HOME=str(home),XDG_DATA_HOME=str(home/"data"),XDG_CONFIG_HOME=str(home/"config"),
             XDG_CACHE_HOME=str(home/"cache"),XDG_RUNTIME_DIR=str(home),DISPLAY=os.environ["DISPLAY"],
             PATH=str(home)+":/usr/bin:/bin",GIT_CONFIG_NOSYSTEM="1",GIT_ALLOW_PROTOCOL="file",
             LIBGL_ALWAYS_SOFTWARE="1",LANG="C.UTF-8",DBUS_SESSION_BUS_ADDRESS="disabled:")
    if upgrade:
        settings=home/"config/agent-hub/settings.toml"
        settings.parent.mkdir(parents=True)
        settings.write_text('[telegram]\nusers=[]\n[workspace]\nroot="'+str(home)+'"\n')
        env["DBUS_SESSION_BUS_ADDRESS"]=os.environ["DBUS_SESSION_BUS_ADDRESS"]
        if packages:
            with settings.open("a") as out:
                print(f'[qwen]\ncli="{home / "qwen"}"', file=out)
        initial_settings=settings.read_bytes()
    if os.getenv("BROKEN_SETTINGS"):
        cfg=home/"config/agent-hub"
        cfg.mkdir(parents=True)
        (cfg/"settings.toml").write_text("deliberately incomplete = [" if os.getenv("BROKEN_SETTINGS")=="parse" else 'workspace_root = ""\n')
    if os.getenv("ASK"):env["ASK"]="1"
    if case=="workspace/g06":env.update(G06="1",ASK="1")
    cli=home/"qwen"
    cli.write_text('''#!/usr/bin/python3 -I
import sys,json,os
from pathlib import Path
if "--version" in sys.argv:
    print("0.25.0")
    sys.exit()
for line in sys.stdin:
    msg=json.loads(line)
    method=msg["method"]
    if not ISOLATED_FIXTURE and (not os.getenv("G06") or (Path.cwd()/"price.txt").exists()):
        with (Path(__file__).parent/"acp").open("a") as out:print(method,file=out)
    if method=="initialize": result={"protocolVersion":1,"agentCapabilities":{},"agentInfo":{"name":"offline","version":"0.25.0"}}
    elif method in ("session/new","session/load"): os.chdir(msg["params"]["cwd"]); result={"sessionId":"s-1"}
    elif method=="session/prompt":
        if os.getenv("TEAM"):
            import time
            H=Path.home()
            n=len(list(H.glob("turn-*")))
            (H/f"turn-{n}").write_text(msg["params"]["prompt"][0]["text"])
            if n==0:
                while not (H/"release").exists():time.sleep(.02)
                answer=json.dumps(dict(steps=[dict(title="Fix",instruction="Fix price",expected_result="Green")]))
            else:
                Path("price.txt").write_text("42"+chr(10))
                answer="done"
            print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":answer}}}}),flush=True)
            print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn"}}),flush=True)
            continue
        p=Path("price.txt")
        if not p.is_file() and os.getenv("G06"):
            assert "unsaved42" in str(msg["params"]["prompt"])
            original=Path.home()/"A/магазин"
            assert not (original/"price.txt").exists()
            try:(original/"price.txt").write_text("bad")
            except OSError:pass
            else:raise AssertionError("source writable")
            print(json.dumps(dict(jsonrpc="2.0",id=700,method="session/request_permission",params=dict(
                sessionId="s-1",options=[dict(optionId="proceed_once",name="Allow",kind="allow_once"),dict(optionId="cancel",name="Reject",kind="reject_once")],
                toolCall=dict(toolCallId="c-1",status="pending",title="edit",kind="execute",rawInput=dict(command="test"))))),flush=True)
            answer=json.loads(next(sys.stdin))
            if answer["result"]["outcome"]["optionId"]!="proceed_once":
                print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn"}}),flush=True)
                continue
            Path("output").write_text("ok")
            print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"opinion-ok"}}}}),flush=True)
            print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn"}}),flush=True)
            continue
        assert p.is_file()
        first=p.read_text().strip()=="41"
        if os.getenv("G06") and (first or "Hold" in str(msg["params"])):
            print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"START-"}}}}),flush=True)
        if (first or "Hold" in str(msg["params"])) and os.getenv("ASK"):
            print(json.dumps(dict(jsonrpc="2.0",id=700,method="session/request_permission",params=dict(
                sessionId="s-1",options=[dict(optionId="proceed_once",name="Allow",kind="allow_once"),dict(optionId="cancel",name="Reject",kind="reject_once")],
                toolCall=dict(toolCallId="c-1",status="pending",title="edit",kind="execute",rawInput=dict(command="test"))))),flush=True)
            answer=json.loads(next(sys.stdin))
            if answer["result"]["outcome"]["optionId"]!="proceed_once":
                print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn"}}),flush=True)
                continue
        p.write_text("42\\n" if first else "042\\n")
        Path("label.txt").write_text("total\\n" if first else "Total\\n")
        log=Path.home()/"calls"
        if ISOLATED_FIXTURE:
            import errno
            source=Path(__file__).parent/"A/магазин"
            assert not source.samefile(Path.cwd())
            for path in (source/"price.txt",source/".git/config"):
                try:
                    with path.open("ab"): pass
                except OSError as error:
                    assert error.errno==errno.EROFS,error
                else:
                    raise AssertionError(path)
            log=Path(".fixture-calls")
        with log.open("a") as out:
            print(json.dumps([os.getcwd(),msg["params"]["prompt"]]),file=out)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"done"}}}}),flush=True)
        result={"stopReason":"end_turn"}
    else: continue
    print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":result}),flush=True)
''')
    isolated=case=="isolated/tasks.start"
    cli.write_text(cli.read_text().replace("ISOLATED_FIXTURE",str(isolated)))
    cli.chmod(0o700)
    if case=="workspace/g06" or os.getenv("ASSIGN96"):
        shutil.copy2(cli,home/"opencode")
        shutil.copyfile(Path(__file__).with_name("ferron-codex.py"),home/"codex")
        (home/"codex").chmod(0o700)
    def cmd(*args):
        return sp.check_output(args,cwd=repo,env=env,timeout=12).decode().strip()
    (repo/"price.txt").write_text("41\n")
    (repo/"label.txt").write_text("sum\n")
    (repo/"sample.txt").write_text("old\n")
    (repo/"test.py").write_text('from pathlib import Path\nassert int(Path("price.txt").read_text())==42\n')
    cmd("git","init","-q","-b","main")
    if isolated:
        (repo/".git/info/exclude").write_text("/.fixture-calls\n")
    cmd("git","add",".")
    cmd("git","-c","user.name=Test","-c","user.email=t@example.invalid","commit","-qm","init")
    cmd("git","clone","-q","--bare",".",str(home/"remote"))
    cmd("git","remote","add","origin",str(home/"remote"))
    cmd("git","fetch","origin")
    assert sp.run(["python3","test.py"],env=env,cwd=repo,capture_output=True).returncode
    if case=="isolated/g07":
        cfg=home/"config/agent-hub"
        cfg.mkdir(parents=True)
        text='[telegram]\nusers=[]\n[workspace]\nroot="'+str(home)+'"\n[agents]\nteam_alpha=true\n'
        for group in ("north","south","lobby"):
            text+=f'[agents.teams.{group}]\nname="{group}"\n'
            for role in ("planner","implementer","reviewer"):
                text+=f'[agents.teams.{group}.lineup.{role}]\nbackend="qwen"\n'
        text+=f'[qwen]\ncli="{cli}"\n'
        (cfg/"settings.toml").write_text(text)
        env["TEAM"]="1"
        env["DBUS_SESSION_BUS_ADDRESS"]=os.environ["DBUS_SESSION_BUS_ADDRESS"]
    pid=gui=None
    def start():
        nonlocal pid,gui
        first=os.getenv("DESKTOP_FIRST")
        if first:
            gui=sp.Popen([owner.binary],env=env,cwd=home)
            owner.until(lambda:(Path(env["XDG_DATA_HOME"])/"agent-hub/run/ferron.sock").is_socket(),"GUI owner")
        pid=int(cmd(owner.binary,"--start-service"))
        assert pid==int(cmd(owner.binary,"--start-service"))
        if not first:gui=sp.Popen([owner.binary],env=env,cwd=home)
        owner.until(lambda:sp.run(["xdotool","search","--onlyvisible","--name",str(pid)+"$"],capture_output=True).returncode==0,"Desktop")
        time.sleep(.7)
        return owner.write_session(root,home,git=True,prepared=True,review=True,decisions=True,data_home=Path(env["XDG_DATA_HOME"]),review_version="1.9" if isolated else "1.8" if case=="isolated/g07" else "1.7" if case=="workspace/g06" or os.getenv("ASSIGN96") else "1.9" if os.getenv("CHECK95") else None)
    def stop():
        if gui and gui.poll() is None:
            gui.terminate()
            gui.wait(timeout=5)
        if pid and not owner.gone(pid):
            os.kill(pid,signal.SIGKILL)
            owner.until(lambda:owner.gone(pid),"owner exit")
    try:
        rpc,project=start()
        rules=dict(revision=0,enabled=False,text="",workflow=dict(command="python3 -I -B test.py"),git=dict(remote="origin",base="main"))
        if case.startswith("workspace/"): del rules["git"]
        print("rules",cmd(owner.binary,"--project-rules",repo,json.dumps(rules)))
        scope=dict(project_id=project)
        agents=rpc("agents.list",scope)["agents"]
        if os.getenv("BROKEN_SETTINGS"):
            assert all(a["state"]!="available" and a["reason"]=="settings_invalid" for a in agents),agents
            rpc("tasks.create",dict(**scope,title="Fix",prompt="Test",agent="qwen",options=dict(model=None,mode=None,effort=None),operation_id=uid(),rules_revision="1",git_mode="shared"),expected="unavailable")
            assert not (home/"calls").exists()
            print("PASS invalid settings",os.environ["BROKEN_SETTINGS"])
            return
        assert next(a for a in agents if a["backend"]=="qwen")["cli"]==str(cli)
        print(agents)
        mode,method=case.split("/")
        options=dict(model=None,mode=None,effort=None)
        create=dict(**scope,title="Fix",prompt="Fix test",agent="qwen",options=options,operation_id=uid(),rules_revision="1",git_mode=mode)
        if mode=="workspace":del create["git_mode"]
        receipt=rpc("tasks.create",create)
        print(receipt)
        assert receipt==rpc("tasks.create",create)
        rpc("tasks.create",dict(create,agent="codex"),expected="operation_conflict")
        task=dict(**scope,task_id=receipt["task"]["task_id"])
        detail=rpc("tasks.get",task)
        if os.getenv("CHECK95") and mode=="workspace":
            for extra in [dict(mode="read-only/on-request"),dict(effort="medium"),dict(model="x"*129),dict(model="b+name")]:
                rpc("tasks.edit",dict(**task,expected_revision=receipt["task"]["revision"],options=dict(options,**extra),operation_id=uid()),expected="unsupported")
                assert rpc("tasks.get",task)==detail
            print("PASS invalid options")
        if case=="workspace/g06":
            spec6=importlib.util.spec_from_file_location("chat", Path(__file__).with_name("ferron-chat.py"))
            chat=importlib.util.module_from_spec(spec6)
            spec6.loader.exec_module(chat)
            return chat.run(owner,home,env,rpc,task,create,start,stop)
        if mode=="workspace":
            plain=dict(**task,expected_revision=receipt["task"]["revision"])
            for action in ("start","queue.enqueue"):
                preview=rpc("tasks.preview", dict(**plain,action=action))
                assert preview["allowed_actions"]==[],preview
                command=dict(**plain,operation_id=uid(),preview_id=preview["preview_id"],rules_revision=preview["rules_revision"])
                rpc("tasks.start" if action=="start" else action,command,expected="unsupported")
            assert not (home/"calls").exists()
        assert detail["backend"]=="qwen" and detail["git_mode"]==mode,detail
        if mode=="workspace":
            status=dict(revision=receipt["task"]["revision"],prepared_sha=cmd("git","rev-parse","HEAD"))
        else:
            assert detail["prompt"]=="Fix test" and detail["options"]==options and not detail.get("prepared")
            if os.getenv("REOPEN"):
                stop()
                rpc,project=start()
                task.update(project_id=project)
                scope.update(project_id=project)
                detail=rpc("tasks.get",task)
                assert detail["prompt"]=="Fix test" and detail["options"]==options
                assert "tasks.edit" not in detail["task"]["allowed_actions"]
            prep=dict(**task,expected_revision=receipt["task"]["revision"],rules_revision="1",branch="review/fix")
            plan=rpc("git.preview",prep)
            commit=dict(**prep,operation_id=uid(),confirmed=True,preview_id=plan["preview_id"],expected_sha=plan["base"]["cached_sha"])
            rpc("git.prepare",commit)
            def ready():
                r=rpc("git.status",dict(**scope,operation_id=commit["operation_id"]))
                return r if r["state"]!="Preparing" else None
            status=owner.until(ready,"ready")
            print(status)
            assert status["state"]=="Ready"
            if case=="isolated/g07":
                print(rpc("teams.list",scope))
                def plan():
                    return rpc("teams.plan",task)
                def command(action,**args):
                    info=plan()
                    print(info)
                    query=dict(**task,expected_revision=info["revision"],rules_revision=info["rules_revision"],group="north",dispatch="manual",action=action,steps=[],**args)
                    preview=rpc("teams.preview",query)
                    print(preview)
                    return dict(query,preview_id=preview["preview_id"],operation_id=uid()),preview
                call,preview=command("teams.start")
                receipt=rpc("teams.start",call)
                print(receipt)
                owner.until(lambda:(home/"turn-0").exists(),"planner")
                assert (home/"turn-0").read_text()==preview["prompt"]
                assert rpc("teams.start",call)==receipt
                live=receipt["active"]["run_token"]
                transfer,_=command("teams.handoff",run_token=live,transfer=dict(target="south",steps=None))
                accepted=rpc("teams.handoff",transfer)
                assert accepted.get("active") is None
                assert rpc("teams.handoff",transfer)==accepted
                assert plan()["transfer"]["target"]=="south"
                (home/"release").touch()
                owner.until(lambda:not plan().get("run_token"),"finish")
                print(plan())
                assert len(list(home.glob("turn-*")))==3
                stop()
                rpc,project=start()
                for req,original in [(call,receipt),(transfer,accepted)]:
                    result=rpc("operations.get",dict(project_id=project,operation_id=req["operation_id"]))
                    assert result==dict(original,project_id=project),(result,original)
                assert len(list(home.glob("turn-*")))==3
                print("PASS G07")
                return
            owner.until(lambda:"tasks.preview" in rpc("tasks.get",task)["task"]["allowed_actions"],"release Git reservation")
            if os.getenv("REOPEN"):
                stop()
                rpc,project=start()
                task.update(project_id=project)
                scope.update(project_id=project)
                other,p=owner.write_session(root,home,git=True,prepared=True,review=True,decisions=True,binding=rpc.binding)
                limited,p2=owner.write_session(root,home,git=True,prepared=True,review=True,grant_git=False)
                redacted=limited("tasks.get",dict(task_id=task["task_id"],project_id=p2))
                assert not any(redacted.get(k) for k in ("prepared","prompt","options"))
                hidden=other("tasks.get",dict(task_id=task["task_id"],project_id=p))
                assert not any(hidden.get(k) for k in ("prepared","prompt","options"))
                rpc("tasks.get",dict(task_id=task["task_id"],project_id="foreign"),expected="wrong_project")
            detail=rpc("tasks.get",task)
            checkout=detail["prepared"]
            assert checkout["revision"]==status["revision"] and checkout["rules_revision"]=="1"
            assert checkout["task_id"]==task["task_id"] and checkout["sha"]==status["prepared_sha"]
            assert detail["prompt"]=="Fix test" and detail["options"]==options
            if os.getenv("REOPEN"):
                marker=Path(checkout["actual_root"])/"foreign-change"
                marker.write_text("changed")
                assert not rpc("tasks.get",task).get("prepared")
                marker.unlink()
                assert rpc("tasks.get",task)["prepared"]==checkout
                assert not (home/"calls").exists()
        query=owner.confirmation_query(rpc,home,dict(**task,expected_revision=status["revision"],rules_revision="1"),repo)
        if mode!="workspace":query["target"].update(mode=mode,base="prepared")
        text="test failed, expected 42"
        query.update(agent="qwen",options=options,confirm_method=method,sources=[dict(kind="file",path="sample.txt",text=text,unsaved=True,sha256=hashlib.sha256(text.encode()).hexdigest())])
        if mode=="workspace" or os.getenv("EMPTY_SOURCES"): query["sources"]=[]
        if os.getenv("PROFILE96"):
            for name,body in [(" x","A"),("a"*65,"B"),("test"," "),("test","x"*4097)]:
                rpc("tasks.preview",dict(query,rule_profile=dict(name=name,text=body)),expected="unsupported")
            query["rule_profile"]=dict(name="Тесты",text="Only check the example")
        plan=rpc("tasks.preview",query)
        if os.getenv("PROFILE96"):
            assert "«Тесты»\nOnly check the example\n\nFix test" in plan["prompt"]
        if mode!="workspace":
            for key in ("repository_id","mode","branch","sha","actual_root"):
                assert plan["context"]["target"][key]==checkout[key]
        if not query["sources"]:assert "Контекст IDE" not in plan["prompt"] and plan["context"]["sources_bytes"]==0
        if os.getenv("SDK_REPLAY"):
            if os.getenv("TRANSCRIPT"):Path(os.environ["TRANSCRIPT"]).write_text(json.dumps(rpc.transcript[:4]+rpc.transcript[-1:]))
            sp.run([os.environ["SDK_REPLAY"]],input=json.dumps(rpc.transcript[:4]+rpc.transcript[-1:]).encode(),env=env,check=True,timeout=10)
        print(plan["agent"],plan["policy"],plan["preview_id"])
        cwd=Path(plan["context"]["target"]["actual_root"])
        if isolated:
            access=plan["context"]["access"]
            assert access["source_protection"]=="os_readonly" and access["network"] is False
            config=(repo/".git/config").read_bytes()
        start_cmd=owner.confirmation_body(query,plan)
        accepted=rpc(method,start_cmd)
        assert accepted["operation_id"]==start_cmd["operation_id"]
        if os.getenv("QUEUE96"):
            owner.until(lambda:rpc("approvals.list",scope)["pending"],"held first run")
            second=rpc("tasks.create",dict(create,title="queued",operation_id=uid()))
            task=dict(**scope,task_id=second["task"]["task_id"])
            q=dict(query,**task,expected_revision=second["task"]["revision"],confirm_method="queue.enqueue")
            enq=rpc("tasks.preview",q)
            saved=rpc("queue.enqueue",owner.confirmation_body(q,enq))
            print("QUEUED",saved)
            stop()
            rpc,project=start()
            task.update(project_id=project)
            card=rpc("tasks.get",task)["task"]
            print("RECOVERED",card)
            assert "queue.resume" in card["allowed_actions"]
            q=dict(**task,expected_revision=card["revision"],rules_revision="1",run=0,confirm_method="queue.resume",instructions=None)
            view=rpc("tasks.preview",q)
            body=dict(**q,operation_id=uid(),preview_id=view["preview_id"],snapshot_sha256=view["snapshot_sha256"],prompt_sha256=hashlib.sha256(view["prompt"].encode()).hexdigest())
            receipt=rpc("queue.resume",body)
            assert receipt==rpc("queue.resume",body)
            pending=owner.until(lambda:rpc("approvals.list",dict(project_id=project))["pending"],"queued launch")
            request=pending[0]
            assert request["task_id"]==task["task_id"]
            rpc("approvals.respond",dict(**task,run_token=request["run_token"],request_id=request["request_id"],expected_revision=request["revision"],allow=True,operation_id=uid()))
            owner.until(lambda:(home/"calls").exists(),"resumed")
            assert any(t.get("text")==view["prompt"] for t in json.loads((home/"calls").read_text().splitlines()[0])[1])
            print("PASS queue.resume")
            return
        if os.getenv("ASK"):
            request=owner.until(lambda:next(iter(rpc("approvals.list",scope)["pending"]),None),"permission")
            if upgrade:
                if packages:
                    packages.apply(current, busy=True)
                    packages.apply(busy=True)
                    assert Path(f"/proc/{pid}/exe").samefile(owner.binary)
                    assert request == rpc("approvals.list",scope)["pending"][0]
                verdict=preinstall()
                assert verdict.returncode and b"update deferred" in verdict.stderr
                assert sp.run([owner.binary,"--stop-idle-service"],cwd=repo,env=env,capture_output=True,timeout=15).returncode
                print("PASS active update deferred")
            gui.terminate()
            gui.wait(timeout=5)
            assert pid==int(cmd(owner.binary,"--start-service"))
            gui=sp.Popen([owner.binary],env=env,cwd=home)
            owner.until(lambda:sp.run(["xdotool","search","--onlyvisible","--pid",str(gui.pid)],capture_output=True).returncode==0,"reopen")
            assert request==rpc("approvals.list",scope)["pending"][0]
            rpc("approvals.respond",dict(**task,run_token=request["run_token"],request_id=request["request_id"],expected_revision=request["revision"],allow=True,operation_id=uid()))
            print("permission retained",pid)
        def get(run):
            return rpc("results.get",dict(**task,run=run))
        def completed(run):
            current=rpc("tasks.get",task)
            return current if len(current.get("attempts",[]))>=run and current["attempts"][-1]["state"]!="running" else None
        owner.until(lambda:completed(1),"attempt")
        a=get(1)
        if os.getenv("ASSIGN96"):
            time.sleep(.6)
            info=rpc("tasks.get",task)
            assert "tasks.assign" in info["task"]["allowed_actions"],info
            transfer=dict(**task,expected_revision=info["task"]["revision"],rules_revision="1",backend="codex",action="tasks.assign",summary="Check limit",runs=[1],options=options,sources=[])
            offer=rpc("handoff.preview",transfer)
            assert offer["execution"]["workspace"]==mode,offer
            def deliver():
                return dict(transfer,preview_id=offer["preview_id"],operation_id=uid())
            cmd("git","-C",cwd,"switch","-c","wrong")
            rpc("tasks.assign",deliver(),expected="stale_result")
            cmd("git","-C",cwd,"switch","review/fix")
            offer=rpc("handoff.preview",transfer)
            result=rpc("tasks.assign",deliver())
            assert "acp" in rpc("tasks.get",task)["task"]["allowed_actions"]
            check_managed_chat(home,env,rpc,repo,task,mode)
            owner.until(lambda:completed(2),"assigned attempt")
            assert (home/"codex-turns").read_text().splitlines()==["turn"]
            print("PASS assignment",mode)
            return
        if os.getenv("FOLLOW96"):
            def step(intent,run,text=None):
                card=rpc("tasks.get",task)["task"]
                print(intent,card)
                assert intent in card["allowed_actions"]
                q=dict(**task,expected_revision=card["revision"],rules_revision="1",confirm_method=intent,run=run,instructions=text)
                rpc("tasks.preview",dict(q,run=run+1),expected="stale_run")
                view=rpc("tasks.preview",q)
                assert view["allowed_actions"]==[intent]
                body=dict(**q,operation_id=uid(),preview_id=view["preview_id"],snapshot_sha256=view["snapshot_sha256"],prompt_sha256=hashlib.sha256(view["prompt"].encode()).hexdigest())
                got=rpc(intent,body)
                assert rpc(intent,body)==got
                assert rpc("operations.get",dict(project_id=task["project_id"],operation_id=body["operation_id"]))==got
                if intent!="messages.enqueue":
                    owner.until(lambda:completed(run+1),intent)
                    time.sleep(.4)
                    assert any(t.get("text")==view["prompt"] for t in json.loads((home/"calls").read_text().splitlines()[-1])[1])
                print("PASS",intent)
            time.sleep(.5)
            step("tasks.retry",1)
            step("tasks.resume",2,"next")
            step("messages.enqueue",3,"first")
            step("messages.enqueue",3,"second")
            page=rpc("messages.list",task)
            assert page["messages"]==["first","second"] and page["paused"],page
            def update(action,**fields):
                args=dict(**task,expected_revision=rpc("messages.list",task)["revision"],**fields)
                if action=="messages.edit":
                    plan=rpc("tasks.preview",dict(**args,action=action))
                    assert plan["allowed_actions"]==[action] and fields["instructions"] in plan["prompt"]
                    args.update(preview_id=plan["preview_id"],rules_revision=plan["rules_revision"])
                args.update(operation_id=uid())
                receipt=rpc(action,args)
                assert rpc(action,args)==receipt
                return receipt
            update("messages.edit",index=0,instructions="edited")
            update("messages.move",index=1,to=0)
            step("messages.enqueue",3,"remove")
            update("messages.remove",index=2)
            stop()
            rpc,project=start()
            task.update(project_id=project)
            page=rpc("messages.list",task)
            assert page["messages"]==["second","edited"] and page["paused"],page
            step("messages.resume",3)
            assert rpc("messages.list",task)["paused"]
            step("messages.resume",4)
            assert not rpc("messages.list",task)["messages"]
            assert len((home/"calls").read_text().splitlines())==5
            print("PASS followup")
            return
        print(a["attempt"],a["allowed_actions"])
        assert a["actual_root"]==str(cwd) and a["run_delta"]=="complete"
        assert (cwd/"price.txt").read_text().strip()=="42"
        assert len(a["files"])==2 and a["sha"]==status["prepared_sha"]
        if os.getenv("CHECK95") and mode!="workspace":
            checkout=a["checkout"]
            assert checkout==dict(project_root=str(repo),worktree=str(cwd),branch=a["branch"],base_sha=a["sha"],head_sha=a["sha"]),checkout
            cmd("git","-C",cwd,"switch","-c","substitute")
            assert not get(1).get("checkout")
            cmd("git","-C",cwd,"switch",a["branch"])
            assert get(1)["checkout"]==checkout
            print("PASS checkout",mode)
        calls=cwd/".fixture-calls" if isolated else home/"calls"
        first=json.loads(calls.read_text().splitlines()[0])
        assert first[0]==str(cwd) and any(t.get("text")==plan["prompt"] for t in first[1]),first
        identity=a["root_identity"]
        assert int(identity["device"])==cwd.stat().st_dev and int(identity["inode"])==cwd.stat().st_ino and int(identity["birth_ns"])>0
        if upgrade:
            gui.terminate()
            gui.wait(timeout=5)
            cmd(owner.binary,"--stop-idle-service")
            owner.until(lambda:owner.gone(pid),"idle exit")
            assert preinstall().returncode==0
            backup=root/"backup"
            for name in ("data","config"):
                if (home/name).is_dir():
                    shutil.copytree(home/name,backup/name)
            if packages:
                packages.apply(current)
                packages.apply(current)
            else:
                shutil.copy2(current,owner.binary.with_suffix(".next"))
                owner.binary.with_suffix(".next").replace(owner.binary)
        else:
            stop()
        rpc,project=start()
        task.update(project_id=project)
        def lookup(op):
            return rpc("operations.get",dict(project_id=project,operation_id=op["operation_id"]))
        assert lookup(create)["task"]==receipt["task"]
        assert lookup(start_cmd)["operation_id"]==start_cmd["operation_id"]
        recovered=get(1)
        assert recovered["snapshot_id"]==a["snapshot_id"]
        assert recovered["root_identity"]==identity
        if mode=="workspace":
            if upgrade:
                assert len((home/"calls").read_text().splitlines())==1
                assert len(rpc("tasks.get",task)["attempts"])==1
                assert settings.read_bytes()==initial_settings
                print("PASS upgrade previous book, receipt and one effect")
                gui.terminate()
                gui.wait(timeout=5)
                cmd(owner.binary,"--stop-idle-service")
                owner.until(lambda:owner.gone(pid),"updated idle exit")
                if packages:
                    (home/"data/new-version-only").write_text("keep")
                # This disposable profile has no bot bindings or credentials.
                for name in ("data","config"):
                    (home/name).rename(root/("updated-"+name))
                    shutil.copytree(backup/name,home/name)
                if packages:
                    packages.apply()
                    packages.apply(packages.old)
                else:
                    shutil.copy2(upgrade,owner.binary.with_suffix(".prior"))
                    owner.binary.with_suffix(".prior").replace(owner.binary)
                rpc,project=start()
                task.update(project_id=project)
                assert settings.read_bytes()==initial_settings
                assert lookup(start_cmd)["operation_id"]==start_cmd["operation_id"]
                assert get(1)["snapshot_id"]==a["snapshot_id"]
                assert len((home/"calls").read_text().splitlines())==1
                if packages:
                    assert (root/"updated-data/new-version-only").read_text() == "keep"
                    assert not (home/"data/new-version-only").exists()
                    for config in (home/"config", root/"updated-config", backup/"config"):
                        assert not list((config/"autostart").glob("*.desktop"))
                    gui.terminate()
                    gui.wait(timeout=5)
                    cmd(owner.binary,"--stop-idle-service")
                    owner.until(lambda:owner.gone(pid),"restored idle exit")
                    packages.apply()
                    assert settings.read_bytes() == initial_settings
                print("PASS rollback stopped profile and settings")
            print("PASS",case,"restart")
            return
        print("after restart",recovered["allowed_actions"])
        assert rpc("results.checks",dict(**task,run=1,snapshot_id=a["snapshot_id"]))["checks"][-1]["passed"]
        def target(result):
            return dict(**task,run=result["run"],snapshot_id=result["snapshot_id"],expected_revision=result["revision"],rules_revision=result["rules_revision"])
        comments=[dict(path=name,side="new",line=1,fragment=value,text="Revise "+name) for name,value in [("price.txt","42"),("label.txt","total")]]
        review=dict(**target(recovered),comments=comments)
        if isolated:
            assert "review.preview" not in recovered["allowed_actions"]
            rpc("review.preview",review,expected="unavailable")
            rpc("tasks.rework",dict(review,operation_id=uid(),preview_id="review:"+uid()),expected="stale_result")
            assert len(rpc("tasks.get",task)["attempts"])==1
            assert len(calls.read_text().splitlines())==1
            assert (repo/"price.txt").read_text()=="41\n" and (repo/"label.txt").read_text()=="sum\n"
            assert (repo/".git/config").read_bytes()==config
            b=recovered
        else:
            revision=rpc("review.preview",review)
            assert revision["execution"]["agent"]=="qwen" and revision["execution"]["checks"]==["python3 -I -B test.py"]
            redo=dict(**review,operation_id=uid(),preview_id=revision["preview_id"])
            rpc("tasks.rework",redo,drop=True)
            if os.getenv("CHANGE_CLI"):
                replace_cli_during_final_stamp(pid, cli)
            rpc,project=owner.write_session(root,home,git=True,prepared=True,review=True,decisions=True,binding=rpc.binding)
            task.update(project_id=project)
            rpc("events.subscribe",dict(project_id=project))
            owner.until(lambda:completed(2),"rework")
            time.sleep(.5)
            if os.getenv("CHANGE_CLI"):
                attempt=completed(2)["attempts"][-1]
                assert attempt["state"]!="completed",attempt
                assert len((home/"calls").read_text().splitlines())==1
                print("PASS rework CLI replaced at final stamp",attempt)
                return
            b=get(2)
            assert b["attempt"]["rework_of"]==1 and b["attempt"]["state"]=="completed",b
            redo.update(project_id=project)
            assert lookup(redo)==rpc("tasks.rework",redo)
            assert get(1)["snapshot_id"]==a["snapshot_id"]
            assert len((home/"calls").read_text().splitlines())==2
        def state():
            return [cmd("git","-C",cwd,*args) for args in [("diff","--binary"),("ls-files","-s"),("rev-parse","HEAD"),("worktree","list","--porcelain")]]
        before=state()
        rpc("tasks.accept",dict(**target(b),operation_id=uid()))
        assert before==state()
        assert get(1)["root_identity"]==identity
        if mode=="isolated":
            branch=cmd("git","-C",cwd,"branch","--show-current")
            cmd("git","worktree","remove","--force",cwd)
            cmd("git","worktree","add",cwd,branch)
            assert get(1)["root_identity"]==identity
            assert str(cwd.stat().st_ino)!=identity["inode"] or int(cmd("stat","-c","%W",cwd))!=int(identity["birth_ns"])//1000000000
        if os.getenv("REVIEW_BOOK"):shutil.copyfile(home/"data/agent-hub/topics.tasks.json",os.environ["REVIEW_BOOK"])
        print("PASS",case,"restart, denied rework, accept" if isolated else "restart, loss, rework, accept",flush=True)
    finally:
        if sys.exc_info()[0]:
            for f in [home/"acp",*home.glob("data/agent-hub/logs/*")]:
                if f.is_file():print(f.name,f.read_text()[-1200:])
            book=home/"data/agent-hub/topics.tasks.json"
            if book.exists():print(book.read_text()[-2500:])
        stop()
        owner.binary=current

# Settings cause a keyring lookup. Never inherit the developer's session bus.
if os.getenv("H10_UPGRADE_FROM") and sys.argv[-1] != "--private-upgrade-bus":
    with tempfile.TemporaryDirectory() as tmp:
        conf=Path(tmp)/"bus.conf"
        services=Path(tmp)/"services"
        services.mkdir()
        (services/"org.freedesktop.secrets.service").write_text(
            "[D-BUS Service]\nName=org.freedesktop.secrets\nExec=/usr/bin/gnome-keyring-daemon --start --foreground --components=secrets\n")
        from xml.sax.saxutils import escape
        conf.write_text(f"""<busconfig><servicedir>{escape(str(services))}</servicedir><type>session</type><listen>unix:tmpdir=/tmp</listen>
          <policy context="default"><allow user="*"/><allow own="*"/>
          <allow send_destination="*"/><allow receive_sender="*"/></policy></busconfig>""")
        private=dict(HOME=tmp,XDG_CONFIG_HOME=tmp,XDG_DATA_HOME=tmp,XDG_RUNTIME_DIR=tmp,
                     PATH="/usr/bin:/bin",LANG="C.UTF-8",ASK="1",CHECK95="1",
                     H10_UPGRADE_FROM=os.environ["H10_UPGRADE_FROM"])
        if os.getenv("H12_DEB"): private["H12_DEB"]="1"
        private.update({k:os.environ[k] for k in ("PATH","LD_LIBRARY_PATH") if k in os.environ})
        sys.exit(sp.call(["dbus-run-session","--config-file="+str(conf),"--",
                          sys.executable,"-IBu",*sys.argv,"--private-upgrade-bus"],env=private))
if os.getenv("H10_UPGRADE_FROM"):
    sys.argv.pop()
for case in sys.argv[2:] or ["isolated/tasks.start"]:
    owner.isolated(case,run)
