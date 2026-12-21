"""Offline rollback. Pass 5bdc1fc, 30b984f, candidate and optionally 2252ba8, a46152b and abaf47a."""
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def check(old, base, candidate, root, previous=None, h03=None, r3=None):
    home = root / "profile"
    home.mkdir(mode=0o700)
    repo = home / "repo"
    repo.mkdir()
    data = home / "data/agent-hub"
    data.mkdir(parents=True)
    path = data / "topics.tasks.json"
    env = dict(HOME=str(home), AGENT_HUB_ISOLATED_PROFILE=str(home),
               XDG_CONFIG_HOME=str(home / "config"), XDG_DATA_HOME=str(home / "data"),
               PATH="/usr/bin:/bin")

    def cycle(program, accepted=True):
        def run(option):
            return subprocess.run([program, option], env=env, cwd=home, timeout=12,
                                  capture_output=True, text=True)
        started = run("--start-service")
        if started.returncode == 0:
            run("--stop-idle-service").check_returncode()
        assert (started.returncode == 0) == accepted, started
        assert not (data / "run/owner.sock").exists()

    origin = dict(chat=-100, thread=0, user=1)
    message = dict(text="Follow up", rules_revision=0, origin=origin)
    entry = dict(sequence=1, revision=2, rules_revision=0, next=None,
                 isolated=False, origin=origin, error=None, chat=True)
    task = dict(id=1, revision=2, project=str(repo), backend="qwen", title="Board",
                prompt="Offline", runs=[], messages=[message], queue=entry)
    book = dict(version=1, next_id=2, tasks=[task])
    path.write_text(json.dumps(book))
    cycle(old)
    cycle(base)
    original = path.read_bytes()
    backup = root / "backup"
    shutil.copytree(home, backup, symlinks=True)
    cycle(candidate)
    current = json.loads(path.read_bytes())["tasks"][0]
    assert path.read_bytes() == original and current["queue"]["origin"] == origin
    assert not current["runs"] and current["messages"][0]["origin"] == origin
    cycle(base)
    cycle(old)
    print("Both earlier readers accept the board record, session pause leaves imported bytes intact")
    if previous:
        cycle(previous)
        book["operations"] = [dict(key=dict(project="a"*64, digest="b"*64,
                                   id="00000000-0000-4000-8000-000000000001"),
                                   task=1, created=True, effect=None)]
        path.write_text(json.dumps(book))
        extended = path.read_bytes()
        cycle(candidate)
        cycle(previous, accepted=False)
        assert path.read_bytes() == extended
        home.rename(root / "extended")
        shutil.copytree(backup, home, symlinks=True)
        cycle(previous)
        assert path.read_bytes() == original
        del book["operations"]
        print("2252ba8 rejects spent keys without rewriting them and reopens the full backup")
    if h03:
        cycle(h03)
        book["desktop_projects"] = {"1": "a"*64}
        path.write_text(json.dumps(book))
        extended = path.read_bytes()
        cycle(candidate)
        cycle(h03, accepted=False)
        assert path.read_bytes() == extended
        home.rename(root / "bound")
        shutil.copytree(backup, home, symlinks=True)
        cycle(h03)
        assert path.read_bytes() == original
        del book["desktop_projects"]
        print("a46152b rejects desktop bindings without rewriting them and reopens the full backup")
    if r3:
        effect = dict(title="Board", revision=1, status="planned", token=None, run=None)
        book["operations"] = [dict(key=dict(project="a"*64, digest="b"*64,
                                   id="00000000-0000-4000-8000-000000000001"),
                                   task=1, created=False, effect=effect)]
        path.write_text(json.dumps(book))
        legacy = path.read_bytes()
        cycle(r3)
        cycle(candidate)
        assert path.read_bytes() == legacy
        effect["attempts_exhausted"] = True
        path.write_text(json.dumps(book))
        extended = path.read_bytes()
        cycle(candidate)
        cycle(r3, accepted=False)
        assert path.read_bytes() == extended
        home.rename(root / "exhausted")
        shutil.copytree(backup, home, symlinks=True)
        cycle(r3)
        assert path.read_bytes() == original
        del book["operations"]
        print("Legacy receipts unchanged, abaf47a rejects exhausted effects and reopens the backup")
    message.update(origin=None, detached_user=True)
    entry.update(origin=None, error="Detached")
    path.write_text(json.dumps(book))
    cycle(candidate)
    cycle(base)
    before = path.read_bytes()
    cycle(old, accepted=False)
    assert path.read_bytes() == before
    print("5bdc1fc rejects detached_user from 30b984f without rewriting it")
    home.rename(root / "retained")
    shutil.copytree(backup, home, symlinks=True)
    cycle(old)
    assert path.read_bytes() == original
    print("Full offline backup restored at original path, 5bdc1fc reopened unchanged")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        check(*(Path(arg).resolve() for arg in sys.argv[1:4]), Path(folder),
              Path(sys.argv[4]).resolve() if len(sys.argv) > 4 else None,
              Path(sys.argv[5]).resolve() if len(sys.argv) > 5 else None,
              Path(sys.argv[6]).resolve() if len(sys.argv) > 6 else None)
