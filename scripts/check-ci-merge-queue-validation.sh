#!/usr/bin/env bash
set -euo pipefail

output="${GITHUB_OUTPUT:?GITHUB_OUTPUT is required}"
event="${GITHUB_EVENT_NAME:-}"
ref="${GITHUB_REF:-}"
repository="${GITHUB_REPOSITORY:-}"

printf 'run-fast-validation=true\n' >>"$output"

if [[ "$event" != "push" || "$ref" != "refs/heads/main" ]]; then
    echo "Merge-queue tree dedupe applies only to main pushes; running Fast Validation for ${event:-unknown} ${ref:-unknown}."
    exit 0
fi

tree_hash="$(git rev-parse 'HEAD^{tree}')"
printf 'tree-hash=%s\n' "$tree_hash" >>"$output"
marker="merge-queue-validated-tree-$tree_hash"

if [[ -z "$repository" ]] || ! command -v gh >/dev/null || ! command -v jq >/dev/null; then
    echo "::warning::Merge-queue validation lookup prerequisites unavailable; running Fast Validation."
    exit 0
fi

if ! artifacts="$(gh api "/repos/$repository/actions/artifacts?name=$marker&per_page=100" 2>/dev/null)"; then
    echo "::warning::Could not query merge-queue validation receipts; running Fast Validation."
    exit 0
fi

# cas-46b9: main reuses only a qualifying full proof. The tree's receipt must
# come from a completed factory push (factory/** including candidate refs) in
# which every job .github/landing-receipt.json requires succeeded, every k/M
# member of a job family included. A merge_group run tests a selection, a
# lint-only or docs-only run skips the suite, and a cancelled required shard
# proves nothing: each runs the main-push suite. A cancelled optional job does
# not disqualify a run whose required jobs all passed (cas-f0b3).
policy="$(git rev-parse --show-toplevel)/.github/landing-receipt.json"
if [[ ! -f "$policy" ]]; then
    echo "::warning::No landing-receipt policy at $policy; running Fast Validation."
    exit 0
fi

qualifying_jobs() {
    jq -e --slurpfile policy "$policy" '
        [.jobs[] | {job: (.name | split(" / ") | last), status, conclusion}] as $jobs
        | all($policy[0].required_jobs[]; . as $pattern
            | ($pattern | endswith("*")) as $family
            | [$jobs[] | select(if $family then (.job | startswith($pattern | .[:-1])) else .job == $pattern end)] as $matched
            | ($matched | length) > 0
              and all($matched[]; .status == "completed" and .conclusion == "success")
              and (if $family then
                    [$matched[] | .job | split(" ") | last | split("/") | map(tonumber? // -1)] as $members
                    | all($members[]; length == 2)
                      and ($members | map(.[1]) | unique | length) == 1
                      and ($members | map(.[0]) | sort) == [range(1; $members[0][1] + 1)]
                  else true end))' >/dev/null
}

# cas-073a: `cas release precheck` dispatches ci.yml on precheck/<SHA>, which
# runs the same whole graph on hosted runners. That run vouches like a factory
# push only when GitHub's own records show this repository's ci.yml succeeded
# on the branch named for its head commit, and that commit has this exact
# tree. Any other dispatch, a cancelled run or a different tree does not.
precheck_run() {
    IFS=$'\t' read -r precheck_attempt precheck_head < <(jq -er --arg repo "$repository" '
        select(.status == "completed" and .conclusion == "success" and .run_attempt == 1
            and .event == "workflow_dispatch" and .path == ".github/workflows/ci.yml"
            and .repository.full_name == $repo and .head_repository.full_name == $repo
            and .head_branch == "precheck/\(.head_sha)") | [.run_attempt, .head_sha] | @tsv' <<<"$run") || return 1
    [[ "$precheck_attempt" =~ ^[0-9]+$ && "$precheck_head" =~ ^[0-9a-f]{40}$ ]] || return 1
    [[ "$(gh api "/repos/$repository/git/commits/$precheck_head" 2>/dev/null | jq -r '.tree.sha')" == "$tree_hash" ]]
}

# GitHub relists the jobs a rerun carries over under the new attempt with new
# job IDs (run 51814594424), so a rerun cannot show one attempt that ran the
# whole suite. A precheck vouches only on its first attempt, with that
# attempt's complete job list bound to this run and the checked commit.
one_attempt() {
    jq -e --argjson run "$run_id" --argjson attempt "$precheck_attempt" --arg head "$precheck_head" '
        .total_count == (.jobs | length)
        and all(.jobs[]; .run_id == $run and .run_attempt == $attempt and .head_sha == $head)' >/dev/null
}

mapfile -t run_ids < <(jq -r '.artifacts[] | select(.expired == false) | .workflow_run.id // empty' <<<"$artifacts")
for run_id in "${run_ids[@]}"; do
    [[ "$run_id" =~ ^[0-9]+$ ]] || continue
    if ! run="$(gh api "/repos/$repository/actions/runs/$run_id" 2>/dev/null)"; then
        continue
    fi
    reuse_source=factory
    jobs_path="jobs?filter=latest&per_page=100"
    if ! jq -e 'select(.status == "completed" and (.conclusion == "success" or .conclusion == "cancelled")
            and .event == "push" and ((.head_branch // "") | startswith("factory/")))' <<<"$run" >/dev/null; then
        precheck_run || continue
        reuse_source=precheck
        jobs_path="attempts/$precheck_attempt/jobs?per_page=100"
    fi
    if ! jobs="$(gh api "/repos/$repository/actions/runs/$run_id/$jobs_path" 2>/dev/null)" \
            || ! qualifying_jobs <<<"$jobs" \
            || { [[ "$reuse_source" == precheck ]] && ! one_attempt <<<"$jobs"; }; then
        echo "Run $run_id carries the tree receipt but is not a qualifying full proof; not reusing it."
        continue
    fi
    run_url="$(jq -r '.html_url' <<<"$run")"
    if [[ "$run_url" == https://* ]]; then
        printf 'run-fast-validation=false\nreuse-source=%s\nvalidating-run-id=%s\nprior-run-url=%s\n' "$reuse_source" "$run_id" "$run_url" >>"$output"
        echo "::notice title=Fast Validation deduplicated::Tree $tree_hash already passed every required job in $reuse_source run $run_id ($run_url); reusing its Rust proof."
        exit 0
    fi
done

echo "No qualifying full factory or precheck receipt exists for tree $tree_hash; running Fast Validation."
