"""Bind a complete native build to one protected workflow attempt."""
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import zipfile

targets = runpy.run_path(str(Path(__file__).with_name("release-manifest.py")))["TARGETS"]


def require(condition, reason):
    if not condition:
        raise SystemExit(reason)


def validate(env, publish=True):
    require(env["GITHUB_EVENT_NAME"] == "workflow_dispatch"
            and env["GITHUB_RUN_ATTEMPT"] == "1"
            and env["GITHUB_REPOSITORY"] == "aprazdnikov/agent-hub-rs"
            and ((env["GITHUB_REF"] == "refs/heads/main"
                  and env["GITHUB_REF_PROTECTED"] == "true")
                 or (not publish and env["GITHUB_REF"] == "refs/heads/g17/integration")),
            "protected main or integration build dispatch required")
    require(re.fullmatch("[0-9a-f]{40}", env["REVISION"])
            and env["REVISION"] == env["GITHUB_SHA"], "wrong commit")
    pin = env["AGENT_HUB_RELEASE_PUBLIC_KEY"]
    require(re.fullmatch("[0-9a-f]{64}", pin) and pin != "0" * 64, "invalid pin")


def approved(history, actor):
    reviews = [review for review in history
               if any(item["name"] == "hub-release" for item in review["environments"])]
    require(len(reviews) == 1 and reviews[0]["state"] == "approved"
            and reviews[0]["user"]["login"].lower() not in ("", actor.lower()),
            "independent hub-release approval required")


def collect(data, revision, run, repository, branch, download, destination):
    artifacts = data["artifacts"]
    require(data["total_count"] == len(artifacts) == len(targets)
            and {item["name"] for item in artifacts} == set(targets), "unexpected targets")
    destination.mkdir()
    for item in artifacts:
        origin = item["workflow_run"]
        require(origin["id"] == int(run) and origin["head_sha"] == revision
                and origin["repository_id"] == origin["head_repository_id"] == int(repository)
                and origin["head_branch"] == branch and item["expired"] is False,
                "wrong artifact origin")
        content = download(int(item["id"]))
        require("sha256:" + hashlib.sha256(content).hexdigest() == item["digest"],
                "artifact digest mismatch")
        with zipfile.ZipFile(io.BytesIO(content)) as archive:
            require(len(archive.infolist()) == 6, "wrong asset count")
            for entry in archive.infolist():
                name = entry.filename
                require(name.startswith("agent-hub-" + item["name"])
                        and Path(name).name == name and not entry.is_dir(), "misplaced asset")
                with (destination / name).open("xb") as output:
                    output.write(archive.read(entry))
    return hashlib.sha256(json.dumps(sorted(
        (item["name"], item["id"], item["digest"]) for item in artifacts
    )).encode()).hexdigest()


def tag_check(tag, revision, commit, releases):
    require(commit == revision, "tag does not resolve to candidate")
    require(all(release["tag_name"] != tag for page in releases for release in page),
            "release already exists")


def main():
    env = os.environ
    validate(env, sys.argv[1] != "verify")
    run = env["GITHUB_RUN_ID"]
    base = "repos/" + env["GITHUB_REPOSITORY"] + "/actions/"
    endpoint = base + "runs/" + run

    def api(path):
        return subprocess.check_output(["gh", "api", path])

    if sys.argv[1] == "publish":
        approved(json.loads(api(endpoint + "/approvals")), env["GITHUB_ACTOR"])
        require(env["APPROVED_PIN"] == env["AGENT_HUB_RELEASE_PUBLIC_KEY"],
                "environment pin mismatch")
        tag = env["RELEASE_TAG"]
        commit = json.loads(api(f"repos/{env['GITHUB_REPOSITORY']}/commits/refs/tags/{tag}"))
        releases = subprocess.check_output(["gh", "api", "--paginate", "--slurp",
                                            f"repos/{env['GITHUB_REPOSITORY']}/releases"])
        tag_check(tag, env["REVISION"], commit["sha"], json.loads(releases))
    digest = collect(json.loads(api(endpoint + "/artifacts")), env["REVISION"], run,
                     env["GITHUB_REPOSITORY_ID"], env["GITHUB_REF_NAME"],
                     lambda number: api(base + f"artifacts/{number}/zip"), Path("dist"))
    if sys.argv[1] == "publish":
        require(env["EXPECTED"] == digest, "artifact set changed after verification")
    print("inventory=" + digest)


if __name__ == "__main__":
    main()
