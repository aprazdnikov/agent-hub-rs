"""Write a new, offline automation book for inspection before rollback."""
import json
import os
from pathlib import Path
import sys


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        sys.exit("Ambiguous book. Keep external traffic blocked.")
    return obj


def manual(rule):
    policy = rule.get("publication")
    if policy not in ("Automatic", "Manual", "Local"):
        sys.exit("Unknown publication policy. Keep external traffic blocked.")
    if policy == "Automatic":
        rule["publication"] = "Manual"
        return True
    return False


if len(sys.argv) != 3:
    sys.exit("Usage: ferron-rollback.py BACKUP_JSON NEW_JSON")
source, dest = map(Path, sys.argv[1:])
book = json.loads(source.read_bytes(), object_pairs_hook=unique_object)
if book["version"] != 3 or book.get("rules"):
    sys.exit("Unsupported book. Keep external traffic blocked.")
for job in book["jobs"]:
    if job.get("publish_approved") is not False or job.get("in_flight") is not None or job.get("status") not in (
            "Pending", "Queued", "Running", "Review", "Done", "Skipped", "Cancelled", "Stale", "Failed"):
        sys.exit("Pending approval or delivery. Reconcile offline before restoring.")
    manual(job["rule"])
changed = sum(manual(binding) for bot in book["bots"] for binding in bot["bindings"])
data = json.dumps(book, ensure_ascii=False).encode()
with os.fdopen(os.open(dest, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as stream:
    stream.write(data)
    stream.flush()
    os.fsync(stream.fileno())
if json.loads(dest.read_bytes()) != book:
    sys.exit("Verification failed. Do not start the service.")
print(f"Verified copy. Automatic bindings switched to Manual: {changed}")
