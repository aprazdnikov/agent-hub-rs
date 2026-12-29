"""Real mount namespace, no provider, no remote repositories."""
import os
from pathlib import Path
import subprocess
import tempfile
import select

launcher = Path(__file__).resolve().parents[1] / "crates/hub-agent/src/cli/isolated.py"
with tempfile.TemporaryDirectory() as home:
    os.environ.clear()
    os.environ.update(HOME=home, PATH="/usr/bin:/bin", GIT_CONFIG_NOSYSTEM="1")
    source = Path(home) / "source"
    copy = source / ".agent-hub-worktrees/1"
    def git(*args):
        subprocess.run(["git", "-C", source, *args], check=True)

    source.mkdir()
    git("init", "-q")
    git("-c", "user.name=Lab", "-c", "user.email=lab@example.invalid", "commit", "-qm", "root", "--allow-empty")
    git("worktree", "add", "--detach", copy)
    secret = source / "original"
    secret.write_text("unchanged")
    config = source / ".git/config"
    before = config.read_bytes()
    (copy / "alias").symlink_to(secret)
    meta = copy.stat()
    cmd = ["/usr/bin/python3", "-I", "-S", launcher, copy, copy, str(meta.st_dev), str(meta.st_ino)]
    script = """
        set -eu
        echo changed > allowed
        if echo direct > ../../original; then exit 10; fi
        if echo indirect > alias; then exit 11; fi
        if ln ../../original newlink; then exit 12; fi
        if git config --local lab.write true; then exit 13; fi
        if git -C ../.. config --local lab.write true; then exit 14; fi
        if python3 -c 'import socket; socket.socket()'; then exit 15; fi
    """
    for prefix in [[], ["/bin/sh", "-c", 'sh -c "$1"', "child"]]:
        args = prefix or ["/bin/sh", "-c"]
        subprocess.run([*cmd, *args, script], check=True, timeout=10)
        assert secret.read_text() == "unchanged" and config.read_bytes() == before
        assert (copy / "allowed").read_text().strip() == "changed"
    # A hostile inherited temp path must not alter either tree. A new
    # Workflow process cannot reuse an earlier CLI's scratch files.
    os.environ.update(TMPDIR=str(source), TMP=str(copy), TEMP=str(source))
    def status():
        return subprocess.check_output(["git", "-C", copy, "status", "--porcelain", "-uall"])
    baseline = status()
    temp_check = """
        set -eu
        test "$TMPDIR" = "$TEMP" && test "$TMP" = "$TMPDIR"
        test "$(stat -c %a "$TMPDIR")" = 700
        echo ok > "$TMPDIR/marker"
        sh -c 'test "$(cat "$TMPDIR/marker")" = ok'
        echo "$TMPDIR"
    """
    def scratch():
        path = Path(subprocess.check_output([*cmd, "/bin/sh", "-c", temp_check],
                                           timeout=10, text=True).strip())
        assert path.parent == Path("/dev/shm") and not path.exists()
        return path
    first = scratch()
    with subprocess.Popen([*cmd, "/bin/sh", "-c", temp_check + "sleep 30 & wait"],
                          stdout=subprocess.PIPE, text=True) as process:
        try:
            assert select.select([process.stdout], [], [], 5)[0]
            pending = Path(process.stdout.readline().strip())
            assert pending.parent == first.parent and pending != first
        finally:
            process.kill()
            process.wait(timeout=5)
        # EOF also requires the descendant to release its inherited stdout.
        assert select.select([process.stdout], [], [], 5)[0] and process.stdout.read(1) == ""
    assert not pending.exists() and scratch() not in (first, pending)
    assert status() == baseline and not (source / "marker").exists()
    print("PASS private temporary files, cancellation, unchanged Git status")
    os.link(secret, copy / "hardlink")
    def refused():
        result = subprocess.run([*cmd, "/usr/bin/touch", "executed"], timeout=10)
        assert result.returncode != 0 and not (copy / "executed").exists()
    refused()
    (copy / "hardlink").unlink()
    held = os.open(copy, os.O_DIRECTORY)
    cmd[4] = f"/proc/{os.getpid()}/fd/{held}"
    copy.rename(copy.with_name("old"))
    copy.mkdir()
    refused()
    assert not (copy.with_name("old") / "executed").exists()
    os.close(held)
    print("PASS direct, descendant, symlink, hardlink, Git config, network, replacement")
