#!/usr/bin/env bash
# Deterministic self-test for scripts/find-release-prebuild.sh.
#
# This lookup decides whether a tag publishes prebuilt bytes or compiles from
# scratch. It must adopt only a *complete* prebuild of the *exact* commit, wait
# for an in-flight matching run for a bounded period, and decline — never fail —
# on every degraded input, because declining costs minutes while failing costs
# the release. The one exception is a hand run whose repository cannot be
# resolved: it exits 2 with an error rather than a found=false that would look
# like a missing prebuild (cas-0906).
set -euo pipefail
# A git hook (the pre-push fast rows) exports GIT_DIR and friends. A fixture
# `git init` would then reinitialise the real repository (cas-f95b), so drop
# every repository-local git variable before touching a fixture repository.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars)

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
lookup_script="$script_dir/find-release-prebuild.sh"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/test-find-release-prebuild.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin"

pass=0
fail=0

# Exercise the real lookup with logical time: process scheduling must not use
# up a fixture's one-second deadline. Unsetting Bash's special SECONDS makes it
# an ordinary variable; the real retry sleeps advance it deterministically.
# API timeouts are represented by the fake gh's exit124/137, the timeout process
# boundary's public result, rather than waiting for a real child to be killed.
run_lookup() (
    unset SECONDS
    SECONDS=0
    sleep() {
        SECONDS=$((SECONDS + $1))
        if [[ -n "${FAKE_LOOKUP_CLOCK_FILE:-}" ]]; then
            printf '%s\n' "$SECONDS" >"$FAKE_LOOKUP_CLOCK_FILE"
        fi
    }
    if [[ -n "${FAKE_LOOKUP_CLOCK_FILE:-}" ]]; then
        printf '0\n' >"$FAKE_LOOKUP_CLOCK_FILE"
    fi
    source "$lookup_script" "$@"
)

expect_field() {
    local output="$1" field="$2" expected="$3" label="$4" actual
    actual="$(grep -m1 "^$field=" <<<"$output" | cut -d= -f2-)"
    if [[ "$actual" == "$expected" ]]; then
        printf 'ok   %s\n' "$label"
        pass=$((pass + 1))
    else
        printf 'FAIL %s (expected %s=%s; got %s)\n' "$label" "$field" "$expected" "$actual"
        fail=$((fail + 1))
    fi
}

# A fake `gh api` whose two responses are supplied as files. Anything else it
# is asked for is an error, so an unexpected API call cannot pass silently.
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
# `gh repo view` answers FAKE_REPO_VIEW, or fails as gh does with no default.
if [[ "$1" == repo && "$2" == view ]]; then
  if [[ -n "${FAKE_REPO_VIEW:-}" ]]; then printf '%s\n' "$FAKE_REPO_VIEW"; exit 0; fi
  echo "no default remote repository has been set" >&2
  exit 1
fi
[[ -n "${FAKE_GH_LOG:-}" ]] && printf '%s\n' "$2" >>"$FAKE_GH_LOG"
if [[ "$1" != api ]]; then
  echo "unexpected fake gh invocation: $*" >&2
  exit 2
