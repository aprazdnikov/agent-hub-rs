"""Write a new, offline automation book for inspection before rollback."""
import json
import os
from pathlib import Path
import sys

if len(sys.argv) != 3:
    sys.exit("Usage: ferron-rollback.py BACKUP_JSON NEW_JSON")
source, dest = map(Path, sys.argv[1:])
book = json.loads(source.read_bytes())
if book["version"] != 3 or book.get("rules"):
    sys.exit("Unsupported book. Keep external traffic blocked.")
for job in book["jobs"]:
    if job.get("publish_approved") or job.get("in_flight") is not None or job["status"] == "Publishing":
        sys.exit("Pending approval or delivery. Reconcile offline before restoring.")
    if job["rule"]["publication"] == "Automatic":
        job["rule"]["publication"] = "Manual"
changed = 0
for bot in book["bots"]:
    for binding in bot["bindings"]:
        if binding["publication"] == "Automatic":
            binding["publication"] = "Manual"
            changed += 1
        elif binding["publication"] not in ("Manual", "Local"):
            sys.exit("Unknown publication policy. Keep external traffic blocked.")
data = json.dumps(book, ensure_ascii=False).encode()
with os.fdopen(os.open(dest, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as stream:
    stream.write(data)
    stream.flush()
    os.fsync(stream.fileno())
if json.loads(dest.read_bytes()) != book:
    sys.exit("Verification failed. Do not start the service.")
print(f"Verified copy. Automatic bindings switched to Manual: {changed}")
