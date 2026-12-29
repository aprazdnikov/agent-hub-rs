"""Private HOME, synthetic executor and real owner. No ssh configuration is read."""
import os
import shlex
import subprocess as s
import json
import sys
import tempfile
import time
import uuid
from pathlib import Path
from contextlib import ExitStack

binary=Path(sys.argv[1]).resolve(strict=True)
def service(home,stack):
    home.mkdir(mode=0o700)
    env=dict(HOME=str(home),XDG_DATA_HOME=str(home/'data'),XDG_CONFIG_HOME=str(home/'config'),
             XDG_CACHE_HOME=str(home/'cache'),XDG_RUNTIME_DIR=str(home),GIT_CONFIG_NOSYSTEM='1',
             PATH=f'{home}:/usr/bin:/bin',LANG='C.UTF-8',DBUS_SESSION_BUS_ADDRESS='disabled:')
    for name in ['qwen','opencode']:
        path=home/name
        path.write_text(EXECUTOR)
        path.chmod(0o700)
    owner=s.Popen([binary,'--service'],env=env,cwd=home,stdin=s.DEVNULL)
    def close():
        owner.terminate()
        owner.wait(timeout=10)
    stack.callback(close)
    for _ in range(150):
        if (home/'data/agent-hub/run/ferron.sock').is_socket():return env
        assert owner.poll() is None
        time.sleep(.04)
    raise RuntimeError('owner timeout')

def conn(h):
    p=s.Popen([binary,'--stdio-bridge'],env=h,stdin=s.PIPE,stdout=s.PIPE,text=True)
    stack.callback(p.wait,timeout=5)
    stack.callback(p.terminate)
    return p

def term(h,op=''):
    cmd=shlex.join([str(binary),'--remote-access',*op.split()])
    return s.check_output(['script','-qec',cmd,'/dev/null'],text=True,stdin=s.DEVNULL,env=h,timeout=6)

EXECUTOR='''#!/usr/bin/python3 -I
import sys,json,time,os
from pathlib import Path
if '--version' in sys.argv:
 print('0.25.0')
 sys.exit()
for line in sys.stdin:
 m=json.loads(line)
 if 'id' not in m:continue
 method=m['method']
 r={}
 if method=='initialize':r=dict(protocolVersion=1,agentCapabilities={},agentInfo=dict(name='demo',version='0.25.0'))
 if method in ('session/new','session/load'):
  os.chdir(m['params']['cwd'])
  r=dict(sessionId='demo')
 if method=='session/prompt':
  with open(Path.home()/'attempts','a') as f:print(os.getcwd(),m['params']['prompt'][0]['text'],file=f)
  time.sleep(3)
  print(json.dumps(dict(jsonrpc='2.0',method='session/update',params=dict(sessionId='demo',update=dict(sessionUpdate='agent_message_chunk',content=dict(type='text',text='completed'))))),flush=True)
  r=dict(stopReason='end_turn')
 print(json.dumps(dict(jsonrpc='2.0',id=m['id'],result=r)),flush=True)
'''
def rpc(p,m,**args):
 i=str(uuid.uuid4())
 print(json.dumps(dict(jsonrpc="2.0",id=i,method=m,params=args)),file=p.stdin,flush=True)
 while True:
  v=json.loads(p.stdout.readline())
  if v.get('id')==i: return v
def call(p,m,**args):
 v=rpc(p,m,**args)
 assert 'result' in v,(m,v.get('error'))
 return v['result']
def hello(p):
 return call(p,'system.hello',client='ferron-remote',min_version='1.9',max_version='1.9')
def uid():return str(uuid.uuid4())
def grant(p,h,actions=['tasks.read']):
 r=call(p,'access.request',root=root,actions=actions,operation_id=uid())
 i=r['request_id']
 assert i in term(h)
 term(h,'approve '+i)
 g=call(p,'access.status',request_id=i)
 assert g['state']=='granted'
 return g,i
def profile(p):
 w=hello(p)
 assert 'remote' in w['capabilities'] and not set(w['capabilities'])&{'acp','mcp','desktop.open'}
 return next(k for k in w['capabilities'] if k.startswith('remote.profile.'))
