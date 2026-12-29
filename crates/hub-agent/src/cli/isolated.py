"""Linux x86_64 checkout-only exec. No shell, no fallback on namespace failure."""
import os
import stat
import struct
import sys

# Reject alternate ABIs. Block socket creation (including host Unix sockets)
# and asynchronous socket operations. The filter survives fork and exec.
def filter_fd():
    if os.uname().machine != "x86_64":
        sys.exit(125)
    rules = [(32, 0, 0, 4), (21, 1, 0, 0xc000003e), (6, 0, 0, 0),
             (32, 0, 0, 0), (53, 0, 1, 0x40000000), (6, 0, 0, 0)]
    for nr in (41, 42, 44, 46, 307, 425, 426, 427):
        rules.extend([(21, 0, 1, nr), (6, 0, 0, 0x50001)])
    rules.append((6, 0, 0, 0x7fff0000))
    data = b"".join(struct.pack("HBBI", *r) for r in rules)
    fd = os.memfd_create("hub-filter", 0)
    if os.write(fd, data) != len(data):
        sys.exit(125)
    os.lseek(fd, 0, 0)
    return str(fd)

guard = """
import os, stat, sys, tempfile
def stop(error):
    raise error
root = os.stat(".")
if (root.st_dev, root.st_ino) != (int(sys.argv[1]), int(sys.argv[2])):
    sys.exit(125)
if not os.statvfs("/").f_flag & os.ST_RDONLY or os.statvfs(".").f_flag & os.ST_RDONLY:
    sys.exit(125)
for _, dirs, files, parent in os.fwalk(".", onerror=stop):
    for name in dirs + files:
        entry = os.stat(name, dir_fd=parent, follow_symlinks=False)
        if stat.S_ISLNK(entry.st_mode):
            continue
        if entry.st_dev != root.st_dev or not (stat.S_ISDIR(entry.st_mode) or
                (stat.S_ISREG(entry.st_mode) and entry.st_nlink == 1)):
            sys.exit(125)
# --dev provides a fresh tmpfs per launch. Never overlay /tmp (the
# checkout or executable may live there), nor use a host-provided temp path.
shm = os.stat("/dev/shm", follow_symlinks=False)
if not stat.S_ISDIR(shm.st_mode) or shm.st_dev != os.stat("/dev").st_dev or shm.st_dev == root.st_dev:
    sys.exit(125)
scratch = tempfile.mkdtemp(prefix="hub-", dir="/dev/shm")
os.environ.update(TMPDIR=scratch, TEMP=scratch, TMP=scratch)
os.execv(sys.argv[3], sys.argv[3:])
"""
path, dest, dev, ino, *command = sys.argv[1:]
fd = os.open(path, os.O_DIRECTORY | os.O_PATH)
os.set_inheritable(fd, True)
info = os.fstat(fd)
# A held FD can still point to a renamed checkout. Never mount it over
# a different directory that appeared at the confirmed name.
named = os.stat(dest, follow_symlinks=False)
if (os.path.realpath(dest) != dest or dest == "/" or
        (named.st_dev, named.st_ino) != (info.st_dev, info.st_ino) or
        (info.st_dev, info.st_ino) != (int(dev), int(ino))):
    sys.exit(125)
argv = ["/usr/bin/bwrap", "--die-with-parent", "--unshare-user", "--unshare-pid", "--unshare-net", "--unshare-ipc", "--disable-userns",
        "--cap-drop", "ALL", "--ro-bind", "/", "/", "--bind-fd", str(fd), dest,
        "--proc", "/proc", "--dev", "/dev", "--chdir", dest, "--seccomp", filter_fd(),
        "--", "/usr/bin/python3", "-I", "-S", "-c", guard, dev, ino, *command]
os.execv(argv[0], argv)
