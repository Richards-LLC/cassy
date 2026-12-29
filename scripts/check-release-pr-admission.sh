#!/usr/bin/env bash
# Admit a release PR to the required `Fast Validation` check without rebuilding
# its tree (cas-3169). A release PR changes only version fields, generated
# assets, changelog and release notes; the code it ships is the main commit it
# was cut from, which a main push already built and tested. It passes only when
#   (a) the main commit it was cut from (the merge base with main) has a green
#       main-push Fast Validation run that built the suite or reused an
#       exact-tree receipt, or a first-parent ancestor does and everything since
#       is documentation or release files; and
#   (b) the PR diff against that commit touches only release files.
# Every reason it fails is printed. It reads the Actions API and git, builds
# nothing, and fails closed when either cannot answer.
#
# usage: check-release-pr-admission.sh <main-ref> <pr-head-sha>
# env:   GITHUB_REPOSITORY, GH_TOKEN; GH_BIN overrides gh; RELEASE_PR_DEPTH
#        bounds the first-parent walk (default 20).
set -euo pipefail

[[ $# == 2 ]] || { echo "usage: $0 <main-ref> <pr-head-sha>" >&2; exit 2; }
main_ref="$1"
head="$2"
repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
gh_bin="${GH_BIN:-gh}"
depth="${RELEASE_PR_DEPTH:-20}"

# shellcheck source=scripts/release-files.sh
source "$(dirname "${BASH_SOURCE[0]}")/release-files.sh"

failures=()
fail() { failures+=("$1"); }

# Version fields only: a manifest or lock whose every changed line is a
# `version` line (Cargo.toml, Cargo.lock, package.json).
version_lines_only() {
    git diff -U0 --no-color --no-ext-diff "$1" "$2" -- "$3" | awk '
        /^@@/ { hunk = 1; next }
        hunk && /^[+-]/ && $0 !~ /^[+-][[:space:]]*"?version"?[[:space:]]*[=:][[:space:]]*"[^"]*",?[[:space:]]*$/ { bad = 1 }
        END { exit bad }'
}

# Print the files of <base>..<head> that are not release files for <version>;
# with a fourth argument also let documentation through, as CI's own docs-only
# class does.
unreleasable() {
    local file
    git diff --name-only --no-renames "$1" "$2" | while IFS= read -r file; do
        release_file_for_version "$file" "$3" && continue
        case "$file" in
            Cargo.toml | */Cargo.toml | Cargo.lock | package.json | */package.json)
                version_lines_only "$1" "$2" "$file" || printf '%s (not only version lines)\n' "$file" ;;
            cas-cli/src/*) printf '%s\n' "$file" ;;
            docs/* | *.md) [[ -n "${4:-}" ]] || printf '%s\n' "$file" ;;
            *) printf '%s\n' "$file" ;;
        esac
    done
}

main_runs() {
    "$gh_bin" api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$1&event=push&branch=main&$2" |
        jq -c --arg sha "$1" '.workflow_runs[] | select(.head_sha == $sha and .event == "push"
            and .head_branch == "main" and (.id | type) == "number")'
}

# 0 when a successful main-push run at <sha> built the suite or reused an
# exact-tree receipt; 1 when none did; the API failing stops the check.
built_at() {
    local runs id jobs
    runs="$(main_runs "$1" 'status=success&per_page=10' | jq -r 'select(.status == "completed" and .conclusion == "success") | .id')" \
        || { echo "cannot read Fast Validation runs at $1" >&2; exit 1; }
    for id in $runs; do
        [[ -z "${2:-}" || "$id" == "$2" ]] || continue
        jobs="$("$gh_bin" api --paginate "repos/$repo/actions/runs/$id/jobs?per_page=100" --jq '.jobs[]' | jq -s .)" \
            || { echo "cannot read the jobs of run $id" >&2; exit 1; }
        if jq -e '
            [.[] | select(.name == "Fast Validation" and .conclusion == "success")] as $gate
            | ($gate | length) > 0
              and (any(.[]; (.name | startswith("Fast Validation — suite archive build")) and .conclusion == "success")
                or any($gate[].steps[]?; .name == "Report successful merge-queue validation reused by this main push"
                       and .conclusion == "success"))' <<<"$jobs" >/dev/null; then
            built_run="$id"
            return 0
        fi
    done
    return 1
}

# Only an otherwise uncovered cut needs to wait. Main may have finished
# during the ancestor walk. In either case recheck the same run's proof.
await_cut() {
    local run id status
    run="$(main_runs "$base" per_page=1 | jq -r '[.id, (.conclusion // .status)] | @tsv')" \
        || { echo "cannot read Fast Validation runs at $base" >&2; exit 1; }
    read -r id status <<<"$run"
    case "$status" in
        queued|in_progress)
            echo "Waiting up to 5 minutes for main $short in run $id"
            timeout 5m "$gh_bin" run watch "$id" --repo "$repo" --interval 20 --exit-status >/dev/null || return 1 ;;
        success) ;;
        *) return 1 ;;
    esac
    built_at "$base" "$id"
}

base="$(git merge-base "$main_ref" "$head")" \
    || { echo "::error title=Fast Validation (release PR)::cannot find the PR head ${head:0:10} beside main; it is not on a fetched branch, so re-run once the branch is current" >&2; exit 1; }
version="$(git show "$head:cas-cli/Cargo.toml" | awk -F'"' '/^version = "/ { print $2; exit }')"
stray="$(unreleasable "$base" "$head" "$version")"
if [[ -n "$stray" ]]; then
    fail "the PR changes files that are not release files: $(tr '\n' ' ' <<<"$stray")"
fi
short="${base:0:10}"

built_run=""
validated=""
mapfile -t candidates < <(git rev-list --first-parent -n "$depth" "$base")
for sha in "${candidates[@]}"; do
    if built_at "$sha"; then validated="$sha"; break; fi
done
code=""
if [[ -n "$validated" && "$validated" != "$base" ]]; then
    code="$(unreleasable "$validated" "$base" "" docs)"
fi
if [[ -z "$stray" && ( -z "$validated" || -n "$code" ) ]] && await_cut; then
    validated="$base"
elif [[ -z "$validated" ]]; then
    fail "main $short has no successful main-push Fast Validation run that built, nor does any of its $depth previous first-parent commits; wait for main's run to go green, then re-run this check"
elif [[ -n "$code" ]]; then
    fail "main $short has no successful main-push Fast Validation run that built; the latest that did is ${validated:0:10}, and code changed since: $(tr '\n' ' ' <<<"$code")"
fi

if (( ${#failures[@]} > 0 )); then
    for reason in "${failures[@]}"; do
        echo "::error title=Fast Validation (release PR)::Release PR not admitted: $reason"
    done
    exit 1
fi
echo "Release PR admitted: it cut from main $short; ${validated:0:10} built in run $built_run; the PR changes only release files."
