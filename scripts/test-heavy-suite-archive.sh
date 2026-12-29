#!/usr/bin/env bash
# Behavioral fixtures for scripts/heavy-suite-archive.sh: a fake gh serves
# the heavy job's state, one fixture line per poll, and the archive listing.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="$repo_root/scripts/heavy-suite-archive.sh"
pass=0
fail=0
tmp="$(mktemp -d "${TMPDIR:-/tmp}/test-heavy-suite-archive.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin"
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >>"${FAKE_CALLS:-/dev/null}"
case "$*" in
    *'/workflows/mac-ci-runner-probe.yml/dispatches'*) [[ "${FAKE_DISPATCH:-ok}" == ok ]] && echo 88 || exit 1 ;;
    *'/runs/88/jobs'*)
        # FAKE_PROBE: one <runner id>:<seconds queued> per probe job, "-" while it is still queued.
        for job in ${FAKE_PROBE:-}; do
            if [[ "$job" == - ]]; then printf '{"runner_id":null,"created_at":"2020-01-01T00:00:00Z","started_at":null}\n'
            else printf '{"runner_id":%s,"created_at":"2020-01-01T00:00:00Z","started_at":"2020-01-01T00:00:%02dZ"}\n' "${job%%:*}" "${job#*:}"; fi
        done | jq -sc '{jobs: .}' | jq -r "$(for a in "$@"; do [[ "${prev:-}" == --jq ]] && echo "$a"; prev="$a"; done)" ;;
    *'/runs/88/cancel'*) ;;
    *'/attempts/1/jobs'*)
        [[ -s "$FAKE_STATES" ]] || exit 1
        state="$(head -n 1 "$FAKE_STATES")"
        (( $(wc -l <"$FAKE_STATES") > 1 )) && sed -i 1d "$FAKE_STATES"
        [[ "$state" == error ]] && exit 1
        if [[ "$state" == hosted-only ]]; then
            echo '{"jobs":[{"name":"Fast Validation — suite archive build","status":"in_progress"}]}'
            exit 0
        fi
        # <status> <conclusion|-> <age> [<pickup> [<upload step>]]
        IFS=' ' read -r status conclusion age pickup upload <<<"$state"
        [[ "$conclusion" == - ]] && conclusion=null || conclusion="\"$conclusion\""
        now="$(date -u +%s)"
        created="$(date -u -d "@$(( now - age ))" +%Y-%m-%dT%H:%M:%SZ)"
        started="$(date -u -d "@$(( now - age + ${pickup:-0} ))" +%Y-%m-%dT%H:%M:%SZ)"
        step='{"name":"Upload full suite archive and CLI runner","conclusion":"success"}'
        case "${upload:-success}" in
            missing) steps='' ;;
            null) steps=',"steps":null' ;;
            empty) steps=',"steps":[]' ;;
            uploading) steps=',"steps":[{"name":"Upload full suite archive and CLI runner","status":"in_progress","conclusion":null}]' ;;
            unsettled) steps=",\"steps\":[${step/\"success\"/null}]" ;;
            duplicate) steps=",\"steps\":[$step,$step]" ;;
            *) steps=",\"steps\":[${step/success/${upload:-success}}]" ;;
        esac
        job="$(printf '{"name":"%sFast Validation — suite archive build (heavy slot)","status":"%s","conclusion":%s,"created_at":"%s","started_at":"%s"%s}' \
            "${FAKE_PREFIX:-}" "$status" "$conclusion" "$created" "$started" "$steps")"
        if [[ "${FAKE_PAGE:-}" == second ]]; then
            echo '{"jobs":[{"name":"Fast Validation — suite archive build"}]}'
            [[ "$*" == *--paginate* ]] || exit 0
        fi
        printf '{"jobs":[%s]}\n' "$job"
        if [[ "${FAKE_PAGE:-}" == ambiguous && "$*" == *--paginate* ]]; then printf '{"jobs":[%s]}\n' "$job"; fi
        ;;
    *'/runs/77/artifacts?name=fast-validation-suite-archive'*)
        name=fast-validation-suite-archive
        expired=false
        case "$FAKE_ARTIFACTS" in
            0) echo '{"total_count":0,"artifacts":[]}'; exit 0 ;;
            expired) expired=true ;;
            selected) name+=-selected ;;
            transient) [[ -e "$FAKE_STATES.failed" ]] || { touch "$FAKE_STATES.failed"; exit 1; } ;;
        esac
        printf '{"total_count":1,"artifacts":[{"name":"%s","expired":%s}]}\n' "$name" "$expired" ;;
    *'orgs/o/actions/runners'*)
        # FAKE_RUNNERS: one <status>:<label> per org runner, or "error".
        [[ "${FAKE_RUNNERS:-}" != error && "$GH_TOKEN" == read-token ]] || exit 1
        for runner in ${FAKE_RUNNERS:-}; do printf '{"id":1,"status":"%s","labels":[{"name":"self-hosted"},{"name":"%s"}]}\n' "${runner%%:*}" "${runner#*:}"; done \
            | jq -sc '{runners: .}' | jq -r "$(for a in "$@"; do [[ "${prev:-}" == --jq ]] && echo "$a"; prev="$a"; done)" ;;
    *'actions/runs?event=push&status=in_progress'*)
        [[ "${FAKE_RUNS:-}" == error ]] && exit 1
        [[ "$*" == *--paginate* ]] || exit 1
        # Run 70 is the same push's release workflow: it never uses the slots.
        printf '{"workflow_runs":[{"id":77,"name":"CI","event":"push","head_branch":"main"},{"id":71,"name":"CI","event":"push","head_branch":"factory/worker"},{"id":70,"name":"Release Prebuild","event":"push","head_branch":"main"}'
        for run in ${FAKE_RUNS:-}; do printf ',{"id":%s,"name":"CI","event":"push","head_branch":"main"}' "${run%%:*}"; done
        for run in ${FAKE_FACTORY_RUNS:-}; do printf ',{"id":%s,"name":"CI","event":"push","head_branch":"factory/candidate/x/abc"}' "${run%%:*}"; done
        printf ']}\n' ;;
    *'actions/runs?event=merge_group&status=in_progress'*)
        [[ "$*" == *--paginate* ]] || exit 1
        printf '{"workflow_runs":[{"id":9,"name":"CI","event":"merge_group","head_branch":"gh-readonly-queue/main/pr-1"}]}\n' ;;
    *'/actions/runs/'*'/jobs?filter=latest'*)
        # <run id>:<heavy job status>[:<status of slot shard 1>[:<status of slot shard 2>]]; every run has a hosted shard running.
        args="$*"; id="${args#*actions/runs/}"; id="${id%%/*}"
        state=queued
        for run in ${FAKE_RUNS:-} ${FAKE_FACTORY_RUNS:-} ${FAKE_QUEUE_RUN:-}; do [[ "${run%%:*}" == "$id" ]] && state="${run#*:}"; done
        IFS=: read -r heavy shard shard2 <<<"$state"
        [[ "$heavy" == error ]] && exit 1
        printf '{"jobs":[{"name":"Fast Validation — suite shard 3/6","status":"in_progress","labels":["ubuntu-latest"]},'
        printf '{"name":"Fast Validation — suite shard 1/2","status":"%s","labels":["self-hosted","Linux","X64","cas-ci-32core"]},' "${shard:-completed}"
        printf '{"name":"Fast Validation — suite shard 2/2","status":"%s","labels":["self-hosted","Linux","X64","cas-ci-32core"]},' "${shard2:-completed}"
        printf '{"name":"Merge queue proof / Fast Validation — suite archive build (heavy slot)","status":"%s","labels":["self-hosted","Linux","X64","cas-ci-32core"]}]}\n' "$heavy" ;;
    *) echo "unexpected gh call: $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

