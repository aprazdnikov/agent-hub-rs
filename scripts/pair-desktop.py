import os,sys,subprocess as sp,time,json,tempfile
from pathlib import Path
assert os.environ["RUNNER_ENVIRONMENT"]=="github-hosted"
win=sys.platform=="win32"
def run(*a):sp.run(a,check=True,timeout=240)
import hashlib,shutil
previous={'agent-hub-x86_64-apple-darwin.app.zip': 'fdbcae618a31fbaa2078b938b297cf930f84ca3081ec2d9f25d588bc4af2149f', 'agent-hub-aarch64-apple-darwin.app.zip': '064d7187113aba59d0b1ace9656c8f97af4ce36f788e6f88c30ac41a17e99ae2', 'agent-hub-x86_64-pc-windows-msvc-setup.exe': '11dc61d5c408975b270cbfd5b5605765e8af51d3fcea503a4864209516236cb4', 'Ferron-1.33.0-3-macos-x86_64.pkg': 'a74bd659ebcf6d2316988690ff93962b714fa98f3c372be1c3d77dd56c77bae4', 'Ferron-1.33.0-3-windows-x86_64.exe': 'e9c6e61e74367a1f3069486566cb2345202f57ce92fed57a71985759e9523a50', 'Ferron-1.33.0-3-macos-aarch64.pkg': 'e683c969d02c3ac53c6d7c7511217ee18b2ea32e19e52b975c8edccb6e1e8896'}
def baseline(file,repo,tag):
    name=file.name
    dest=file.with_name("previous-"+name)
    run("curl","-fsSL","--retry","3","--proto","=https","--proto-redir","=https","https://github.com/aprazdnikov/"+repo+"/releases/download/"+tag+"/"+name,"-o",dest)
    assert hashlib.sha256(dest.read_bytes()).hexdigest()==previous[name]
    return dest
def fingerprints():
    return [hashlib.sha256(p.read_bytes()).hexdigest() for p in (hub,editor)]
if win:
    home=Path(os.environ['LOCALAPPDATA'])/'Programs'
    hub=home/'agent-hub/agent-hub.exe'
    editor=home/'Ferron/Ferron.exe'
    setup=next(Path.cwd().glob('*setup.exe'))
    installer=next(Path.cwd().glob('Ferron-*.exe'))
    run(baseline(setup,'agent-hub-rs','v1.7.0'),'/S')
    run(baseline(installer,'Ferron-IDE','v1.33.0-3'),'/S')
    before=fingerprints()
    run(setup,'/S')
    run(next(Path.cwd().glob('Ferron-*.exe')),'/S')
    import shutil,hashlib
    os.environ.update(GALLIUM_DRIVER="llvmpipe",LIBGL_ALWAYS_SOFTWARE="1",MESA_DEBUG="1")
    for lib in ('opengl32.dll','libgallium_wgl.dll'):
        dll,=[f for f in Path("mesa").rglob("*") if f.name.lower()==lib and f.parent.name.lower()=="x64"]
        assert not (hub.parent/lib).exists()
        shutil.copyfile(dll,hub.parent/lib)
        print("Isolated Mesa",lib,hashlib.sha256(dll.read_bytes()).hexdigest())
    assert hashlib.sha256(hub.read_bytes()).hexdigest()==json.loads(Path("scripts/verified-inputs.json").read_text())["files"]["agent-hub-x86_64-pc-windows-msvc.exe"]
    config=Path(os.environ['APPDATA'])/'Ferron'
else:
    hub=Path.home()/'Applications/agent-hub.app/Contents/MacOS/agent-hub'
    editor=Path('/Applications/Ferron.app/Contents/MacOS/ferron')
    archive=next(Path.cwd().glob('*.app.zip'))
    installer=next(Path.cwd().glob('*.pkg'))
    run('ditto','-x','-k',baseline(archive,'agent-hub-rs','v1.7.0'),Path.home()/'Applications')
    run('sudo','installer','-pkg',baseline(installer,'Ferron-IDE','v1.33.0-3'),'-target','/')
    before=fingerprints()
    shutil.rmtree(hub.parents[2])
    run('ditto','-x','-k',archive,Path.home()/'Applications')
    run('codesign','--verify','--strict','--deep',hub.parents[2])
    run('sudo','installer','-pkg',installer,'-target','/')
    config=Path.home()/'.config/ferron'
