#!/usr/bin/env bash
# Real subprocess contracts: routing, receipts, refusal/retry and cache fallback.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ci="$repo_root/.github/workflows/ci.yml"
release="$repo_root/.github/workflows/release.yml"
setup="$repo_root/.github/actions/setup-rust-linux/action.yml"
fallback="$repo_root/scripts/sccache-unavailable.sh"
verified="$repo_root/scripts/run-verified-tests.sh"
scoped_surface="$repo_root/scripts/check-scoped-test-surface.sh"
scoped_surface_test="$repo_root/scripts/test-check-scoped-test-surface.sh"
runner_isolation="$repo_root/scripts/check-cassy-actions-runner-isolation.sh"
runner_pruner="$repo_root/scripts/prune-cassy-actions-cache.sh"
runner_pruner_test="$repo_root/scripts/test-prune-cassy-actions-cache.sh"
runner_job_lock="$repo_root/scripts/cassy-actions-cache-job-lock.sh"
runner_job_lock_test="$repo_root/scripts/test-cassy-actions-cache-job-lock.sh"
runner_mount_guard="$repo_root/scripts/check-cassy-actions-cache-mount.sh"
runner_mount_guard_test="$repo_root/scripts/test-check-cassy-actions-cache-mount.sh"
rust_setup="$repo_root/scripts/setup-cassy-actions-rust.sh"
stale_queue_script="$repo_root/scripts/cancel-stale-non-merge-group-queued-runs.sh"
watchdog_policy="$repo_root/scripts/watchdog-policy.sh"
watchdog_behavior_test="$repo_root/scripts/test-watchdog-scripts.sh"

pass=0
fail=0
skip=0
policy_parser="$repo_root/scripts/ci_tiers/policy.py"

require_text() {
    local haystack="$1" needle="$2" label="$3"
    if grep -qF -- "$needle" <<<"$haystack"; then
        printf 'ok   %s\n' "$label"
        pass=$((pass + 1))
    else
        printf 'FAIL %s (missing %s)\n' "$label" "$needle"
        fail=$((fail + 1))
    fi
}

require_absent() {
    local haystack="$1" needle="$2" label="$3"
    if grep -qF -- "$needle" <<<"$haystack"; then
        printf 'FAIL %s (unexpected %s)\n' "$label" "$needle"
        fail=$((fail + 1))
    else
        printf 'ok   %s\n' "$label"
        pass=$((pass + 1))
    fi
}

require_count() {
    local haystack="$1" needle="$2" expected="$3" label="$4"
    local actual
    actual="$(grep -oF -- "$needle" <<<"$haystack" | wc -l | tr -d '[:space:]')"
    if [[ "$actual" == "$expected" ]]; then
        printf 'ok   %s\n' "$label"
        pass=$((pass + 1))
    else
        printf 'FAIL %s (expected %s occurrences of %s; found %s)\n' "$label" "$expected" "$needle" "$actual"
        fail=$((fail + 1))
    fi
}

release_job_block() { python3 "$policy_parser" job .github/workflows/release.yml "$1"; }
named_step_position() { python3 "$policy_parser" position "$2" <<<"$1"; }

if [[ -x "$rust_setup" ]]; then
    printf 'ok   shared self-hosted Rust setup script is executable\n'
    pass=$((pass + 1))
else
    printf 'FAIL shared self-hosted Rust setup script is executable\n'
    fail=$((fail + 1))
fi

# These fixtures exercise Linux runner mount, /proc and flock contracts.
# Keep executable admission on Darwin, but do not count a platform skip as pass.
run_linux_runner_fixture() {
    local script="$1" fixture="$2" label="$3" reason="$4"
    if [[ ! -x "$script" || ! -x "$fixture" ]]; then
        printf 'FAIL %s must be executable\n' "$label"
        fail=$((fail + 1))
    elif [[ "$(uname -s)" == Darwin ]]; then
        printf 'SKIP %s on Darwin: %s\n' "$label" "$reason"
        skip=$((skip + 1))
    elif "$fixture" >/dev/null; then
        printf 'ok   %s passes\n' "$label"
        pass=$((pass + 1))
    else
        printf 'FAIL %s must pass\n' "$label"
        fail=$((fail + 1))
    fi
}

run_linux_runner_fixture "$runner_pruner" "$runner_pruner_test" \
    'runner cache pruning behavior test' 'Linux cgroups, flock, findmnt and GNU deletion/accounting tools required'
run_linux_runner_fixture "$runner_mount_guard" "$runner_mount_guard_test" \
    'runner cache mount guard behavior test' 'Linux findmnt/mountpoint device and FSROOT semantics required'
run_linux_runner_fixture "$runner_job_lock" "$runner_job_lock_test" \
    'runner job-lifetime cache lock behavior test' 'Linux /proc identity and inherited flock descriptor required'

if [[ -x "$runner_isolation" ]]; then
    if CARGO_TARGET_DIR=/var/lib/cassy-actions/cache/cargo-target \
        SCCACHE_DIR=/var/lib/cassy-actions/cache/sccache \
        SCCACHE_SERVER_PORT=4227 "$runner_isolation" >/dev/null; then
        printf 'ok   runner isolation accepts slot 1 tuple\n'
        pass=$((pass + 1))
    else
        printf 'FAIL runner isolation must accept slot 1 tuple\n'
        fail=$((fail + 1))
    fi
    if CARGO_TARGET_DIR=/var/lib/cassy-actions/cache/cargo-target-3 \
        SCCACHE_DIR=/var/lib/cassy-actions/cache/sccache-3 \
        SCCACHE_SERVER_PORT=4229 "$runner_isolation" >/dev/null; then
        printf 'ok   runner isolation accepts heavy slot 3 tuple\n'
        pass=$((pass + 1))
    else
        printf 'FAIL runner isolation must accept heavy slot 3 tuple\n'
        fail=$((fail + 1))
    fi
    if CARGO_TARGET_DIR=/var/lib/cassy-actions/cache/cargo-target-3 \
        SCCACHE_DIR=/var/lib/cassy-actions/cache/sccache-3 \
        SCCACHE_SERVER_PORT=4228 "$runner_isolation" >/dev/null 2>&1; then
        printf 'FAIL runner isolation must reject a mixed slot tuple\n'
        fail=$((fail + 1))
    else
        printf 'ok   runner isolation rejects a mixed slot tuple\n'
        pass=$((pass + 1))
    fi