# run <mode> <artifact fixture> <state lines...>; prints the GITHUB_OUTPUT value.
run() {
    local mode="$1" artifacts="$2"; shift 2
    local -a command=("$script" "$mode")
    [[ "$mode" != adopt ]] || command=(timeout 5 "$script" adopt)
    printf '%s\n' "$@" >"$tmp/states"
    : >"$tmp/output"
    # CI runs this suite inside a factory push; pin the ref so it is never inherited.
    PATH="$tmp/bin:$PATH" GITHUB_REPOSITORY=o/r GITHUB_RUN_ID=77 GITHUB_RUN_ATTEMPT="${ATTEMPT:-1}" GITHUB_REF="${REF:-refs/heads/main}" \
        GITHUB_OUTPUT="$tmp/output" FAKE_STATES="$tmp/states" FAKE_ARTIFACTS="$artifacts" \
        HEAVY_POLL_SECONDS="${HEAVY_POLL_SECONDS:-0}" "${command[@]}" >"$tmp/log" 2>&1
    cat "$tmp/output"
}

expect() {
    local label="$1" expected="$2" actual="$3"
    if [[ "$actual" == "$expected" ]]; then
        printf 'ok   %s\n' "$label"; pass=$((pass + 1))
    else
        printf 'FAIL %s: expected %q, got %q\n' "$label" "$expected" "$actual" >&2
        sed 's/^/     /' "$tmp/log" >&2
        fail=$((fail + 1))
    fi
}

