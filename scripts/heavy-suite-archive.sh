#!/usr/bin/env bash
# Main-push, factory-push and merge-queue suite archive on a soundwave heavy
# slot with a sequential hosted fallback. A main or queue run counts only
# other main or queue archives. A candidate yields to them, and running
# shards may finish during the pickup grace.
#
#   route  ci-diff: choose hosted when no heavy slot is available or the
#          active runs cannot be read.
#   build  heavy job: run $BUILD. On a factory ref, stop it and print
#          yielded=true as soon as a main or queue heavy job waits for the
#          slot; this run's hosted job then builds the archive.
#   late   heavy job, first step: skip=true when the slot picked the job up
#          HEAVY_PICKUP_SECONDS or more after it was queued; the hosted job
#          has already taken over by then.
#   adopt  first attempt only: wait for an on-time pickup to finish and
#          require a successful upload step and an unexpired full archive.
#          Reruns build hosted because run artifacts span attempts.
#   slots  hosted archive job, last step: print the shards that run on the
#          slots, one per slot that starts a probe job, at most two and at
#          most the slot count less what other runs keep. Each
#          other active main-push, factory-push or opted-in merge-queue run
#          keeps its slot holders (slot_holders), and at least one slot for
#          its archive, and an
#          unreadable API keeps every shard hosted (cas-3daae, cas-4939): two
#          slot shards save half a minute over six hosted ones, and a slot
#          they hold costs the next archive ten minutes of hosted build.
set -euo pipefail