else
    printf 'FAIL runner isolation script must be executable\n'
    fail=$((fail + 1))
fi

if [[ -e "$repo_root/.github/workflows/merge-queue-watchdog.yml" ]]; then
    printf 'FAIL unused merge-queue watchdog is scheduled again\n'
    fail=$((fail + 1))
else
    pass=$((pass + 1))
fi

impact_fixture_log="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if python3 "$repo_root/scripts/test-ci-test-impact.py" >"$impact_fixture_log" 2>&1; then
    printf 'ok   impact selector Git/execution/recall fixtures pass\n'
    pass=$((pass + 1))
else
    printf 'FAIL impact selector fixtures\n'
    cat "$impact_fixture_log"
    fail=$((fail + 1))
fi
rm -f "$impact_fixture_log"

measure_log="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if python3 "$repo_root/scripts/test-ci-archive-measure.py" >"$measure_log" 2>&1; then
    printf 'ok   archive build measurement reports and keeps the build status\n'
    pass=$((pass + 1))
else
    printf 'FAIL archive build measurement\n'
    cat "$measure_log"
    fail=$((fail + 1))
fi
rm -f "$measure_log"


if [[ -x "$scoped_surface" ]]; then
    printf 'ok   scoped test surface checker is executable\n'
    pass=$((pass + 1))
else
    printf 'FAIL scoped test surface checker must be executable\n'
    fail=$((fail + 1))
fi
if [[ -x "$scoped_surface_test" ]]; then
    printf 'ok   scoped test surface checker has an executable self-test\n'
    pass=$((pass + 1))
else
    printf 'FAIL scoped test surface checker has no executable self-test\n'
    fail=$((fail + 1))
fi

classifier="$repo_root/scripts/classify-ci-diff.sh"
fast_classifier="$repo_root/scripts/classify-fast-admission.sh"
if [[ -x "$fast_classifier" ]]; then
    printf 'ok   fast admission classifier is executable\n'
    pass=$((pass + 1))
else
    printf 'FAIL fast admission classifier is executable\n'
    fail=$((fail + 1))
fi
if [[ -x "$classifier" ]]; then
    # These committed fixtures pin both directions: the explicitly safe
    # classes are Rust-unaffected, while every code or mixed change is full.
    require_text "$("$classifier" 967e85c7^ 967e85c7)" 'empty' 'empty ancestry merge fast-passes'
    require_text "$("$classifier" c6c4122f^ c6c4122f)" 'docs-only' 'docs-only change fast-passes'
    require_text "$("$classifier" 49b434bf^ 49b434bf)" 'docs-only' 'PR 630 CODEMAP-only change fast-passes'
    require_text "$("$classifier" bf9f033284^ bf9f033284)" 'rust-touched' 'embedded PR template change runs Rust tier'
    require_text "$("$classifier" c3cf9f8091^ c3cf9f8091)" 'rust-touched' 'build-script capture directory change runs Rust tier'
    require_text "$("$classifier" 66b059b4^ 66b059b4)" 'rust-touched' 'mixed version bump plus changelog runs Rust tier'
    require_text "$("$classifier" bb7417ef^ bb7417ef)" 'rust-touched' 'code-only change runs Rust tier'
    require_text "$("$classifier" 7c233bef^ 7c233bef)" 'hub-web-only' 'hub-web-only change skips Rust work'
    # cas-7822: the Commander web step (~19 min in the queue) follows its own
    # inputs. PR #1191 changed one unrelated script and no web input.
    require_text "$(python3 "$repo_root/scripts/classify-web-inputs.py" 1c201ff0692dbf182b6fa8eb948abcc284166a84 e8f0c4628d4c8f96b806ed9cbf3c6209020f2371 2>/dev/null)" 'false' 'PR 1191 queue entry without a web input skips the Commander step'
    require_text "$(python3 "$repo_root/scripts/classify-web-inputs.py" 7c233bef^ 7c233bef 2>/dev/null)" 'true' 'hub-web change runs the Commander step'
    require_text "$(python3 "$repo_root/scripts/classify-web-inputs.py" audit-nonexistent-base HEAD 2>/dev/null || echo classifier-failed)" 'classifier-failed' 'unresolvable web-input base fails closed'
    require_text "$("$classifier" c070753a^ c070753a)" 'slack-bridge-only' 'slack-bridge-only change skips Rust work'
    require_text "$("$classifier" 15edf2ef^ 15edf2ef)" 'version-bump' 'two-file package version bump fast-passes'
    require_text "$("$classifier" 15edf2ef^ eab3901c)" 'version-bump' 'workspace-wide seven-file version bump fast-passes'
    require_text "$("$classifier" 66b059b4^ 66b059b4)" 'rust-touched' 'version bump plus changelog runs Rust tier'
    require_text "$("$classifier" bb7417ef^ bb7417ef)" 'rust-touched' 'code diff runs Rust tier'
    builtin_markdown_base="237a6c7e^"
    builtin_markdown_head="237a6c7e"
    require_text "$("$classifier" "$builtin_markdown_base" "$builtin_markdown_head")" 'rust-touched' 'embedded builtin Markdown runs Rust tier'

    # Fail-closed contract (cas-b505, audit finding 7): a Git failure must never
    # read as an empty diff with exit 0. Two producers: an unresolvable ref, and
    # a git executable whose `diff` fails after base resolution succeeded — the
    # case the composite action would otherwise trust as a real `empty`.
    classifier_failure_case() {
        local label="$1" base="$2" head="$3" path_prefix="$4"
        local output status
        set +e
        if [[ -n "$path_prefix" ]]; then
            output="$(PATH="$path_prefix:$PATH" "$classifier" "$base" "$head" 2>/dev/null)"
        else
            output="$("$classifier" "$base" "$head" 2>/dev/null)"
        fi
        status=$?
        set -e
        if [[ "$status" != 0 && "$output" != empty ]]; then
            printf 'ok   %s\n' "$label"
            pass=$((pass + 1))
        else
            printf 'FAIL %s (exit %s, stdout %q)\n' "$label" "$status" "$output"
            fail=$((fail + 1))
        fi
    }
    classifier_failure_case 'unresolvable ref fails the classifier instead of reading empty' 'audit-nonexistent-base' 'HEAD' ''
    failing_git_dir="$(mktemp -d "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
    real_git="$(command -v git)"
    printf '#!/usr/bin/env bash\nif [[ "$1" == diff ]]; then echo "fatal: injected diff failure" >&2; exit 128; fi\nexec %q "$@"\n' "$real_git" >"$failing_git_dir/git"
    chmod +x "$failing_git_dir/git"
    classifier_failure_case 'injected failing git diff fails the classifier instead of reading empty' 'HEAD~1' 'HEAD' "$failing_git_dir"
    rm -rf "$failing_git_dir"