expect 'routes to an idle slot (only its own and finished runs active)' 'archive-mode=self-hosted' \
    "$(FAKE_RUNS='5:completed 6:completed' run route 0)"
expect 'routes hosted while another main push builds on the slot' 'archive-mode=hosted' \
    "$(FAKE_RUNS='5:completed 6:in_progress' run route 0)"
expect 'routes hosted while another run waits for the slot' 'archive-mode=hosted' \
    "$(FAKE_RUNS='6:queued' run route 0)"
expect 'routes hosted while an opted-in queue run holds the slot' 'archive-mode=hosted' \
    "$(SELF_HOSTED_ENABLED=local FAKE_QUEUE_RUN='9:in_progress' run route 0)"
expect 'ignores queue runs unless the queue opted in' 'archive-mode=self-hosted' \
    "$(FAKE_QUEUE_RUN='9:in_progress' run route 0)"
expect 'routes hosted when the run list is unreadable' 'archive-mode=hosted' "$(FAKE_RUNS=error run route 0)"
expect 'routes hosted when a run'"'"'s jobs are unreadable' 'archive-mode=hosted' "$(FAKE_RUNS='6:error' run route 0)"
# cas-ceca: a main push keeps priority over factory builds on the one slot.
expect 'a main push routes to a slot a factory build holds, waiting for it to yield' \
    'archive-mode=self-hosted' "$(FAKE_FACTORY_RUNS='6:in_progress' run route 0)"
expect 'a factory push routes hosted while another factory build holds the slot' 'archive-mode=hosted' \
    "$(REF=refs/heads/factory/candidate/y/def FAKE_FACTORY_RUNS='6:in_progress' run route 0)"
# cas-4939: soundwave-cas-ci-2 sat idle while one factory build held soundwave-cas-ci.
expect 'a factory push routes to a free second slot while one factory build holds the other' $'heavy-slots=2\narchive-mode=self-hosted' \
    "$(CI_HEAVY_SLOTS=2 REF=refs/heads/factory/candidate/y/def FAKE_FACTORY_RUNS='6:in_progress' run route 0)"
expect 'a factory push routes hosted while two builds hold both slots' $'heavy-slots=2\narchive-mode=hosted' \
    "$(CI_HEAVY_SLOTS=2 REF=refs/heads/factory/candidate/y/def FAKE_FACTORY_RUNS='6:in_progress 7:queued' run route 0)"
