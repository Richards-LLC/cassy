#!/usr/bin/env bash
# Verify that a trusted self-hosted lane received one complete, isolated slot
# tuple. Accepting the target, cache, and port independently could combine
# two slots and silently reintroduce a shared Cargo lock or cache
# server.
set -euo pipefail

fail() {
    echo "error: $1" >&2
    exit 1
}

# Slot 1 keeps unsuffixed paths and port 4227; heavy slot N in 2..8 uses -N
# paths and port 4226+N (scripts/install-cassy-actions-runner.sh renders them).
cache=/var/lib/cassy-actions/cache
tuple="${CARGO_TARGET_DIR:?}:${SCCACHE_DIR:?}:${SCCACHE_SERVER_PORT:?}"
slot=''
if [[ "$tuple" == "$cache/cargo-target:$cache/sccache:4227" ]]; then
    slot=1
elif [[ "$CARGO_TARGET_DIR" =~ ^$cache/cargo-target-([2-8])$ ]]; then
    candidate="${BASH_REMATCH[1]}"
    if [[ "$tuple" == "$cache/cargo-target-$candidate:$cache/sccache-$candidate:$((4226 + candidate))" ]]; then
        slot="$candidate"
    fi
fi
[[ -n "$slot" ]] || fail "runner target/cache/port is not an approved isolated slot tuple"

test "$(id -u)" -ne 0 || fail "trusted lane must not run as root"
echo "runner isolation contract satisfied: slot=$slot target=$CARGO_TARGET_DIR"