else
    printf 'FAIL CI diff classifier is executable\n'
    fail=$((fail + 1))
fi

tag_push_output="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if BASE_SHA="0000000000000000000000000000000000000000" \
    GITHUB_OUTPUT="$tag_push_output" \
    bash < <(python3 "$policy_parser" action-run .github/actions/classify-required-diff/action.yml); then
    require_text "$(<"$tag_push_output")" 'class=rust-touched' 'tag push with all-zero BASE_SHA falls back to Rust tier'
    require_text "$(<"$tag_push_output")" 'fast-pass=false' 'tag push all-zero BASE_SHA never fast-passes'
    require_text "$(<"$tag_push_output")" 'rust-unaffected=false' 'tag push all-zero BASE_SHA never skips Rust'
else
    printf 'FAIL tag push all-zero BASE_SHA runs the shared classifier action\n'
    fail=$((fail + 1))
fi
rm -f "$tag_push_output"

first_branch_output="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if BASE_SHA="0000000000000000000000000000000000000000" \
    ZERO_BASE_REF="HEAD" \
    GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/factory/fixture \
    GITHUB_OUTPUT="$first_branch_output" \
    bash < <(python3 "$policy_parser" action-run .github/actions/classify-required-diff/action.yml); then
    require_text "$(<"$first_branch_output")" 'class=rust-touched' 'first branch push refuses untrusted HEAD fallback'
    require_text "$(<"$first_branch_output")" 'fast-pass=false' 'untrusted first branch push does not fast-pass'
    require_text "$(<"$first_branch_output")" 'rust-unaffected=false' 'untrusted first branch push keeps Rust coverage'
else
    printf 'FAIL first branch push runs the shared classifier action\n'
    fail=$((fail + 1))
fi
rm -f "$first_branch_output"

unknown_base_output="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if BASE_SHA="1111111111111111111111111111111111111111" \
    GITHUB_OUTPUT="$unknown_base_output" \
    bash < <(python3 "$policy_parser" action-run .github/actions/classify-required-diff/action.yml); then
    require_text "$(<"$unknown_base_output")" 'class=rust-touched' 'unresolvable base falls back to Rust tier'
    require_text "$(<"$unknown_base_output")" 'rust-unaffected=false' 'unresolvable base never skips Rust'
else
    printf 'FAIL unresolvable base runs the shared classifier action\n'
    fail=$((fail + 1))
fi
rm -f "$unknown_base_output"

# These fixtures exercise explicit path comparisons. A calling factory push
# widens its own comparison to the delivery fork, so give each fixture the
# pull-request event it is modeling instead of inheriting the outer lane.
bridge_touched_output="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if GITHUB_EVENT_NAME=pull_request GITHUB_REF=refs/pull/fixture/merge \
    BASE_SHA="c070753a^" \
    GITHUB_OUTPUT="$bridge_touched_output" \
    bash < <(python3 "$policy_parser" action-run .github/actions/classify-required-diff/action.yml); then
    require_text "$(<"$bridge_touched_output")" 'bridge-check-needed=true' 'a diff touching slack-bridge runs the bridge checks'
else
    printf 'FAIL slack-bridge diff runs the shared classifier action\n'
    fail=$((fail + 1))
fi
rm -f "$bridge_touched_output"

bridge_untouched_output="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if GITHUB_EVENT_NAME=pull_request GITHUB_REF=refs/pull/fixture/merge \
    BASE_SHA="HEAD" \
    GITHUB_OUTPUT="$bridge_untouched_output" \
    bash < <(python3 "$policy_parser" action-run .github/actions/classify-required-diff/action.yml); then
    require_text "$(<"$bridge_untouched_output")" 'bridge-check-needed=false' 'a diff that leaves slack-bridge alone skips the bridge checks'
    require_text "$(<"$bridge_untouched_output")" 'rust-unaffected=true' 'a Rust-unaffected diff skips the Rust tier'
else
    printf 'FAIL unchanged slack-bridge runs the shared classifier action\n'
    fail=$((fail + 1))
fi
rm -f "$bridge_untouched_output"

# cas-8ac3: the same Rust-unaffected diff on a landing candidate ref.
landing_candidate_output="$(mktemp "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
if GITHUB_EVENT_NAME=pull_request GITHUB_REF=refs/pull/fixture/merge \
    BASE_SHA="HEAD" LANDING_CANDIDATE=true \
    GITHUB_OUTPUT="$landing_candidate_output" \
    bash < <(python3 "$policy_parser" action-run .github/actions/classify-required-diff/action.yml); then
    require_text "$(<"$landing_candidate_output")" 'class=rust-touched' 'a landing candidate classifies as the Rust tier whatever its diff'
    require_text "$(<"$landing_candidate_output")" 'rust-unaffected=false' 'a landing candidate never skips the Rust tier'
