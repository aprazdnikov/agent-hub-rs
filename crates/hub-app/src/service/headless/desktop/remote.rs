//! The private owner channel selects the transport before any untrusted JSON is read.
use super::{Action, Address, Row, Shared, UnixStream, connect, receive, send};
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, IsTerminal, Write},
    os::unix::fs::MetadataExt,
};
pub(crate) const REMOTE: u8 = 11;
pub(crate) const TERMINAL: u8 = 12;

pub(crate) fn profile_id() -> Result<String> {
    let (dirs, _) = super::super::profile_paths()?;
    let path = dirs.endpoint();
    let data = path.ancestors().nth(2).context("profile")?;
    let meta = data.metadata()?;
    let key = serde_json::to_vec(&(meta.uid(), meta.dev(), meta.ino(), data, dirs.settings()))?;
    Ok(format!("remote.profile.{}", crate::updates::sha256_hex(&key)))
}

pub(crate) async fn terminal(stream: &mut UnixStream, registry: &Shared) -> Result<()> {
    let action: Action = receive(stream, 128).await?;
    let (valid, rows) = {
        let mut r = registry.lock().map_err(|_| anyhow::anyhow!("registry"))?;
        let before = r.manage_channel(&Action::Poll, true);
        let valid = match &action {
            Action::Poll => true,
            Action::Approve(id) | Action::Deny(id) => {
                before.iter().any(|g| g.id == *id && !g.granted)
            }
            Action::Revoke(id) => before.iter().any(|g| g.id == *id && g.granted),
        };
        (valid, r.manage_channel(&action, true))
    };
    send(stream, &(valid, rows)).await
}

pub fn remote_cli(mode: &str, args: Vec<std::ffi::OsString>) -> Result<()> {
    let bridge = mode == "--stdio-bridge";
    ensure!(std::env::var_os("AGENT_HUB_ISOLATED_PROFILE").is_none(), "Обычный профиль не выбран");
    let action = if bridge {
        ensure!(args.is_empty(), "--stdio-bridge");
        Action::Poll
    } else {
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "Нужен доверенный терминал"
        );
        match args.as_slice() {
            [] => Action::Poll,
            [verb, id] => {
                let id = uuid::Uuid::parse_str(id.to_str().context("request_id")?)?.to_string();
                match verb.to_str() {
                    Some("approve") => Action::Approve(id),
                    Some("deny") => Action::Deny(id),
                    Some("revoke") => Action::Revoke(id),
                    _ => anyhow::bail!("approve | deny | revoke"),
                }
            }
            _ => anyhow::bail!("--remote-access [approve|deny|revoke REQUEST_ID]"),
        }
    };
    let (dirs, _) = super::super::profile_paths()?;
    let address = Address::pin(dirs.endpoint()).context("Запустите сервис текущего профиля")?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let stream = rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (mut stream, _) = connect(&address, if bridge { REMOTE } else { TERMINAL }).await?;
            let selected: String = receive(&mut stream, 128).await?;
            ensure!(selected == profile_id()?, "Профиль сервиса не совпадает");
            if !bridge {
                send(&mut stream, &action).await?;
                let (valid, rows): (bool, Vec<Row>) =
                    receive(&mut stream, hub_protocol::MAX).await?;
                ensure!(valid, "Запрос неизвестен, истёк или уже обработан");
                println!("{selected}");
                for row in rows {
                    println!(
                        "{} {} {:?} {:?} {}",
                        row.id,
                        if row.granted { "granted" } else { "pending" },
                        row.selected,
                        row.root,
                        row.actions().join(" ")
                    );
                }
            }
            Ok::<_, anyhow::Error>(stream.into_std()?)
        })
        .await?
    })?;
    if bridge {
        stream.set_nonblocking(false)?;
        let mut input = stream.try_clone()?;
        let (errors, input_error) = std::sync::mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            if let Err(error) = forward(io::stdin().lock(), &mut input) {
                let _ = errors.send(error);
            }
            if let Err(error) = input.shutdown(std::net::Shutdown::Write) {
                let _ = errors.send(error.into());
            }
        })?;
        let mut stream = stream;
        let mut out = io::stdout().lock();
        let result = forward(&mut stream, &mut out);
        if let Ok(error) = input_error.try_recv() {
            return Err(error);
        }
        result?;
        out.flush()?;
    }
    Ok(())
}

fn forward(reader: impl io::Read, writer: &mut impl Write) -> Result<()> {
    use io::{BufRead, Read};
    let mut reader = io::BufReader::new(reader);
    let mut frame = Vec::new();
    loop {
        frame.clear();
        let size =
            (&mut reader).take(hub_protocol::MAX as u64 + 1).read_until(b'\n', &mut frame)?;
        if size == 0 {
            return Ok(());
        }
        ensure!(frame.ends_with(b"\n"), "Неполный или слишком большой кадр");
        ensure!(
            serde_json::from_slice::<serde::de::IgnoredAny>(&frame).is_ok()
                && frame.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'),
            "Некорректный кадр IPC"
        );
        writer.write_all(&frame)?;
        writer.flush()?;
    }
}

#[test]
fn bridge_frame_limit_excludes_lf() {
    let mut frame = b"{}".to_vec();
    frame.resize(hub_protocol::MAX, b' ');
    frame.push(b'\n');
    let mut output = Vec::new();
    forward(frame.as_slice(), &mut output).unwrap();
    assert_eq!(frame, output);
    frame.insert(2, b' ');
    for input in [frame.as_slice(), b"{}", b"\n", b"{secret\n"] {
        output.clear();
        let err = forward(input, &mut output).unwrap_err();
        assert!(!err.to_string().contains("secret"));
        assert!(output.is_empty());
    }
}
