#!/usr/bin/env bash
set -uo pipefail

here="$(dirname -- "$(realpath -e -- "$0")")"
slot="${CASSY_ACTIONS_RUNNER_SLOT:-}"
heavy_slots="${CASSY_ACTIONS_HEAVY_SLOTS:-2}"
job_tmp="${CASSY_ACTIONS_JOB_TMP:-/var/tmp}"
# Only heavy slots (1..CASSY_ACTIONS_HEAVY_SLOTS) own this hook and a private
# /var/tmp (systemd PrivateTmp), so their leftovers are safe to clear.
if [[ "$slot" =~ ^[1-8]$ && "$heavy_slots" =~ ^[1-8]$ ]] && (( slot <= heavy_slots )) &&
    [[ -d "$job_tmp" && ! -L "$job_tmp" ]]; then
    find "$job_tmp" -mindepth 1 -maxdepth 1 \
        ! -name 'dotnet-diagnostic-*' ! -name 'clr-debug-pipe-*' \
        ! -name 'CoreFxPipe_*' ! -name '.dotnet' \
        -exec rm -rf -- {} + 2>/dev/null
fi
exec "$here/cache-job-completed.sh"
