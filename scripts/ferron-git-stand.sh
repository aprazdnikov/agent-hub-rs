#!/bin/bash
# New isolated, local-only Git project. Never reuse an existing profile.
set -euo pipefail
home=${1:?absolute profile path}
[[ "$home" = /* && ${#home} -lt 74 ]]
mkdir -m 700 -- "$home"
export HOME="$home" GIT_CONFIG_NOSYSTEM=1 GIT_ALLOW_PROTOCOL=file
unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE GIT_COMMON_DIR GIT_CONFIG_GLOBAL
git init -q --template= --initial-branch=main "$home/repo"
echo sample >"$home/repo/sample.txt"
git -C "$home/repo" add sample.txt
git -C "$home/repo" -c user.name=Stand -c user.email=stand@example.invalid commit -qm initial
git clone -q --bare "$home/repo" "$home/origin.git"
git -C "$home/repo" remote add origin "$home/origin.git"
git -C "$home/repo" fetch -q origin
touch "$home/git-stand"
