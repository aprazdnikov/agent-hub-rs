"""Measure ad-hoc resource sealing on a disposable copy, never publish it."""
import os,hashlib,subprocess as sp,zipfile,tempfile,json
from pathlib import Path
target=os.environ["TARGET"]
cfg=json.loads(Path("scripts/clean-native.json").read_text())
ident,sha=cfg["artifacts"][target]
name="agent-hub-"+target+".app.zip"
with tempfile.TemporaryDirectory() as d:
    folder=Path(d)
    archive=folder/"archive.zip"
    with archive.open("wb") as stream:
        sp.run(["gh","api",f"repos/aprazdnikov/agent-hub-rs/actions/artifacts/{ident}/zip"],stdout=stream,check=True)
    os.environ.pop("GH_TOKEN")
    assert hashlib.sha256(archive.read_bytes()).hexdigest()==sha
    source=folder/name
    source.write_bytes(zipfile.ZipFile(archive).read(name))
    assert hashlib.sha256(source.read_bytes()).hexdigest()==cfg["files"][name]
    print("original",name,cfg["files"][name],flush=True)
    def run(*cmd):sp.run(cmd,check=True)
    run("ditto","-x","-k",source,folder)
    app=folder/"agent-hub.app"
    run("codesign","--force","--sign","-","--timestamp=none",app)
    run("codesign","--verify","--strict","--deep",app)
    run("ditto","-c","-k","--keepParent",app,folder/"copy.zip")
    run("ditto","-x","-k",folder/"copy.zip",folder/"check")
    copy=folder/"check"/"agent-hub.app"
    run("codesign","--verify","--strict","--deep",copy)
    run("python3","scripts/test-release-modes.py",copy/"Contents/MacOS/agent-hub","1.7.0")
    result=sp.run(["spctl","--assess","-vv",copy])
    assert result.returncode==3,result.returncode
    with (copy/"Contents/Resources/agent-hub.icns").open("ab") as icon:icon.write(b"changed")
    assert sp.run(["codesign","--verify","--strict","--deep",copy]).returncode!=0
    print("PASS sealed disposable copy, untrusted, alteration rejected")
