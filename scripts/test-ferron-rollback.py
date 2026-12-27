"""Offline v3 fixture, including a real bot binding and both event kinds."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

scripts = Path(__file__).resolve().parent
with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp) / "lab"
    subprocess.run([sys.executable, "-IB", scripts / "ferron-gitlab.py", "prepare",
                    home, "--policy", "Automatic"], check=True)
    source = home / "data/agent-hub/automation-v1.json"
    original = source.read_bytes()
    dest = home / "out.json"

    def run(ok):
        result = subprocess.run([sys.executable, "-IB", scripts / "ferron-rollback.py",
                                 source, dest], capture_output=True)
        assert (result.returncode == 0) == ok and dest.exists() == ok, result

    for scope in ("job", "binding"):
        for bad in ("Unexpected", "", None, 1, {}, [], False, "missing"):
            book = json.loads(original)
            rule = (book["jobs"][0]["rule"] if scope == "job"
                    else book["bots"][0]["bindings"][0])
            if bad == "missing":
                del rule["publication"]
            else:
                rule["publication"] = bad
            source.write_text(json.dumps(book))
            run(False)
    for field, value in (("publish_approved", True), ("in_flight", 0), ("status", "Unknown"), ("status", "Publishing")):
        book = json.loads(original)
        book["jobs"][0][field] = value
        source.write_text(json.dumps(book))
        run(False)
    for field in ("publish_approved", "status"):
        book = json.loads(original)
        del book["jobs"][0][field]
        source.write_text(json.dumps(book))
        run(False)
    source.write_bytes(original)
    run(True)
    expected = json.loads(original)
    expected["jobs"][0]["rule"]["publication"] = "Manual"
    expected["bots"][0]["bindings"][0]["publication"] = "Manual"
    assert json.loads(dest.read_bytes()) == expected and source.read_bytes() == original
    assert dest.stat().st_mode & 0o777 == 0o600
