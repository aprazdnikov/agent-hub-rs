"""Private G08 profile or loopback GitLab simulator. Never uses the caller's Git profile."""
import argparse
import json
import os
from pathlib import Path
import subprocess as sp
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit, unquote

repo = "group/demo"
timestamp = "2026-12-27T00:00:00Z"


def prepare(home, host, policy):
    home.mkdir(mode=0o700)
    clone = home/"repo"
    clone.mkdir()
    def git(*args):
        return sp.check_output(["git", *args], cwd=clone, text=True,
            env=dict(PATH="/usr/bin:/bin", HOME=str(home), GIT_CONFIG_NOSYSTEM="1")).strip()
    git("init","-b","main")
    git("remote","add","origin",f"{host}/{repo}.git")
    refs = []
    for value in ["old", "new"]:
        (clone/"total.py").write_text(value+"\n")
        git("add","total.py")
        git("-c","user.name=Lab","-c","user.email=lab@localhost","commit","-m",value)
        refs.append(git("rev-parse","HEAD"))
    base, head = refs
    (home/"refs.json").write_text(json.dumps(refs))
    (home/".agent-hub").mkdir()
    (home/".agent-hub/gitlab-projects.json").write_text(json.dumps({host:{repo:str(clone)}}))
    jobs, bindings, streams = [], [], []
    for key,kind in [("mr","merge_request"),("ci","failed_pipeline")]:
        mr = key=="mr"
        common=dict(id=key,plugin="gitlab",kind=kind,repositories=[repo],branches=[],
                    enabled=True,ignore_drafts=False,automatic_start=False,instruction="Review",
                    publication=policy if mr else "Local")
        bindings.append(dict(common,name=key,trigger="Manual",gitlab_url=host,
                             parameters={},include_context=False))
        streams.append(dict(rule=key,repo=repo,cursor=None))
        rule=dict(common,name="Lab",agent="qwen",options={},
                  profile=dict(bot="bot",url=host,parameters={},trigger="Manual",include_context=False,signature="",legacy_wire=False))
        event=dict(id="7",version=f"{base}:{base}:{head}" if mr else head+":"+timestamp,
                   title="Lab",url=f"{host}/{repo}/-/"+("merge_requests" if mr else "pipelines")+"/7",
                   source_branch="fix",target_branch="main" if mr else None)
        positions=[dict(old_path="total.py",new_path="total.py",old_line=1,new_line=None),
                   dict(old_path="total.py",new_path="total.py",old_line=None,new_line=1),None] if mr else []
        findings=[dict(body="Finding "+str(i),path="total.py" if pos else None,line=1 if pos else None,selected=False,sent=False) for i,pos in enumerate(positions)]
        jobs.append(dict(id=key,rule_name="Lab",repository=repo,event=event,agent="qwen",
            status="Review" if mr else "Pending",summary="Lab",findings=findings,local_only=rule["publication"]=="Local",
            rule=rule,origin=host,positions=positions,publish_approved=False,revision=1))
    bot=dict(id="bot",name="Lab",enabled=True,agent="qwen",options={},instruction="",bindings=bindings)
    plugin=dict(registration="gitlab",enabled=True,description=dict(id="gitlab",name="GitLab",event_kinds=["merge_request","failed_pipeline"],publish_kinds=["merge_request"],capabilities=["poll","inspect","publish_idempotent"]))
    dest=home/"data/agent-hub"
    dest.mkdir(parents=True)
    (dest/"automation-v1.json").write_text(json.dumps(dict(version=3,plugins=[plugin],bots=[bot],jobs=jobs,streams=streams)))
    print(clone,base,head,flush=True)


def serve(home, host, port):
    base,head=json.loads((home/"refs.json").read_text())
    log=home/"posts.jsonl"
    class GitLab(BaseHTTPRequestHandler):
        def answer(self,obj,code=200):
            self.send_response(code)
            self.send_header("Content-Type","application/json")
            self.end_headers()
            self.wfile.write(json.dumps(obj).encode())
        def posts(self):
            return [json.loads(x) for x in log.read_text().splitlines()] if log.exists() else []
        def do_GET(self):
            path=unquote(urlsplit(self.path).path)
            if path=="/api/v4/user":
                return self.answer(dict(id=42,username="lab"))
            prefix="/api/v4/projects/"+repo+"/"
            if not path.startswith(prefix):
                return self.answer({},404)
            path=path[len(prefix):]
            sha="e"*40 if (home/"stale").exists() else head
            v=dict(id=1,base_commit_sha=base,start_commit_sha=base,head_commit_sha=sha)
            diff=dict(old_path="total.py",new_path="total.py",a_mode="100644",b_mode="100644",diff="@@ -1 +1 @@\n-old\n+new\n",new_file=False,renamed_file=False,deleted_file=False)
            choices={"merge_requests/7":dict(iid=7,state="opened",source_branch="other" if (home/"midsource").exists() and self.posts() else "fix",target_branch="main",sha=sha,title="Review",
                web_url=f"{host}/{repo}/-/merge_requests/7",diff_refs=dict(base_sha=base,start_sha=base,head_sha=sha)),
                "merge_requests/7/versions":[v],"merge_requests/7/versions/1":dict(v,state="collected",real_size="1",diffs=[diff]),
                "merge_requests/7/discussions":self.posts(),
                "pipelines/7":dict(id=7,sha=sha,ref="fix",status="failed",updated_at=timestamp,web_url=f"{host}/{repo}/-/pipelines/7"),
                "pipelines/7/jobs":[dict(id=15,name="PRIVATE_TEST_VALUE",stage="test",failure_reason="script_failure")]}
            self.answer(choices.get(path,[]))
        def do_POST(self):
            assert unquote(self.path)=="/api/v4/projects/group/demo/merge_requests/7/discussions"
            data=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            num=len(self.posts())+1
            if (home/f"fail-{num}").exists():
                return self.answer({},400)
            receipt=dict(notes=[dict(data,id=100+num,author=dict(id=42))])
            with log.open("a") as out:
                print(json.dumps(receipt),file=out)
            if (home/f"drop-{num}").exists():
                self.close_connection=True
                return
            self.answer(receipt,201)
    ThreadingHTTPServer(("127.0.0.1",port),GitLab).serve_forever()


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("action",choices=["prepare","serve"])
    parser.add_argument("profile",type=Path)
    parser.add_argument("--port",type=int,default=18808)
    parser.add_argument("--policy",choices=["Manual","Local","Automatic"],default="Manual")
    args=parser.parse_args()
    address=f"http://127.0.0.1:{args.port}"
    if args.action=="prepare":
        prepare(args.profile.resolve(),address,args.policy)
    else:
        serve(args.profile.resolve(),address,args.port)
