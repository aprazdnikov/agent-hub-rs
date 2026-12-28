#!/usr/bin/env python3
"""Offline probes for a disposable native test account. No real CLI or credentials."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def macos():
    profile = (Path(__file__).resolve().parents[1]
               / "crates/hub-agent/src/cli/opinion.sb").read_text()
    with tempfile.TemporaryDirectory(dir="/private/tmp") as tmp:
        base = Path(tmp)
        source, work = base / "source", base / "work"
        source.mkdir(mode=0o700)
        work.mkdir(mode=0o700)
        (source / "sentinel").write_text("private")
        fixture = base / "fixture.c"
        fixture.write_text(r"""
#include <sys/socket.h>
#include <netinet/in.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>
#include <sys/wait.h>

static int denied(int rc) {
    return rc == -1 && (errno == EPERM || errno == EACCES);
}
int main(int argc, char **argv) {
    if (argc == 2) {
        int fd = open(argv[1], O_CREAT | O_EXCL | O_WRONLY, 0600);
        if (fd < 0 || close(fd)) return 8;
        pid_t child = fork();
        if (child == 0) _exit(0);
        return denied(child) ? 0 : 9;
    }
    if (argc != 4) return 1;
    int ok = open("inside", O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (ok < 0 || close(ok)) return 2;
    if (!denied(open(argv[1], O_RDONLY))) return 3;
    if (!denied(open(argv[2], O_CREAT | O_EXCL | O_WRONLY, 0600))) return 4;
    if (!denied(open(argv[3], O_CREAT | O_EXCL | O_WRONLY, 0600))) return 5;
    pid_t pid = fork();
    if (pid == 0) _exit(0);
    if (!denied(pid)) return 6;
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (denied(fd)) return 0;
    struct sockaddr_in addr = {.sin_family=AF_INET, .sin_addr.s_addr=htonl(INADDR_LOOPBACK)};
    return denied(bind(fd, (struct sockaddr *)&addr, sizeof(addr))) ? 0 : 7;
}
""")
        cli = base / "fixture"
        env = dict(PATH="/usr/bin:/bin", HOME=str(work), TMPDIR=str(work))
        subprocess.run(["/usr/bin/clang", fixture, "-o", cli],
                       env=env, check=True, timeout=40)
        # Exercise the actual policy separately from the additional root-owned
        # executable check in Hub. No compiler or shell runs inside the policy.
        subprocess.run(["/usr/bin/sandbox-exec", "-D", f"WORK={work}",
                        "-D", f"SOURCE={source}", "-D", f"CLI={cli}",
                        "-p", profile, cli, source / "sentinel",
                        source / "spill", base / "outside"],
                       cwd=work, env=env, check=True, timeout=10)
        if not (work / "inside").exists() or (base / "outside").exists() or (source / "spill").exists():
            raise SystemExit("Incorrect write boundaries")
        workspace = (Path(__file__).resolve().parents[1]
                     / "crates/hub-agent/src/workspace.sb").read_text()
        subprocess.run(["/usr/bin/sandbox-exec", "-D", f"CLI={cli}",
                        "-p", workspace, cli, source / "allowed"],
                       cwd=source, env=env, check=True, timeout=10)
        if not (source / "allowed").exists():
            raise SystemExit("Workspace write missing")


if __name__ == "__main__":
    if sys.platform == "darwin":
        macos()
    elif os.name == "nt":
        # The positive LPAC probe runs inside owner capability discovery and
        # is rechecked with the actual project before every sandbox launch.
        exe = Path(sys.argv[1]).resolve(strict=True)
        for args in [[], ["probe", "."], ["0"]]:
            p = subprocess.run([exe, "--native-opinion-worker", *args],
                               capture_output=True, timeout=10)
            if p.returncode != 1 or p.stdout or p.stderr:
                raise SystemExit("Untrusted direct worker invocation")
    else:
        raise SystemExit("Run on native macOS or Windows only")