fi
case "$2" in
  *"/git/commits/"*)
    if [[ -z "${FAKE_TREE:-}" ]]; then exit 1; fi
    printf '%s\n' "$FAKE_TREE"
    ;;
  *"/actions/workflows/"*"/runs?event=workflow_dispatch"*)
    if [[ -n "${FAKE_RECENT_SEQUENCE_DIR:-}" ]]; then
      file="$FAKE_RECENT_SEQUENCE_DIR/recent-$(<"$FAKE_RUNS_SEQUENCE_DIR/count").json"
      if [[ ! -f "$file" ]]; then echo "request failed: HTTP 502" >&2; exit 1; fi
      cat "$file"
      exit 0
    fi
    cat "${FAKE_RECENT_RUNS_JSON:?}"
    ;;
  *"/actions/workflows/"*"/runs?"*)
    if [[ "$2" == *"status=success"* ]]; then
      echo "unexpected status-restricted prebuild run query: $2" >&2
      exit 2
    fi
    if [[ -n "${FAKE_RUNS_STATUS:-}" ]]; then exit "$FAKE_RUNS_STATUS"; fi
    if [[ -n "${FAKE_RUNS_SEQUENCE_DIR:-}" ]]; then
      count_file="$FAKE_RUNS_SEQUENCE_DIR/count"
      count=0
      [[ -f "$count_file" ]] && count="$(<"$count_file")"
      count=$((count + 1))
      printf '%s\n' "$count" >"$count_file"
      sequence_file="$FAKE_RUNS_SEQUENCE_DIR/$count.json"
      if [[ -f "$FAKE_RUNS_SEQUENCE_DIR/$count.fail" ]]; then
        echo "request failed: HTTP 502; authorization: Bearer fixture-secret" >&2
        if [[ -f "$FAKE_RUNS_SEQUENCE_DIR/$count.timeout" ]]; then
          exit "$(<"$FAKE_RUNS_SEQUENCE_DIR/$count.timeout")"
        fi
        exit 1
      fi
      [[ -f "$sequence_file" ]] || sequence_file="$FAKE_RUNS_SEQUENCE_DIR/last.json"
      cat "$sequence_file"
    else
      cat "${FAKE_RUNS_JSON:?}"
    fi
    ;;
  *"/actions/runs/"*"/jobs?"*)
    cat "${FAKE_JOBS_JSON:?}"
    ;;
  *"/actions/runs/"*"/artifacts?"*)
    run_id="${2#*/actions/runs/}"
    run_id="${run_id%%/artifacts*}"
    file="${FAKE_ARTIFACTS_DIR:?}/$run_id.json"
    if [[ ! -f "$file" ]]; then exit 1; fi
    if [[ -f "$FAKE_ARTIFACTS_DIR/$run_id.fail-always" ]]; then
      echo "${FAKE_ARTIFACT_ERROR:-request failed}: HTTP ${FAKE_ARTIFACT_HTTP_STATUS:-502}; authorization: Bearer fixture-secret" >&2
      exit "${FAKE_ARTIFACT_EXIT_STATUS:-1}"
    fi
    if [[ -f "$FAKE_ARTIFACTS_DIR/$run_id.fail-once" || -f "$FAKE_ARTIFACTS_DIR/$run_id.fail-count" ]]; then
      count_file="$FAKE_ARTIFACTS_DIR/$run_id.artifact-attempts"
      count=0
      [[ -f "$count_file" ]] && count="$(<"$count_file")"
      count=$((count + 1))
      printf '%s\n' "$count" >"$count_file"
      failures=1
      [[ ! -f "$FAKE_ARTIFACTS_DIR/$run_id.fail-count" ]] || failures="$(<"$FAKE_ARTIFACTS_DIR/$run_id.fail-count")"
      if (( count <= failures )); then
        echo "request failed: HTTP 502; authorization: Bearer fixture-secret" >&2
        exit 1
      fi
    fi
    cat "$file"
    ;;
  *)
    echo "unexpected fake gh api path: $2" >&2
    exit 2
    ;;
esac
EOF
chmod +x "$tmp/bin/gh"
export GH_BIN="$tmp/bin/gh"
export GITHUB_REPOSITORY=Richards-LLC/cassy
mkdir -p "$tmp/artifacts"

both_live='{"artifacts":[
  {"name":"cas-x86_64-unknown-linux-gnu","expired":false},
  {"name":"cas-aarch64-apple-darwin","expired":false}]}'
linux_only='{"artifacts":[{"name":"cas-x86_64-unknown-linux-gnu","expired":false}]}'
macos_expired='{"artifacts":[
  {"name":"cas-x86_64-unknown-linux-gnu","expired":false},
  {"name":"cas-aarch64-apple-darwin","expired":true}]}'

echo '{"workflow_runs":[{"id":111,"status":"completed","conclusion":"success"}]}' >"$tmp/runs.json"
export FAKE_RUNS_JSON="$tmp/runs.json"
export FAKE_ARTIFACTS_DIR="$tmp/artifacts"

# 1. Complete prebuild -> adopt it.
printf '%s' "$both_live" >"$tmp/artifacts/111.json"
out="$(run_lookup deadbeef)"
expect_field "$out" found true 'a complete prebuild for the commit is adopted'
expect_field "$out" run-id 111 'adoption names the prebuild run'

# 2. Linux built, macOS missing -> decline (never publish half a release).
printf '%s' "$linux_only" >"$tmp/artifacts/111.json"
out="$(run_lookup deadbeef)"
expect_field "$out" found false 'a partial prebuild is not adopted'

