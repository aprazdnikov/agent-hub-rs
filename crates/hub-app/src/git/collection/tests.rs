use super::*;
use hub_core::tasks::TaskBook;

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = crate::git::repository_command(cwd).args(args).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn fixture() -> (tempfile::TempDir, Task) {
    let temp = tempfile::tempdir().unwrap();
    for relative in ["apps/api", "client", "unused"] {
        let cwd = temp.path().join(relative);
        fs::create_dir_all(&cwd).unwrap();
        git(&cwd, &["init", "-b", "main"]);
        git(
            &cwd,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@example.org",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
    }
    let mut book = TaskBook::default();
    let id = book.create(temp.path().into(), "qwen", "Inspect", "Fix").unwrap();
    book.set_agent_worktrees(id, 1).unwrap();
    (temp, book.get(id).unwrap().clone())
}

#[tokio::test]
async fn concurrent_attaches_preserve_existing_branches_and_retry_without_touching_siblings() {
    let (temp, task) = fixture();
    let cancel = CancellationToken::new();
    let cwd = open(&task, None, &cancel).await.unwrap();
    fs::write(cwd.join("findings.md"), "Read-only report").unwrap();
    validate_result(&cwd, &cancel).await.unwrap();
    let client = temp.path().join("client");
    git(&client, &["branch", "hub/task-1"]);
    assert!(
        attach(&cwd, Path::new("client"), &cancel).await.unwrap_err().contains("уже существует")
    );
    assert_eq!(git(&client, &["branch", "--show-current"]), "main");
    assert!(attached(&cwd).unwrap().is_empty());
    let api = Path::new("apps/api");
    let (a, b) = tokio::join!(attach(&cwd, api, &cancel), attach(&cwd, api, &cancel));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(attached(&cwd).unwrap(), [api]);
    git(&client, &["branch", "-m", "hub/task-1", "saved"]);
    attach(&cwd, Path::new("client"), &cancel).await.unwrap();
    assert_eq!(attached(&cwd).unwrap(), [api, Path::new("client")]);
    let unused = temp.path().join("unused");
    assert!(git(&unused, &["branch", "--list", "hub/task-1"]).is_empty());

    assert!(attach(&cwd, Path::new("../client"), &cancel).await.is_err());
    let outside = tempfile::tempdir().unwrap();
    assert!(attach(&cwd, outside.path(), &cancel).await.is_err());
    fs::rename(cwd.join("client"), cwd.join("lost")).unwrap();
    assert!(attach(&cwd, Path::new("client"), &cancel).await.is_err());
    assert!(!cwd.join("client").exists());
    assert!(open(&task, None, &cancel).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn replaced_group_or_manifest_never_redirects_or_reconstructs_a_workspace() {
    let (temp, task) = fixture();
    let cancel = CancellationToken::new();
    let cwd = open(&task, None, &cancel).await.unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), cwd.join("apps")).unwrap();
    assert!(attach(&cwd, Path::new("apps/api"), &cancel).await.is_err());
    assert!(!outside.path().join("api").exists());
    assert!(git(&temp.path().join("apps/api"), &["branch", "--list", "hub/task-1"]).is_empty());
    fs::remove_file(cwd.join("apps")).unwrap();
    attach(&cwd, Path::new("apps/api"), &cancel).await.unwrap();
    fs::remove_file(cwd.parent().unwrap().join(".collection-1.json")).unwrap();
    assert!(open(&task, None, &cancel).await.is_err());
    assert!(catalog(&cwd).is_err());
    assert!(cwd.join("apps/api/.git").is_file());
}

#[tokio::test]
async fn changed_project_policy_only_applies_to_new_attachments_on_the_next_run() {
    let (temp, task) = fixture();
    let cancel = CancellationToken::new();
    let cwd = open(&task, None, &cancel).await.unwrap();
    let old = attach(&cwd, Path::new("apps/api"), &cancel).await.unwrap();
    let original_base = git(&old, &["rev-parse", "HEAD"]);
    fs::write(old.join("ongoing.txt"), "in progress").unwrap();

    let mut book = TaskBook::default();
    let id = book.create(temp.path().into(), "qwen", "Inspect", "Fix").unwrap();
    book.set_agent_worktrees(id, 1).unwrap();
    let run = book
        .begin(
            id,
            book.get(id).unwrap().revision,
            None,
            jiff::Timestamp::now(),
            &hub_core::settings::AgentRoles::default(),
        )
        .unwrap();
    book.finish(id, run, hub_core::tasks::RunState::Completed, jiff::Timestamp::now()).unwrap();
    let task = book.get(id).unwrap();
    let client = temp.path().join("client");
    git(&client, &["switch", "-c", "release"]);
    git(
        &client,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "--allow-empty",
            "-m",
            "release",
        ],
    );
    let release_base = git(&client, &["rev-parse", "HEAD"]);
    git(&client, &["switch", "main"]);
    assert_ne!(git(&client, &["rev-parse", "HEAD"]), release_base);
    git(&client, &["remote", "add", "origin", "."]);
    let policy = GitPolicy { remote: "origin".into(), base: "release".into() };
    assert_eq!(open(task, Some(policy), &cancel).await.unwrap(), cwd);
    assert_eq!(attach(&cwd, Path::new("apps/api"), &cancel).await.unwrap(), old);
    let new = attach(&cwd, Path::new("client"), &cancel).await.unwrap();
    assert_eq!(git(&new, &["rev-parse", "HEAD"]), release_base);
    assert_eq!(git(&old, &["rev-parse", "HEAD"]), original_base);
    assert_eq!(fs::read_to_string(old.join("ongoing.txt")).unwrap(), "in progress");
}

