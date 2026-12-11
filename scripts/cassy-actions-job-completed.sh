#!/usr/bin/env bash
set -uo pipefail

here="$(dirname -- "$(realpath -e -- "$0")")"
slot="${CASSY_ACTIONS_RUNNER_SLOT:-}"
job_tmp="${CASSY_ACTIONS_JOB_TMP:-/var/tmp}"
if [[ "$slot" =~ ^[12]$ && -d "$job_tmp" && ! -L "$job_tmp" ]]; then
    find "$job_tmp" -mindepth 1 -maxdepth 1 \
        ! -name 'dotnet-diagnostic-*' ! -name 'clr-debug-pipe-*' \
        ! -name 'CoreFxPipe_*' ! -name '.dotnet' \
        -exec rm -rf -- {} + 2>/dev/null
fi
exec "$here/cache-job-completed.sh"