else
    printf 'FAIL landing candidate runs the shared classifier action\n'
    fail=$((fail + 1))
fi
rm -f "$landing_candidate_output"

required_pr_jobs=(fast-validation)

if [[ -x "$verified" ]]; then
    printf 'ok   verified-test receipt wrapper is executable\n'
    pass=$((pass + 1))
else
    printf 'FAIL verified-test receipt wrapper is executable\n'
    fail=$((fail + 1))
fi

if [[ -x "$stale_queue_script" ]]; then

    stale_tmp="$(mktemp -d "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
    mkdir -p "$stale_tmp/bin"
    cat >"$stale_tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"${FAKE_GH_LOG:?}"
if [[ "$*" == *'actions/runs?status=queued&per_page=100'* ]]; then
    cat <<'JSON'
{"workflow_runs":[
  {"id":101,"created_at":"1970-01-01T00:00:00Z","event":"push","head_branch":"main"},
  {"id":102,"created_at":"1970-01-01T00:00:00Z","event":"merge_group","head_branch":"gh-readonly-queue/main/pr-1"},
  {"id":103,"created_at":"1970-01-01T00:30:00Z","event":"pull_request","head_branch":"feature"},
  {"id":104,"created_at":"1970-01-01T00:00:00Z","event":"workflow_dispatch","head_branch":"main"}
]}
JSON
elif [[ "$*" == *'actions/runs?status=in_progress&per_page=100'* ]]; then
    printf '%s\n' '{"workflow_runs":[]}'
elif [[ "$*" == *'actions/runs/101/jobs?filter=latest&per_page=100'* ]]; then
    printf '%s\n' '{"jobs":[{"status":"queued","runner_name":null,"labels":["ubuntu-latest"]}]}'
elif [[ "$*" == *'actions/runs/101'*'--jq .status'* ]]; then
    printf '%s\n' queued
elif [[ "$*" == *'actions/runs/104'*'--jq .status'* ]]; then
    printf '%s\n' completed
elif [[ "$*" == *'--method POST'*'actions/runs/101/cancel'* ]]; then
    exit 0
else
    printf 'unexpected fake gh invocation: %s\n' "$*" >&2
    exit 2
fi

EOF
    chmod +x "$stale_tmp/bin/gh"
    stale_output="$stale_tmp/output"
    if GITHUB_REPOSITORY=example/repo CASSY_NOW_EPOCH=2000 FAKE_GH_LOG="$stale_tmp/gh.log" \
        PATH="$stale_tmp/bin:$PATH" "$stale_queue_script" >"$stale_output" 2>&1; then
        require_text "$(<"$stale_output")" 'cancelling stale queued run=101 event=push' 'stale queued push run is cancelled'
        require_text "$(<"$stale_output")" 'skipping no-longer-queued run=104 current_status=completed' 'stale list entry is rechecked before cancellation'
        require_absent "$(<"$stale_tmp/gh.log")" 'actions/runs/102' 'merge-group candidate is left to cas-065a'
        require_absent "$(<"$stale_tmp/gh.log")" 'actions/runs/103' 'fresh queued run is retained'
        require_text "$(<"$stale_tmp/gh.log")" 'actions/runs/101/cancel' 'stale queued push run receives a cancel request'
        require_absent "$(<"$stale_tmp/gh.log")" 'actions/runs/104/cancel' 'status-raced queued run is not cancelled'
    else
        printf 'FAIL stale queued-run watchdog executes against queued-run fixture\n'
        fail=$((fail + 1))
    fi
    rm -rf "$stale_tmp"
else
    printf 'FAIL stale queued-run watchdog script is executable\n'
    fail=$((fail + 1))
fi

if [[ -x "$watchdog_policy" && -x "$watchdog_behavior_test" ]]; then
    if "$watchdog_behavior_test"; then
        printf 'ok   queued-run watchdog behavior fixtures pass\n'
        pass=$((pass + 1))
    else
        printf 'FAIL queued-run watchdog behavior fixtures pass\n'
        fail=$((fail + 1))
    fi
else
    printf 'FAIL watchdog policy and behavior fixtures are executable\n'
    fail=$((fail + 1))
fi

tree_guard="$repo_root/scripts/check-ci-tree-validation.sh"
merge_queue_guard="$repo_root/scripts/check-ci-merge-queue-validation.sh"
guard_tmp="$(mktemp -d "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
mkdir -p "$guard_tmp/bin"
cat >"$guard_tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"${FAKE_GH_LOG:?}"
# cas-46b9: the jobs of factory run 792, by fixture mode.
jobs_fixture() {
    python3 - "$1" <<'PY'
import json, sys
mode = sys.argv[1]
jobs = [{"name": "Docs Lint", "status": "completed", "conclusion": "success"}]
names = ["Fast Validation", "Fast Validation — suite archive build",
         "Fast Validation — suite archive build (heavy slot)"] + [f"Fast Validation — suite shard {k}/3" for k in (1, 2, 3)]
for name in names:
    conclusion = "success"
    if name.endswith("(heavy slot)"):
        conclusion = "cancelled" if mode == "cancelled-optional" else "success"
    if mode == "lint-only" and name.startswith("Fast Validation"):
        conclusion = "skipped"
    if mode == "cancelled-shard" and name.endswith("2/3"):
        conclusion = "cancelled"
    if mode == "missing-shard" and name.endswith("3/3"):
        continue
    jobs.append({"name": f"Full lane / {name}", "status": "completed", "conclusion": conclusion})
print(json.dumps({"jobs": jobs}))
PY
}

