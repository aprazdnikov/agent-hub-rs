# Hub dependency ports

Hub maintainers own these patches until the corresponding upstream releases
support this dependency graph. Each directory is the published crate at the
version in its manifest, including its original licenses. We omit Cargo.lock,
Cargo.toml.orig and .cargo_vcs_info.json. scripts/check-ports.py pins the
original crates.io checksums from Hub 202bec78.

* keyring 4.2.0 keeps the v1 entry API with zbus-secret-service-keyring-store 2.
* tray-icon 0.26.0 uses ksni 0.4 with zruntime. The existing click callbacks
  have no XDG token field. Menu labels, events and coordinates are unchanged.
* teloxide-core 0.13.0 uses time with large dates and preserves the Chrono UTC
  bounds and integer seconds. Only the serde_with macros are needed. Both
  giveaway fields use the existing integer MessageId adapter.
* syntect 5.3.0 loads yaml-rust2 grammars and reads the shipped binary assets
  with grovedb-bincode legacy encoding. Only use dumps from trusted sources.

At each dependency refresh and on RustSec notices, review these four upstream
projects and their dependencies. Obtain the pinned archives from crates.io,
then run the following from the repository root to regenerate the complete
patch against the four extracted directories. Check the original hashes before
applying the patch to new sources and review every conflict.

    python3 scripts/check-ports.py ~/.cargo/registry/cache/index.crates.io-* > /tmp/hub-ports.diff

Remove a port and its lock check when upstream supports the migration.
Otherwise update the archive checksum, source, tests and notices together.
Run cargo deny --locked --all-features check, python3 scripts/package-licenses.py,
cargo test --workspace --locked, and the isolated native keyring and desktop
tests. The syntax_formats and telegram_dates tests cover the wire formats.