expect 'two slots still route hosted when the run list is unreadable' $'heavy-slots=2\narchive-mode=hosted' \
    "$(CI_HEAVY_SLOTS=2 REF=refs/heads/factory/candidate/y/def FAKE_RUNS=error run route 0)"
expect 'the slot count is the online heavy runners, over CI_HEAVY_SLOTS' $'heavy-slots=2\narchive-mode=self-hosted' \
    "$(CI_RUNNER_READ_TOKEN=read-token FAKE_RUNNERS='online:cas-ci-32core online:cas-ci-32core offline:cas-ci-32core online:macos' \
        CI_HEAVY_SLOTS=1 REF=refs/heads/factory/candidate/y/def FAKE_FACTORY_RUNS='6:in_progress' run route 0)"
expect 'an unreadable runner list falls back to CI_HEAVY_SLOTS' $'heavy-slots=2\narchive-mode=self-hosted' \
    "$(CI_RUNNER_READ_TOKEN=read-token FAKE_RUNNERS=error CI_HEAVY_SLOTS=2 REF=refs/heads/factory/candidate/y/def FAKE_FACTORY_RUNS='6:in_progress' run route 0)"
expect 'no online heavy runner routes hosted past a run holding no slot' $'heavy-slots=0\narchive-mode=hosted' \
    "$(CI_RUNNER_READ_TOKEN=read-token FAKE_RUNNERS='offline:cas-ci-32core' REF=refs/heads/factory/candidate/y/def FAKE_FACTORY_RUNS='6:completed' run route 0)"
expect 'a main build runs to completion' '' "$(BUILD='true' FAKE_RUNS='6:queued' run build 0)"
# cas-3daae: run 48865209932's archive job waited 214 s behind another run's
# suite shards, lost the slot at 15 s and built hosted in 856 s.
expect 'a main push waits out suite shards on the slots, within the pickup grace' \
    'archive-mode=self-hosted' "$(FAKE_FACTORY_RUNS='6:completed:in_progress' run route 0)"
expect 'a factory push routes hosted while suite shards hold the slots' 'archive-mode=hosted' \
    "$(REF=refs/heads/factory/candidate/y/def FAKE_FACTORY_RUNS='6:completed:in_progress' run route 0)"

# cas-2759: the suite shards collapse onto the slots that started the probe run.
slots() { CI_HEAVY_SLOTS="${CI_HEAVY_SLOTS:-2}" FAKE_CALLS="$tmp/calls" HEAVY_PICKUP_SECONDS="${HEAVY_PICKUP_SECONDS:-1}" HEAVY_POLL_SECONDS="${HEAVY_POLL_SECONDS:-0}" SHARDS="${SHARDS:-[1, 2, 3, 4, 5, 6]}" run slots 0; }
: >"$tmp/calls"
expect 'two free slots take two shards, on a probe of the pushed branch' $'shards=[1,2]\nshard-slots=true' \
    "$(REF=refs/heads/factory/candidate/y/def FAKE_PROBE='7:0 8:0' slots)"
expect 'the probe run is dispatched for the Linux slots on the branch' 1 \
    "$(grep -c 'mac-ci-runner-probe.yml/dispatches -f ref=factory/candidate/y/def -f inputs\[linux\]=true' "$tmp/calls")"
expect 'one configured slot takes one shard though two probes start' $'shards=[1]\nshard-slots=true' \
    "$(CI_HEAVY_SLOTS=1 FAKE_PROBE='7:0 8:0' slots)"
