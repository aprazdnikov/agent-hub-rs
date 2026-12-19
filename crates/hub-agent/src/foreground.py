"""Linux exec trampoline. Only the detached monitor keeps the profile lease."""
import fcntl
import os
import select
import signal
import socket
import sys
import time

owner, directory, kind, completion, *argv = sys.argv[1:]
leader = os.getpid()
if os.getsid(0) != leader:
    os.setsid()
session = os.getsid(0)
if directory:
    lease = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
    fcntl.flock(lease, fcntl.LOCK_SH)
parent = os.pidfd_open(int(owner))
direct = os.pidfd_open(leader)
if os.getppid() != int(owner):
    sys.exit(125)


def members():
    # The monitor stays in this private session, pinning its SID even after
    # the leader is reaped. Nested process groups (e.g. timeout) share it.
    for name in os.listdir("/proc"):
        if not name.isdecimal() or int(name) == os.getpid():
            continue
        try:
            if os.getsid(int(name)) != session:
                continue
            with open("/proc/" + name + "/stat", "rb") as stat:
                state, _, group, sid = stat.read().rsplit(b") ", 1)[1].split()[:4]
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        if int(sid) == session and state not in (b"Z", b"X"):
            yield int(name), int(group)


def stop_session():
    # Re-scan for children forked during this pass. Pin the target first,
    # then revalidate membership so PID reuse cannot hit a neighbour.
    while remaining := list(members()):
        for pid, _ in remaining:
            try:
                fd = os.pidfd_open(pid)
                try:
                    if os.getsid(pid) == session:
                        signal.pidfd_send_signal(fd, signal.SIGKILL)
                finally:
                    os.close(fd)
            except ProcessLookupError:
                pass
        time.sleep(.005)


def monitor(ready):
    os.setpgid(0, 0)
    if completion:
        token = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        token.bind(bytes(1) + completion.encode())
    os.chdir("/")
    for fd in (0, 1, 2):
        os.close(fd)
    # Fail before exec if process observation is unavailable.
    os.listdir("/proc")
    signal.pidfd_send_signal(direct, 0)
    events = select.poll()
    events.register(parent, select.POLLIN)
    events.register(direct, select.POLLIN)
    os.write(ready, b"+")
    os.close(ready)
    events.poll()
    events.unregister(direct)
    # actions::run owns graceful TERM handling while Hub is alive.
    if kind == "shell":
        while not events.poll(0) and any(group == leader for _, group in members()):
            events.poll(20)
    stop_session()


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
