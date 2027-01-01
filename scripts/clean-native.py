"""Only on disposable GitHub runners. No signing, trust changes or publication."""
import hashlib,json,os,platform,shutil,subprocess as sp,sys,tempfile,time,zipfile
from pathlib import Path
assert os.environ["GITHUB_ACTIONS"]=="true" and os.environ["RUNNER_ENVIRONMENT"]=="github-hosted"
cfg=json.loads(Path("scripts/clean-native.json").read_text())
target=sys.argv[1]
windows=sys.platform=="win32"
mac=sys.platform=="darwin"
smoke=Path("scripts/test-release-modes.py").resolve()
def run(*a,**kw):
    return sp.run(a,check=True,timeout=150,**kw)
def verify(p,h):
    digest=hashlib.sha256(p.read_bytes()).hexdigest()
    assert digest==h,(p,digest,h)
    print(p,digest,flush=True)
expected_license = Path("packaging/LICENSE").read_text(encoding="utf-8")
assert hashlib.sha256(expected_license.encode()).hexdigest() == '66dd425bcfc0a97246103efe08b8050edee5299323c3ebe9ac710d0f5c9a25d5'
def check_license(path):
    assert path.read_text(encoding="utf-8") == expected_license, path
    print("PASS license", path)
def version(p,v):
    assert sp.check_output([p,"--version"],timeout=20).decode().strip()=="agent-hub "+v
    print("version",p,v,flush=True)
def gui(p):
    proc=sp.Popen([p])
    try:
        time.sleep(8)
        assert proc.poll() is None,proc.returncode
        if windows:
            run("powershell","-NoProfile","-Command",f"if ((Get-Process -Id {proc.pid}).MainWindowHandle -eq 0) {{exit 1}}")
        if mac:
            run("swift","-e",f'import CoreGraphics; let w=CGWindowListCopyWindowInfo(.optionOnScreenOnly,kCGNullWindowID) as! [[String:Any]];guard w.contains(where: {{($0[kCGWindowOwnerPID as String] as? Int) == {proc.pid}}}) else {{exit(1)}}')
        if not mac and not windows:run("xdotool","search","--onlyvisible","--pid",str(proc.pid))
        print("visible window",flush=True)
    finally:
        if proc.poll() is None:proc.terminate()
        proc.wait(timeout=20)
        time.sleep(2)
        run(p,"--stop-idle-service")
        time.sleep(3)
with tempfile.TemporaryDirectory() as tmp:
    os.chdir(tmp)
    print(sys.platform,platform.machine(),target)
    meta=cfg["artifacts"][target]
    run("gh","api","repos/aprazdnikov/agent-hub-rs/actions/artifacts/"+str(meta[0])+"/zip",stdout=open("data.zip","wb"))
    os.environ.pop("GH_TOKEN")
    verify(Path("data.zip"),meta[1])
    with zipfile.ZipFile("data.zip") as z:z.extractall()
    base="agent-hub-"+target
    for name,h in cfg["files"].items():
        if name.startswith(base):
            verify(Path(name),h)
            run("curl","-fsSL","--retry","3","--proto","=https","--proto-redir","=https",
                "https://github.com/aprazdnikov/agent-hub-rs/releases/download/v1.7.0/"+name,"-o",name)
            verify(Path(name),h)
            print("PASS public package",name,h,flush=True)
    raw=Path(base+(".exe" if windows else "")).resolve()
    raw.chmod(0o755)
    run(sys.executable,smoke,raw,"1.7.0")
    Path("portable").mkdir()
    run("tar","xf",base+(".zip" if windows else ".tar.gz"),"-C","portable")
    binary=Path("portable")/("agent-hub.exe" if windows else "agent-hub")
    verify(binary,cfg["files"][raw.name])
    version(binary.resolve(),"1.7.0")
    check_license(Path("portable/LICENSE"))
    if mac or windows:
        name=base+("-setup.exe" if windows else ".app.zip")
        old=Path("old-"+name)
        run("curl","-fsSL","--retry","3","https://github.com/aprazdnikov/agent-hub-rs/releases/download/v1.6.1/"+name,"-o",old)
        verify(old,cfg["old"][name])
        if windows:
            root=Path(os.environ["LOCALAPPDATA"])/"Programs/agent-hub"
            exe=root/"agent-hub.exe"
            run("powershell","-NoProfile","-Command",f"Get-AuthenticodeSignature ./{name} | Format-List Status,StatusMessage")
        else:
            root=Path(tmp)/"agent-hub.app"
            exe=root/"Contents/MacOS/agent-hub"
        assert not root.exists()
        for file,v in [(old,"1.6.1"),(Path(name),"1.7.0"),(old,"1.6.1")]:
            if windows:run(file.resolve(),"/S")
            else:
                if root.exists():shutil.rmtree(root)
                run("ditto","-x","-k",file,".")
            version(exe,v)
            if v=="1.7.0":
                check_license(root / ("Contents/Resources/LICENSE" if mac else "LICENSE"))
                if mac:
                    run("codesign","--verify","--strict","--deep",root)
                    run("spctl","--status")
                    with (root/"Contents/Resources/agent-hub.icns").open("ab") as stream:stream.write(b"altered")
                    assert sp.run(["codesign","--verify","--strict","--deep",root]).returncode != 0
                    shutil.rmtree(root)
                    run("ditto","-x","-k",file,".")
                    run("codesign","--verify","--strict","--deep",root)
                    for command in [["codesign","-dv",root],["spctl","--assess","-vv",root]]:
                        print("policy",command,sp.run(command).returncode)
                else:verify(exe,cfg["files"][raw.name])
                run(sys.executable,smoke,exe,v)
                if mac:gui(exe)
        if windows:
            run(root/"uninstall.exe","/S")
            for _ in range(60):
                if not exe.exists():break
                time.sleep(.5)
        else:shutil.rmtree(root)
        assert not exe.exists()
    else:
        run("sudo","apt-get","install","-y","./"+base+".deb")
        exe=Path(shutil.which("agent-hub"))
        check_license(Path("/usr/share/doc/agent-hub/copyright"))
        verify(exe,cfg["files"][raw.name])
        run(sys.executable,smoke,exe,"1.7.0")
        gui(exe)
        run("sudo","dpkg","-r","agent-hub")
        assert not exe.exists()
    os.chdir(smoke.parent)
    print("PASS",target)
