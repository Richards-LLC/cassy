#!/usr/bin/env bash
# Shared launch wrapper for every heavy slot; the unit passes the slot's runner
# directory. Start the slot's own sccache server (SCCACHE_SERVER_PORT comes from
# the unit) outside Runner.Worker's per-step process tracking, which would reap a
# server started inside a workflow step. Then replace this wrapper with GitHub's
# runsvc.sh, which translates systemd SIGTERM to Runner.Listener SIGINT so the
# remote session closes cleanly.
set -euo pipefail

runner_dir="${1:?usage: run-service-heavy.sh <runner dir>}"
case "$runner_dir" in
    /var/lib/cassy-actions/runner|/var/lib/cassy-actions/runner-[2-8]) ;;
    *) echo "unexpected heavy runner directory: $runner_dir" >&2; exit 1 ;;
esac
"${RUSTC_WRAPPER:?missing sccache executable}" --start-server
"$RUSTC_WRAPPER" --show-stats >/dev/null
exec "$runner_dir/bin/runsvc.sh"