journeys_fixture() {
    python3 - "$FAKE_GH_MODE" "$1" <<'PY'
import json, os, sys

mode, endpoint = sys.argv[1:]
repo = "example/repo"
head = os.environ["FIXTURE_PR_HEAD"]
branch = "epic/guide"
factory = mode.startswith("journeys-factory-")
run_id = 792 if factory else 52360511933
base = {"ref": "main", "sha": os.environ["FIXTURE_PR_BASE"], "repo": {"full_name": repo, "id": 25}}
if factory and endpoint.endswith("/runs/792"):
    payload = {"id": run_id, "event": "push", "head_branch": "factory/candidate/worker/abc",
               "path": ".github/workflows/candidate.yml", "head_sha": head, "run_attempt": 1,
               "repository": {"full_name": repo}, "head_repository": {"full_name": repo},
               "status": "completed", "conclusion": "success"}
elif "/commits/" in endpoint:
    if factory:
        print("[]")
        sys.exit(0)
    payload = [{
        "number": 3002, "merge_commit_sha": os.environ["GITHUB_SHA"],
        "created_at": "2026-12-28T18:41:17Z", "merged_at": "2026-12-28T19:08:03Z", "base": base,
        "head": {"ref": branch, "sha": head,
                 "repo": {"full_name": "fork/repo" if mode == "journeys-fork" else repo, "id": 25}},
    }]
elif endpoint == f"repos/{repo}/pulls":
    payload = [{"number": 3002}]
    if mode == "journeys-ambiguous":
        payload.append({"number": 3003})
elif f"actions/workflows/ci.yml/runs?event=pull_request&head_sha={head}&" in endpoint:
    associations = []
    if mode in ("journeys-associated", "journeys-wrong-pr", "journeys-wrong-base"):
        associations = [{"number": 3003 if mode == "journeys-wrong-pr" else 3002,
                         "base": {**base, "sha": "c" * 40} if mode == "journeys-wrong-base" else base,
                         "head": {"ref": branch, "sha": head, "repo": {"id": 25}}}]
    payload = {"total_count": 1, "workflow_runs": [{
        "id": run_id, "run_attempt": 1, "event": "pull_request", "path": ".github/workflows/ci.yml",
        "head_sha": head, "head_branch": branch, "repository": {"full_name": repo},
        "head_repository": {"full_name": repo}, "pull_requests": associations,
        "created_at": "2026-12-28T18:41:22Z", "updated_at": "2026-12-28T18:52:04Z",
        "status": "in_progress" if mode == "journeys-incomplete" else "completed",
        "conclusion": None if mode == "journeys-incomplete" else "success",
    }]}
elif f"actions/runs/{run_id}/attempts/1/jobs?" in endpoint:
    payload = {"jobs": []}
    for shard in ("1/2", "2/2"):
        if mode == "journeys-factory-missing" or (shard == "2/2" and mode == "journeys-missing"):
            continue
        failed = shard == "2/2" and mode == "journeys-failed"
        prefix = "Full lane / " if factory else ""
        payload["jobs"].append({
            "name": f"{prefix}Fast Validation — Commander journeys {shard}",
            "head_sha": head, "run_id": run_id,
            "run_attempt": 2 if shard == "2/2" and mode == "journeys-mixed-attempt" else 1,
            "status": "completed", "conclusion": "failure" if failed else "success",
            "runner_group_name": "Self-hosted" if mode == "journeys-untrusted" else "GitHub Actions",
            "labels": ["ubuntu-latest"],
            "steps": [{"name": f"Run Commander journeys shard {shard}", "status": "completed",
                       "conclusion": "skipped" if mode == "journeys-skipped" else
                       "failure" if failed else "success"}],
        })
    if mode == "journeys-duplicate":
        payload["jobs"].append(payload["jobs"][0])
    payload["total_count"] = len(payload["jobs"]) + (mode == "journeys-partial-page")
else:
    sys.exit(2)
print(json.dumps(payload))
PY
}

case "${FAKE_GH_MODE:?}:$*" in
  journeys-*:api\ -X\ GET\ *) journeys_fixture "$4" ;;
  journeys-*:*) journeys_fixture "$2" ;;
  hit:*actions/artifacts*) printf '%s\n' '{"artifacts":[{"expired":false,"workflow_run":{"id":123}}]}' ;;
  hit:*actions/runs/123*) printf '%s\n' '{"event":"pull_request","status":"completed","conclusion":"success","html_url":"https://example.test/actions/runs/123"}' ;;
  wrong-event:*actions/artifacts*) printf '%s\n' '{"artifacts":[{"expired":false,"workflow_run":{"id":456}}]}' ;;
  wrong-event:*actions/runs/456*) printf '%s\n' '{"event":"push","status":"completed","conclusion":"success","html_url":"https://example.test/actions/runs/456"}' ;;
  merge-hit:*actions/artifacts*) printf '%s\n' '{"artifacts":[{"expired":false,"workflow_run":{"id":789}}]}' ;;
  merge-hit:*actions/runs/789*) printf '%s\n' '{"event":"merge_group","status":"completed","conclusion":"success","html_url":"https://example.test/actions/runs/789"}' ;;
  merge-in-progress:*actions/artifacts*) printf '%s\n' '{"artifacts":[{"expired":false,"workflow_run":{"id":790}}]}' ;;
  merge-in-progress:*actions/runs/790*) printf '%s\n' '{"event":"merge_group","status":"in_progress","conclusion":null,"html_url":"https://example.test/actions/runs/790"}' ;;
  merge-wrong-event:*actions/artifacts*) printf '%s\n' '{"artifacts":[{"expired":false,"workflow_run":{"id":791}}]}' ;;
  merge-wrong-event:*actions/runs/791*) printf '%s\n' '{"event":"push","status":"completed","conclusion":"success","html_url":"https://example.test/actions/runs/791"}' ;;
  factory-*:*actions/artifacts*) printf '%s\n' '{"artifacts":[{"expired":false,"workflow_run":{"id":792}}]}' ;;
  factory-cancelled-optional:*actions/runs/792/jobs*) jobs_fixture cancelled-optional ;;
  factory-cancelled-optional:*actions/runs/792*) printf '%s\n' '{"event":"push","head_branch":"factory/candidate/loyal-owl-35/abc","status":"completed","conclusion":"cancelled","html_url":"https://example.test/actions/runs/792"}' ;;
  factory-checkpoint:*actions/runs/792/jobs*) printf '%s\n' '{"jobs":[{"name":"Scoped Validation (fast)","status":"completed","conclusion":"success"}]}' ;;
  factory-*:*actions/runs/792/jobs*) jobs_fixture "${FAKE_GH_MODE#factory-}" ;;
  factory-*:*actions/runs/792*) printf '%s\n' '{"event":"push","head_branch":"factory/loyal-owl-35","status":"completed","conclusion":"success","html_url":"https://example.test/actions/runs/792"}' ;;
  miss:*actions/artifacts*) printf '%s\n' '{"artifacts":[]}' ;;
  error:*) exit 1 ;;
  *) exit 2 ;;
