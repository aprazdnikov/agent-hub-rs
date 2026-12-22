"""Mutation tests for the draft, independent of manifest integrity."""
from pathlib import Path
import runpy

draft = runpy.run_path(str(Path(__file__).with_name("check.py")))
read, check = draft["read"], draft["check"]
cases = []


def reject(label, mutate, name="isolated"):
    rows = read(name)
    check(name, rows)
    mutate(rows)
    try:
        check(name, rows)
    except (ValueError, KeyError, TypeError, StopIteration):
        cases.append(label)
        return
    raise RuntimeError(f"accepted invalid example: {label}")


def alias_main(rows):
    view = rows[1]["result"]
    view["execution_dir"] = rows[-1]["result"]["execution_dir"] = view["actual_root"]


reject("unknown mode", lambda r: r[1]["result"].update(mode="other"))
reject("no permission", lambda r: r[1]["result"].update(allowed_actions=[]))
reject("no root", lambda r: r[1]["result"].pop("actual_root"))
reject("missing git identity", lambda r: r[1]["result"].pop("git_dir_id"))
reject("isolated alias", alias_main)
reject("path traversal", lambda r: r[1]["result"].update(actual_root="/tmp/../repo"))
reject("cwd injection", lambda r: r[2]["params"].update(cwd="/tmp"))
reject("8000 bytes", lambda r: r[1]["result"]["tree"].update(sample=["x"*8000]))
reject("replacement bytes", lambda r: r[1]["result"]["tree"].update(sample=["�"*171]))
reject("boolean attempts", lambda r: r[-1]["result"].update(attempts_created=False))
reject("nonzero attempts", lambda r: r[-1]["result"].update(attempts_created=1))
reject("bad SHA", lambda r: r[2]["params"].update(expected_sha="d"*40))
reject("no consent", lambda r: r[2]["params"].update(confirmed=False))
reject("integer consent", lambda r: r[2]["params"].update(confirmed=1))
reject("revision", lambda r: r[2]["params"].update(expected_revision="8"))
reject("partial", lambda r: r[1]["result"]["changes"].update(partial=True))
reject("false count", lambda r: r[1]["result"]["tree"].update(total=True))
reject("missing samples", lambda r: r[1]["result"]["tree"].update(total=40, partial=True))
reject("negative skipped", lambda r: r[1]["result"]["tree"].update(oversized=-1))
reject("dirty confirmation", lambda r: r[1]["result"].update(allowed_actions=["git.prepare"]), "dirty_shared")
reject("changed root", lambda r: r[3]["error"]["data"].update(reason="busy"), "root_changed")
reject("unknown receipt", lambda r: r[4]["result"].update(operation_id="x"), "lost_ack")
reject("wrong task", lambda r: r[4]["result"]["task"].update(task_id="41"), "lost_ack")
reject("unexpected active", lambda r: r[4]["result"].update(active={}), "lost_ack")
reject("replayed preparation", lambda r: r[3].update(method="git.prepare"), "lost_ack")
reject("status revision", lambda r: r[6]["result"].update(revision="8"), "lost_ack")
reject("numeric id", lambda r: r[0].update(id=1))
reject("invalid UUID", lambda r: r[2]["params"].update(operation_id="op-test"))
draft["listing"](dict(total=34, oversized=1, sample=["я"*256]*31, partial=True))
print(len(cases), "mutations rejected, UTF-8 boundary OK")
