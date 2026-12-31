import os,sys,subprocess as sp,time,json,tempfile
from pathlib import Path
assert os.environ["RUNNER_ENVIRONMENT"]=="github-hosted"
win=sys.platform=="win32"
def run(*a):sp.run(a,check=True,timeout=240)
if win:
    home=Path(os.environ['LOCALAPPDATA'])/'Programs'
    hub=home/'agent-hub/agent-hub.exe'
    editor=home/'Ferron/Ferron.exe'
    run(next(Path.cwd().glob('*setup.exe')),'/S')
    run(next(Path.cwd().glob('Ferron-*.exe')),'/S')
    config=Path(os.environ['APPDATA'])/'Ferron'
else:
    hub=Path.home()/'Applications/agent-hub.app/Contents/MacOS/agent-hub'
    editor=Path('/Applications/Ferron.app/Contents/MacOS/ferron')
    import hashlib,shutil
    current=next(Path.cwd().glob('*.app.zip'))
    old=Path("baseline.zip")
    run('curl','-fsSL','--retry','3','https://github.com/aprazdnikov/agent-hub-rs/releases/download/v1.6.1/'+current.name,'-o',old)
    assert hashlib.sha256(old.read_bytes()).hexdigest()==json.loads(Path('scripts/verified-inputs.json').read_text())['old'][current.name]
    assert not hub.parents[2].exists()
    def replace(src,version):
        if hub.parents[2].exists():shutil.rmtree(hub.parents[2])
        run('ditto','-x','-k',src,Path.home()/'Applications')
        assert sp.check_output([hub,'--version']).decode().strip()=='agent-hub '+version
        print('installed',version,flush=True)
    replace(old,'1.6.1')
    replace(current,'1.7.0')
    run('codesign','--verify','--strict','--deep',hub.parents[2])
    run('sudo','installer','-pkg',next(Path.cwd().glob('*.pkg')),'-target','/')
    config=Path.home()/'.config/ferron'
assert hub.exists() and editor.exists()
run(sys.executable,'scripts/test-release-modes.py',hub,'1.7.0')

with open("service.pid","wb") as stream:
    sp.run([hub,"--start-service"],stdout=stream,check=True,timeout=25)
pid=int(Path("service.pid").read_bytes().strip())
print("Service PID",pid,flush=True)
try:
    out=sp.check_output([Path("ipc-sdk/target/debug/examples/paired"+(".exe" if win else "")).resolve()],timeout=30,text=True)
    print(out,flush=True)
    assert out.strip().endswith("peer "+str(pid))
finally:
    run(hub,'--stop-idle-service')
if not win:
    replace(old,'1.6.1')
    shutil.rmtree(hub.parents[2])
    assert not hub.exists()
    print("PASS Mac upgrade rollback removal")