# 3. Artifact aged out of retention -> decline.
printf '%s' "$macos_expired" >"$tmp/artifacts/111.json"
out="$(run_lookup deadbeef)"
expect_field "$out" found false 'an expired artifact is not adopted'

# 4. No prebuild run for the commit -> decline.
echo '{"workflow_runs":[]}' >"$tmp/runs.json"
out="$(run_lookup deadbeef)"
expect_field "$out" found false 'a commit with no prebuild falls back to building'

# 5. Newest incomplete run must not mask an older complete one.
echo '{"workflow_runs":[
  {"id":222,"status":"completed","conclusion":"failure"},
  {"id":111,"status":"completed","conclusion":"success"}]}' >"$tmp/runs.json"
printf '%s' "$linux_only" >"$tmp/artifacts/222.json"
printf '%s' "$both_live" >"$tmp/artifacts/111.json"
out="$(run_lookup deadbeef)"
expect_field "$out" found true 'a complete older prebuild is still adopted'
expect_field "$out" run-id 111 'adoption skips the incomplete run'

# 6. API outage -> decline, exit 0. The release must still be able to ship.
out="$(FAKE_RUNS_STATUS=1 run_lookup deadbeef)"
expect_field "$out" found false 'an API failure declines instead of failing the release'

# 7. A tag racing an in-flight prebuild waits, then adopts its completed assets.
mkdir -p "$tmp/runs-sequence"
echo '{"workflow_runs":[{"id":333,"status":"in_progress","conclusion":null}]}' \
  >"$tmp/runs-sequence/1.json"
echo '{"workflow_runs":[{"id":333,"status":"completed","conclusion":"success"}]}' \
  >"$tmp/runs-sequence/2.json"
printf '%s' "$both_live" >"$tmp/artifacts/333.json"
rm -f "$tmp/runs-sequence/count"
export FAKE_RUNS_SEQUENCE_DIR="$tmp/runs-sequence"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=1 RELEASE_PREBUILD_POLL_SECONDS=0 run_lookup racecommit)"
expect_field "$out" found true 'an in-flight prebuild is awaited and adopted'
expect_field "$out" run-id 333 'the completed racing prebuild run is adopted'
unset FAKE_RUNS_SEQUENCE_DIR

# 8. A transient failure polling an in-flight exact-SHA run is retried, then
# the completed run is adopted; diagnostics must not echo API error contents.
mkdir -p "$tmp/transient-sequence"
echo '{"workflow_runs":[{"id":555,"status":"in_progress","conclusion":null}]}' \
  >"$tmp/transient-sequence/1.json"
touch "$tmp/transient-sequence/2.fail"
echo '{"workflow_runs":[{"id":555,"status":"completed","conclusion":"success"}]}' \
  >"$tmp/transient-sequence/3.json"
printf '%s' "$both_live" >"$tmp/artifacts/555.json"
touch "$tmp/artifacts/555.fail-once"
rm -f "$tmp/transient-sequence/count"
export FAKE_RUNS_SEQUENCE_DIR="$tmp/transient-sequence"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=6 RELEASE_PREBUILD_POLL_SECONDS=0 \
  run_lookup transientcommit 2>"$tmp/transient.err")"
expect_field "$out" found true 'a failed in-flight poll and artifacts query are retried before adoption'
expect_field "$out" run-id 555 'retry adoption names the completed run'
if grep -qF 'HTTP 502' "$tmp/transient.err" \
    && ! grep -qF 'fixture-secret' "$tmp/transient.err" \
    && ! grep -qF 'request failed' "$tmp/transient.err"; then
  printf 'ok   a failed poll logs its HTTP status without leaking API error contents\n'
  pass=$((pass + 1))
else
  printf 'FAIL retry diagnostic missing HTTP status or leaked API error: %s\n' \
    "$(<"$tmp/transient.err")"
  fail=$((fail + 1))
fi
unset FAKE_RUNS_SEQUENCE_DIR
rm -f "$tmp/artifacts/555.fail-once" "$tmp/artifacts/555.artifact-attempts"

# One broken completed run must not consume the poll's entire remaining wait
# before the next completed run can supply its valid artifacts.
mkdir -p "$tmp/fair-sequence"
echo '{"workflow_runs":[{"id":666,"status":"in_progress","conclusion":null}]}' \
  >"$tmp/fair-sequence/1.json"
