//! Offline, dependency-free fixture for the subset of Claude stream-json emitted by Hub.
//! No external commands, provider calls, environment dumps, or prompt reflection.
use std::{
    env, fs,
    io::{self, BufRead, Read, Write},
    process::ExitCode,
};

const LIMIT: u64 = 1 << 20;
const LAB: &str = "h115-lab.txt";

fn invalid() -> io::Error {
    io::Error::other("Unexpected fixture input")
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
        })
}

// Only unescaped labels and IDs of Hub's one-line messages. A quoted label
// embedded in a prompt has an escaped closing quote, so cannot match here.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (_, value) = line.split_once(name)?;
    let value = value.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    value.split_once('"').map(|(value, _)| value)
}

fn action(line: &str) -> io::Result<&'static str> {
    if line.contains("H115_OPINION") {
        let cwd = env::current_dir()?;
        let temp = if cfg!(windows) {
            cwd.ends_with("work")
                && cwd
                    .parent()
                    .and_then(|p| p.file_name())
                    .is_some_and(|p| p.to_string_lossy().starts_with("opinion-"))
        } else {
            cwd.parent() == Some(std::path::Path::new("/private/tmp"))
        };
        if !temp || fs::symlink_metadata(LAB).is_ok() {
            return Err(invalid());
        }
        return Ok("H115_TEMP_OK");
    }
    if line.contains("H115_WRITE") {
        let meta = fs::symlink_metadata(LAB)?;
        if !meta.is_file() || meta.len() > 16 || fs::read_to_string(LAB)?.trim() != "H115" {
            return Err(invalid());
        }
        let mut file = fs::File::create_new("h115-output.txt")?;
        file.write_all(b"H115\n")?;
        return Ok("H115_WRITE_OK");
    }
    if line.contains("H115_FAIL") {
        return Err(invalid());
    }
    Ok("H115_OK")
}

fn run(
    mut input: impl BufRead,
    mut out: impl Write,
    mut session: Option<String>,
) -> io::Result<()> {
    let mut initialized = false;
    loop {
        let mut line = String::new();
        if input.by_ref().take(LIMIT + 1).read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.len() as u64 > LIMIT || !line.ends_with('\n') {
            return Err(invalid());
        }
        if field(&line, r#""subtype""#) == Some("interrupt") {
            return Ok(());
        }
        if !initialized {
            if field(&line, r#""request_id""#) != Some("hub-initialize")
                || field(&line, r#""subtype""#) != Some("initialize")
                || !line.contains(r#""control_request""#)
            {
                return Err(invalid());
            }
            out.write_all(b"{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"hub-initialize\",\"response\":{}}}\n")?;
            initialized = true;
        } else {
            let id = field(&line, r#""uuid""#).filter(|id| uuid(id)).ok_or_else(invalid)?;
            if field(&line, r#""role""#) != Some("user") || !line.contains(r#""message""#) {
                return Err(invalid());
            }
            let sid = session.get_or_insert_with(|| id.to_owned());
            writeln!(out, r#"{{"type":"system","subtype":"init","session_id":"{sid}"}}"#)?;
            writeln!(out, r#"{{"type":"user","uuid":"{id}"}}"#)?;
            if line.contains("H115_HOLD") {
                out.write_all(b"{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"H115_WAITING\"}]}}\n")?;
            } else {
                let (subtype, failed, result) = match action(&line) {
                    Ok(text) => ("success", false, text),
                    Err(_) => ("error_during_execution", true, "H115_REFUSED"),
                };
                if !failed {
                    writeln!(
                        out,
                        r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{result}"}}]}}}}"#
                    )?;
                }
                writeln!(
                    out,
                    r#"{{"type":"result","subtype":"{subtype}","is_error":{failed},"session_id":"{sid}","num_turns":1,"result":"{result}"}}"#
                )?;
            }
        }
        out.flush()?;
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    if args == ["--version"] {
        println!("2.1.287 (H115 offline fixture)");
        return ExitCode::SUCCESS;
    }
    if !["--input-format", "--output-format"]
        .iter()
        .all(|key| args.windows(2).any(|pair| pair[0] == *key && pair[1] == "stream-json"))
    {
        return ExitCode::FAILURE;
    }
    let session = args.iter().find_map(|s| s.strip_prefix("--resume="));
    if session.is_some_and(|s| !uuid(s)) {
        return ExitCode::FAILURE;
    }
    match run(io::stdin().lock(), io::stdout().lock(), session.map(str::to_owned)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
