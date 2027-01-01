import hashlib,json,os,subprocess,sys,zipfile
from pathlib import Path
data=json.loads(Path("scripts/verified-inputs.json").read_text())
target=sys.argv[1]
f=target in data["ferron"]
i,digest,*extra=(data["ferron"] if f else data["artifacts"])[target]
repo="Ferron-IDE" if f else "agent-hub-rs"
with open("source.zip","wb") as stream:
    subprocess.run(["gh","api",f"repos/aprazdnikov/{repo}/actions/artifacts/{i}/zip"],stdout=stream,check=True)
assert hashlib.sha256(Path("source.zip").read_bytes()).hexdigest()==digest
files={extra[0]:extra[1]} if f else {k:v for k,v in data["files"].items() if target in k}
with zipfile.ZipFile("source.zip") as z:
    for name,value in files.items():
        b=z.read(name)
        assert hashlib.sha256(b).hexdigest()==value
        tag = "v1.33.0-3" if f else "v1.7.0"
        subprocess.run(["curl","-fsSL","--retry","3","--proto","=https","--proto-redir","=https",
                        f"https://github.com/aprazdnikov/{repo}/releases/download/{tag}/{name}",
                        "-o",name],check=True)
        assert Path(name).read_bytes() == b
        print("PASS public package",name,value,flush=True)
        print(name,value)
