#!/usr/bin/env bash
set -euo pipefail

# Browser reuse requires both native shards from one complete hosted attempt.
# GitHub's job metadata supplies the proof, rather than branch-uploaded files.
passed_shards() {
    local run="$1" attempt="$2" head="$3" prefix="$4" jobs
    [[ "$run" =~ ^[0-9]+$ && "$attempt" =~ ^[0-9]+$ ]] || return 1
    jobs="$(gh api "repos/$repo/actions/runs/$run/attempts/$attempt/jobs?per_page=100")" || return 1
    jq -e --arg head "$head" --arg prefix "$prefix" --argjson run "$run" --argjson attempt "$attempt" '
        .jobs as $jobs | .total_count == ($jobs | length)
        and all("1/2", "2/2"; . as $shard
            | [$jobs[] | select(.name == "\($prefix)Fast Validation — Commander journeys \($shard)")] as $matches
            | ($matches | length == 1)
              and ($matches[0] | .run_id == $run and .run_attempt == $attempt and .head_sha == $head
                  and .status == "completed" and .conclusion == "success"
                  and .runner_group_name == "GitHub Actions" and .labels == ["ubuntu-latest"]
                  and ([.steps[] | select(.name == "Run Commander journeys shard \($shard)")]
                      | length == 1 and .[0].status == "completed" and .[0].conclusion == "success")))' <<<"$jobs" >/dev/null || return 1
    printf 'journeys-prior-url=%s/%s/actions/runs/%s\n' "$GITHUB_SERVER_URL" "$repo" "$run" >>"$GITHUB_OUTPUT"
}

# cas-073a: a hosted precheck (ci.yml dispatched on precheck/<its head SHA>)
# is checked here on its own run record, never on the Rust guard's word.
reuse_factory_journeys() {
    local run_id="${FACTORY_RUN_ID:-}" run attempt head route prefix tree
    [[ "$run_id" =~ ^[0-9]+$ ]] || return 1
    run="$(gh api "repos/$repo/actions/runs/$run_id")" || return 1
    IFS=$'\t' read -r attempt head route prefix < <(jq -er --arg repo "$repo" --argjson id "$run_id" '
        select(.id == $id and .repository.full_name == $repo and .head_repository.full_name == $repo
            and .status == "completed")
        | (if .event == "push" and (.head_branch | startswith("factory/"))
                and (.conclusion == "success" or .conclusion == "cancelled")
                and (.path == ".github/workflows/candidate.yml" or .path == ".github/workflows/ci.yml") then "factory"
            elif .event == "workflow_dispatch" and .head_branch == "precheck/\(.head_sha)"
                and .conclusion == "success" and .run_attempt == 1
                and .path == ".github/workflows/ci.yml" then "precheck"
            else empty end) as $route
        | [.run_attempt, .head_sha, $route, (if .path == ".github/workflows/candidate.yml" then "Full lane / " else "" end)]
        | @tsv' <<<"$run") || return 1
    [[ "$head" =~ ^[0-9a-f]{40}$ ]] || return 1
    if [[ "$route" == precheck ]]; then
        # The precheck ref is deleted once its run completes, so GitHub names the tree.
        tree="$(gh api "repos/$repo/git/commits/$head" | jq -er '.tree.sha')" || return 1
    else
        tree="$(git rev-parse "$head^{tree}")" || return 1
    fi
    [[ "$tree" == "$main_tree" ]] || return 1
    passed_shards "$run_id" "$attempt" "$head" "$prefix"
}

reuse_pr_journeys() {
    local prs pr head branch repo_id created merged parents base head_tree runs run_id attempt associations branch_prs
    prs="$(gh api "repos/$repo/commits/$sha/pulls")" || return 1
    read -r pr head branch repo_id created merged < <(jq -er --arg repo "$repo" --arg sha "$sha" '
        map(select(.merge_commit_sha == $sha and .merged_at != null
            and .base.ref == "main" and .base.repo.full_name == $repo
            and .head.repo.full_name == $repo))
        | select(length == 1) | .[0]
        | [.number, .head.sha, .head.ref, .head.repo.id, .created_at, .merged_at] | @tsv' <<<"$prs") || return 1
    [[ "$pr" =~ ^[0-9]+$ && "$repo_id" =~ ^[0-9]+$ && "$head" =~ ^[0-9a-f]{40}$ && -n "$created" && -n "$merged" ]] || return 1
    parents="$(git show -s --format=%P "$sha")" || return 1
    read -r base _ <<<"$parents"
    [[ "$parents" == "$base $head" ]] || return 1
    # The shard checks out the PR head, independent of its synthetic merge ref.
    head_tree="$(git rev-parse "$head^{tree}")" || return 1
    [[ "$head_tree" == "$main_tree" ]] || return 1

    runs="$(gh api "repos/$repo/actions/workflows/ci.yml/runs?event=pull_request&head_sha=$head&per_page=100")" || return 1
    read -r run_id attempt associations < <(jq -er --arg repo "$repo" --arg head "$head" --arg branch "$branch" \
        --arg created "$created" --arg merged "$merged" --arg base "$base" --argjson pr "$pr" --argjson repo_id "$repo_id" '
        select(.total_count == (.workflow_runs | length))
        | [.workflow_runs[] | select(.event == "pull_request" and .path == ".github/workflows/ci.yml"
            and .head_sha == $head and .head_branch == $branch
            and .head_repository.full_name == $repo and .repository.full_name == $repo
            and .created_at >= $created and .created_at <= $merged)]
        | max_by(.id) | select(.status == "completed" and .conclusion == "success"
            and .updated_at >= .created_at and .updated_at <= $merged and (.pull_requests | type == "array"))
        | select(.pull_requests == [] or (.pull_requests | length == 1 and (.[0]
            | .number == $pr and .base.ref == "main" and .base.repo.id == $repo_id
              and .base.sha == $base and .head.ref == $branch and .head.sha == $head and .head.repo.id == $repo_id)))
        | [.id, .run_attempt, (.pull_requests | length)] | @tsv' <<<"$runs") || return 1

    if [[ "$associations" == 0 ]]; then
        # GitHub sometimes omits the association (including #3002). Require
        # that the source branch has only ever had this one PR in the repo.
        branch_prs="$(gh api -X GET "repos/$repo/pulls" -f state=all \
            -f "head=${repo%%/*}:$branch" -F per_page=100)" || return 1
        jq -e --argjson pr "$pr" 'length == 1 and .[0].number == $pr' <<<"$branch_prs" >/dev/null || return 1
    fi
    passed_shards "$run_id" "$attempt" "$head" ""
}

if [[ "${GITHUB_EVENT_NAME:-}:${GITHUB_REF:-}" == push:refs/heads/main ]]; then
    repo="$GITHUB_REPOSITORY"
    sha="$GITHUB_SHA"
    main_tree="${MAIN_TREE:-}"
    if [[ "$main_tree" =~ ^[0-9a-f]{40}$ ]] && { reuse_factory_journeys || reuse_pr_journeys; }; then
        exit 0
    fi
    echo "No qualifying exact-tree proof for both Commander shards; running the journeys normally."
fi
