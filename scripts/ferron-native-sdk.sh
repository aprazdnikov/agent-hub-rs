#!/usr/bin/env bash
# Export a client-only workspace. The server TaskBook contract runs in Hub.
set -euo pipefail
out=${1:?new output directory required}
rev=$(git rev-parse HEAD)
mkdir "$out"
git archive HEAD Cargo.toml Cargo.lock clippy.toml LICENSE crates/hub-local crates/hub-protocol crates/hub-client protocol/ferron 'scripts/FERRON-*.md' 'scripts/ferron-*'|tar xmf - -C "$out"
export CARGO_TARGET_DIR="$PWD/target"
cd "$out"
sed -i 's|^members = .*|members = ["crates/hub-client", "crates/hub-local", "crates/hub-protocol"]|;/^\[patch.crates-io\]/,+1d' Cargo.toml
sed -i "/hub-core.workspace/d" crates/hub-protocol/Cargo.toml
python3 -c 'import pathlib; p=pathlib.Path("crates/hub-protocol/tests/contract.rs"); s=p.read_text(); i=s.index("#[test]\nfn revisions_follow_task_book()"); p.write_text(s[:i]+s[s.index("#[test]",i+1):])'
cargo check --offline -p hub-client
find . -type f ! -name CLIENT.SHA256SUMS -printf '%P\0'|LC_ALL=C sort -z|xargs -0 sha256sum >CLIENT.SHA256SUMS
printf '{"revision":"%s","manifest_sha256":"%s","ipc":"1.9"}\n' "$rev" "$(sha256sum CLIENT.SHA256SUMS |cut -d' ' -f1)" >SOURCE.json
cat SOURCE.json
