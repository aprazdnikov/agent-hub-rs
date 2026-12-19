"""One fixed offline turn. No user prompt, credentials or executable from the profile."""
import ctypes
import os
from pathlib import Path
import signal
import sys
import time

owner, mode, role = sys.argv[1:]
# Arm first, then check for death between fork and prctl.
if ctypes.CDLL(None).prctl(1, signal.SIGKILL, 0, 0, 0) or os.getppid() != int(owner):
    sys.exit("owner lost")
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
    mark("started")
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
