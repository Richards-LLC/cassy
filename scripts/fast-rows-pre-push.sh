#!/usr/bin/env bash
# Git pre-push gate for factory worker and epic branches (cas-043b, cas-1efb).
#
# Cassy installs a pre-push hook in worker worktrees that delegates here. A
# worker or epic branch push must carry a fast-rows PASS
# for the pushed tip as early local feedback; CI owns the authoritative
# proof and park ignores this receipt. An existing same-tip receipt makes a repeat
# push free for the same comparison base. Other refs (including main) pass through.
#
# Override, logged to <git-common-dir>/cas/fast-rows/overrides.log:
#   CAS_SKIP_FAST_ROWS='<reason>' git push ...
#
# Git calls this with <remote> <url> and feeds one line per ref on stdin:
#   <local ref> <local sha> <remote ref> <remote sha>
set -uo pipefail

# Every failed script exit emits its registered check codes, including early
# argument errors and failures propagated from child commands.
gate_exit() {
    local status="$1"; shift
    if (( status != 0 )); then
        printf '\n%s\n' "$@" >&2
        # Reporting is best effort and must preserve the refusal's exit code.
        local bin="${CAS_BIN:-cas}"
        if command -v "$bin" >/dev/null 2>&1; then
            "$bin" gates record-refusal --message "script exit $status $*" >/dev/null 2>&1 || :
        fi
    fi
}
trap 'status=$?; worker_run_end "$status"; gate_exit "$status" "[H-38]"' EXIT
# shellcheck source=scripts/worker-run.sh
. "$(dirname "${BASH_SOURCE[0]}")/worker-run.sh"
# The rows read the pushing checkout (the hook's working directory).
worker_run_begin "$PWD"

zero='0000000000000000000000000000000000000000'
common="$(git rev-parse --path-format=absolute --git-common-dir)" || exit 1
# Git exports GIT_DIR, GIT_INDEX_FILE and friends to hooks. The gate runs
# script tests that create fixture repositories; with those variables set, a
# fixture `git init` reinitialised the shared repository as bare (cas-f95b).
# The hook runs at the worktree root, so discovery finds the same repository.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars)
receipts="$common/cas/fast-rows"
status=0

# The checked-out lane's task target ref, or nothing without one task context.
task_target_ref() {
    local target ref
    target="$(python3 - "$common" "$(git symbolic-ref --quiet --short HEAD 2>/dev/null)" <<'PY'
import json
import os
from pathlib import Path
import sqlite3
import sys

root = Path(os.environ.get("CAS_ROOT") or Path(sys.argv[1]).parent / ".cas").expanduser().resolve()
try:
    with sqlite3.connect((root / "cas.db").as_uri() + "?mode=ro", uri=True) as db:
        targets = set()
        for (raw,) in db.execute("SELECT deliverables FROM tasks WHERE status IN ('in_progress', 'awaiting_merge')"):
            data = json.loads(raw or "{}")
            if (data.get("factory_branch_start") or {}).get("branch") == sys.argv[2]:
                target = (data.get("work_target") or {}).get("target_branch")
                if target:
                    targets.add(target)
        if len(targets) == 1:
            print(targets.pop())
except (OSError, sqlite3.Error, ValueError):
    pass  # No readable task context: retain the default-branch fallback.
PY
)" || target=''
    [[ -n "$target" ]] || return 0
    for ref in "origin/$target" "$target"; do
        if git rev-parse --verify --quiet --end-of-options "$ref^{commit}" >/dev/null; then
            printf '%s\n' "$ref"
            return 0
        fi
    done
}

