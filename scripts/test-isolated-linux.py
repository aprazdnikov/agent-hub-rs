"""Real mount namespace, no provider, no remote repositories."""
import os
from pathlib import Path
import subprocess
import tempfile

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
    os.link(secret, copy / "hardlink")
    def refused():
        result = subprocess.run([*cmd, "/usr/bin/touch", "executed"], timeout=10)
        assert result.returncode != 0 and not (copy / "executed").exists()
    refused()
    copy.rename(copy.with_name("old"))
    copy.mkdir()
    refused()
    print("PASS direct, descendant, symlink, hardlink, Git config, network, replacement")
