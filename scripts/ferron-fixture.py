"""Offline external CLI profile. Usage: python3 ferron-fixture.py BIN HOME MODE ACTION."""
import os
from pathlib import Path
import subprocess
import sys


def environment(home, mode):
    assert mode in ("run", "permission", "team", "worker", "check", "timeout", "timeout-check", "before-cli")
    return dict(HOME=str(home), AGENT_HUB_ISOLATED_PROFILE=str(home), AGENT_HUB_FIXTURE=mode,
                XDG_CONFIG_HOME=str(home / "config"), XDG_DATA_HOME=str(home / "data"),
                XDG_CACHE_HOME=str(home / "cache"), XDG_RUNTIME_DIR=str(home),
                LANG="C.UTF-8", PATH="/usr/bin:/bin", DISPLAY=os.environ.get("DISPLAY", ""),
                XAUTHORITY=os.environ.get("XAUTHORITY", str(Path.home() / ".Xauthority")),
                LIBGL_ALWAYS_SOFTWARE="1")


def prepare(home, mode):
    env = environment(home, mode)
    home.mkdir(mode=0o700)
    repo = home / "repo"
    repo.mkdir()
    (repo / "sample.txt").write_text("before\n")
    for args in [["init", "-q", "--template="], ["add", "sample.txt"],
                 ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                  "commit", "-qm", "before"]]:
        subprocess.run(["/usr/bin/git", *args], env=dict(env, GIT_CONFIG_NOSYSTEM="1"),
                       cwd=repo, check=True, timeout=10)
    (home / "scenario").write_text(mode)


if __name__ == "__main__":
    binary, profile, scenario, action = sys.argv[1:]
    root = Path(profile).absolute()
    if action == "init":
        prepare(root, scenario)
    elif (root / "scenario").read_text() != scenario:
        sys.exit("profile mode mismatch")
    elif action == "release":
        if not (root / "started").exists():
            sys.exit("wait for started")
        (root / "release").touch(exist_ok=False)
    elif action in ("desktop", "--start-service", "--stop-idle-service", "--open-desktop"):
        args = [] if action == "desktop" else [action]
        os.execve(binary, [binary, *args], environment(root, scenario))
    else:
        sys.exit("unknown action")
