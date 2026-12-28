use std::{io, path::Path, process::Command};

pub fn probe(temp: &Path, source: &Path) -> io::Result<()> {
    hub_local::opinion::probe(temp, source)
}
pub fn validate_cli(program: &Path) -> io::Result<()> {
    hub_local::Chain::open(program, false)?.check()
}
pub(crate) fn command(program: &Path, temp: &Path, source: &Path) -> io::Result<Command> {
    hub_local::opinion::command(program, temp, source)
}
