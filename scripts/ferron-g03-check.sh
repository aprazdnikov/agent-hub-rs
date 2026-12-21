#!/bin/bash
# Mount the unpacked delivery and system dependencies only. No user home or checkout.
set -euo pipefail
package=$(cd "$(dirname "$0")/.." && pwd -P)
test -x "$package/agent-hub-g03"
deps=()
path=/usr/bin:/bin
libs=
if [[ -n ${G03_X11_PREFIX:-} ]]; then
    deps+=(--ro-bind "$(realpath "$G03_X11_PREFIX")" /x11)
    path=/x11/bin:$path
    libs=/x11/lib/x86_64-linux-gnu:/x11/lib
fi
exec bwrap --die-with-parent --unshare-net --unshare-pid --clearenv \
    --ro-bind /usr /usr --ro-bind /etc /etc --ro-bind /bin /bin \
    --ro-bind /lib /lib --ro-bind-try /lib64 /lib64 \
    --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix \
    --ro-bind "$package" /delivery --chdir /delivery "${deps[@]}" \
    --setenv HOME /tmp --setenv LANG C.UTF-8 --setenv PATH "$path" \
    --setenv LD_LIBRARY_PATH "$libs" \
    /usr/bin/python3 -I -u scripts/ferron-owner-tests.py /delivery/agent-hub-g03 g03
