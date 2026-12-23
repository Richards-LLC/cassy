#!/usr/bin/env bash
set -euo pipefail

export PATH=/usr/bin:/bin
for harness in claude codex grok opencode agy gemini; do
    if command -v "$harness" >/dev/null; then
        echo "Clean shutdown test found $harness on PATH" >&2
        exit 1
    fi
done

clean_home="$(mktemp -d "${TMPDIR:-/tmp}/cas-daemon-test.XXXXXX")"
trap 'rm -rf "$clean_home"' EXIT
env -i HOME="$clean_home" XDG_CONFIG_HOME="$clean_home/.config" PATH="$PATH" "$@"
