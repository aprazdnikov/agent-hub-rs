"""Linux exec trampoline. Only the detached monitor keeps the profile lease."""
import fcntl
import os
import select
import signal
import sys
import time

owner, directory, kind, *argv = sys.argv[1:]
leader = os.getpid()
if os.getpgrp() != leader:
    os.setpgid(0, 0)
session = os.getsid(0)
if directory:
    lease = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
    fcntl.flock(lease, fcntl.LOCK_SH)
parent = os.pidfd_open(int(owner))
direct = os.pidfd_open(leader)
if os.getppid() != int(owner):
    sys.exit(125)


def live_group():
    # Ignore unreaped zombies, including those adopted by a container init.
    try:
        os.killpg(leader, 0)
    except ProcessLookupError:
        return False
    for name in os.listdir("/proc"):
        if not name.isdecimal():
            continue
        try:
            with open("/proc/" + name + "/stat", "rb") as stat:
                state, _, group, sid = stat.read().rsplit(b") ", 1)[1].split()[:4]
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        if int(group) == leader and int(sid) == session and state not in (b"Z", b"X"):
            return True
    return False


def monitor(ready):
    os.setpgid(0, 0)
    os.chdir("/")
    for fd in (0, 1, 2):
        os.close(fd)
    # Fail before exec if process observation is unavailable.
    os.listdir("/proc")
    events = select.poll()
    events.register(parent, select.POLLIN)
    events.register(direct, select.POLLIN)
    os.write(ready, b"+")
    os.close(ready)
    events.poll()
    events.unregister(direct)
    # actions::run owns graceful TERM handling while Hub is alive.
    while kind == "shell" and not events.poll(0) and live_group():
        events.poll(20)
    # A dead leader may still have synchronous children. Keep the shared
    # lease until even a child racing fork can no longer write.
    while True:
        try:
            os.killpg(leader, signal.SIGKILL)
        except ProcessLookupError:
            break
        if not live_group():
            break
        time.sleep(.005)


read, write = os.pipe()
intermediate = os.fork()
if not intermediate:
    os.close(read)
    # Do not leave an unexpected child for a CLI that calls wait().
    if not os.fork():
        monitor(write)
    os._exit(0)
os.close(write)
os.waitpid(intermediate, 0)
if os.read(read, 1) != b"+" or os.getppid() != int(owner):
    sys.exit(125)
os.close(read)
signal.signal(signal.SIGPIPE, signal.SIG_DFL)
signal.signal(signal.SIGXFSZ, signal.SIG_DFL)
os.execv(argv[0], argv)