# gate[H-38 git-hook]: Pre-push fast rows (worker and main checkout; factory ref needs a same-tip fast-rows PASS)
while read -r _local_ref local_sha remote_ref remote_sha; do
    [[ ( "$remote_ref" == refs/heads/factory/* || "$remote_ref" == refs/heads/epic/* ) && "$local_sha" != "$zero" ]] || continue
    # Landing candidates include regenerated output. Candidate CI checks the pinned commit.
    if [[ "$remote_ref" =~ ^refs/heads/factory/candidate/[A-Za-z0-9._-]+/[0-9a-f]{40}$ \
        && "${remote_ref##*/}" == "$local_sha" ]]; then
        printf 'pre-push: allowing exact-SHA landing candidate %s\n' "${remote_ref#refs/heads/}" >&2
        continue
    fi
    # The merge engine sets these only after checking its pinned delivery.
    # Bind the exemption to this exact epic update, never the parent receipt
    # or ambient factory identity: a new supervisor commit must run its checks.
    if [[ "$remote_ref" == refs/heads/epic/* && "$remote_sha" != "$zero" \
        && "${CAS_PROVEN_MERGE_HEAD:-}" == "$local_sha" \
        && "${CAS_PROVEN_MERGE_BASE:-}" == "$remote_sha" ]] \
        && git merge-base --is-ancestor "$remote_sha" "$local_sha"; then
        printf 'pre-push: reusing proven integration content for %s\n' "${local_sha:0:12}" >&2
        continue
    fi
    # Publishing a freshly created epic branch that points directly at verified
    # origin/main introduces no unproven commits; allow it from any checkout
    # state (including a dirty or unrelated HEAD) while keeping full checks on
    # updates, unproven commits, local-only main, and factory/* refs (cas-0d51).
    if [[ "$remote_ref" == refs/heads/epic/* && "$remote_sha" == "$zero" ]]; then
        origin_main="$(git rev-parse --verify --quiet --end-of-options 'refs/remotes/origin/main^{commit}' 2>/dev/null || :)"
        if [[ -n "$origin_main" && "$local_sha" == "$origin_main" ]]; then
            printf 'pre-push: allowing new epic branch %s at verified origin/main (%s)\n' \
                "${remote_ref#refs/heads/}" "${local_sha:0:12}" >&2
            continue
        fi
    fi
    if [[ -n "${CAS_SKIP_FAST_ROWS:-}" ]]; then
        # Persist the same typed per-code facts that `cas gates report` reads.
        # A skip is accepted only after recording succeeds.
        if ! "${CAS_BIN:-cas}" gates record-override H-38 \
            --reason "$local_sha $CAS_SKIP_FAST_ROWS"; then
            printf 'pre-push: refused: could not record the fast-row override\n' >&2
            status=1
            continue
        fi
        mkdir -p "$receipts"
        printf '%s %s %s skipped fast rows: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$local_sha" \
            "${remote_ref#refs/heads/}" "$CAS_SKIP_FAST_ROWS" >>"$receipts/overrides.log"
        printf 'pre-push: fast rows SKIPPED for %s (%s); logged to %s\n' "${local_sha:0:12}" \
            "$CAS_SKIP_FAST_ROWS" "$receipts/overrides.log" >&2
        continue
    fi
    # Compare a first push with its task target, not unrelated changes on main.
    # Existing branches compare with the tip this push replaces, unless the
    # lane merged newer target commits since then: those are the train's
    # changes, not the lane's (cas-10de, GH #2285).
    base="$remote_sha"
    if [[ "$base" == "$zero" ]]; then
        base="${ZERO_BASE_REF:-$(task_target_ref)}"
        base="${base:-origin/main}"
    elif target_ref="$(task_target_ref)" && [[ -n "$target_ref" ]] \
        && fork="$(git merge-base "$target_ref" "$local_sha" 2>/dev/null)" \
        && ! git merge-base --is-ancestor "$fork" "$remote_sha" 2>/dev/null; then
        base="$fork"
    fi
    base="$(git merge-base "$base" "$local_sha" 2>/dev/null || printf '%s' "$base")"
    # cas-e621: a lane delivers source, never committed Commander output. The
    # merge regenerates hub-web/dist on the target and release preparation
    # rebuilds it, so a lane's copy is discarded at landing; carrying it only
    # makes the check below demand a fresh build after every merge of the
    # target. The lane's net change from the newest target commit it contains
    # decides, so merged-in target output is not the lane's. A version change
    # (release preparation) keeps the equality check below.
    if [[ "$remote_ref" == refs/heads/factory/* ]]; then
        lane_target="$(task_target_ref)"
        lane_fork="$(git merge-base "${lane_target:-origin/main}" "$local_sha" 2>/dev/null || :)"
        manifest_version() { git show "$1:cas-cli/Cargo.toml" 2>/dev/null | sed -n 's/^version = "\([^" ]*\)".*/\1/p' | head -n1; }
        lane_dist=0
        if [[ -n "$lane_fork" && "$(manifest_version "$lane_fork")" == "$(manifest_version "$local_sha")" ]]; then
            git diff --quiet "$lane_fork" "$local_sha" -- hub-web/dist
            lane_dist=$?
        fi
        if [[ "$lane_dist" == 1 ]]; then
            printf 'pre-push: refused: LANE_COMMANDER_OUTPUT %s carries committed Commander output (hub-web/dist) against %s:\n' \
                "${remote_ref#refs/heads/}" "${lane_fork:0:12}" >&2
            git diff --name-only "$lane_fork" "$local_sha" -- hub-web/dist | sed -n '1,5s/^/  /p' >&2
            printf 'A lane delivers source only. Merging the target and release preparation rebuild hub-web/dist, so a lane copy is thrown away and only forces a rebuild after every target merge.\n' >&2
            printf 'FIX: git fetch origin, then git restore --source=%s --staged --worktree -- hub-web/dist && git commit -m "drop generated hub-web/dist" and push again\n' "${lane_fork:0:12}" >&2
            status=1
            continue
        fi
    fi
    # cas-5a04: committed Commander output must match a fresh build exactly
    # where the merge queue requires it: the shared classifier's dist policy
    # (a version or dist change, or an unreadable version). A source-only lane
    # defers it to release preparation, which rebuilds and commits dist. A
    # failed classifier keeps the check.
    dist_needed=true
    if [[ "$(python3 scripts/classify-web-inputs.py "$base" "$local_sha" --dist-policy 2>/dev/null)" == *' false' ]]; then
        dist_needed=false
    fi
    web_receipt="$receipts/$local_sha.web.pass"
    web_proved=false
    if head -n1 "$web_receipt" 2>/dev/null | grep -q "^hub-web-dist-drift: PASS $local_sha base=$base$"; then
        web_proved=true
    fi
    # Row selection depends on the push range: a receipt over a narrower range
    # may not have built the web assets that this epic push changes.
    if [[ "$dist_needed" == false || "$web_proved" == true ]] \
        && head -n1 "$receipts/$local_sha.pass" 2>/dev/null | grep -q "^fast-rows: PASS $local_sha base=$base "; then
        continue
    fi
    # A receipt proves the pushed objects, regardless of the current checkout.
    # Only running missing checks requires this exact tip to be checked out cleanly.
    if [[ "$local_sha" != "$(git rev-parse HEAD)" || -n "$(git status --porcelain --untracked-files=no)" ]]; then
        printf 'pre-push: refused: %s lacks reusable fast-row proof for base %s and is not the clean checked-out HEAD.\n' \
            "${local_sha:0:12}" "$base" >&2
        printf 'FIX: check out %s in a clean worktree and retry this push from that worktree; the hook runs missing fast rows and required web proof.\n' \
            "${local_sha:0:12}" >&2
        status=1
        continue
    fi
    printf 'pre-push: running fast rows on %s (base %s)\n' "${local_sha:0:12}" "$base" >&2
    # The gate's guardian removes its scratch tree on exit. Keep each push
    # attempt's complete diagnostics outside that tree, even if the gate exits
    # before it can write a receipt. A later attempt must not overwrite it.
    if ! mkdir -p "$receipts" || ! attempt_logs="$(mktemp -d "$receipts/$local_sha.logs.XXXXXX")"; then
        printf 'pre-push: refused: cannot create durable fast-row logs for %s\n' "${local_sha:0:12}" >&2
        status=1
        continue
    fi
    if [[ "$dist_needed" == true && "$web_proved" == false ]]; then
        # cas-5a04: build the pushed tip in a disposable checkout, so a refused
        # comparison never leaves generated output in this one.
        dist_tree="$attempt_logs/tree"
        drift=1
        if git worktree add -q --detach "$dist_tree" "$local_sha" >"$attempt_logs/gate.log" 2>&1; then
            version="$(sed -n 's/^version = "\([^" ]*\)".*/\1/p' "$dist_tree/cas-cli/Cargo.toml" 2>/dev/null | head -n1)"
            (cd "$dist_tree" && CAS_RELEASE_GATE_LOG_DIR="$attempt_logs" bash scripts/release-gate.sh "$version" --only hub-web-dist-drift) \
                </dev/null >"$attempt_logs/gate.log" 2>&1
            drift=$?
        fi
        git worktree remove --force "$dist_tree" >/dev/null 2>&1 || { rm -rf "$dist_tree"; git worktree prune; }
        if (( drift != 0 )); then
            cat "$attempt_logs/gate.log" >&2
            printf 'FIX: run npm --prefix hub-web ci --no-audit --no-fund && npm --prefix hub-web run build, then commit hub-web/dist and retry the push\n' >&2
            printf 'pre-push: web build logs: %s\n' "$attempt_logs" >&2
            status=1
            continue
        fi
        printf 'hub-web-dist-drift: PASS %s base=%s\n' "$local_sha" "$base" >"$web_receipt"
    fi
    CAS_RELEASE_GATE_LOG_DIR="$attempt_logs" bash scripts/release-gate.sh --fast-rows --base "$base" \
        </dev/null >"$attempt_logs/gate.log" 2>&1
    if ! head -n1 "$receipts/$local_sha.pass" 2>/dev/null | grep -q "^fast-rows: PASS $local_sha "; then
        printf 'pre-push: fast-row logs: %s\n' "$attempt_logs" >&2
        # Keep up to 20 diagnostic lines per failed row beside its FIX.
        awk '
            /^FAIL / { failed = 1; count = 0; found = 1; print; next }
            /^(PASS|SKIP) / { failed = 0 }
            /^(FIX |RELEASE GATE FAILED)/ { found = 1; print; next }
            failed && /^  \|/ && count++ < 20 { print }
            END { exit !found }
        ' "$attempt_logs/gate.log" >&2 \
            || tail -n 20 "$attempt_logs/gate.log" >&2
        failed_rows="$(awk '/^FAIL / { print $2 }' "$attempt_logs/gate.log" | paste -sd' ' -)"
        printf 'pre-push: refused: fast rows failed on %s (rows: %s; logs: %s). Apply each FIX, commit, push again. Override (logged): CAS_SKIP_FAST_ROWS=<reason> git push\n' \
            "${local_sha:0:12}" "${failed_rows:-unknown}" "$attempt_logs" >&2
        status=1
    else
        grep '^NOTICE: ' "$attempt_logs/gate.log" >&2
        rm -rf -- "$attempt_logs"
    fi
done
exit "$status"