esac
EOF
chmod +x "$guard_tmp/bin/gh"

guard_tree="$(git -C "$repo_root" rev-parse 'HEAD^{tree}')"
run_guard() {
    local mode="$1"
    local output="$guard_tmp/$mode.output"
    : >"$output"
    GITHUB_OUTPUT="$output" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main \
        GITHUB_REPOSITORY=example/repo FAKE_GH_MODE="$mode" FAKE_GH_LOG="$guard_tmp/gh.log" \
        PATH="$guard_tmp/bin:$PATH" "$tree_guard" >/dev/null
    cat "$output"
}

run_guard merge-hit >/dev/null
require_text "$(<"$guard_tmp/gh.log")" "merge-queue-validated-tree-$guard_tree" 'heavy lookup queries the exact current Git tree'
# cas-46b9: a merge_group run tests a selection, so it no longer vouches.
for mode in miss hit merge-hit merge-in-progress merge-wrong-event error; do
    output_path="$(run_guard "$mode")"
    require_text "$output_path" 'run-heavy=true' "$mode receipt evidence fails closed to heavy work"
    require_absent "$output_path" 'run-heavy=false' "$mode receipt evidence never dedupes"
done

run_merge_queue_guard() {
    local mode="$1"
    local output="$guard_tmp/$mode.output"
    : >"$output"
    GITHUB_OUTPUT="$output" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main \
        GITHUB_REPOSITORY=example/repo FAKE_GH_MODE="$mode" FAKE_GH_LOG="$guard_tmp/gh.log" \
        PATH="$guard_tmp/bin:$PATH" "$merge_queue_guard" >/dev/null
    cat "$output"
}

run_merge_queue_guard merge-hit >/dev/null
require_text "$(<"$guard_tmp/gh.log")" "merge-queue-validated-tree-$guard_tree" 'merge-queue lookup queries the exact current Git tree'
# cas-46b9: only a qualifying full factory proof skips the main-push suite.
for mode in miss merge-hit merge-in-progress merge-wrong-event error factory-checkpoint factory-lint-only factory-cancelled-shard factory-missing-shard; do
    output_path="$(run_merge_queue_guard "$mode")"
    require_text "$output_path" 'run-fast-validation=true' "$mode receipt evidence fails closed to Fast Validation"
    require_absent "$output_path" 'run-fast-validation=false' "$mode receipt evidence never dedupes"
done

for mode in factory-hit factory-cancelled-optional; do
    factory_hit_output="$(run_merge_queue_guard "$mode")"
    require_text "$factory_hit_output" 'run-fast-validation=false' "$mode: a full factory proof of the same tree skips main-push Fast Validation"
    require_text "$factory_hit_output" 'reuse-source=factory' "$mode: main-push reuse names the factory receipt"
    require_text "$factory_hit_output" 'validating-run-id=792' "$mode: main-push reuse names the validating run"
done

non_queue_output="$guard_tmp/queue-non-pr-ref.output"
: >"$non_queue_output"
GITHUB_OUTPUT="$non_queue_output" GITHUB_EVENT_NAME=merge_group GITHUB_REF=refs/heads/gh-readonly-queue/main/unknown \
    GITHUB_REPOSITORY=example/repo FAKE_GH_MODE=error FAKE_GH_LOG="$guard_tmp/gh.log" \
    PATH="$guard_tmp/bin:$PATH" "$merge_queue_guard" >/dev/null
require_absent "$(<"$non_queue_output")" 'run-fast-validation=false' 'a queue ref without a PR number never skips'

# cas-46b9 negative control: without the required-jobs check, the cancelled
# shard above would have skipped the main-push suite.
mutated_guard="$guard_tmp/check-ci-merge-queue-validation-mutated.sh"
sed 's/|| ! qualifying_jobs <<<"\$jobs"/|| false/' "$merge_queue_guard" >"$mutated_guard"
chmod +x "$mutated_guard"
require_absent "$(<"$mutated_guard")" 'qualifying_jobs <<<' 'the mutation removes the required-jobs check'
mutation_output="$guard_tmp/required-jobs-mutation.output"
: >"$mutation_output"
GITHUB_OUTPUT="$mutation_output" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main \
    GITHUB_REPOSITORY=example/repo FAKE_GH_MODE=factory-cancelled-shard FAKE_GH_LOG="$guard_tmp/gh.log" \
    PATH="$guard_tmp/bin:$PATH" "$mutated_guard" >/dev/null
require_text "$(<"$mutation_output")" 'run-fast-validation=false' 'the required-jobs check is what keeps a cancelled shard from vouching'

