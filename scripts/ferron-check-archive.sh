#!/bin/bash
# Linux, isolated display and profile. Pass two unpacked Ferron deliveries.
set -euo pipefail
candidate=$(realpath "${1:?candidate directory}")
old=$(realpath "${2:?3fa8363 directory}")
for package in "$candidate" "$old"; do
    (
        cd "$package"
        sha256sum --quiet -c DELIVERY.SHA256SUMS
        sha256sum --quiet -c CLIENT.SHA256SUMS
        (cd protocol/ferron/v1 && sha256sum --quiet -c SHA256SUMS)
    )
done
grep -q '3fa83632c64e851942b35af4b98f8af98b7468bf' "$old/SOURCE.json"
export HUB_PRE_ARCHIVE="$old/agent-hub"
exec python3 -I -u "$candidate/scripts/ferron-owner-tests.py" "$candidate/agent-hub" archive-rollback
