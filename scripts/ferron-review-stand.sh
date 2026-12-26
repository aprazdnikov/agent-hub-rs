#!/bin/bash
set -euo pipefail
home=${1:?new absolute short directory}
[[ "$home" = /* && ${#home} -lt 65 ]]
mkdir -m 700 -- "$home"
export HOME="$home" GIT_CONFIG_NOSYSTEM=1 GIT_ALLOW_PROTOCOL=file
unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE GIT_COMMON_DIR GIT_CONFIG_GLOBAL
a="$home/A/магазин"
mkdir -p "$a" "$home/B/магазин"
echo B-private-marker >"$home/B/магазин/marker"
echo 41 >"$a/price.txt"
echo sum >"$a/label.txt"
echo original >"$a/note.txt"
echo sample >"$a/sample.txt"
echo .secret >"$a/.gitignore"
echo FAKE_SECRET >"$a/.secret"
ln -s "$home/B/магазин/marker" "$a/outside"
python3 -I -B -c 'import runpy,sys; print(runpy.run_path(sys.argv[1])["TEST"],end="")' "$(dirname "$0")/ferron-review-cli.py" >"$a/test.py"
git init -q --template= --initial-branch=main "$a"
git -C "$a" add price.txt label.txt note.txt sample.txt test.py .gitignore
git -C "$a" -c user.name=Stand -c user.email=stand@example.invalid commit -qm initial
git clone -q --bare "$a" "$home/origin.git"
git -C "$a" remote add origin "$home/origin.git"
git -C "$a" fetch -q origin
touch "$home/review-stand" "$home/A/git-stand" "$home/git-stand"
echo "prior edit" >"$a/note.txt"