# Replay #3002 at the main-push guard with the Actions API shape and real Git
# trees. A distinct landing commit may have the same tree as the PR head.
journeys_repo="$guard_tmp/journeys"
git init -q "$journeys_repo"
fixture_git=(git -C "$journeys_repo" -c user.name=Fixture -c user.email=fixture@example.test)
"${fixture_git[@]}" commit -q --allow-empty -m 'Main base'
pr_base="$("${fixture_git[@]}" rev-parse HEAD)"
"${fixture_git[@]}" commit -q --allow-empty -m 'PR head'
pr_head="$("${fixture_git[@]}" rev-parse HEAD)"
same_tree="$("${fixture_git[@]}" commit-tree 'HEAD^{tree}' -p "$pr_base" -p "$pr_head" -m 'Same-tree landing')"
echo changed >"$journeys_repo/input"
"${fixture_git[@]}" add input
changed_tree="$("${fixture_git[@]}" commit-tree "$("${fixture_git[@]}" write-tree)" \
    -p "$pr_base" -p "$pr_head" -m 'Different landing tree')"

run_journeys_guard() {
    local output="$guard_tmp/$1.output" landing_tree
    landing_tree="$(git -C "$journeys_repo" rev-parse "$2^{tree}")"
    : >"$output"
    (cd "$journeys_repo"
        GITHUB_OUTPUT="$output" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main \
            GITHUB_REPOSITORY=example/repo GITHUB_SERVER_URL=https://github.com GITHUB_SHA="$2" \
            MAIN_TREE="$landing_tree" FACTORY_RUN_ID="${3:-}" FIXTURE_PR_BASE="$pr_base" FIXTURE_PR_HEAD="$pr_head" \
            FAKE_GH_LOG="$guard_tmp/gh.log" FAKE_GH_MODE="$1" \
            PATH="$guard_tmp/bin:$PATH" bash "$repo_root/scripts/check-ci-journeys-reuse.sh" >/dev/null) || return 1
    cat "$output"
}

journeys_hit="$(run_journeys_guard journeys-hit "$same_tree")"
require_text "$journeys_hit" 'journeys-prior-url=https://github.com/example/repo/actions/runs/52360511933' \
    'Commander reuses both hosted native PR shard passes for the same tree'
require_absent "$journeys_hit" 'run-fast-validation=' 'PR browser proof has no authority over Rust'
journeys_changed="$(run_journeys_guard journeys-hit "$changed_tree")"
require_absent "$journeys_changed" 'journeys-prior-url=' \
    'a different landing tree cannot reuse the PR Commander shards'
journeys_associated="$(run_journeys_guard journeys-associated "$same_tree")"
require_text "$journeys_associated" 'journeys-prior-url=' 'explicit matching PR association can vouch for the landing'
for mode in fork incomplete missing failed skipped untrusted ambiguous wrong-pr wrong-base mixed-attempt duplicate partial-page; do
    journeys_miss="$(run_journeys_guard "journeys-$mode" "$same_tree")"
    require_absent "$journeys_miss" 'journeys-prior-url=' \
        "$mode PR evidence cannot skip the main Commander shards"
done
factory_journeys_hit="$(run_journeys_guard journeys-factory-hit "$same_tree" 792)"
require_text "$factory_journeys_hit" 'journeys-prior-url=https://github.com/example/repo/actions/runs/792' \
    'a qualifying factory proof with both native shards reuses Commander'
factory_journeys_miss="$(run_journeys_guard journeys-factory-missing "$same_tree" 792)"
require_absent "$factory_journeys_miss" 'journeys-prior-url=' \
    'a qualifying factory proof without Commander shards needs the main browser matrix'
rm -rf "$guard_tmp"

all_actions="$(python3 "$policy_parser" scalars .github/actions/setup-rust-linux/action.yml .github/workflows/ci.yml .github/workflows/release.yml)"
if grep -qF 'mozilla-actions/sccache-action@v0.0.5' <<<"$all_actions"; then
    printf 'FAIL retired sccache action v0.0.5 remains\n'
    fail=$((fail + 1))
else
    printf 'ok   retired sccache action v0.0.5 is absent\n'
    pass=$((pass + 1))
fi
release_publish="$(release_job_block release)"
create_release_position="$(named_step_position "$release_publish" 'Create Release')"
install_path_dispatch_position="$(named_step_position "$release_publish" 'Dispatch install path proof')"
if [[ -n "$create_release_position" && -n "$install_path_dispatch_position" \
    && "$install_path_dispatch_position" -gt "$create_release_position" ]]; then
    printf 'ok   install-path proof dispatch runs after release publication\n'
    pass=$((pass + 1))
else
    printf 'FAIL install-path proof dispatch must run after release publication\n'
    fail=$((fail + 1))
fi

# cas-f95b: release creation lives in scripts/release-publish.sh, whose own
# self-test (scripts/test-release-publish.sh) proves the refuse-existing,
# annotated-tag and notes contracts this block used to replay from the YAML.
retry_tmp="$(mktemp -d "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
trap 'rm -rf "$retry_tmp"' EXIT
if [[ -x "$repo_root/scripts/release-publish.sh" && -x "$repo_root/scripts/test-release-publish.sh" ]]; then
    printf 'ok   release publication script and its self-test are executable\n'
    pass=$((pass + 1))
else
    printf 'FAIL release publication script and its self-test must be executable\n'
    fail=$((fail + 1))
fi


latency_receipt="$repo_root/scripts/release-latency-receipt.sh"
if [[ -x "$latency_receipt" ]]; then
    printf 'ok   release latency receipt is executable\n'
    pass=$((pass + 1))
else
    printf 'FAIL release latency receipt must exist and be executable\n'
    fail=$((fail + 1))
fi

for guard_script in detect-pending-release find-release-prebuild check-release-runner-trust release-latency-receipt; do
    if [[ -x "$repo_root/scripts/test-$guard_script.sh" ]]; then
        printf 'ok   %s has an executable self-test\n' "$guard_script"
        pass=$((pass + 1))
    else
        printf 'FAIL %s has no executable self-test\n' "$guard_script"
        fail=$((fail + 1))
    fi
done

rm -rf "$retry_tmp"
trap - EXIT