mode="${1:-}"
: "${GITHUB_REPOSITORY:?}" "${GITHUB_RUN_ID:?}" "${GITHUB_OUTPUT:?}"
export HEAVY_JOB='Fast Validation — suite archive build (heavy slot)'
export HEAVY_UPLOAD_STEP='Upload full suite archive and CLI runner'
artifact='fast-validation-suite-archive'
pickup_seconds="${HEAVY_PICKUP_SECONDS:-90}"
poll_seconds="${HEAVY_POLL_SECONDS:-10}"
# cas-4939: the heavy slots are the org's online cas-ci-32core runners, read
# with CI_RUNNER_READ_TOKEN (fine-grained, org "Self-hosted runners: read"),
# because GITHUB_TOKEN cannot list org runners. Without the token, or when the
# list is unreadable, the repo variable CI_HEAVY_SLOTS, then 1.
heavy_slots=1
count_slots() {
    local ids
    if [[ -n "${CI_RUNNER_READ_TOKEN:-}" ]] && ids="$(GH_TOKEN="$CI_RUNNER_READ_TOKEN" gh api --paginate \
            "orgs/${GITHUB_REPOSITORY%%/*}/actions/runners?per_page=100" \
            --jq '.runners[] | select(.status == "online" and any(.labels[]; .name == "cas-ci-32core")) | .id')"; then
        heavy_slots="$(grep -c . <<<"$ids" || true)"
        echo "$heavy_slots heavy slot(s) online"
    elif [[ "${CI_HEAVY_SLOTS:-}" =~ ^[1-9][0-9]{0,2}$ ]]; then
        heavy_slots="$CI_HEAVY_SLOTS"
        echo "runner list unread; CI_HEAVY_SLOTS=$heavy_slots heavy slot(s)"
    fi
}

# Selects the heavy job; a merge-queue run calls ci.yml, which prefixes the
# name ("Merge queue proof / ").
heavy_filter='select(.name == env.HEAVY_JOB or (.name | endswith(" / " + env.HEAVY_JOB)))'

# Print status|conclusion|created_at|started_at|upload_conclusion|upload_status. Missing
# steps must not hide a queued or running job from the pickup check.
heavy_state() {
    gh api --paginate \
        "repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/attempts/${GITHUB_RUN_ATTEMPT:?}/jobs?per_page=100" \
        | jq -rs "[.[].jobs[] | $heavy_filter]"'
            | if length > 1 then "ambiguous"
              else .[] | [ .steps[]? | select(.name == env.HEAVY_UPLOAD_STEP) ] as $uploads
              | (if ($uploads | length) == 1 then $uploads[0] else null end) as $upload
              | [.status, .conclusion, .created_at, .started_at, $upload.conclusion, $upload.status]
              | join("|") end'
}

archive_present() {
    gh api --paginate "repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/artifacts?name=$artifact" \
        | jq -rs --arg name "$artifact" 'any(.[].artifacts[]; .name == $name and .expired == false)'
}

epoch() { date -u -d "$1" +%s; }
age_of() { echo $(( $(date -u +%s) - $(epoch "$1") )); }

# Prints "<main|factory> <run id>" for every other active main-push,
# factory-push or (with SELF_HOSTED_ENABLED=local) merge-queue run of the CI
# workflows, the only runs that use the slots. Returns 1 when the API cannot say.
active_runs() {
    local lists
    lists="$(gh api --paginate "repos/$GITHUB_REPOSITORY/actions/runs?event=push&status=in_progress&per_page=100")" || return 1
    if [[ "${SELF_HOSTED_ENABLED:-}" == local ]]; then
        lists+="$(gh api --paginate "repos/$GITHUB_REPOSITORY/actions/runs?event=merge_group&status=in_progress&per_page=100")" || return 1
    fi
    jq -rs --arg self "$GITHUB_RUN_ID" '[.[].workflow_runs[] | select(.name == "CI" and (.id | tostring) != $self)
        | if .event == "merge_group" or .head_branch == "main" then "main \(.id)"
          elif ((.head_branch // "") | startswith("factory/candidate/")) then "factory \(.id)"
          else empty end] | .[]' <<<"$lists"
}

# Prints, for every active_runs run, "run <run id>", then "<main|factory>
# <run id> <heavy job status>" while its heavy job has not completed and
# "shard <run id> <status>" for each other unfinished job on the slots.
# Returns 1 when the API cannot say.
slot_holders() {
    local runs id kind jobs
    runs="$(active_runs)" || return 1
    while read -r kind id; do
        [[ -n "$id" ]] || continue
        echo "run $id"
        jobs="$(gh api --paginate "repos/$GITHUB_REPOSITORY/actions/runs/$id/jobs?filter=latest&per_page=100")" || return 1
        jq -rs --arg kind "$kind" --arg id "$id" "[.[].jobs[] | select(.status != \"completed\")] as \$open
            | ([\$open[] | $heavy_filter][0] | select(.) | \"\\(\$kind) \\(\$id) \\(.status)\"),
              (\$open[] | select((.labels // []) | index(\"cas-ci-32core\")) | select([$heavy_filter] == [])
               | \"shard \\(\$id) \\(.status)\")" <<<"$jobs" || return 1
    done <<<"$runs"
}

case "$mode" in
    route)
        factory=false
        [[ "${GITHUB_REF:-}" == refs/heads/factory/* ]] && factory=true
        count_slots
        # With more than one slot the heavy job leaves the slot-wide
        # concurrency group (ci.yml), so this count is the only admission.
        (( heavy_slots == 1 )) || echo "heavy-slots=$heavy_slots" >>"$GITHUB_OUTPUT"
        busy=''
        if ! holders="$(slot_holders)"; then
            busy='active runs unreadable'
        else
            mains="$(grep -c '^main ' <<<"$holders" || true)"
            all="$(grep -c -E '^(main|factory|shard) ' <<<"$holders" || true)"
            # A main or queue run counts only main holders: factory builds
            # yield to it and shards finish.
            held="$all"; "$factory" || held="$mains"
            (( held < heavy_slots )) || busy="$held of $heavy_slots held: $(grep -m 1 -v '^run ' <<<"$holders" || true)"
        fi
        if [[ -n "$busy" ]]; then
            echo "::notice title=heavy archive route::heavy slots busy ($busy); building on the hosted runner"
            echo 'archive-mode=hosted' >>"$GITHUB_OUTPUT"
        else
            echo "routing the suite archive to a heavy slot"
            echo 'archive-mode=self-hosted' >>"$GITHUB_OUTPUT"
        fi
        ;;
    build)
        : "${BUILD:?}"
        if [[ "${GITHUB_REF:-}" != refs/heads/factory/* ]]; then
            exec bash --noprofile --norc -eo pipefail -c "$BUILD"
        fi
        setsid bash --noprofile --norc -eo pipefail -c "$BUILD" &
        build_pid=$!
        elapsed=0
        while kill -0 "$build_pid" 2>/dev/null; do
            sleep 1
            (( ++elapsed % poll_seconds == 0 )) && kill -0 "$build_pid" 2>/dev/null || continue
            # A waiting main or queue heavy job takes the slot; an unreadable
            # API keeps building.
            waiting="$(slot_holders 2>/dev/null | grep -m 1 -E '^main [0-9]+ (queued|waiting|pending|requested)$' || true)"
            if [[ -n "$waiting" ]]; then
                kill -TERM -- "-$build_pid" 2>/dev/null || true
                wait "$build_pid" || true
                echo "::notice title=heavy archive::yielded the heavy slot to $waiting; the hosted job builds this archive"
                echo 'yielded=true' >>"$GITHUB_OUTPUT"
                exit 0
            fi
        done
        wait "$build_pid"
        ;;
    late)
        state="$(heavy_state)" || state=''
        IFS='|' read -r _ _ created started _ <<<"$state"
        if [[ -z "$created" || -z "$started" ]]; then
            echo "::warning title=heavy archive::job state unreadable; leaving the archive to the hosted job"
            echo 'skip=true' >>"$GITHUB_OUTPUT"
            exit 0
        fi
        waited=$(( $(epoch "$started") - $(epoch "$created") ))
        if (( waited >= pickup_seconds )); then
            echo "::notice title=heavy archive::picked up after ${waited}s; the hosted job builds the archive"
            echo 'skip=true' >>"$GITHUB_OUTPUT"
        else
            echo "heavy slot picked up after ${waited}s"
            echo 'skip=false' >>"$GITHUB_OUTPUT"
        fi
        ;;
    adopt)
        if [[ "${GITHUB_RUN_ATTEMPT:?}" != 1 ]]; then
            echo 'adopted=false' >>"$GITHUB_OUTPUT"
            exit 0
        fi
        # An API outage is no evidence that the slot stopped. The workflow
        # bounds this poll separately from the runner timeout.
        deadline=$((SECONDS + pickup_seconds))
        settle_deadline=''
        while :; do
            state="$(heavy_state)" || state=unreadable
            IFS='|' read -r status conclusion created started upload_conclusion upload_status <<<"$state"
            reason=''
            case "$status" in
                ambiguous) reason="multiple heavy jobs in this attempt" ;;
                '') (( SECONDS < deadline )) || reason="no heavy job in this run attempt" ;;
                completed)
                    # A job that just completed can still lack a conclusion:
                    # give an empty one time to settle.
                    if [[ "${conclusion:-success}" != success || "${upload_conclusion:-success}" != success ]]; then
                        reason="heavy job or archive upload did not succeed"
                    elif [[ -z "$conclusion" || -z "$upload_conclusion" ]]; then
                        : "${settle_deadline:=$((SECONDS + ${HEAVY_SETTLE_SECONDS:-60}))}"
                        (( SECONDS < settle_deadline )) || reason="heavy job or archive upload has no conclusion"
                    else
                        present="$(archive_present)" || present=unreadable
                        case "$present" in
                            true)
                                echo "adopted the heavy-slot archive"
                                echo 'adopted=true' >>"$GITHUB_OUTPUT"
                                exit 0
                                ;;
                            false) reason="no unexpired full archive" ;;
                        esac
                    fi
                    ;;
                in_progress)
                    # The same pickup test as `late`: a late pickup skips its build.
                    if [[ -n "$started" ]] && (( $(epoch "$started") - $(epoch "$created") >= pickup_seconds )); then
                        reason="heavy job picked up late"
                    fi
                    # The runner enforces the heavy job's own timeout from
                    # pickup. An age measured from queueing can race it.
                    ;;
                queued|waiting|pending|requested)
                    if [[ -n "$created" ]] && (( $(age_of "$created") >= pickup_seconds )); then
                        reason="heavy job still $status after ${pickup_seconds}s"
                    fi
                    ;;
            esac
            if [[ -n "$reason" ]]; then
                echo "::warning title=heavy archive takeover::$reason (state: $state); building on the hosted runner"
                echo 'adopted=false' >>"$GITHUB_OUTPUT"
                exit 0
            fi
            # Only tighten the poll during upload and finalization. Still
            # require both conclusions before looking up the run artifact.
            if [[ "$upload_status" == in_progress || "$upload_conclusion" == success ]]; then
                sleep $(( poll_seconds < 2 ? poll_seconds : 2 ))
            else
                sleep "$poll_seconds"
            fi
        done
        ;;
    slots)
        # A shard probe is independent of the archive pickup grace.
        pickup_seconds="${HEAVY_PICKUP_SECONDS:-15}"
        : "${SHARDS:?}"
        count_slots
        if ! holders="$(slot_holders)"; then
            echo "::notice title=heavy slots::active runs unreadable; the suite shards run hosted and leave the slots to archive builds"
            exit 0
        fi
        # Each other active run keeps its slot holders, and at least one slot
        # for its archive; the probe run has two Linux jobs.
        held="$(awk 'NF { n[$2] += ($1 != "run") } END { for (id in n) t += (n[id] > 0 ? n[id] : 1); print t + 0 }' <<<"$holders")"
        cap=$(( heavy_slots - held < 2 ? heavy_slots - held : 2 ))
        if (( cap <= 0 )); then
            echo "::notice title=heavy slots::other runs keep $held of $heavy_slots heavy slot(s) ($(grep -m 1 -v '^run ' <<<"$holders" || true)); the suite shards run hosted and leave the slots to archive builds"
            exit 0
        fi
        total="$(jq length <<<"$SHARDS" 2>/dev/null)" || total=0
        want=$(( total < cap ? total : cap ))
        free=0
        if run="$(gh api -X POST "repos/$GITHUB_REPOSITORY/actions/workflows/mac-ci-runner-probe.yml/dispatches" \
                -f ref="${GITHUB_REF#refs/heads/}" -f 'inputs[linux]=true' -F return_run_details=true --jq .workflow_run_id)" \
                && [[ -n "$run" ]]; then
            deadline=$((SECONDS + pickup_seconds))
            while :; do
                free="$(gh api "repos/$GITHUB_REPOSITORY/actions/runs/$run/jobs" \
                    --jq "[.jobs[] | select(.runner_id != null and .started_at != null
                        and ((.started_at | fromdateiso8601) - (.created_at | fromdateiso8601)) < $pickup_seconds)
                        | .runner_id] | unique | length")" || free=0
                left=$((deadline - SECONDS))
                (( free >= want || left <= 0 )) && break
                sleep $(( poll_seconds < left ? poll_seconds : left ))
            done
            (( free >= 2 )) || gh api -X POST "repos/$GITHUB_REPOSITORY/actions/runs/$run/cancel" >/dev/null || true
        fi
        use=$(( free < want ? free : want ))
        if (( use > 0 )); then
            echo "$use heavy slot(s) started the probe run; the suite shards run there"
            echo "shards=$(jq -cn --argjson n "$use" '[range(1; $n + 1)]')" >>"$GITHUB_OUTPUT"
            echo 'shard-slots=true' >>"$GITHUB_OUTPUT"
        else
            echo "::notice title=heavy slots::no slot started the probe run within ${pickup_seconds}s; the suite shards run hosted"
        fi
        ;;
    *)
        echo 'usage: heavy-suite-archive.sh route|build|late|adopt|slots' >&2
        exit 2
        ;;
esac
