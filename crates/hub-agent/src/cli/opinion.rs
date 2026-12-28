//! A second opinion receives only selected input. No fallback to a plain CLI.
use std::{io, path::Path, process::Command};

const LAUNCHER: &str = "/usr/bin/sandbox-exec";

fn denied() -> io::Error {
    io::Error::other("Second opinion sandbox unavailable")
}

pub fn validate_cli(program: &Path) -> io::Result<()> {
    for path in [Path::new(LAUNCHER), program] {
        let chain = hub_local::Chain::open(path, false)?;
        chain.check()?;
    }
    Ok(())
}

pub(crate) fn command(program: &Path, temp: &Path, source: &Path) -> io::Result<Command> {
    validate_cli(program)?;
    hub_local::check_private_directory(temp)?;
    if source.canonicalize()? != source
        || !source.is_dir()
        || temp.starts_with(source)
        || source.starts_with(temp)
        || program.starts_with(source)
        || !temp.starts_with("/private/tmp")
    {
        return Err(denied());
    }
    let mut command = Command::new(LAUNCHER);
    command.env_clear().env("HOME", temp).env("TMPDIR", temp).current_dir(temp);
    // sandbox-exec -D parameters are values, never interpolated Scheme.
    for (name, value) in [("WORK", temp), ("SOURCE", source), ("CLI", program)] {
        command.arg("-D").arg(format!("{name}={}", value.to_str().ok_or_else(denied)?));
    }
    command.args(["-p", include_str!("opinion.sb")]).arg(program);
    Ok(command)
}

/// Run trusted shell builtins against disposable files before offering the action.
pub fn probe(temp: &Path, source: &Path) -> io::Result<()> {
    use std::io::Write;
    hub_local::check_private_directory(source)?;
    let mut probe = command(Path::new("/bin/sh"), temp, source)?;
    let secret = source.join("sentinel");
    let spill = source.join("spill");
    std::fs::File::create_new(&secret)?.write_all(b"private\n")?;
    let result = probe
        .args([
            "-c",
            r#"
          set -C
          printf ok > output || exit 1
          if read -r value < "$1"; then exit 2; fi
          if printf outside > "$2"; then exit 3; fi
          exit 0
        "#,
            "probe",
        ])
        .arg(&secret)
        .arg(&spill)
        .output()?;
    if result.status.success()
        && std::fs::read(temp.join("output"))? == b"ok"
        && !spill.try_exists()?
    {
        Ok(())
    } else {
        Err(denied())
    }
}