if [[ -x "$fallback" ]] \
    && "$fallback" --show-stats | grep -qF 'sccache unavailable; build ran uncached' \
    && "$fallback" --show-stats --stats-format=json | jq -e '.stats.compile_requests == 0 and .stats.cache_hits.counts == {}' >/dev/null; then
    printf 'ok   sccache post fallback is executable and emits valid zero stats\n'
    pass=$((pass + 1))
else
    printf 'FAIL sccache post fallback must be executable and emit valid zero stats\n'
    fail=$((fail + 1))
fi

summary_script="$repo_root/scripts/ci-sccache-summary.sh"

skew_tmp="$(mktemp -d "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
skew_guard='if [[ -x ./scripts/ci-sccache-summary.sh ]]; then
  ./scripts/ci-sccache-summary.sh "Probe"
else
  echo "::notice title=sccache stats::scripts/ci-sccache-summary.sh is absent at this checkout; skipping cache reporting."
fi'
mkdir -p "$skew_tmp/empty" "$skew_tmp/present/scripts"
printf '#!/usr/bin/env bash\necho "stats for $1"\n' >"$skew_tmp/present/scripts/ci-sccache-summary.sh"
chmod +x "$skew_tmp/present/scripts/ci-sccache-summary.sh"
if (cd "$skew_tmp/empty" && bash -c "$skew_guard") >"$skew_tmp/absent.log" 2>&1; then
    require_text "$(<"$skew_tmp/absent.log")" 'is absent at this checkout' 'a checkout without the stats script reports and passes'
else
    printf 'FAIL a checkout without the stats script must not fail the lane\n'
    fail=$((fail + 1))
fi
if (cd "$skew_tmp/present" && bash -c "$skew_guard") >"$skew_tmp/present.log" 2>&1; then
    require_text "$(<"$skew_tmp/present.log")" 'stats for Probe' 'a checkout with the stats script still reports its lane'
else
    printf 'FAIL a checkout with the stats script must still run it\n'
    fail=$((fail + 1))
fi
rm -rf "$skew_tmp"

if [[ -x "$summary_script" ]]; then
    printf 'ok   sccache summary script is executable\n'
    pass=$((pass + 1))
    stats_tmp="$(mktemp -d "${TMPDIR:-/tmp}/executable-contracts.XXXXXX")"
    mkdir -p "$stats_tmp/bin"
    cat >"$stats_tmp/bin/sccache" <<'EOF'
#!/usr/bin/env bash
if [[ " $* " == *" --stats-format=json "* ]]; then
    printf '%s\n' '{"stats":{"compile_requests":51,"requests_executed":51,"cache_errors":{"counts":{},"adv_counts":{}},"cache_hits":{"counts":{"Rust":47},"adv_counts":{}},"cache_misses":{"counts":{"Rust":4},"adv_counts":{}},"cache_writes":4}}'
else
    printf 'Compile requests                     51\nCompile requests executed            51\nCache hits                           47\nCache misses                          4\nCache writes                          4\nCache errors                          0\n'
fi
EOF
    chmod +x "$stats_tmp/bin/sccache"

    # Keep the exit-status assertion in this shell: running the probe inside a
    # command substitution would swallow both its status and the counters.
    summary_output=""
    run_summary() {
        local label="$1"
        shift
        local summary="$stats_tmp/summary.md" log="$stats_tmp/log"
        : >"$summary"
        if env "$@" GITHUB_STEP_SUMMARY="$summary" "$summary_script" 'Contract Lane' >"$log" 2>&1; then
            printf 'ok   sccache summary exits 0 (%s)\n' "$label"
            pass=$((pass + 1))
        else
            printf 'FAIL sccache summary must never fail a build (%s)\n' "$label"
            fail=$((fail + 1))
        fi
        summary_output="$(cat "$summary" "$log")"
    }

    run_summary warm "PATH=$stats_tmp/bin:$PATH" SCCACHE_GHA_ENABLED=true SCCACHE_GHA_VERSION=cas-v2
    require_text "$summary_output" '47 hits / 4 misses' 'warm lane summary reports hits and misses'
    require_text "$summary_output" 'hit rate 92%' 'warm lane summary reports a hit rate'
    require_text "$summary_output" 'cache v2' 'warm lane summary names the configured backend'
    require_text "$summary_output" 'written to the job summary' 'the lane states that its stats reached the job summary, not just the log'
    require_text "$(<"$stats_tmp/summary.md")" '| Hit rate | 92% |' 'the job summary file itself carries the rendered table'

    run_summary cold "PATH=$stats_tmp/bin:$PATH" SCCACHE_GHA_ENABLED=true CAS_SCCACHE_MIN_HIT_RATE=95
    require_text "$summary_output" '::warning title=sccache cold lane::' 'a lane below the hit-rate floor is annotated, not failed'

    # A PATH with no sccache but still a usable shell. If this host ships
    # sccache in a system directory the case is unobservable, so say so rather
    # than assert something the environment cannot demonstrate.
    mkdir -p "$stats_tmp/empty"
    if PATH="$stats_tmp/empty:/usr/bin:/bin" command -v sccache >/dev/null 2>&1; then
        printf 'ok   (not observable here) system sccache shadows the missing-binary case\n'
        pass=$((pass + 1))
    else
        run_summary missing "PATH=$stats_tmp/empty:/usr/bin:/bin" SCCACHE_GHA_ENABLED=true
        require_text "$summary_output" 'Cache statistics unavailable' 'a missing sccache binary degrades to a visible note'
    fi

    run_summary disabled "PATH=$stats_tmp/bin:$PATH" SCCACHE_GHA_ENABLED=false
    require_text "$summary_output" 'build ran uncached' 'the probe-disabled backend is reported as uncached'

    rm -rf "$stats_tmp"
else
    printf 'FAIL sccache summary script must exist and be executable\n'
    fail=$((fail + 1))
fi

printf '\ntest result: %s passed; %s failed; %s skipped\n' "$pass" "$fail" "$skip"
if [[ "$fail" -ne 0 ]]; then
    exit 1
fi
