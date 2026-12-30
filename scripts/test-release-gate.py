"""Offline publication policy checks."""
import hashlib
import io
from pathlib import Path
import runpy
import zipfile

gate = runpy.run_path(str(Path(__file__).with_name("release-gate.py")))
revision = "a" * 40
env = dict(GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_RUN_ATTEMPT="1",
           GITHUB_REPOSITORY="aprazdnikov/agent-hub-rs", GITHUB_REF="refs/heads/main",
           GITHUB_REF_PROTECTED="true", REVISION=revision, GITHUB_SHA=revision,
           AGENT_HUB_RELEASE_PUBLIC_KEY="b" * 64)


def reject(function, *args):
    try:
        gate[function](*args)
    except SystemExit as error:
        print("Rejected", error)
        return
    raise AssertionError(function)


gate["validate"](env)
integration = env | dict(GITHUB_REF="refs/heads/g17/integration", GITHUB_REF_PROTECTED="false")
gate["validate"](integration, False)
reject("validate", integration)
for key, value in dict(GITHUB_EVENT_NAME="push", GITHUB_RUN_ATTEMPT="2",
                       GITHUB_REPOSITORY="fork/repo", GITHUB_REF="refs/tags/v1",
                       GITHUB_REF_PROTECTED="false", REVISION="a" * 39, GITHUB_SHA="b" * 40,
                       AGENT_HUB_RELEASE_PUBLIC_KEY="0" * 64).items():
    reject("validate", env | {key: value})
review = dict(environments=[dict(name="hub-release")], user=dict(login="reviewer"), state="approved")
gate["approved"]([review], "owner")
for history in ([], [review, review], [review | dict(state="rejected")],
                [review | dict(environments=[])], [review | dict(user=dict(login="OWNER"))]):
    reject("approved", history, "owner")
gate["tag_check"]("v1", revision, revision, [[]])
reject("tag_check", "v1", revision, "c" * 40, [])
reject("tag_check", "v1", revision, revision, [[], [dict(tag_name="v1")]])

import tempfile

origin = dict(id=9, head_sha=revision, head_branch="main", repository_id=1, head_repository_id=1)
artifacts = []
archives = {}
for number, target in enumerate(gate["targets"]):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        for index in range(6):
            archive.writestr(f"agent-hub-{target}.{index}", b"content")
    archives[number] = stream.getvalue()
    artifacts.append(dict(id=number, name=target, workflow_run=origin, expired=False,
                          digest="sha256:" + hashlib.sha256(archives[number]).hexdigest()))
data = dict(total_count=4, artifacts=artifacts)
with tempfile.TemporaryDirectory() as root:
    args = revision, 9, 1, "main", archives.get
    gate["collect"](data, *args, Path(root) / "ok")
    reject("collect", data | dict(total_count=5), *args, Path(root) / "extra")
    changes = [dict(expired=True), dict(digest="wrong")]
    for field in origin:
        changes.append(dict(workflow_run=origin | {field: 2}))
    for index, change in enumerate(changes):
        bad = [artifacts[0] | change, *artifacts[1:]]
        reject("collect", data | dict(artifacts=bad), *args, Path(root) / str(index))