echo '{"workflow_runs":[
  {"id":666,"status":"completed","conclusion":"success"},
  {"id":777,"status":"completed","conclusion":"success"}]}' \
  >"$tmp/fair-sequence/2.json"
printf '%s' "$both_live" >"$tmp/artifacts/666.json"
printf '%s' "$both_live" >"$tmp/artifacts/777.json"
touch "$tmp/artifacts/666.fail-always"
export FAKE_RUNS_SEQUENCE_DIR="$tmp/fair-sequence"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=6 RELEASE_PREBUILD_POLL_SECONDS=0 \
  run_lookup faircommit 2>"$tmp/fair.err")"
expect_field "$out" found true 'a persistently failing artifacts query does not starve another completed run'
expect_field "$out" run-id 777 'the other completed run is adopted within the same poll'
unset FAKE_RUNS_SEQUENCE_DIR

# A lone completed run can recover after several failed artifact queries,
# even if it was already completed at the initial lookup.
echo '{"workflow_runs":[{"id":888,"status":"completed","conclusion":"success"}]}' >"$tmp/runs.json"
printf '%s' "$both_live" >"$tmp/artifacts/888.json"
printf '4\n' >"$tmp/artifacts/888.fail-count"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=60 RELEASE_PREBUILD_POLL_SECONDS=5 \
  run_lookup recoverycommit 2>"$tmp/recovery.err")"
expect_field "$out" found true 'a lone completed run recovers after more than two failed queries'
expect_field "$out" run-id 888 'the recovered completed run is adopted'

# A just-completed run whose queries never recover uses the bounded wait,
# then reports a query failure rather than claiming its artifacts are absent.
mkdir -p "$tmp/query-failure-sequence"
echo '{"workflow_runs":[{"id":889,"status":"in_progress","conclusion":null}]}' \
  >"$tmp/query-failure-sequence/1.json"
echo '{"workflow_runs":[{"id":889,"status":"completed","conclusion":"success"}]}' \
  >"$tmp/query-failure-sequence/last.json"
printf '%s' "$both_live" >"$tmp/artifacts/889.json"
touch "$tmp/artifacts/889.fail-always"
export FAKE_RUNS_SEQUENCE_DIR="$tmp/query-failure-sequence"
for artifact_failure in 502 124 137 408 429 rate403; do
  artifact_status=1
  artifact_http_status="$artifact_failure"
  artifact_error='request failed'
  case "$artifact_failure" in
    124|137) artifact_status="$artifact_failure"; artifact_http_status=502 ;;
    rate403) artifact_http_status=403; artifact_error='secondary rate limit' ;;
  esac
  rm -f "$tmp/query-failure-sequence/count"
  out="$(RELEASE_PREBUILD_WAIT_SECONDS=12 RELEASE_PREBUILD_POLL_SECONDS=5 \
    FAKE_ARTIFACT_EXIT_STATUS="$artifact_status" FAKE_ARTIFACT_HTTP_STATUS="$artifact_http_status" \
    FAKE_ARTIFACT_ERROR="$artifact_error" FAKE_LOOKUP_CLOCK_FILE="$tmp/query-clock" \
    run_lookup outagecommit 2>"$tmp/query-failure.err")"
  expect_field "$out" found false "persistent artifact query failure ($artifact_failure) falls back at the deadline"
  if [[ "$(<"$tmp/query-clock")" == 12 ]] \
      && ! grep -qF 'fixture-secret' "$tmp/query-failure.err"; then
    printf 'ok   persistent query failure consumes its wait budget with a sanitized cause\n'
    pass=$((pass + 1))
  else
    printf 'FAIL persistent query failure ended at %ss with output: %s\n' "$(<"$tmp/query-clock")" "$out"
    fail=$((fail + 1))
  fi
done
unset FAKE_RUNS_SEQUENCE_DIR

# A definite permission failure on a completed run cannot recover by polling.
echo '{"workflow_runs":[{"id":889,"status":"completed","conclusion":"success"}]}' >"$tmp/runs.json"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=12 RELEASE_PREBUILD_POLL_SECONDS=5 \
  FAKE_ARTIFACT_HTTP_STATUS=403 FAKE_LOOKUP_CLOCK_FILE="$tmp/query-clock" \
  run_lookup forbiddencommit 2>"$tmp/forbidden.err")"
