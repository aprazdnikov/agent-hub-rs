use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;

// After session/prompt the peer only polls the filesystem. Closing stdin
// or losing the ACP transport cannot stop this write.
const PEER: &str = r"#!/usr/bin/python3 -I
import json, os, time, subprocess, sys
from pathlib import Path
if Path('timeout').exists() and 'worker' not in sys.argv:
    Path('cli').write_text(str(os.getpid()))
    sys.exit(subprocess.run(['/usr/bin/timeout', '20s', __file__, 'worker']).returncode)
for method, result in [
    ('initialize', {'protocolVersion': 1, 'agentInfo': {'name':'offline','version':'0.25.0'}}),
    ('session/new', {'sessionId':'s-1'}),
    ('session/prompt', None),
]:
    frame = json.loads(input())
    assert frame['method'] == method
    if result is not None:
        print(json.dumps(dict(jsonrpc='2.0', id=frame['id'], result=result)), flush=True)
if Path('nested').exists():
    Path('cli').write_text(str(os.getpid()))
    worker = os.fork()
    if worker:
        os.waitpid(worker, 0)
        raise SystemExit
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
        hub_agent::cli::drain_foreground(&cwd).unwrap();
        let backend = QwenBackend::new(cwd.join("offline peer"), settings(QwenDraft::default()));
        let (conversation, _events) = conversation();
        let (_sender, inbox) = mpsc::channel(1);
        let _remaining = backend.run(&topic(None), prompt("offline"), inbox, conversation).await;
        panic!("adapter returned before SIGKILL");
    }
    for mode in ["direct", "nested", "timeout"] {
        crash(mode).await;
    }
}

fn parent_group(pid: u32) -> (u32, u32) {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let mut fields = stat.rsplit_once(") ").unwrap().1.split_whitespace().skip(1);
    (fields.next().unwrap().parse().unwrap(), fields.next().unwrap().parse().unwrap())
}

async fn crash(mode: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(mode), "").unwrap();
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
    assert!(root.join("started").exists());
    let read_pid = |name| fs::read_to_string(root.join(name)).unwrap().parse::<u32>().unwrap();
    let pid = read_pid("pid");
    let cli = if mode == "direct" { pid } else { read_pid("cli") };
    assert_eq!(parent_group(cli), (owner.id(), cli));
    let parent = parent_group(pid).0;
    if mode == "timeout" {
        assert_ne!(parent, cli);
        assert_eq!(parent_group(parent), (cli, parent));
        assert_eq!(parent_group(pid), (parent, parent));
    } else if mode == "nested" {
        assert_eq!(parent_group(pid), (cli, cli));
    }
    owner.kill().unwrap();
    assert_eq!(owner.wait().unwrap().signal(), Some(9));
    // Take the replacement owner's exclusive barrier immediately, without
    // waiting for either writer. Release the peer even if it survived.
    let lease = fs::File::open(root).unwrap();
    lease.lock().unwrap();
    let alive =
        |id| fs::read_to_string(format!("/proc/{id}/stat")).is_ok_and(|s| !s.contains(") Z "));
    let survived = alive(pid) || alive(cli) || (mode == "timeout" && alive(parent));
    fs::write(root.join("release"), "").unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(fs::read_to_string(file).unwrap(), "before");
    assert!(!root.join("finished").exists());
    assert!(!survived);
}
