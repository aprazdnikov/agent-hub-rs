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

    # An editor may update all checksums after accidentally breaking a correlation.
    import hashlib
    import json
    file.write_bytes(original)
    review = clone / "protocol/ferron/v1/review.jsonl"
    exchange = review.read_bytes()
    for change in ("project", "empty_project", "run_overflow", "revision_overflow", "equivalent"):
        rows = list(map(json.loads, exchange.splitlines()))
        request, receipt = rows[10]["params"], rows[11]["result"]
        if change == "project":
            receipt["project_id"] = "p2"
        elif change == "empty_project":
            request["project_id"] = receipt["project_id"] = ""
        elif change == "run_overflow":
            request["run"], receipt["active"]["run"] = 2**32 - 1, 2**32
        elif change == "revision_overflow":
            request["expected_revision"], receipt["task"]["revision"] = str(2**64 - 1), str(2**64)
        else:
            receipt["task"]["revision"] = "08"
            request["operation_id"] = "aaaaaaaa-0000-4000-8000-000000000001"
            receipt["operation_id"] = request["operation_id"].upper()
        review.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows))
        subprocess.run(cmd + ["--update"], check=True)
        result = subprocess.run(cmd + ["--validate"], capture_output=True)
        assert (result.returncode == 0) == (change == "equivalent"), (change, result.stderr)
    review.write_bytes(exchange)
    directory = file.parent.parent / "git-1.5"
    index = directory.parent / "v1/extensions.json"
    example = directory / "shared.jsonl"
    original = example.read_bytes()
    for change in ("missing_revision", "different_task"):
        rows = list(map(json.loads, original.splitlines()))
        if change == "missing_revision":
            del rows[0]["params"]["rules_revision"]
        else:
            rows[5]["result"]["task"]["task_id"] = "999"
        example.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows))
        manifest = directory / "SHA256SUMS"
        manifest.write_text("".join(
            f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
            for p in sorted(directory.iterdir()) if p.is_file() and p != manifest))
        pins = json.loads(index.read_bytes())
        pins[directory.name] = hashlib.sha256(manifest.read_bytes()).hexdigest()
        index.write_text(json.dumps(pins, indent=2, sort_keys=True) + "\n")
        subprocess.run(cmd + ["--update"], check=True)
        invalid = subprocess.run(cmd + ["--validate"], capture_output=True)
        assert invalid.returncode and b"git-1.5/check.py" in invalid.stderr, invalid.stderr