if grep -qFx 'found=false' <<<"$out" \
    && grep -q 'reason=.*permanent.*HTTP 403' <<<"$out" \
    && [[ "$(<"$tmp/query-clock")" == 0 ]] \
    && ! grep -qF 'fixture-secret' "$tmp/forbidden.err"; then
  printf 'ok   permanent artifacts permission failure declines without spending the wait budget\n'
  pass=$((pass + 1))
else
  printf 'FAIL permanent artifacts failure ended at %ss with output: %s\n' "$(<"$tmp/query-clock")" "$out"
  fail=$((fail + 1))
fi

# A missing completed run must not prevent adoption of another run that is
# still in progress and publishes its artifacts on the next poll.
mkdir -p "$tmp/missing-run-sequence"
echo '{"workflow_runs":[{"id":889,"status":"completed","conclusion":"success"},
  {"id":890,"status":"in_progress","conclusion":null}]}' >"$tmp/missing-run-sequence/1.json"
echo '{"workflow_runs":[{"id":889,"status":"completed","conclusion":"success"},
  {"id":890,"status":"completed","conclusion":"success"}]}' >"$tmp/missing-run-sequence/last.json"
printf '%s' "$both_live" >"$tmp/artifacts/890.json"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=12 RELEASE_PREBUILD_POLL_SECONDS=5 \
  FAKE_RUNS_SEQUENCE_DIR="$tmp/missing-run-sequence" FAKE_ARTIFACT_HTTP_STATUS=404 \
  FAKE_LOOKUP_CLOCK_FILE="$tmp/query-clock" run_lookup missingruncommit 2>"$tmp/missing-run.err")"
if grep -qFx 'found=true' <<<"$out" && grep -qFx 'run-id=890' <<<"$out" \
    && [[ "$(<"$tmp/query-clock")" == 5 ]]; then
  printf 'ok   a run-specific 404 keeps waiting for another pending run\n'
  pass=$((pass + 1))
else
  printf 'FAIL a run-specific 404 canceled another pending run: %s\n' "$out"
  fail=$((fail + 1))
fi

# The last actual poll determines the deadline cause, even after an earlier
# artifacts failure. The final sleep consumes the remaining logical second.
mkdir -p "$tmp/last-poll-sequence"
cp "$tmp/runs.json" "$tmp/last-poll-sequence/1.json"
touch "$tmp/last-poll-sequence/2.fail"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=2 RELEASE_PREBUILD_POLL_SECONDS=1 \
  FAKE_RUNS_SEQUENCE_DIR="$tmp/last-poll-sequence" FAKE_LOOKUP_CLOCK_FILE="$tmp/query-clock" \
  run_lookup lastpollcommit 2>"$tmp/last-poll.err")"
if grep -qFx 'found=false' <<<"$out" \
    && grep -q 'reason=.*run lookup failed.*HTTP 502' <<<"$out" \
    && [[ "$(<"$tmp/query-clock")" == 2 ]]; then
  printf 'ok   final run-list failure replaces the previous artifacts deadline cause\n'
  pass=$((pass + 1))
else
  printf 'FAIL final run-list failure has output: %s\n' "$out"
  fail=$((fail + 1))
fi

# 9. A timed-out poll stays within the deadline and falls back with a sanitized
# timeout diagnostic.
mkdir -p "$tmp/timeout-sequence"
echo '{"workflow_runs":[{"id":444,"status":"queued","conclusion":null}]}' \
  >"$tmp/timeout-sequence/1.json"
touch "$tmp/timeout-sequence/2.fail"
export FAKE_RUNS_SEQUENCE_DIR="$tmp/timeout-sequence"
for timeout_status in 124 137; do
  printf '%s' "$timeout_status" >"$tmp/timeout-sequence/2.timeout"
  rm -f "$tmp/timeout-sequence/count"
  out="$(RELEASE_PREBUILD_WAIT_SECONDS=2 RELEASE_PREBUILD_POLL_SECONDS=0 \
    RELEASE_PREBUILD_API_TIMEOUT_SECONDS=1 run_lookup timeoutcommit 2>&1)"
  expect_field "$out" found false 'an in-flight prebuild times out to the cold build'
  if grep -qF "(exit $timeout_status)" <<<"$out" \
      && ! grep -qF 'fixture-secret' <<<"$out"; then
    printf 'ok   a timed-out poll reports exit %s without leaking API error contents\n' "$timeout_status"
    pass=$((pass + 1))
  else
    printf 'FAIL timeout diagnostic missing exit %s or leaked API error: %s\n' "$timeout_status" "$out"
    fail=$((fail + 1))
  fi
