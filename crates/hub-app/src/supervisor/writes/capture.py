"""Read-only, bounded review capture. The owner supplies the before image via stdin."""
import difflib
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import stat

LIMIT = 98304
def digest(b):
    return hashlib.sha256(b).hexdigest()


def git(*args):
    return subprocess.check_output(["/usr/bin/git", "--no-optional-locks", "-c", "core.fsmonitor=false",
                                    *args], timeout=4)


def compare(old, new, left_modes, right_modes):
    files, lines, patches = [], [], []
    missing = set(old) - set(new)
    added = set(new) - set(old)
    renamed = {}
    for path in sorted(added):
        same = next((p for p in sorted(missing) if old[p] == new[path]), None)
        if same:
            renamed[path] = same
            missing.remove(same)
    for path in sorted(missing | set(new)):
        source = renamed.get(path, path)
        mode_change = source in old and path in new and left_modes[source] != right_modes[path]
        if source == path and old.get(path) == new.get(path) and not mode_change:
            continue
        a, b = old.get(source, b""), new.get(path, b"")
        kind = ("renamed" if source != path else "added" if path in added
                else "deleted" if path in missing else "modified")
        item = dict(path=path, old_path=renamed.get(path), status=kind, binary=False)
        files.append(item)
        header = f"diff --git a/{source} b/{path}\n"
        if kind == "renamed":
            header += f"rename from {source}\nrename to {path}\n"
        if kind == "added":
            header += f"new file mode {right_modes[path]}\n"
        elif kind == "deleted":
            header += f"deleted file mode {left_modes[source]}\n"
        if mode_change:
            header += f"old mode {left_modes[source]}\nnew mode {right_modes[path]}\n"
        patches.append(header)
        try:
            left, right = a.decode().splitlines(True), b.decode().splitlines(True)
            item["binary"] = b"\0" in a or b"\0" in b
        except UnicodeDecodeError:
            item["binary"] = True
        if item["binary"]:
            patches.append("Binary files differ\n")
            continue
        for line in difflib.unified_diff(left, right, "a/"+source if source in old else "/dev/null",
                                         "b/"+path if path in new else "/dev/null"):
            patches.append(line if line.endswith("\n") else line+"\n\\ No newline at end of file\n")
        for op, i, j, k, l in difflib.SequenceMatcher(None, left, right).get_opcodes():
            if op != "equal":
                for side, name, seq, lo, hi in (("old", source, left, i, j), ("new", path, right, k, l)):
                    lines.extend(dict(side=side, path=name, line=n+1, fragment=seq[n].removesuffix("\n"))
                                 for n in range(lo, hi))
    text = "".join(patches).encode()
    if len(text) > LIMIT or len(lines) > 2048 or len(files) > 128:
        return dict(state="truncated", text=text[:LIMIT].decode(errors="ignore"), files=files[:128], lines=[])
    return dict(state="complete" if files else "empty", files=files, text=text.decode(), lines=lines)


def read_file(name):
    fd=os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    with os.fdopen(fd,"rb") as stream:
        if not stat.S_ISREG(os.fstat(fd).st_mode) or os.readlink(f"/proc/self/fd/{fd}") != str(Path.cwd()/name):
            raise ValueError("outside checkout")
        data=stream.read(262145)
        if len(data)>262144:
            raise ValueError("file limit")
        return data


def capture():
    head=git("rev-parse","HEAD").decode().strip()
    names=git("diff","--no-ext-diff","--no-textconv","--no-renames","--relative","--name-only","-z",head,"--",".").split(b"\0")
    names+=git("ls-files","-z","--others","--exclude-standard").split(b"\0")
    paths=sorted({n.decode() for n in names if n})
    if len(paths)>128:
        raise ValueError("path limit")
    changes={}
    modes={}
    total=0
    for name in paths:
        try:
            data=read_file(name)
        except FileNotFoundError:
            changes[name]=None
            continue
        total+=len(data)
        if total>524288:
            raise ValueError("output limit")
        changes[name]=data.hex()
        modes[name]="100755" if os.lstat(name).st_mode & 0o100 else "100644"
    return dict(root=os.getcwd(), inode=os.stat(".").st_ino, device=os.stat(".").st_dev,
                sha=head, branch=git("branch","--show-current").decode().strip(),
                index=digest(git("ls-files","-s","-z")), changes=changes,modes=modes)


def stamp(state):
    return dict(state,changes=digest(json.dumps(state["changes"],sort_keys=True).encode()))


def finish(before,after):
    if any(before[k]!=after[k] for k in ("root","inode","device","sha","branch")):
        raise ValueError("checkout changed")
    base={}
    modes={}
    prefix=git("rev-parse","--show-prefix").decode().rstrip("\n")
    total=0
    for name in sorted(set(before["changes"]) | set(after["changes"])):
        obj=before["sha"]+":"+prefix+name
        entry=git("--literal-pathspecs","ls-tree","-z",before["sha"],"--",name)
        if not entry:
            continue
        modes[name]=entry.split(b" ",1)[0].decode()
        if modes[name] not in ("100644","100755"):
            raise ValueError("unsupported base")
        size=int(git("cat-file","-s",obj))
        total+=size
        if size>262144 or total>524288:
            raise ValueError("base limit")
        base[name]=git("cat-file","blob",obj)
    def image(state):
        files=base.copy()
        for name,value in state["changes"].items():
            if value is None:
                files.pop(name,None)
            else:
                files[name]=bytes.fromhex(value)
        return files
    old,new=image(before),image(after)
    delta = compare(old,new,modes|before["modes"],modes|after["modes"])
    blobs = {}
    for item in delta["files"]:
        for kind, pool in [("old",old), ("new",new)]:
            path = item["old_path"] if kind == "old" and item["old_path"] else item["path"]
            if path in pool:
                data = pool[path]
                key = digest(kind.encode()+b"\0"+path.encode()+b"\0"+data)
                blobs[key] = dict(path=path, kind=kind, size=len(data), sha256=digest(data), hex=data.hex())
    return dict(stamp=stamp(after),run_delta=delta,all_changes=compare(base,new,modes,modes|after["modes"]),blobs=blobs)


current=capture()
mode=sys.argv[1]
print(json.dumps(current if mode=="before" else stamp(current) if mode=="stamp" else finish(json.load(sys.stdin),current),separators=(",",":")))
