#!/bin/bash
# Linux lab only. No host installation, private key or network required.
set -euo pipefail
[[ $# == 2 ]] || { echo "usage: $0 PAIR_DIRECTORY TRUSTED_PUBLIC_HEX_FILE" >&2; exit 2; }
pair=$(realpath -e "$1")
pin=$(cat "$2")
[[ $pin =~ ^[0-9a-f]{64}$ ]]
cd "$(dirname "$0")/.."
extra=()
if [[ -n ${G03_X11_PREFIX:-} ]]; then
    extra=(--ro-bind "$G03_X11_PREFIX" /x)
fi
for name in passwd group fonts X11 ld.so.cache machine-id ssl/openssl.cnf; do
    extra+=(--ro-bind "/etc/$name" "/etc/$name")
done
exec bwrap --uid 0 --gid 0 --unshare-all --die-with-parent --new-session \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/sbin /sbin \
    --symlink usr/lib /lib --symlink usr/lib64 /lib64 "${extra[@]}" \
    --ro-bind /var/lib/dpkg/status /var/lib/dpkg/status \
    --ro-bind /var/cache/fontconfig /var/cache/fontconfig \
    --ro-bind "$PWD/scripts" /scripts --ro-bind "$PWD/packaging" /packaging \
    --ro-bind "$PWD/protocol" /protocol --ro-bind "$pair/1.5.99" /old \
    --ro-bind "$pair/1.6.0" /new --chdir / --clearenv \
    --setenv PATH /x/bin:/usr/bin:/bin --setenv LD_LIBRARY_PATH /x/lib/x86_64-linux-gnu \
    --setenv HOME /tmp --setenv LANG C.UTF-8 --tmpfs /tmp --tmpfs /run --dev /dev --proc /proc \
    -- python3 -IBu /scripts/h12_deb.py "$pin"