expect 'one free slot takes one shard' $'shards=[1]\nshard-slots=true' "$(FAKE_PROBE='7:0 -' slots)"
expect 'a selected single shard never takes two slots' $'shards=[1]\nshard-slots=true' "$(SHARDS='[1]' FAKE_PROBE='7:0 8:0' slots)"
expect 'no free slot leaves the shards hosted' '' "$(FAKE_PROBE='- -' slots)"
expect 'a failed probe dispatch leaves the shards hosted' '' "$(FAKE_DISPATCH=fail FAKE_PROBE='7:0 8:0' slots)"
expect 'one slot running both probes is one free slot' $'shards=[1]\nshard-slots=true' "$(FAKE_PROBE='7:0 7:0' slots)"
expect 'a probe picked up after the pickup grace is not a free slot' $'shards=[1]\nshard-slots=true' "$(FAKE_PROBE='7:0 8:5' slots)"
began=$SECONDS
expect 'a busy slot ends the wait at the pickup grace, not a poll later' '' \
    "$(HEAVY_PICKUP_SECONDS=2 HEAVY_POLL_SECONDS=30 FAKE_PROBE='- -' slots)"
expect 'the wait for a slot stayed within the pickup grace' 1 "$(( SECONDS - began < 10 ))"
# cas-3daae: 25 of 33 slot shard placements on 2026-12-11 had another run
# active, and eight of the nine late main archive pickups waited behind them.
: >"$tmp/calls"
expect 'another active run keeps the shards hosted, off free slots' '' "$(CI_HEAVY_SLOTS=1 FAKE_FACTORY_RUNS='6:completed' FAKE_PROBE='7:0 8:0' slots)"
expect 'an unreadable run list keeps the shards hosted' '' "$(FAKE_RUNS=error FAKE_PROBE='7:0 8:0' slots)"
expect 'shards kept hosted dispatch no probe run' 0 "$(grep -c dispatches "$tmp/calls" || true)"
expect 'with three slots, another run holding two shards leaves one slot to the shards' $'shards=[1]\nshard-slots=true' \
    "$(CI_HEAVY_SLOTS=3 FAKE_FACTORY_RUNS='6:completed:in_progress:queued' FAKE_PROBE='7:0 8:0' slots)"
expect 'with two slots, another active run leaves one slot to the shards' $'shards=[1]\nshard-slots=true' \
    "$(FAKE_FACTORY_RUNS='6:completed' FAKE_PROBE='7:0 8:0' slots)"