with ExitStack() as stack:
    temp=Path(stack.enter_context(tempfile.TemporaryDirectory()))
    root=str(temp/'repo')
    Path(root).mkdir()
    s.run(['git','init','-q',root],check=True,env=dict(HOME=str(temp),PATH='/usr/bin:/bin',GIT_CONFIG_NOSYSTEM='1'))
    a=service(temp/'a',stack)
    b=service(temp/'b',stack)
    for client,version,kind in [("ferron","1.9","access_denied"),("agent-hub-acp","1.9","access_denied"),("ferron-remote","1.8","incompatible_version")]:
        refused=conn(a)
        reply=rpc(refused,"system.hello",client=client,min_version=version,max_version=version)
        assert reply["error"]["data"]["kind"]==kind,reply
        refused.stdin.close()
    assert s.run([binary,"--remote-access"],env=a,stdin=s.DEVNULL,capture_output=True).returncode
    denied=conn(a)
    profile(denied)
    req=call(denied,"access.request",root=root,actions=["tasks.read"],operation_id=uid())
    term(a,"deny "+req["request_id"])
    assert call(denied,"access.status",request_id=req["request_id"])["state"]=="denied"
    p=conn(a)
    key=profile(p)
    actions=['tasks.read','tasks.write','handoff','templates','teams','repositories','automation.read']
    g,i=grant(p,a,actions)
    bind=dict(root=root,binding_id=g['binding_id'])
    t=conn(b)
    assert profile(t)!=key
    assert 'error' in rpc(t,'access.bind',operation_id=uid(),**bind)
    scope=dict(project_id=g['project_id'])
    call(p,'events.subscribe',**scope)
    for method in ["system.shutdown","desktop.open","acp.start","mcp.list"]:
        assert "error" in rpc(p,method,**scope)
    for m in ['templates.list' ,'teams.list','automation.list','agents.list']:
     r=call(p,m,**scope)
     assert 'desktop.open' not in r.get('allowed_actions',[])
     print(m,list(r))
    opts=dict(model=None,mode=None,effort=None)
    create=dict(**scope,title='Test',prompt='Remote task',agent='qwen',options=opts,operation_id=uid(),rules_revision='0')
    j=call(p,'tasks.create',**create)['task']
    task=dict(**scope,task_id=j['task_id'])
    repo=call(p,'projects.resolve',root=root)['repository_id']
    print("repositories",call(p,"repositories.list",**task).keys())
    tpl=dict(template_id="local",title="Review",backend="qwen",options=opts,instruction="Review",git_mode="workspace",verification=False,reviewer=None)
    save=dict(**scope,template=tpl,operation_id=uid(),expected_revision="0",rules_revision="0")
    change=call(p,"templates.save",**save)
    assert change==call(p,"templates.save",**save)
    assert change==call(p,"templates.receipt",**scope,operation_id=save["operation_id"])
    assert rpc(p,"templates.receipt",**scope,operation_id=uid())["error"]["data"]["kind"]=="outcome_unknown"
    assert call(p,"automation.page",**scope,offset=0,snapshot=None)["jobs"]==[]
    q=dict(**task,expected_revision=j['revision'],rules_revision='0')
    plan=call(p,'tasks.preview',**q,action='start',agent='qwen',options=opts,confirm_method='tasks.start',target=dict(repository_id=repo,mode='shared',base='workspace'),sources=[])
    ctx=plan['context']
    cmd=dict(**q,operation_id=uid(),preview_id=plan['preview_id'],prompt_sha256=ctx['prompt_sha256'],snapshot_sha256=ctx['confirmation']['snapshot_sha256'])
    if len(sys.argv)>2:
     print(json.dumps(dict(jsonrpc="2.0",id=uid(),method="tasks.start",params=cmd)),file=p.stdin,flush=True)
     time.sleep(.25)
     r=None
    else:
     r=call(p,"tasks.start",**cmd)
    p.terminate();p.wait()
    p=conn(a)
    assert profile(p)==key
    g=call(p,'access.bind',operation_id=uid(),**bind)
    scope=dict(project_id=g['project_id'])
    call(p,'events.subscribe',**scope)
    cmd.update(scope)
    saved=call(p,"operations.get",**scope,operation_id=cmd["operation_id"])
    assert saved["active"]==call(p,"tasks.start",**cmd)["active"]
    if r:assert saved["active"]==r["active"]
    print('same active')
    time.sleep(4)
    task.update(scope)
    detail=call(p,"tasks.get",**task)
    print(detail["attempts"][0]["state"])
    assert detail["attempts"][0]["operation_id"]==cmd["operation_id"]
    assert len(detail["attempts"])==1
    assert detail["attempts"][0]["state"]=="completed"
    preview=dict(**task,expected_revision=detail["task"]["revision"],rules_revision="0",backend="qwen",action="tasks.second_opinion",summary="review",runs=[1],options=opts,sources=[])
    allowed=detail['task']['allowed_actions']
    print('task actions',allowed)
    assert 'acp' not in allowed
    if 'tasks.second_opinion' in allowed:
     plan=call(p,'handoff.preview',**preview)
     assert not plan["execution"]["source_writable"]
     print("opinion",call(p,"tasks.second_opinion",**preview,operation_id=uid(),preview_id=plan["preview_id"]).keys())
    else:
     assert 'error' in rpc(p,'handoff.preview',**preview)
     print('sandbox unavailable')
    preview.update(backend='opencode',action='tasks.assign')
    plan=call(p,'handoff.preview',**preview)
    assignment=dict(preview,operation_id=uid(),preview_id=plan['preview_id'])
    assert call(p,'tasks.assign',**assignment)==call(p,'tasks.assign',**assignment)
    term(a,'revoke '+i)
    assert (temp/'a/attempts').read_text().splitlines()==[root+' Remote task']
    p.wait(timeout=5)
    revoked=conn(a)
    assert profile(revoked)==key
    assert 'error' in rpc(revoked,'access.bind',operation_id=uid(),**bind)
    assert "error" in rpc(revoked,"templates.receipt",**scope,operation_id=save["operation_id"])
    old=conn(b)
    profile(old)
    data=temp/"b/data/agent-hub"
    moved=temp/"b/saved"
    data.rename(moved)
    try:
        data.mkdir(mode=0o700)
        print(json.dumps(dict(jsonrpc="2.0",id=uid(),method="system.health",params={})),file=old.stdin,flush=True)
        old.wait(timeout=6)
        assert not old.stdout.read()
        print("PASS profile replacement")
    finally:
        data.rmdir()
        moved.rename(data)
    print('PASS')
