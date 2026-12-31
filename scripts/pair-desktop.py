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
    print("UI status",[v for _,v,_ in items or [] if any(k in v.lower() for k in ("pairprobe","profile","hub","connect","trust","waiting","approv","access"))],flush=True)
    return [(v,round((min(x for x,y in pts)+.22*(max(x for x,y in pts)-min(x for x,y in pts)))*ui.size().width/img.width),round(sum(y for x,y in pts)/4*ui.size().height/img.height)) for pts,v,_ in items or []]
ui.hotkey('ctrl','shift','j',interval=.15)
items=observe()
for attempt in range(3):
    button=next((v for v in items if v[0].lower().strip().startswith("connect to running")),None)
    assert button,"No connect button"
    ui.click(button[1],button[2])
    items=observe()
    if any("open agent hub desktop" in v.lower() for v,x,y in items):
        print("Desktop heartbeat unavailable; refocus and reconnect",flush=True)
        focus(desktop)
        observe()
        focus(ide)
        items=observe()
        continue
    if any("disconnect" == v.lower().strip() or "waiting for approval" in v.lower() for v,x,y in items):
        break
    raise RuntimeError("Unexpected Ferron state")
else:raise RuntimeError("No desktop response after three explicit requests")
if win:
    import ctypes
    import win32gui,win32process,win32con
    handle=win32gui.GetForegroundWindow()
    assert win32process.GetWindowThreadProcessId(handle)[1]==ide.pid
    win32gui.ShowWindow(handle,win32con.SW_MINIMIZE)
else:
    assert AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(ide.pid).hide()
focus(desktop)
items=observe()
assert any("pairprobe" in v.lower() and (chr(92) in v or "/" in v) for v,x,y in items),"Project path not visible on Desktop"
print("PASS Ferron requested project read access from Desktop via IPC",flush=True)
