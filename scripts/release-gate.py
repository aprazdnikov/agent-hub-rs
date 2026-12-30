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


def approved(env, api):
    validate(env)
    owner = "aprazdnikov"
    owner_id = 31470767
    run = env["GITHUB_RUN_ID"]
    require(re.fullmatch("[1-9][0-9]*", run)
            and env["GITHUB_ACTOR"] == env["GITHUB_TRIGGERING_ACTOR"] == owner
            and env["GITHUB_ACTOR_ID"] == env["GITHUB_REPOSITORY_OWNER_ID"] == str(owner_id),
            "owner dispatch required")
    endpoint = f"repos/{env['GITHUB_REPOSITORY']}/actions/runs/{run}"
    data = json.loads(api(endpoint))
    require(isinstance(data, dict) and data.get("id") == int(run)
            and data.get("run_attempt") == 1 and data.get("event") == "workflow_dispatch"
            and data.get("path") == ".github/workflows/release.yml"
            and data.get("head_branch") == "main" and data.get("head_sha") == env["REVISION"],
            "wrong release run")
    for field in ("repository", "head_repository"):
        repo = data.get(field)
        require(isinstance(repo, dict) and repo.get("full_name") == env["GITHUB_REPOSITORY"]
                and repo.get("id") == int(env["GITHUB_REPOSITORY_ID"]), "wrong repository")
    history = json.loads(api(endpoint + "/approvals"))
    require(isinstance(history, list) and len(history) == 1 and isinstance(history[0], dict),
            "one manual approval required")
    review = history[0]
    environments = review.get("environments")
    require(review.get("state") == "approved" and isinstance(environments, list)
            and len(environments) == 1 and isinstance(environments[0], dict)
            and environments[0].get("name") == "hub-release"
            and environments[0].get("id") == 32673244705, "hub-release approval required")
    for user in (data.get("actor"), data.get("triggering_actor"), review.get("user")):
        require(isinstance(user, dict) and user.get("login") == owner
                and user.get("id") == owner_id and user.get("type") == "User",
                "owner identity required")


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
        approved(env, api)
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