#[tokio::test]
async fn switched_or_rebased_worktree_reopens_in_place_and_retains_edits() {
    let (_temp, task) = fixture();
    let cancel = CancellationToken::new();
    let cwd = open(&task, None, &cancel).await.unwrap();
    let repo = attach(&cwd, Path::new("client"), &cancel).await.unwrap();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    // Independent root commit with the same tree, as after a history rewrite.
    let other = git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.org",
            "commit-tree",
            "HEAD^{tree}",
            "-m",
            "different history",
        ],
    );
    git(&repo, &["switch", "-c", "ticket-42", &other]);
    fs::write(repo.join("progress.txt"), "unfinished work").unwrap();

    for branch in ["ticket-42", "hub/task-1"] {
        if branch == "hub/task-1" {
            git(&repo, &["switch", branch]);
            git(&repo, &["reset", "--keep", &other]);
        }
        validate_result(&cwd, &cancel).await.unwrap();
        open(&task, None, &cancel).await.unwrap();
        assert_eq!(attach(&cwd, Path::new("client"), &cancel).await.unwrap(), repo);
        assert_eq!(git(&repo, &["branch", "--show-current"]), branch);
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), other);
        assert_eq!(bases(&cwd).unwrap()[Path::new("client")], base);
        assert_eq!(fs::read_to_string(repo.join("progress.txt")).unwrap(), "unfinished work");
    }
}

#[tokio::test]
async fn attach_accepts_worktree_list_larger_than_action_output_limit() {
    let (temp, task) = fixture();
    let cancel = CancellationToken::new();
    let cwd = open(&task, None, &cancel).await.unwrap();
    let client = temp.path().join("client");
    git(&client, &["worktree", "add", "--detach", "../other"]);
    git(&client, &["worktree", "lock", "--reason", &"x".repeat(5000), "../other"]);
    assert!(git(&client, &["worktree", "list", "--porcelain", "-z"]).len() > 4096);

    attach(&cwd, Path::new("client"), &cancel).await.unwrap();
    validate_result(&cwd, &cancel).await.unwrap();
}