done
unset FAKE_RUNS_SEQUENCE_DIR

# 10. A missing commit declines rather than crash the workflow step.
out="$(GITHUB_SHA= run_lookup)"
expect_field "$out" found false 'an unset commit declines'

# 11. A hand run without GITHUB_REPOSITORY resolves the repository and makes
# the real lookup (cas-0906): the gh default repository first, then origin.
echo '{"workflow_runs":[{"id":111,"status":"completed","conclusion":"success"}]}' >"$tmp/runs.json"
printf '%s' "$both_live" >"$tmp/artifacts/111.json"
export FAKE_GH_LOG="$tmp/gh.log"
looked_up() {
    local expected="$1" label="$2"
    if grep -q "^repos/$expected/actions/workflows/" "$FAKE_GH_LOG" 2>/dev/null \
        && ! grep -qv "^repos/$expected/" "$FAKE_GH_LOG"; then
        printf 'ok   %s\n' "$label"
        pass=$((pass + 1))
    else
        printf 'FAIL %s (gh api calls: %s)\n' "$label" "$(tr '\n' ' ' <"$FAKE_GH_LOG" 2>/dev/null)"
        fail=$((fail + 1))
    fi
}
make_repo() {
    rm -rf "$tmp/repo"
    git init -q "$tmp/repo"
    local name url
    while (( $# )); do
        name="$1"; url="$2"; shift 2
        git -C "$tmp/repo" remote add "$name" "$url"
    done
}
export GIT_CEILING_DIRECTORIES="$tmp"

make_repo origin https://github.com/Example/from-origin.git upstream https://github.com/Other/upstream-project
: >"$FAKE_GH_LOG"
out="$(cd "$tmp/repo" && GITHUB_REPOSITORY='' FAKE_REPO_VIEW=Example/from-gh run_lookup deadbeef 2>"$tmp/err")"
expect_field "$out" found true 'an unset repository uses the gh default repository'
looked_up Example/from-gh 'the lookup asks the gh default repository'

: >"$FAKE_GH_LOG"
out="$(cd "$tmp/repo" && GITHUB_REPOSITORY='' run_lookup deadbeef 2>/dev/null)"
expect_field "$out" found true 'without a gh default the origin remote is used'
looked_up Example/from-origin 'origin wins over the upstream remote'

for url in git@github.com:Example/scp-form.git ssh://git@github.com/Example/ssh-form https://github.com/Example/trailing/; do
    make_repo origin "$url"
    expected="$(sed -E 's#^(git@github.com:|ssh://git@github.com/|https://github.com/)##; s#/$##; s#\.git$##' <<<"$url")"
    : >"$FAKE_GH_LOG"
    out="$(cd "$tmp/repo" && GITHUB_REPOSITORY='' run_lookup deadbeef 2>/dev/null)"
    expect_field "$out" found true "origin $url resolves"
    looked_up "$expected" "origin $url is looked up as $expected"
done

# 12. Unresolvable -> exit 2 with an error, no found= line and no API call:
# a non-GitHub origin (even beside a GitHub upstream), no origin, no checkout.
unresolvable() {
    local dir="$1" label="$2" status=0
    : >"$FAKE_GH_LOG"
    out="$(cd "$dir" && GITHUB_REPOSITORY='' run_lookup deadbeef 2>"$tmp/err")" || status=$?
    if [[ "$status" -eq 2 ]] && ! grep -q '^found=' <<<"$out" \
        && [[ ! -s "$FAKE_GH_LOG" ]]; then
        printf 'ok   %s\n' "$label"
        pass=$((pass + 1))
    else
        printf 'FAIL %s (exit %s; stdout: %s; stderr: %s)\n' "$label" "$status" "$out" "$(<"$tmp/err")"
        fail=$((fail + 1))
    fi
}
make_repo origin https://gitlab.com/Example/elsewhere.git upstream https://github.com/Other/upstream-project
unresolvable "$tmp/repo" 'a non-GitHub origin fails loudly instead of found=false'
make_repo upstream https://github.com/Other/upstream-project
unresolvable "$tmp/repo" 'no origin fails loudly; upstream is never used'
mkdir -p "$tmp/not-a-checkout"
unresolvable "$tmp/not-a-checkout" 'outside a checkout fails loudly'
make_repo origin https://github.com/Example/x.git
FAKE_REPO_VIEW='not a slug' unresolvable "$tmp/not-a-checkout" 'a malformed gh answer is not used'
unset FAKE_GH_LOG GIT_CEILING_DIRECTORIES

tree=2a8b2a348aa3b0291dbfeaded555e6a7178f6485
echo '{"workflow_runs":[]}' >"$tmp/runs.json"
printf '{"workflow_runs":[{"id":222,"status":"completed","conclusion":"success","head_sha":"35a177531","head_commit":{"tree_id":"%s"}}]}' \
    "$tree" >"$tmp/recent.json"
printf '%s' "$both_live" >"$tmp/artifacts/222.json"
out="$(FAKE_TREE="$tree" FAKE_RECENT_RUNS_JSON="$tmp/recent.json" run_lookup 5fe54c3d5 2>/dev/null)"
expect_field "$out" found true 'a dispatched prebuild of the identical tree is adopted at land'
expect_field "$out" run-id 222 'adoption names the dispatched run'

# 14. A complete run of a different tree is never adopted: the tag rebuilds.
out="$(FAKE_TREE=1111111111111111111111111111111111111111 FAKE_RECENT_RUNS_JSON="$tmp/recent.json" \
    run_lookup 5fe54c3d5 2>/dev/null)"
expect_field "$out" found false 'a prebuild of a different tree is not adopted'

# v5.38.0: the push run finished without an archive while the dispatched run of
# the same tree was still building, and one listing lacked the dispatched run.
# Each scenario names what is wrong with that listing, and on which poll.
seq="$tmp/two-run-sequence"
mkdir -p "$seq"
tree=64029c40317a2a94809d15a31ec88b32167049bf
push_run() { printf '{"workflow_runs":[{"id":52764791246,"status":"%s","conclusion":%s}]}' "$1" "$2"; }
dispatched_run() {
    printf '{"workflow_runs":[{"id":52764569508,"status":"%s","conclusion":%s,"head_commit":{"tree_id":"%s"}}]}' \
        "$1" "$2" "$tree"
}
push_run completed '"success"' >"$seq/last.json"
echo '{"artifacts":[]}' >"$tmp/artifacts/52764791246.json"
echo '{"jobs":[]}' >"$tmp/jobs.json"
for scenario in failed-second omitted-second failed-first no-archive; do
    rm -f "$seq/count"
    push_run in_progress null >"$seq/1.json"
    dispatched_run in_progress null | tee "$seq/recent-1.json" >"$seq/recent-2.json"
    dispatched_run completed '"success"' >"$seq/recent-3.json"
    printf '%s' "$linux_only" >"$tmp/artifacts/52764569508.json"
    expected=true
    case "$scenario" in
        failed-second) rm "$seq/recent-2.json" ;;
        omitted-second) echo '{"workflow_runs":[]}' >"$seq/recent-2.json" ;;
        failed-first) cp "$seq/last.json" "$seq/1.json"; rm "$seq/recent-1.json" ;;
        no-archive) echo '{"artifacts":[]}' >"$tmp/artifacts/52764569508.json"; expected=false ;;
    esac
    out="$(FAKE_TREE="$tree" FAKE_RUNS_SEQUENCE_DIR="$seq" FAKE_RECENT_SEQUENCE_DIR="$seq" \
        FAKE_JOBS_JSON="$tmp/jobs.json" FAKE_LOOKUP_CLOCK_FILE="$tmp/query-clock" \
        RELEASE_PREBUILD_PLATFORM=linux RELEASE_PREBUILD_WAIT_SECONDS=1800 \
        RELEASE_PREBUILD_POLL_SECONDS=15 run_lookup 64b785831a28 2>/dev/null)"
    expect_field "$out" found "$expected" "finished push run beside a dispatched run: $scenario"
    expect_field "clock=$(<"$tmp/query-clock")" clock 30 "the wait ends when the dispatched run does: $scenario"
