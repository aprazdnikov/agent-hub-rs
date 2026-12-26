"""Offline G05 executor. Embedded by the test owner. Never evaluates prompts."""
import difflib
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

TEST = """from pathlib import Path
price = int(Path("price.txt").read_text())
assert price == 42, f"expected 42, got {price}"
print("price OK")
"""
LIMIT = 98304


def digest(b):
    return hashlib.sha256(b).hexdigest()


def git(*args):
    return subprocess.check_output(["/usr/bin/git", "--no-optional-locks", "-c", "core.fsmonitor=false",
                                    *args], timeout=4)


def compare(old, new):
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
        if source == path and old.get(path) == new.get(path):
            continue
        a, b = old.get(source, b""), new.get(path, b"")
        kind = ("renamed" if source != path else "added" if path in added
                else "deleted" if path in missing else "modified")
        item = dict(path=path, old_path=renamed.get(path), status=kind, binary=False)
        files.append(item)
        header = f"diff --git a/{source} b/{path}\n"
        if kind == "renamed":
            header += f"rename from {source}\nrename to {path}\n"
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


def tracked():
    names = git("ls-files", "-z", "--cached", "--others", "--exclude-standard").decode().split("\0")[:-1]
    result = {}
    for name in names:
        path = Path(name)
        if not path.is_file() or path.is_symlink() or path.resolve() != Path.cwd()/path:
            continue
        if path.stat().st_size > 262144 or len(result) >= 128:
            raise ValueError("fixture limit")
        result[name] = path.read_bytes()
    if sum(map(len, result.values())) > 524288:
        raise ValueError("fixture limit")
    return result


def stamp():
    return dict(root=os.getcwd(), inode=os.stat(".").st_ino, device=os.stat(".").st_dev,
                sha=git("rev-parse","HEAD").decode().strip(),
                branch=git("branch","--show-current").decode().strip(),
                index=digest(git("ls-files","-s","-z")),
                contents={k:digest(v) for k,v in tracked().items()})


def run():
    prompt = sys.stdin.buffer.read()
    assert prompt
    old = tracked()
    staged = set()
    # Independent fixture edits before taking the first attempt baseline.
    if old.get("price.txt") == b"41\n" and old.get("test.py") == TEST.encode():
        for name, value in [("note.txt",b"prior edit\n"), ("label.txt",b"subtotal\n")]:
            initial = {"note.txt": b"original\n", "label.txt": b"sum\n"}
            if old.get(name) != initial[name] or Path(name).read_bytes() != initial[name]:
                continue
            with tempfile.NamedTemporaryFile(dir=".",delete=False) as tmp:
                tmp.write(value)
            os.replace(tmp.name,name)
            staged.add(name)
        old = tracked()
    assert old["test.py"] == TEST.encode()
    base = {p:git("show","HEAD:"+p) for p in git("ls-tree","-r","--name-only","-z","HEAD").decode().split("\0")[:-1]
            if not Path(p).is_symlink()}
    first = old["price.txt"] == b"41\n"
    assert first or int(old["price.txt"]) == 42
    for name, value in [("price.txt", b"42\n" if first else b"042\n"),
                        ("label.txt", b"total\n" if first else b"Total\n")]:
        if first and name == "label.txt" and name not in staged:
            continue
        expected = {"price.txt": b"41\n" if first else b"42\n",
                    "label.txt": b"subtotal\n" if first else b"total\n"}
        if old.get(name) != expected[name] or Path(name).read_bytes() != expected[name]:
            continue
        with tempfile.NamedTemporaryFile(dir=".",delete=False) as tmp:
            tmp.write(value)
        os.replace(tmp.name,name)
    check = subprocess.run(["/usr/bin/python3","-I","-B","-c",TEST],capture_output=True,timeout=4)
    new = tracked()
    delta = compare(old,new)
    blobs = {}
    for item in delta["files"]:
        for kind, pool in [("old",old), ("new",new)]:
            path = item["old_path"] if kind == "old" and item["old_path"] else item["path"]
            if path in pool:
                data = pool[path]
                key = digest(kind.encode()+b"\0"+path.encode()+b"\0"+data)
                blobs[key] = dict(path=path, kind=kind, size=len(data), sha256=digest(data), hex=data.hex())
    return dict(input_sha256=digest(prompt),stamp=stamp(),run_delta=delta,all_changes=compare(base,new),blobs=blobs,pid=os.getpid(),
                checks=[dict(command="python3 -I -B test.py",passed=check.returncode==0,
                             output=(check.stdout+check.stderr).decode(errors="replace")[:4096])])


if __name__=="__main__":
    print(json.dumps(stamp() if sys.argv[1]=="stamp" else run(),separators=(",",":")))