assert hub.exists() and editor.exists()
after=fingerprints()
assert all(x!=y for x,y in zip(before,after)),(before,after)
print('PASS replacement of same-version G19 pair',before,after,flush=True)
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
        import win32gui,win32process,win32con
        def report(hwnd,unused):
            if win32process.GetWindowThreadProcessId(hwnd)[1]==proc.pid and win32gui.IsWindowVisible(hwnd):
                print("WINDOW",win32gui.GetClassName(hwnd),win32gui.GetWindowText(hwnd),win32gui.GetWindowRect(hwnd),flush=True)
                def child(h,u):
                    if win32gui.GetClassName(h)=="Static":
                        print("Diagnostic",win32gui.SendMessage(h,win32con.WM_GETTEXTLENGTH,0,0),win32gui.GetWindowText(h),flush=True)
                win32gui.EnumChildWindows(hwnd,child,None)
        win32gui.EnumWindows(report,None)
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
if win and desktop.poll() is not None:
    print("Desktop exit",hex(desktop.returncode),flush=True)
    run("powershell","-NoProfile","-Command","Get-WinEvent -FilterHashtable @{LogName='Application'; StartTime=(Get-Date).AddSeconds(-30)} -ErrorAction SilentlyContinue | Where-Object Message -match 'agent-hub.exe' | Select-Object -ExpandProperty Message; exit 0")
focus(desktop)
if win:
    run('powershell','-NoProfile','-Command',f'Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion; $p=Get-Process -Id {desktop.pid}; $p | Select-Object MainWindowTitle,Responding; if ($p.MainWindowTitle -notlike "Agent Hub*") {{Write-Output "Unexpected desktop title"}}')
    import pyautogui as ui
    from rapidocr_onnxruntime import RapidOCR
    import numpy as np
    result,_=RapidOCR()(np.array(ui.screenshot())[:,:,::-1].copy())
    print("Hub window rendered",len(result or []),flush=True)
    run("powershell","-NoProfile","-Command",f'$p=Get-Process -Id {desktop.pid}; $p.Modules | Where-Object ModuleName -Match "gallium|opengl32" | Select-Object FileName; if ($p.MainWindowTitle -notlike "Agent Hub*") {{throw "No Hub UI"}}')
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
def normalized(text):
    return "".join(text.casefold().split())

def observe():
    global screen, boxes
    time.sleep(3)
    img=ui.screenshot()
    items,_=ocr(np.array(img)[:,:,::-1].copy())
    screen=img
    boxes=[(text, min(x for x,y in pts),max(y for x,y in pts)) for pts,text,_ in items or []]
    print("UI status",[v for _,v,_ in items or [] if any(k in v.lower() for k in ("pairprobe","profile","hub","connect","trust","waiting","approv","access"))],flush=True)
    controls=[]
    for points,text,_ in items or []:
        left=min(x for x,y in points)
        width=max(x for x,y in points)-left
        y=round(sum(y for x,y in points)/4*ui.size().height/img.height)
        # RapidOCR can merge the two adjacent macOS buttons into one box.
        if normalized(text)=="disconnectforgetconnection":
            controls.append(("Forget connection",round((left+.72*width)*ui.size().width/img.width),y))
        else:
            controls.append((text,round((left+.22*width)*ui.size().width/img.width),y))
    return controls
ui.hotkey('ctrl','shift','j',interval=.15)
items=observe()
for attempt in range(3):
    button=next((v for v in items if normalized(v[0]).startswith(normalized("connect to running"))),None)
    assert button,"No connect button"
    ui.click(button[1],button[2])
    items=observe()
    if any(normalized("open agent hub desktop") in normalized(v) for v,x,y in items):
        print("Desktop heartbeat unavailable; refocus and reconnect",flush=True)
        if win:
            import win32gui,win32con
            win32gui.ShowWindow(win32gui.GetForegroundWindow(),win32con.SW_MINIMIZE)
        focus(desktop)
        observe()
        focus(ide)
        items=observe()
        continue
    if any("disconnect" == v.lower().strip() or normalized("waiting for approval") in normalized(v) for v,x,y in items):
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
    import AppKit
    ui.hotkey("command","h",interval=.15)
    time.sleep(2)
    assert AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(ide.pid).isHidden()
if win and desktop.poll() is not None:
    print("Desktop exit",hex(desktop.returncode),flush=True)
    run("powershell","-NoProfile","-Command","Get-WinEvent -FilterHashtable @{LogName='Application'; StartTime=(Get-Date).AddSeconds(-30)} -ErrorAction SilentlyContinue | Where-Object Message -match 'agent-hub.exe' | Select-Object -ExpandProperty Message; exit 0")
