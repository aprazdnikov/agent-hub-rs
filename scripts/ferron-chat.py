"""Live private owner, Xvfb, separate Python panel, Hub stdio adapter and synthetic Qwen."""
import hashlib
import json
import subprocess as sp
import uuid
import select

def uid():
    return str(uuid.uuid4())

def run(owner,home,env,rpc,task,create,start,stop):
    root=home/"A/магазин"
    scope=dict(project_id=task["project_id"])
    info=rpc("tasks.get",task)
    print("G06",info)
    assert "acp" in info["task"]["allowed_actions"]
    t=dict(template_id="local",title="Review",backend="qwen",options=create["options"],instruction="Review",git_mode="workspace",verification=True,reviewer=None)
    actual=rpc("templates.preview",dict(**scope,template=dict(t,verification=False),expected_revision="0",rules_revision="1"))
    assert actual["execution"]["checks"]==["python3 -I -B test.py"],actual
    save=dict(**scope,template=t,operation_id=uid(),expected_revision="0",rules_revision="1")
    rpc("templates.save",dict(save,operation_id=create["operation_id"]),expected="operation_conflict")
    assert rpc("templates.save",save)==rpc("templates.save",save)
    delete=dict(**scope,template_id="local",operation_id=uid(),expected_revision="1")
    rpc("templates.delete",dict(delete,operation_id=create["operation_id"]),expected="operation_conflict")
    assert rpc("templates.delete",delete)==rpc("templates.delete",delete)
    for cmd in (save,delete):
        rpc("tasks.create",dict(create,operation_id=cmd["operation_id"]),expected="operation_conflict")
    rpc("templates.save",dict(save,operation_id=uid()),expected="stale_revision")
    print("PASS template_revision_conflict")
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
    def open_session(session=None,run=None,expected=None,binding=None):
        nonlocal proc
        proc=sp.Popen([owner.binary,"--acp"],env=env,cwd=home,stdin=sp.PIPE,stdout=sp.PIPE,bufsize=0)
        send("initialize",dict(protocolVersion=1,clientCapabilities={}))
        init=read()["result"]
        assert init["_meta"]["hub"]["pid"]==proc.pid
        assert init["agentCapabilities"]["loadSession"] and init["_meta"]["hub"]["history"]
        body=dict(cwd=str(root),mcpServers=[],_meta=dict(hub=dict(binding_id=binding or rpc.binding,task_id=task["task_id"])))
        if run is not None:body["_meta"]["hub"]["run"]=run
        send("session/load" if session else "session/new",dict(body,sessionId=session) if session else body)
        if expected:
            read(expected)
            close()
            return
        return read()["result"]["sessionId"]
    def chunk(sid,kind,text,live=False):
        frame=read()
        params=frame["params"]
        meta=params["_meta"]["hub"]
        assert frame["method"]=="session/update" and params["sessionId"]==sid
        assert meta["task_id"]==task["task_id"] and meta["run"]==1 and bool(meta["run_token"])==live
        assert params["update"]==dict(sessionUpdate=kind+"_message_chunk",content=dict(type="text",text=text)),frame
    def allow(frame):
        send(key=frame["id"],result=dict(outcome=dict(outcome="selected",optionId="allow_once")))
    def close():
        proc.stdin.close()
        assert proc.wait(timeout=5)==0
    def resume():
        info=rpc("tasks.get",task)
        assert info["git_mode"]=="workspace",info
        card=next(c for c in rpc("events.subscribe",scope)["tasks"] if c["task_id"]==task["task_id"])
        for c in (card,info["task"]):
            assert "acp.resume" in c["allowed_actions"] and "acp" not in c["allowed_actions"],c
    def terminal():
        while True:
            f=read()
            if f.get("method")=="session/update":
                meta=f["params"]["_meta"]["hub"]
                if meta["run_token"] is None:
                    assert meta["run"]==1,meta
                    break
    proc=None
    primary=task
    quota=rpc("tasks.create",dict(create,agent="codex",operation_id=uid()))
    task=dict(**scope,task_id=quota["task"]["task_id"])
    sid=open_session()
    for i,text in enumerate(("Fix test","Check again")):
        turn=send("session/prompt",dict(sessionId=sid,prompt=[dict(type="text",text=text)],_meta=dict(hub=dict(operation_id=uid()))))
        allow(read())
        while read().get("id")!=turn:pass
        agents=rpc("agents.list",scope)["agents"]
        codex=next(a for a in agents if a["backend"]=="codex")
        print("LIMIT",codex)
        assert codex["state"]==("unavailable" if i else "available"),codex
        assert (codex.get("reason")=="quota_exhausted")==bool(i)
    close()
    detail=rpc("tasks.get",task)
    assert detail["backend"]=="codex" and "tasks.assign" in detail["task"]["allowed_actions"],detail
    assert (home/"codex-turns").read_text().splitlines()==["turn","turn"]
    alternative=dict(**task,expected_revision=detail["task"]["revision"],rules_revision="1",backend="qwen",action="tasks.assign",summary="Check limit",runs=[2],options=create["options"],sources=[])
    assert rpc("handoff.preview",alternative)["execution"]["agent"]=="qwen"
    assert detail==rpc("tasks.get",task)
    task=primary
    print("PASS quota")
    session=open_session()
    cmd=dict(sessionId=session,prompt=[dict(type="text",text="Fix test")],_meta=dict(hub=dict(operation_id=uid())))
    send("session/prompt",dict(cmd,sessionId="different"))
    read("wrong_project")
    assert not (home/"calls").exists()
    cancelled=send("session/prompt",cmd)
    ticket=read()
    send("session/cancel",dict(sessionId=session))
    response=read()
    assert response["id"]==cancelled and response["result"]["stopReason"]=="cancelled"
    allow(ticket)
    turn=send("session/prompt",cmd)
    plan=read()
    meta=plan["params"]["_meta"]["hub"]
    assert meta["kind"]=="plan" and meta["execution"]["workspace"]=="workspace"
    assert meta["input_sha256"]==hashlib.sha256(cmd["prompt"][0]["text"].encode()).hexdigest()
    assert meta["prompt_sha256"]==hashlib.sha256(meta["prompt"].encode()).hexdigest()
    assert not (home/"calls").exists()
    print("PASS ACP PID, foreign session, cancelled ticket, input and prompt")
    allow(plan)
    streamed=""
    closed=False
    while True:
        frame=read()
        update=frame.get("params",{}).get("update",{})
        if update.get("sessionUpdate")=="agent_message_chunk":streamed+=update["content"]["text"]
        if update.get("sessionUpdate")=="tool_call_update":closed=True
        if frame.get("method")=="session/request_permission":
            assert streamed=="START-",streamed
            tool=frame["params"]["_meta"]["hub"]
            q=rpc("approvals.list",scope)["pending"][0]
            assert tool["kind"]=="tool" and q["deadline"]==tool["deadline"] and q["request_id"]==tool["request_id"]
            rpc("approvals.respond",dict(**task,request_id=q["request_id"],run_token=q["run_token"],expected_revision=q["revision"],allow=True,operation_id=uid()))
        if frame.get("id")==turn:break
    assert closed and streamed=="START-done",streamed
    close()
    assert len((home/"calls").read_text().splitlines())==1
    previous=rpc.binding
    print("PASS acp_round_trip")
    stop()
    rpc,project=start()
    scope=dict(project_id=project)
    task.update(scope)
    assert next(a for a in rpc("agents.list",scope)["agents"] if a["backend"]=="codex")["state"]=="available"
    for mutation,body in [("templates.save",save),("templates.delete",delete)]:
        rpc(mutation,dict(body,**scope))
        rpc("tasks.create",dict(create,**scope,operation_id=body["operation_id"]),expected="operation_conflict")
    assert open_session(session)==session
    close()
    open_session(session,2,"stale_run")
    open_session("0"*64,1,"wrong_project")
    open_session(session,1,"access_denied",previous)
    assert open_session(session,1)==session
    chunk(session,"user","Fix test")
    chunk(session,"agent","START-done")
    assert len((home/"calls").read_text().splitlines())==1
    print("PASS completed load")
    repeat=send("session/prompt",cmd)
    while True:
        frame=read()
        assert frame.get("method")!="session/request_permission"
        if frame.get("id")==repeat:break
    close()
    assert len((home/"calls").read_text().splitlines())==1
    original=rpc("tasks.get",task)
    print("SOURCE",original)
    source=dict(kind="file",path="sample.txt",text="unsaved42",unsaved=True,sha256=hashlib.sha256(b"unsaved42").hexdigest())
    preview=dict(**task,expected_revision=original["task"]["revision"],rules_revision="1",backend="qwen",action="tasks.second_opinion",summary="Please review",runs=[1],options=create["options"],sources=[source])
    plan=rpc("handoff.preview",preview)
    assert plan["execution"]["checks"]==[] and not plan["execution"]["source_writable"]
    command=dict(preview,operation_id=uid(),preview_id=plan["preview_id"])
    saved=rpc("tasks.second_opinion",command)
    opinion_id=command["operation_id"]
    opinion_receipt=saved
    assert saved==rpc("operations.get",dict(**scope,operation_id=command["operation_id"]))
    assert saved["task"]["opinion_of"]==task["task_id"]
    task=dict(**scope,task_id=saved["task"]["task_id"])
    linked=rpc("tasks.get",task)
    print("LINKED",linked)
    assert linked["git_mode"]=="workspace" and "acp" in linked["task"]["allowed_actions"]
    sid=open_session()
    turn=send("session/prompt",dict(sessionId=sid,prompt=[dict(type="text",text=linked["prompt"])],_meta=dict(hub=dict(operation_id=uid()))))
    allow(read())
    while read().get("method")!="session/request_permission":pass
    close()
    resume()
    assert open_session(sid)==sid
    result=""
    while True:
        frame=read()
        result+=str(frame)
        if frame.get("method")=="session/request_permission":allow(frame)
        if frame.get("method")=="session/update" and frame["params"]["_meta"]["hub"]["run_token"] is None:break
    close()
    assert (root/"price.txt").read_text().strip()=="42" and "opinion-ok" in result
    print("PASS second_opinion")
    task=dict(**scope,task_id=original["task"]["task_id"])
    query=dict(preview,backend="opencode",action="tasks.assign",runs=[],sources=[],summary="Continue selected only")
    plan=rpc("handoff.preview",query)
    command=dict(query,preview_id=plan["preview_id"],operation_id=uid())
    assigned=rpc("tasks.assign",command)
    assert assigned==rpc("tasks.assign",command)
    assert assigned["task"]["task_id"]==task["task_id"]
    assert int(assigned["task"]["revision"])==int(query["expected_revision"])+1
    open_session(session,1,"stale_run")
    assert open_session(session)==session
    turn=send("session/prompt",dict(sessionId=session,prompt=[dict(type="text",text="Next step")],_meta=dict(hub=dict(operation_id=uid()))))
    plan=read()
    meta=plan["params"]["_meta"]["hub"]
    assert meta["execution"]["agent"]=="opencode" and "Continue selected only" in meta["prompt"] and "Fix test" not in meta["prompt"]
    allow(plan)
    while read().get("id")!=turn:pass
    close()
    card=rpc("tasks.get",task)
    assert card["attempts"][0]==original["attempts"][0] and card["attempts"][1]["state"]=="completed",card
    assert len((home/"calls").read_text().splitlines())==2
    assert open_session(session)==session
    def advance(text):
        turn=send("session/prompt",dict(sessionId=session,prompt=[dict(type="text",text=text)],_meta=dict(hub=dict(operation_id=uid()))))
        plan=read()
        meta=plan["params"]["_meta"]["hub"]
        assert {"mode","effort"}<=meta["execution"].keys()
        allow(plan)
        while read().get("id")!=turn:pass
        blocks=json.loads((home/"calls").read_text().splitlines()[-1])[1]
        assert meta["prompt"] in [b["text"] for b in blocks],blocks
        return meta["prompt"]
    third=advance("Third question")
    assert "Next step" in third and "done" in third and "Fix test" not in third
    again=dict(query,backend="qwen",expected_revision=rpc("tasks.get",task)["task"]["revision"],runs=[3],summary="Second assignment")
    plan=rpc("handoff.preview",again)
    rpc("tasks.assign",dict(again,operation_id=uid(),preview_id=plan["preview_id"]))
    fourth=advance("Fourth question")
    assert "Third question" in fourth and "Next step" not in fourth and "Fix test" not in fourth
    print("PASS handoff_preserves_steps")
    for n in range(5,33):
        advance(str(n))
        assert len(rpc("tasks.get",task)["attempts"])==n
    cap=rpc("tasks.get",task)
    for c in (cap["task"],next(c for c in rpc("events.subscribe",scope)["tasks"] if c["task_id"]==task["task_id"])):
        assert "tasks.second_opinion" in c["allowed_actions"] and not {"acp","tasks.assign"}.intersection(c["allowed_actions"]),c
    full=dict(query,expected_revision=cap["task"]["revision"])
    rpc("handoff.preview",full,expected="limit_exceeded")
    rpc("tasks.assign",dict(full,operation_id=uid(),preview_id=plan["preview_id"]),expected="limit_exceeded")
    extra=send("session/prompt",dict(sessionId=session,prompt=[dict(type="text",text="33")],_meta=dict(hub=dict(operation_id=uid()))))
    assert read("limit_exceeded")["id"]==extra
    assert cap==rpc("tasks.get",task)
    close()
    print("PASS capacity")
    for mode in ("cancel","reload","reject","panel","chat"):
        created=rpc("tasks.create",dict(create,**scope,operation_id=uid(),prompt="Hold"))
        task=dict(**scope,task_id=created["task"]["task_id"])
        sid=open_session()
        turn=send("session/prompt",dict(sessionId=sid,prompt=[dict(type="text",text="Hold")],_meta=dict(hub=dict(operation_id=uid()))))
        allow(read())
        def waiting():
            text=""
            while True:
                f=read()
                if f.get("method")=="session/request_permission":
                    assert text=="START-"
                    return f
                u=f["params"]["update"]
                if u["sessionUpdate"]=="agent_message_chunk":text+=u["content"]["text"]
        pending=waiting()
        loaded=mode in ("reload","panel","chat")
        if loaded:
            close()
            resume()
            assert open_session(sid,1)==sid
            chunk(sid,"user","Hold",True)
            old=pending["params"]["_meta"]["hub"]
            pending=waiting()
            assert pending["params"]["_meta"]["hub"]==old
        if mode=="panel":
            q=rpc("approvals.list",scope)["pending"][0]
            rpc("approvals.respond",dict(**task,request_id=q["request_id"],run_token=q["run_token"],expected_revision=q["revision"],allow=True,operation_id=uid()))
        elif mode=="chat":allow(pending)
        elif mode=="reject":
            send(key=pending["id"],result=dict(outcome=dict(outcome="selected",optionId="reject_once")))
        else:
            send("session/cancel",dict(sessionId=sid))
        if loaded:
            terminal()
            send("session/prompt",dict(sessionId=sid,prompt=[dict(type="text",text="Next")],_meta=dict(hub=dict(operation_id=uid()))))
            next_plan=read()
            assert next_plan["params"]["_meta"]["hub"]["kind"]=="plan"
            send(key=next_plan["id"],result=dict(outcome=dict(outcome="selected",optionId="reject_once")))
            assert read()["result"]["stopReason"]=="cancelled"
        else:
            while True:
                f=read()
                if f.get("id")==turn:
                    assert f["result"]["stopReason"]==("end_turn" if mode=="reject" else "cancelled")
                    break
        owner.until(lambda:not rpc("approvals.list",scope)["pending"],"panel close")
        close()
        if mode in ("cancel","reload"):
            owner.until(lambda:rpc("tasks.get",task)["attempts"][0]["state"]=="interrupted","interruption")
        assert len(rpc("tasks.get",task)["attempts"])==1
        print("PASS",mode)
    stop()
    keys=("XDG_DATA_HOME","XDG_CONFIG_HOME","XDG_CACHE_HOME")
    first_env={k:env[k] for k in keys}
    env.update({k:v+"-b" for k,v in first_env.items()})
    other,b=start()
    other("operations.get",dict(project_id=b,operation_id=opinion_id),expected="outcome_unknown")
    assert all(t["builtin"] for t in other("templates.list",dict(project_id=b))["items"])
    assert not other("events.subscribe",dict(project_id=b))["tasks"]
    second=dict(save,project_id=b,rules_revision="0",template=dict(t,title="B",verification=False))
    assert other("templates.save",second)["revision"]=="1"
    stop()
    env.update(first_env)
    rpc,a=start()
    assert rpc("operations.get",dict(project_id=a,operation_id=opinion_id))==dict(opinion_receipt,project_id=a)
    assert rpc("templates.save",dict(save,project_id=a))["revision"]=="1"
    old=next(x for x in rpc("templates.list",dict(project_id=a))["items"] if x["template_id"]=="local")
    assert old["revision"]=="2" and old["template"] is None
    print("PASS profile A-B-A")
    rpc("access.revoke",dict(project_id=a,operation_id=uid(),binding_id=rpc.binding))
    open_session(sid,1,"access_denied")
    stop()
    env["XDG_CONFIG_HOME"]+="-separate"
    rpc,_project=start()
    open_session(sid,1,"wrong_project")
    print("PASS revoked and changed configuration")
