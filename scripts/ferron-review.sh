#!/bin/bash
set -euo pipefail
dir=$(cd "$(dirname "$0")/.." && pwd -P)
home=${1:?profile}
shift
test -f "$home/review-stand" && test -f "$home/A/git-stand" || exit 2
test "$(realpath "$home")" = "$home"
cd "$home"
uuid() { cat /proc/sys/kernel/random/uuid; }
case ${1:-desktop} in
    allow|read)
        exec "$dir/review" "$home" "$1" "${3:-2}" "${2:?run}" "$(uuid)" "$(uuid)" ;;
    start) set -- --start-service ;;
    stop) set -- --stop-idle-service ;;
    desktop) set -- ;;
    *) exit 2 ;;
esac
exec env -i HOME="$home" AGENT_HUB_ISOLATED_PROFILE="$home" XDG_CONFIG_HOME="$home/config" \
 XDG_DATA_HOME="$home/data" XDG_CACHE_HOME="$home/cache" XDG_RUNTIME_DIR="$home" \
 GIT_CONFIG_NOSYSTEM=1 GIT_ALLOW_PROTOCOL=file PATH=/usr/bin:/bin LANG=C.UTF-8 \
 DISPLAY="${DISPLAY:-}" XAUTHORITY="${XAUTHORITY:-$HOME/.Xauthority}" LIBGL_ALWAYS_SOFTWARE=1 \
 "$dir/agent-hub-review" "$@"
