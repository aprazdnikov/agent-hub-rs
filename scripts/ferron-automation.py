"""G08 process check, with an isolated X server and synthetic loopback GitLab only."""
import importlib.util
import json
import os
from pathlib import Path
import socket
import subprocess as sp
import sys
import tempfile
import time
import uuid

binary=Path(sys.argv[1]).resolve(strict=True)
case=sys.argv[2]
spec=importlib.util.spec_from_file_location("owner",Path(__file__).with_name("ferron-owner-tests.py"))
owner=importlib.util.module_from_spec(spec)
spec.loader.exec_module(owner)
mock=Path(__file__).with_name("ferron-gitlab.py")
def uid():
    return str(uuid.uuid4())


def exercise(root):
    home=root/"profile"
    sp.check_call([sys.executable,"-IB",mock,"prepare",home,"--policy","Local" if case=="local" else "Manual"])
    if case=="wrong-origin":
        path=home/"data/agent-hub/automation-v1.json"
        book=json.loads(path.read_text())
        for job in book["jobs"]:
            job["origin"]="http://127.0.0.1:18809"
        path.write_text(json.dumps(book))
    server=sp.Popen([sys.executable,"-IB",mock,"serve",home])
    env=dict(HOME=str(home),XDG_DATA_HOME=str(home/"data"),XDG_CONFIG_HOME=str(home/"config"),
             XDG_CACHE_HOME=str(home/"cache"),XDG_RUNTIME_DIR=str(home),DISPLAY=os.environ["DISPLAY"],
             PATH="/usr/bin:/bin",GIT_CONFIG_NOSYSTEM="1",GIT_ALLOW_PROTOCOL="file",
             LIBGL_ALWAYS_SOFTWARE="1",LANG="C.UTF-8",DBUS_SESSION_BUS_ADDRESS="disabled:")
    if case=="uuid":
        (home/"bin").mkdir(exist_ok=True)
        (home/"bin/pi").symlink_to("/bin/false")
        env["PATH"]=str(home/"bin")+":"+env["PATH"]
    gui=None
    def connect():
        nonlocal gui
        if gui is None:
            pid=int(sp.check_output([binary,"--start-service"],env=env))
            gui=sp.Popen([binary],cwd=home,env=env)
            owner.until(lambda:sp.run(["xdotool","search","--onlyvisible","--name",str(pid)+"$"],capture_output=True).returncode==0,"Desktop")
        sock=socket.socket(socket.AF_UNIX)
        sock.settimeout(10)
        sock.connect(str(home/"data/agent-hub/run/ferron.sock"))
        stream=sock.makefile("rb")
        project=None
        def rpc(method,expected=None,drop=False,**params):
            if project and not method.startswith("access."):
                params.update(project_id=project)
            frame=dict(jsonrpc="2.0",id=uid(),method=method,params=params)
            sock.sendall(json.dumps(frame).encode()+b"\n")
            if drop:
                stream.close()
                sock.close()
                return
            while True:
                answer=json.loads(stream.readline())
                if answer.get("method")!="events.changed":
                    break
            if expected:
                assert answer["error"]["data"]["kind"]==expected,answer
                return
            assert "result" in answer,(method,answer)
            return answer["result"]
        version="1.8" if case=="old" else "1.9"
        hello=rpc("system.hello",client="ferron",min_version="1.0",max_version=version)
        assert hello["version"]==version,hello
        if case=="old":
            assert "automation.read" not in hello["capabilities"]
            return
        actions=["tasks.read"]
        if case not in ("readonly","publish-only"):
            actions.append("tasks.write")
        actions.append("automation.read")
        if case not in ("readonly","write-only"):
            actions.append("automation.publish")
        if case=="uuid":
            actions.insert(2,"templates")
        req=rpc("access.request",root=str(home/"repo"),operation_id=uid(),actions=actions)
        if case=="readonly":
            # The read-only grant button is narrower than the write grant.
            owner.x("mousemove",10,10)
            time.sleep(.8)
            pixels=(root/"Xvfb_screen0").read_bytes()[-1200*900*4:]
            rows=[pixels[y*4800:(y+1)*4800] for y in range(900)]
            edges={y for y in range(172,860) if rows[y][480:888]==rows[y][600:604]*102
                   and rows[y][:4]!=rows[y][600:604]}
            owner.click(180,min(y for y in edges if y+31 in edges)+16)
            time.sleep(.5)
        else:
            owner.approve(root)
        grant=rpc("access.status",request_id=req["request_id"])
        assert grant["state"]=="granted" and grant["actions"]==actions,grant
        project=grant["project_id"]
        rpc("automation.list",expected="unavailable")
        rpc("events.subscribe")
        return rpc
    try:
        rpc=connect()
        if case=="old":return
        jobs=rpc("automation.list")["jobs"]
        print("jobs",jobs,flush=True)
        if case=="wrong-origin":
            assert not jobs
            rpc("automation.get",expected="wrong_project",job_id="mr")
            return
        assert len(jobs)==2
        def get():
            return rpc("automation.get",job_id="mr")
        def mutation(j):
            return dict(job_id=j["job_id"],version=j["version"],expected_revision=j["revision"],operation_id=uid())
        j=get()
        print("verified",j,flush=True)
        q=dict(mutation(j),author=j["author"],findings=[dict(index=i,body=f"Edited {i}",position=f["position"]) for i,f in enumerate(j["findings"][:2])])
        publish="automation.publish"
        posts=home/"posts.jsonl"
        ci=rpc("automation.get",job_id="ci")
        m=mutation(ci)
        if case=="uuid":
            def task(key):
                return dict(operation_id=key,title="UUID",prompt="Draft",agent="pi",
                            options=dict(model=None,mode=None,effort=None),rules_revision="0")
            def template(key):
                return dict(operation_id=key,expected_revision="0",rules_revision="0",
                            template=dict(template_id="test",title="Test",instruction="Draft",
                                          backend="pi",options=task(key)["options"],git_mode="workspace",
                                          verification=False,reviewer=None))
            for method,params in (("tasks.create",task),("templates.save",template)):
                key=uid()
                rpc(method,**params(key))
                for action,body in (("automation.create_task",m),("automation.stop",m),(publish,q)):
                    rpc(action,expected="operation_conflict",
                        **dict(body,operation_id=key,expected_revision="999"))
            rpc("automation.create_task",expected="stale_revision",**dict(m,expected_revision="999"))
            rpc("automation.create_task",**m)
            rpc("tasks.create",expected="operation_conflict",**dict(task(m["operation_id"]),rules_revision="999"))
            rpc("templates.save",expected="operation_conflict",**template(m["operation_id"]))
            assert not posts.exists()
            return
        manage=case not in ("readonly","publish-only")
        for method in ("automation.stop","automation.create_task"):
            assert (method in ci["allowed_actions"])==manage
            if not manage:
                rpc(method,expected="access_denied",**m)
        if case in ("readonly","local","write-only"):
            assert publish not in j["allowed_actions"]
            rpc(publish,expected="access_denied",**q)
            assert not posts.exists()
            if case!="write-only":
                return
        else:
            assert publish in j["allowed_actions"]
        if manage:
            draft=rpc("automation.create_task",**m)
            assert draft==rpc("automation.create_task",**m)
            assert "PRIVATE_TEST_VALUE" not in str(draft) and "script_failure" in str(draft)
            assert draft["draft"]["source"]==ci["url"]
            print("CI",draft)
            stop=rpc("automation.stop",**mutation(ci))
            assert stop["status"]=="stopped"
            if case=="write-only":
                assert not posts.exists()
                return
        if case=="stale":
            (home/"stale").touch()
            assert get()["stale"]
            rpc(publish,expected="stale_result",**q)
            assert not posts.exists()
            return
        if case=="midsource":
            (home/"midsource").touch()
        if case=="drop-first":
            (home/"drop-1").touch()
        if case in ("drop","fail"):
            (home/(case+"-2")).touch()
        receipt=rpc(publish,**q)
        if case not in ("drop","drop-first"):
            assert receipt==rpc(publish,**q)
        rpc(publish,expected="operation_conflict",**dict(q,findings=q["findings"][:1]))
        def terminal():
            j=get()
            return j if j["status"]!="publishing" else None
        result=owner.until(terminal,"publication")
        print(result,flush=True)
        if case=="midsource":
            assert result["stale"] and result["findings"][0]["url"]
            assert len(posts.read_text().splitlines())==1
            return
        if case in ("drop","drop-first"):
            first=case=="drop-first"
            assert result["findings"][0 if first else 1]["state"]=="uncertain"
            for _ in range(2):
                assert receipt==rpc(publish,**q)
                result=get()
                assert result["status"]==("review" if first else "done") and not result["reason"]
                assert (publish in result["allowed_actions"])==first
                assert len(posts.read_text().splitlines())==(1 if first else 2)
            if first:
                rpc(publish,**dict(mutation(result),author=result["author"],findings=q["findings"][1:]))
                result=owner.until(terminal,"explicit remainder")
            assert result["status"]=="done" and publish not in result["allowed_actions"]
        if case=="fail":
            assert result["findings"][1]["state"]=="failed"
            (home/"fail-2").unlink()
            rpc(publish,**dict(mutation(result),author=result["author"],findings=q["findings"][1:]))
            result=owner.until(terminal,"retry")
        assert all(f["url"] and f["state"]=="published" for f in result["findings"][:2]),result
        entries=[json.loads(line)["notes"][0] for line in posts.read_text().splitlines()]
        assert len(entries)==2 and entries[0]["position"]["old_line"]==1 and entries[1]["position"]["new_line"]==1
        assert all(e["body"].startswith("Edited "+str(i)) for i,e in enumerate(entries))
        print("POSTS",entries)
    finally:
        if gui:gui.terminate()
        server.terminate()


with tempfile.TemporaryDirectory() as work:
    r=Path(work)
    rfd,wfd=os.pipe()
    display=sp.Popen(["Xvfb","-displayfd",str(wfd),"-noreset","-nolisten","tcp","-screen","0","1200x900x24","-fbdir",r],pass_fds=(wfd,))
    os.close(wfd)
    number=os.read(rfd,32).strip()
    os.close(rfd)
    assert number.isdigit()
    os.environ["DISPLAY"]=":"+number.decode()
    try:
        owner.until(lambda:(r/"Xvfb_screen0").exists(),"Xvfb")
        exercise(r)
        print("PASS",case)
    finally:
        display.terminate()
        display.wait()