focus(desktop)

def approve_read():
    import cv2
    for _ in range(3):
        observe()
        roots=[(left,bottom) for text,left,bottom in boxes if "pairprobe" in text.lower() and ("/" in text or chr(92) in text)]
        if len(roots)>=2:
            break
    else:
        raise RuntimeError("Project selection and permission request must both be visible")
    print("PASS Ferron requested project read access from Desktop via IPC",flush=True)
    left,bottom=map(round,max(roots,key=lambda row:row[1]))
    scale=screen.width/ui.size().width
    x=max(0,left-round(14*scale))
    strip=screen.crop((x,bottom,min(screen.width,x+round(370*scale)),min(screen.height,bottom+round(78*scale))))
    gray=cv2.cvtColor(np.asarray(strip),cv2.COLOR_RGB2GRAY)
    background=int(np.median(gray[:,-10:]))
    regions=[]
    for threshold in (4,8,12,16,24):
        mask=(np.abs(gray.astype(int)-background)>threshold).astype('uint8')
        contours,_=cv2.findContours(mask,cv2.RETR_EXTERNAL,cv2.CHAIN_APPROX_SIMPLE)
        regions=[]
        for contour in contours:
            a,b,w,h=cv2.boundingRect(contour)
            if (42*scale<w<270*scale and 15*scale<h<58*scale and b+h<len(gray)
                    and cv2.contourArea(contour)>.78*w*h):
                regions.append((a,b,w,h))
        regions.sort()
        print("Button geometry",scale,background,regions,flush=True)
        if len(regions)==2:
            first,second=regions
            if abs(first[1]-second[1])<4*scale and second[2]>first[2] and first[0]<35*scale:
                break
    else:
        import base64,io
        buf=io.BytesIO()
        strip.save(buf,format="PNG")
        print("Control strip",base64.b64encode(buf.getvalue()).decode())
        raise RuntimeError("Cannot identify unique permission controls")
    a,b,w,h=regions[-1]
    if win:
        assert win32process.GetWindowThreadProcessId(win32gui.GetForegroundWindow())[1]==desktop.pid
    else:
        assert AppKit.NSWorkspace.sharedWorkspace().frontmostApplication().processIdentifier()==desktop.pid
    ui.click(round((x+a+w/2)/scale),round((bottom+b+h/2)/scale))
    time.sleep(2)

def editor_state(expected, required):
    if win:
        win32gui.ShowWindow(handle,win32con.SW_RESTORE)
    else:
        ide_app=AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(ide.pid)
        ide_app.unhide()
    focus(ide)
    for _ in range(3):
        current=observe()
        print("Connection state",[v for v,x,y in current if "project" in v.lower() or "revok" in v.lower()])
        labels = [normalized(v) for v, _, _ in current]
        # The connection banner can precede the first authorized read snapshot.
        if all(any(normalized(label) in text for text in labels) for label in (expected, required)):
            print("PASS",required,flush=True)
            print("PASS",expected,flush=True)
            return current
    raise RuntimeError((expected, required))

approve_read()
connected=editor_state("project connected", "Hub project with read access")
assert any(normalized("read access") in normalized(text) for text,x,y in connected), "Read snapshot missing"
def click_label(items, label):
    choices=[(x,y) for text,x,y in items if normalized(text).startswith(normalized(label))]
    assert len(choices)==1,(label,choices)
    ui.click(*choices[0])

click_label(connected,"forget connection")
for _ in range(4):
    items=observe()
    if any(normalized(text)==normalized("project access revoked") for text,x,y in items):
        break
else:
    raise RuntimeError("No confirmation that Ferron forgot the binding")
assert not any(normalized("read access") in normalized(text) for text,x,y in items)
print("PASS revoked and previous snapshot cleared",flush=True)
click_label(items,"connect to running")
for _ in range(3):
    next_state=observe()
    if any(normalized("waiting for approval") in normalized(text) for text,x,y in next_state):
        break
    if any(normalized("open agent hub desktop") in normalized(text) for text,x,y in next_state):
        focus(desktop)
        focus(ide)
        click_label(observe(),"connect to running")
else:
    raise RuntimeError("Missing new access request")
assert source.read_text()=="PairProbe" and desktop.poll() is None and ide.poll() is None
print("PASS fresh consent required after revocation",flush=True)
