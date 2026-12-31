#!/usr/bin/env bash
set -euo pipefail
test "$RUNNER_ENVIRONMENT" = github-hosted
revision=7ad93dd369ce3d917225702dc446c90109f3d282
git init -q ferron-pin
git -C ferron-pin config core.autocrlf false
git -C ferron-pin remote add origin https://github.com/aprazdnikov/Ferron-IDE.git
git -C ferron-pin sparse-checkout init --cone
git -C ferron-pin sparse-checkout set vendor/agent-hub
git -C ferron-pin fetch --no-tags --filter=blob:none --depth=1 origin "$revision"
git -C ferron-pin checkout --detach FETCH_HEAD
test "$(git -C ferron-pin rev-parse HEAD)" = "$revision"
cp -R ferron-pin/vendor/agent-hub ipc-sdk
cp ferron-pin/Cargo.lock ipc-sdk/
mkdir -p ipc-sdk/crates/hub-client/examples
cp scripts/pair-client.rs ipc-sdk/crates/hub-client/examples/paired.rs
RUSTC_WRAPPER="" cargo build --manifest-path ipc-sdk/Cargo.toml -p hub-client --example paired