done

# A failed commit API call reads the tree from the checkout instead.
head="$(git -C "$script_dir" rev-parse HEAD)"
jq --arg tree "$(git -C "$script_dir" rev-parse 'HEAD^{tree}')" \
    '.workflow_runs[0].head_commit.tree_id = $tree' "$tmp/recent.json" >"$tmp/recent-head.json"
out="$(cd "$script_dir" && FAKE_RECENT_RUNS_JSON="$tmp/recent-head.json" run_lookup "$head" 2>/dev/null)"
expect_field "$out" found true 'a failed commit API call still finds the same-tree run'

# A live Linux route job counts as a dispatched Linux build; a finished one does not.
for conclusion in null '"success"'; do
    printf '{"jobs":[{"name":"Route Linux prebuild","conclusion":%s,"steps":[]}]}' "$conclusion" >"$tmp/jobs.json"
    expected=linux
    [[ "$conclusion" == null ]] || expected=''
    out="$(cd "$script_dir" && FAKE_JOBS_JSON="$tmp/jobs.json" FAKE_RECENT_RUNS_JSON="$tmp/recent-head.json" \
        run_lookup --dispatched "$head")"
    expect_field "platform=$out" platform "$expected" "dispatched platforms with a Linux route conclusion of $conclusion"
done

