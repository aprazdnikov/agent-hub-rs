use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;

// After session/prompt the peer only polls the filesystem. Closing stdin
// or losing the ACP transport cannot stop this write.
const PEER: &str = r"#!/usr/bin/python3 -I
import json, os, time
from pathlib import Path
for method, result in [
    ('initialize', {'protocolVersion': 1, 'agentInfo': {'name':'offline','version':'0.25.0'}}),
    ('session/new', {'sessionId':'s-1'}),
    ('session/prompt', None),
]:
    frame = json.loads(input())
    assert frame['method'] == method
    if result is not None:
        print(json.dumps(dict(jsonrpc='2.0', id=frame['id'], result=result)), flush=True)
Path('pid').write_text(str(os.getpid()))
Path('started').touch(exist_ok=False)
for _ in range(500):
    if Path('release').exists():
        Path('sample.txt').write_text('after')
        Path('finished').touch()
        break
    time.sleep(.01)
";

#[tokio::test]
async fn owner_death_stops_acp_writer() {
    if std::env::var_os("HUB_QWEN_TEST_CHILD").is_some() {
        let cwd = std::env::current_dir().unwrap();
        let backend = QwenBackend::new(cwd.join("offline peer"), settings(QwenDraft::default()));
        let (conversation, _events) = conversation();
        let (_sender, inbox) = mpsc::channel(1);
        let _remaining = backend.run(&topic(None), prompt("offline"), inbox, conversation).await;
        panic!("adapter returned before SIGKILL");
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let peer = root.join("offline peer");
    fs::write(&peer, PEER).unwrap();
    fs::set_permissions(&peer, fs::Permissions::from_mode(0o700)).unwrap();
    let file = root.join("sample.txt");
    fs::write(&file, "before").unwrap();
    let mut owner = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "backend::tests::lifecycle::owner_death_stops_acp_writer", "--nocapture"])
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", "/usr/bin:/bin")
        .env("HUB_QWEN_TEST_CHILD", "1")
        .current_dir(root)
        .spawn()
        .unwrap();
    for _ in 0..250 {
        if root.join("started").exists() || owner.try_wait().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(9));
    assert!(root.join("started").exists());
    let pid = fs::read_to_string(root.join("pid")).unwrap().parse::<u32>().unwrap();
    fs::write(root.join("release"), "").unwrap();
    let alive =
        || fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "));
    for _ in 0..100 {
        if !alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fs::read_to_string(file).unwrap(), "before");
    assert!(!root.join("finished").exists());
    assert!(!alive());
}
