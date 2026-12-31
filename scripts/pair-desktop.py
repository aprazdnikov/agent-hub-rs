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
    run('ditto','-x','-k',next(Path.cwd().glob('*.app.zip')),Path.home()/'Applications')
    run('codesign','--verify','--strict','--deep',hub.parents[2])
    run('sudo','installer','-pkg',next(Path.cwd().glob('*.pkg')),'-target','/')
    config=Path.home()/'.config/ferron'
assert hub.exists() and editor.exists()
run(sys.executable,'scripts/test-release-modes.py',hub,'1.7.0')
config.mkdir(parents=True,exist_ok=True)
for name,data in [('settings',dict(ui_language="en-US",auto_update=False,enable_language_server=False,disable_ai=False,base_keymap='JetBrains',session=dict(trust_all_worktrees=True),agent_hub=dict(enabled=True,binary=str(hub)))),('keymap',[{'bindings':{'ctrl-shift-j':'agent_hub::ConnectProject'}}])]:
    (config/(name+'.json')).write_text(json.dumps(data))
project=Path(tempfile.mkdtemp())/'PairProbe'
project.mkdir()
source=project/'pair.txt'
source.write_text('PairProbe')
run('git','init',project)
def focus(proc):
    assert proc.poll() is None,proc.returncode
    if win:
        run('powershell','-NoProfile','-Command',f'$p=Get-Process -Id {proc.pid}; if ($p.MainWindowHandle -eq 0) {{exit 1}}; (New-Object -ComObject WScript.Shell).AppActivate({proc.pid})')
    else:
        import AppKit
        app=AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(proc.pid)
        assert app and app.activateWithOptions_(AppKit.NSApplicationActivateIgnoringOtherApps)
    time.sleep(2)
    print("GUI",proc.pid,proc.args[0],flush=True)
run(hub,'--start-service')
desktop=sp.Popen([hub])
time.sleep(9)
focus(desktop)
ide=sp.Popen([editor,project,source])
time.sleep(14)
focus(ide)
if not win:
    import Quartz
    assert Quartz.CGPreflightPostEventAccess(),"No Accessibility"
    assert Quartz.CGPreflightScreenCaptureAccess(),"No screen recording permission"
import pyautogui as ui
from rapidocr_onnxruntime import RapidOCR
import numpy as np
ocr=RapidOCR()
def observe():
    time.sleep(3)
    img=ui.screenshot()
    items,_=ocr(np.array(img)[:,:,::-1].copy())
    print('UI status', [v for _,v,_ in items or [] if any(k in v.lower() for k in ['agent hub','access','connect','approve','pairprobe','hub service','profile','trust'])],flush=True)
    return [(v,round(sum(x for x,y in pts)/4*ui.size().width/img.width),round(sum(y for x,y in pts)/4*ui.size().height/img.height)) for pts,v,_ in items or []]
ui.hotkey('ctrl','shift','j',interval=.15)
items=observe()
button=next((v for v in items if 'connect to running' in v[0].lower()),None)
assert button,'Connect button not detected'
ui.click(button[1],button[2])
items=observe()
assert any("waiting for approval" in v.lower() for v,x,y in items),"Ferron IPC pending not confirmed"
focus(desktop)
items=observe()
assert any('pairprobe' in v.lower() for v,x,y in items),"No matching project on Desktop"
print("PASS Ferron requested project read access from Desktop via IPC",flush=True)