# A platform is ready after its successful upload, before the sibling build
# or cache housekeeping completes. Read the real Jobs API boundary.
echo '{"workflow_runs":[{"id":111,"status":"in_progress","conclusion":null}]}' >"$tmp/runs.json"
export FAKE_JOBS_JSON="$tmp/jobs.json"
printf '%s' "$linux_only" >"$tmp/artifacts/111.json"
for scenario in ready uploading failed failed-build duplicate expired; do
    conclusion=success
    [[ "$scenario" != uploading ]] || conclusion=null
    [[ "$scenario" != failed ]] || conclusion=failure
    jq -n --arg conclusion "$conclusion" '{jobs:[{name:"Prebuild Linux x86_64",status:"in_progress",conclusion:null,steps:[
      {name:"Build",number:1,conclusion:"success"},
      {name:"Upload artifact",number:2,conclusion:(if $conclusion == "null" then null else $conclusion end)}]}]}' >"$tmp/jobs.json"
    printf '%s' "$linux_only" >"$tmp/artifacts/111.json"
    if [[ "$scenario" == failed-build ]]; then
        jq '.jobs[0].steps[0].conclusion = "failure"' "$tmp/jobs.json" >"$tmp/jobs.tmp"
        mv "$tmp/jobs.tmp" "$tmp/jobs.json"
    elif [[ "$scenario" == duplicate ]]; then
        jq '.jobs += .jobs' "$tmp/jobs.json" >"$tmp/jobs.tmp"
        mv "$tmp/jobs.tmp" "$tmp/jobs.json"
    elif [[ "$scenario" == expired ]]; then
        jq '.artifacts[0].expired = true' "$tmp/artifacts/111.json" >"$tmp/artifacts/111.tmp"
        mv "$tmp/artifacts/111.tmp" "$tmp/artifacts/111.json"
    fi
    expected=false
    [[ "$scenario" != ready ]] || expected=true
    out="$(RELEASE_PREBUILD_PLATFORM=linux RELEASE_PREBUILD_WAIT_SECONDS=0 run_lookup deadbeef 2>/dev/null)"
    expect_field "$out" found "$expected" "platform readiness: $scenario"
done
# Asking for both keeps the old whole-release requirement.
printf '%s' "$linux_only" >"$tmp/artifacts/111.json"
out="$(RELEASE_PREBUILD_WAIT_SECONDS=0 run_lookup deadbeef 2>/dev/null)"
expect_field "$out" found false 'default lookup still requires the complete release'
unset FAKE_JOBS_JSON

# Every path exits 0.
echo '{"workflow_runs":[]}' >"$tmp/runs.json"
for scenario in 'deadbeef'; do
    if run_lookup "$scenario" >/dev/null; then
        printf 'ok   lookup exits 0 for %s\n' "$scenario"
        pass=$((pass + 1))
    else
        printf 'FAIL lookup exited non-zero for %s\n' "$scenario"
        fail=$((fail + 1))
    fi
done

printf '\n%s passed, %s failed\n' "$pass" "$fail"
test "$fail" -eq 0

# The existing release-accelerator lane also owns dependency-cache identity.
python3 "$script_dir/test-release-cache-key.py"
