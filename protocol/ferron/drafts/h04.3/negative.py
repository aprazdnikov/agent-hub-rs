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


def set_revision(rows, rev):
    for obj in (rows[0]["params"], rows[1]["result"], rows[2]["params"]):
        obj["expected_revision"] = str(rev)
    rows[3]["result"]["task"]["revision"] = str(rev + 1)
    rows[5]["result"]["revision"] = str(rev + 2)


def mixed_format(rows):
    rows[1]["result"]["current_branch"] = rows[5]["result"]["primary_branch"] = "feature"
    rows[1]["result"]["base"]["local_sha"] = rows[5]["result"]["local_base_sha"] = "a"*64


def set_branch(rows, branch):
    for obj in (rows[0]["params"], rows[1]["result"], rows[2]["params"]):
        obj["branch"] = branch


reject("receipt overflow", lambda r: set_revision(r, 2**64 - 1))
reject("status overflow", lambda r: set_revision(r, 2**64 - 2))
reject("mixed object formats", mixed_format)
for invalid in ("main", "HEAD", "-foo", "a/.x", "a..b", "a//b", "x.LoCk/z", "x.",
                "a/", "/x", "x y", "x"*161, "a@{b"):
    reject("invalid branch " + invalid, lambda r: set_branch(r, invalid))
reject("invalid base", lambda r: r[1]["result"]["base"].update(branch=".private"))
reject("invalid remote", lambda r: r[1]["result"]["base"].update(remote="-repo"))
reject("NUL in path", lambda r: r[1]["result"]["tree"].update(sample=["a\0b"]))
reject("hidden partial branch", lambda r: r[-1]["result"]["observed"].update(branch_present=False), "partial_add")
reject("false registration", lambda r: r[-1]["result"]["observed"].update(registered=True), "partial_add")
reject("late root as success", lambda r: r[-1]["result"].update(state="Ready"), "root_late")
reject("late dirt with fetched base", lambda r: r[-1]["result"].update(fetched_sha="b"*40), "dirty_late")
reject("branch refusal as receipt", lambda r: r[-1].update(result={}), "branch_busy")
reject("dirty confirmation as busy", lambda r: r[-1]["error"]["data"].update(reason="busy"), "dirty_changed")
valid = read("isolated")
set_revision(valid, 2**64 - 3)
set_branch(valid, "x"*160)
valid[1]["result"]["tree"]["sample"] = [" "]
check("isolated", valid)
reject("unchanged head", lambda r: r[-1]["result"].update(primary_head=r[1]["result"]["head"], local_base_sha=r[1]["result"]["head"]), "head_late")
reject("unchanged branch", lambda r: r[-1]["result"].update(primary_branch="main"), "branch_late")
reject("fetched busy base", lambda r: r[-1]["result"].update(fetched_sha="b"*40), "base_late")
reject("A leaks B", lambda r: r[9].update(result=r[11]["result"]), "status-restart")
reject("B under A", lambda r: r[11]["result"].update(operation_id=r[1]["result"]["operation_id"]), "status-restart")
reject("invented fetch", lambda r: r[3]["result"].update(fetched_sha="c"*40), "status-restart")
reject("edited card", lambda r: r[17].update(result=r[11]["result"]), "status-restart")
print(len(cases), "mutations rejected, UTF-8, path, branch and revision boundaries OK")
