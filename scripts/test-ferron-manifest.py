"""The base verifier must detect removal and byte changes in Git examples."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[1]
with tempfile.TemporaryDirectory() as tmp:
    clone = Path(tmp)
    (clone / "scripts").mkdir()
    check = clone / "scripts/ferron-contract.py"
    shutil.copyfile(root / "scripts/ferron-contract.py", check)
    for name in ["v1", "git-1.4", "git-1.5"]:
        rel = Path("protocol/ferron") / name
        shutil.copytree(root / rel, clone / rel)
    cmd = [sys.executable, "-I", check]
    subprocess.run(cmd, check=True)
    file = clone / "protocol/ferron/git-1.4/shared.jsonl"
    original = file.read_bytes()
    file.unlink()
    assert subprocess.run(cmd, capture_output=True).returncode
    file.write_bytes(original.replace(b"review/checked", b"review/replaced"))
    assert subprocess.run(cmd, capture_output=True).returncode
