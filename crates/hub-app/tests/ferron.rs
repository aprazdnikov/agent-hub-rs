use std::{
    fs,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ferron.py");

fn fixture(script: &str) -> Command {
    assert_eq!(script, SCRIPT, "real CLI forbidden");
    let mut cmd = Command::new(if cfg!(windows) { "python" } else { "python3" });
    cmd.env_clear().arg("-I").arg(script);
    cmd
}

#[test]
#[should_panic(expected = "real CLI forbidden")]
fn reject_real_cli() {
    let _ = fixture("codex");
}

#[test]
fn scripted_cli() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("sample.txt"), "before\n").unwrap();
    let mut command = fixture(SCRIPT);
    command
        .env("USERPROFILE", root)
        .arg("7")
        .current_dir(&repo)
        .env("FERRON_TEST_PROFILE", root)
        .env("HOME", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "USERPROFILE" && value == Some(root.as_os_str()))
    );
    let mut child = command.spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "fixture-start");
    assert!(root.join("started").exists());
    assert!(!root.join("finished").exists());
    fs::write(root.join("release"), "").unwrap();
    for (question, answer) in [("question: edit?", "yes"), ("permission: sample.txt", "allow")] {
        assert_eq!(lines.next().unwrap().unwrap(), question);
        writeln!(child.stdin.as_mut().unwrap(), "{answer}").unwrap();
    }
    assert_eq!(child.wait().unwrap().code(), Some(7));
    assert!(root.join("finished").exists());
    assert_eq!(fs::read_to_string(repo.join("sample.txt")).unwrap(), "after\n");
}
