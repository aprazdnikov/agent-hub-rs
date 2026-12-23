#!/bin/bash
# Mount the unpacked delivery and system dependencies only. No user home or checkout.
set -euo pipefail
package=$(cd "$(dirname "$0")/.." && pwd -P)
script=scripts/ferron-owner-tests.py
case "${1:-g03}" in
    git-ipc) binary=agent-hub-git; script=scripts/ferron-git-ipc.py; set -- /delivery/git_ipc ;;
    git-context) binary=agent-hub-prepared; script=scripts/ferron-git-ipc.py; set -- /delivery/git_ipc reserve15 replace typed-create policy create busy rule13 rule14 rule15 source revoked rights start queue reject slot inherited ;;
    context|confirm) binary=agent-hub ;;
    enqueue) binary=agent-hub-context-queue ;;
    confirm-queue) binary=agent-hub-context-queue; set -- confirm ;;
    g03) binary=agent-hub-g03 ;;
    *) exit 2 ;;
esac
test -x "$package/$binary"
deps=()
path=/usr/bin:/bin
libs=
if [[ -n ${G03_X11_PREFIX:-} ]]; then
    deps+=(--ro-bind "$(realpath "$G03_X11_PREFIX")" /x11)
    path=/x11/bin:$path
    libs=/x11/lib/x86_64-linux-gnu:/x11/lib
fi
if (( $# == 0 )); then set -- g03; fi
exec bwrap --die-with-parent --unshare-net --unshare-pid --clearenv \
    --ro-bind /usr /usr --ro-bind /etc /etc --ro-bind /bin /bin \
    --ro-bind /lib /lib --ro-bind-try /lib64 /lib64 \
    --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix \
    --ro-bind "$package" /delivery --chdir /delivery "${deps[@]}" \
    --setenv HOME /tmp --setenv LANG C.UTF-8 --setenv PATH "$path" \
    --setenv LD_LIBRARY_PATH "$libs" \
    /usr/bin/python3 -I -u "$script" "/delivery/$binary" "$@"
