#!/usr/bin/env bash
set -euo pipefail
root=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir forbidden
printf '[package]\nname="consumer"\nversion="1.0.0"\nlicense="MIT"\n[lib]\npath="lib.rs"\n[dependencies]\nforbidden={path="forbidden",version="1"}\n' >Cargo.toml
printf '[package]\nname="forbidden"\nversion="1.0.0"\npublish=false\nlicense="AGPL-3.0-only"\n[lib]\npath="lib.rs"\n' >forbidden/Cargo.toml
touch lib.rs forbidden/lib.rs
cargo generate-lockfile --offline
cp "$root/deny.toml" .
if cargo deny --frozen check licenses >output 2>&1; then
    echo "Forbidden private dependency accepted" >&2
    exit 1
fi
cat output
grep -q 'AGPL-3.0-only' output
grep -Fq 'error[rejected]' output
