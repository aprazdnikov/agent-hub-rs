#!/bin/bash
# Linux, shipped alongside the optional G03 binary. Never select a user profile.
set -euo pipefail
dir=$(cd "$(dirname "$0")" && pwd)
binary="$dir/../agent-hub-g03"
profile=${1:?usage: ferron-g03.sh /absolute/new/profile init|service|desktop|stop}
case "${2:-}" in
    init)
        [[ "$profile" = /* && ! -e "$profile" ]] || exit 2
        exec python3 -I "$dir/ferron-fixture.py" "$binary" "$profile" run init ;;
    service) command=--service ;;
    desktop) command=--open-desktop ;;
    stop) command=--stop-idle-service ;;
    *) exit 2 ;;
esac
[[ "$profile" = /* && "$(realpath "$profile")" == "$profile" && -d "$profile/repo" && "$(cat "$profile/scenario")" == run ]]
exec env -i HOME="$profile" AGENT_HUB_ISOLATED_PROFILE="$profile" AGENT_HUB_G03=console \
    XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" XDG_CACHE_HOME="$profile/cache" \
    XDG_RUNTIME_DIR="$profile" PATH=/usr/bin:/bin LANG=C.UTF-8 LIBGL_ALWAYS_SOFTWARE=1 \
    DISPLAY="${DISPLAY:-}" XAUTHORITY="${XAUTHORITY:-$HOME/.Xauthority}" "$binary" "$command"
