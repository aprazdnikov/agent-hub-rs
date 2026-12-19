"""One fixed offline turn. No user prompt, credentials or executable from the profile."""
import os
from pathlib import Path
import sys
import time

mode, role = sys.argv[1:]
root = Path.home()
repo = root / "repo"
cwd = Path.cwd()
if repo.resolve(strict=True) != repo or not cwd.is_relative_to(repo):
    sys.exit("unexpected checkout")


def mark(name):
    with (root / name).open("x") as f:
        print(os.getpid(), cwd, file=f)


def sample(expected, edit=False):
    with open("sample.txt", "r+b" if edit else "rb",
              opener=lambda p, flags: os.open(p, flags | os.O_NOFOLLOW | os.O_NONBLOCK)) as f:
        if os.fstat(f.fileno()).st_nlink != 1 or f.read(16) != expected:
            sys.exit("unexpected sample")
        if edit:
            f.seek(0)
            f.write(b"after\n")
            f.truncate()
            f.flush()
            os.fsync(f.fileno())


if mode != "subtask":
    mark(f"invocation-{role}-{os.getpid()}")
if role == "plan":
    mark("planned")
    print('{"steps":[{"title":"Edit","instruction":"Update sample.txt","expected_result":"after"}]}')
elif role == "review":
    sample(b"after\n")
    mark("reviewed")
    print("fixture review passed")
else:
    sample(b"before\n")
    if mode == "subtask":
        mark("worker")
    else:
        mark("started")
    if mode == "timeout":
        import subprocess
        args = ["/usr/bin/timeout", "20s", *sys.orig_argv[:-2], "subtask", role]
        sys.exit(subprocess.run(args, check=False).returncode)
    if mode == "worker":
        worker = os.fork()
        if worker:
            _, status = os.waitpid(worker, 0)
            sys.exit(os.waitstatus_to_exitcode(status))
        mark("worker")
    if mode == "permission":
        print("permission", flush=True)
        if input() != "allow":
            sys.exit("denied")
        mark("allowed")
    deadline = time.monotonic() + 180
    while not (root / "release").is_file():
        if time.monotonic() >= deadline:
            sys.exit("timeout")
        time.sleep(0.02)
    sample(b"before\n", edit=True)
    mark("finished")
    print("fixture implemented sample.txt")