if [[ "$(uname -s)" == Linux ]]; then
    # Replay the upload tail without sleeping or shortening the compile poll.
    expect 'adopts only after the uploading job succeeds' 'adopted=true' "$(
        sleep() { echo "$1" >>"$FAKE_STATES.polls"; }
        export -f sleep
        HEAVY_POLL_SECONDS=10 run adopt 1 'queued - 10 0 missing' 'in_progress - 60 3 missing' \
            'in_progress - 180 3 uploading' 'in_progress - 198 3 success' 'completed success 200'
    )"
    expect 'polls faster during upload and finalization' $'10\n10\n2\n2' "$(cat "$tmp/states.polls")"
    : >"$tmp/retry"
    expect 'reruns always build hosted' 'adopted=false' \
        "$(ATTEMPT=2 FAKE_CALLS="$tmp/retry" run adopt 1 'completed success 100')"
    expect 'reruns query neither sibling jobs nor old artifacts' '' "$(cat "$tmp/retry")"
    expect 'a delayed first-attempt listing can still prove the upload' 'adopted=true' \
        "$(run adopt 1 hosted-only 'completed success 100')"
    : >"$tmp/unproven"
    expect 'a missing sibling gets a bounded pickup grace' 'adopted=false' \
        "$(FAKE_CALLS="$tmp/unproven" HEAVY_PICKUP_SECONDS=0 run adopt 1 hosted-only)"
    # Run 51078570717 rebuilt an uploaded archive: it read the job list as the heavy job ended.
    expect 'waits for the upload conclusion of a job that just completed' 'adopted=true' \
        "$(run adopt 1 'completed success 100 3 unsettled' 'completed - 100' 'completed success 100')"
    expect 'a cancelled heavy job is taken over without waiting' 'adopted=false' \
        "$(run adopt 1 'completed cancelled 100 3 unsettled')"
    expect 'the takeover warning shows the state it was decided on' 1 \
        "$(grep -c '::warning .*completed|cancelled|.*Z|.*Z|' "$tmp/log")"
    for upload in skipped failure; do
        expect "rejects a failed upload at once ($upload)" 'adopted=false' \
            "$(FAKE_CALLS="$tmp/unproven" run adopt 1 "completed success 100 3 $upload")"
    done
    for upload in unsettled missing null empty duplicate; do
        expect "rejects an upload that stays unproven ($upload)" 'adopted=false' \
            "$(HEAVY_SETTLE_SECONDS=1 FAKE_CALLS="$tmp/unproven" run adopt 1 "completed success 100 3 $upload")"
    done
    expect 'two matching jobs on different pages cannot establish ownership' 'adopted=false' \
        "$(FAKE_CALLS="$tmp/unproven" FAKE_PAGE=ambiguous run adopt 1 'completed success 100')"
    expect 'unproven uploads never query artifacts' 0 "$(grep -c /artifacts "$tmp/unproven" || true)"
    expect 'finds a successful heavy upload on the second page' 'adopted=true' \
        "$(FAKE_PAGE=second run adopt 1 'completed success 100')"
    expect 'an expired full archive cannot be adopted' 'adopted=false' "$(run adopt expired 'completed success 100')"
    expect 'a selected archive cannot be adopted as full' 'adopted=false' "$(run adopt selected 'completed success 100')"
    expect 'an artifact API error retries the lookup' 'adopted=true' "$(run adopt transient 'completed success 100')"
    expect 'takes over when the heavy job succeeded without the archive' 'adopted=false' \
        "$(run adopt 0 'completed success 280')"
    expect 'takes over when the heavy build failed' 'adopted=false' \
        "$(run adopt 1 'completed failure 120')"
    expect 'takes over when the heavy job was skipped' 'adopted=false' \
        "$(run adopt 0 'completed skipped 5')"
    expect 'waits past the old 15s cutoff for an on-time slot' 'adopted=true' \
        "$(run adopt 1 'queued - 60' 'completed success 400 89')"
    expect 'takes over at the 90s deadline for an offline slot' 'adopted=false' \
        "$(run adopt 1 'queued - 90')"
    expect 'takes over a job picked up after the grace (the slot skips it)' 'adopted=false' \
        "$(run adopt 1 'in_progress - 100 90')"
    expect 'reads the heavy job under a merge-queue caller prefix' 'adopted=true' \
        "$(FAKE_PREFIX='Merge queue proof / ' run adopt 1 'completed success 200 3')"
    expect 'a transient API error and 600s since queueing never race a running slot' 'adopted=true' \
        "$(run adopt 1 'in_progress - 600 80' error 'completed success 610 80')"
    expect 'a jobs API error never adopts an artifact before checking job failure' 'adopted=false' \
        "$(run adopt 1 error 'completed failure 200')"
    expect 'a fifth upload field does not corrupt the pickup timestamp' 'skip=false' "$(run late 0 'in_progress - 100 89 skipped')"
    expect 'a job without steps still has a pickup timestamp' 'skip=false' "$(run late 0 'in_progress - 100 89 missing')"
    expect 'skips at the same deadline as hosted takeover' 'skip=true' "$(run late 0 'in_progress - 100 90')"
    expect 'skips when its own state is unreadable' 'skip=true' "$(run late 0 error)"
    expect 'a factory build yields the slot to a waiting main heavy job' 'yielded=true' \
        "$(REF=refs/heads/factory/candidate/y/def BUILD='sleep 47; true' HEAVY_POLL_SECONDS=1 FAKE_RUNS='6:queued' run build 0)"
else
    printf 'SKIP heavy archive adoption, pickup timing and yield: GNU date and setsid required\n'
fi

printf '%s passed, %s failed\n' "$pass" "$fail"
(( fail == 0 ))
