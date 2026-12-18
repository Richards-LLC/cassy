#!/usr/bin/env bash
# Docs-only runs skip the Rust suite that normally checks instruction sync.
set -euo pipefail
base="${BASE_SHA:?}"
if [[ "$base" =~ ^0+$ ]]; then base="${ZERO_BASE_REF:?}"; fi
merge_base="$(git merge-base "$base" HEAD)"
while IFS= read -r -d '' draft; do
    body_dir="$(mktemp -d "${TMPDIR:-/tmp}/ci-docs.XXXXXX")"
    python3 scripts/release-train-announce.py --validate "$draft" "$body_dir"
    rm -rf "$body_dir"
done < <(git diff --name-only --diff-filter=ACMR -z "$merge_base" HEAD -- 'docs/release-notes/*draft*.md')

# Grok truncates each instruction file at 10,000 characters.
for file in AGENTS.md CLAUDE.md; do
  chars="$(wc -m < "$file")"
  if (( chars >= 10000 )); then
    echo "::error file=$file::$file is $chars characters; Grok truncates at 10,000"
    exit 1
  fi
done
# A CLAUDE.md that imports @AGENTS.md makes AGENTS.md canonical
# (skills audit D3): there is nothing generated to compare.
if grep -qx '@AGENTS.md' CLAUDE.md; then
  echo 'AGENTS.md is canonical (CLAUDE.md imports it).'
  exit 0
fi
bin_dir="$RUNNER_TEMP/cas-bin"
mkdir -p "$bin_dir" "$RUNNER_TEMP/cas-home"
bash scripts/ci-retry.sh gh release download --repo "$GITHUB_REPOSITORY" \
  --clobber --pattern cas-x86_64-unknown-linux-gnu.tar.gz --dir "$RUNNER_TEMP"
tar -xzf "$RUNNER_TEMP/cas-x86_64-unknown-linux-gnu.tar.gz" -C "$bin_dir"
HOME="$RUNNER_TEMP/cas-home" "$bin_dir/cas" sync agents-md --check
