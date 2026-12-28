#!/usr/bin/env bash
set -euo pipefail

# Only this browser lane can reuse PR work. Ignore artifacts supplied by the PR
# and read GitHub's own workflow, attempt, job, and runner records.
reuse_journeys() {
    local repo="$GITHUB_REPOSITORY" sha="$GITHUB_SHA"
    local prs head branch head_tree main_tree runs run_id attempt jobs
    prs="$(gh api "repos/$repo/commits/$sha/pulls")" || return 1
    read -r head branch < <(jq -er --arg repo "$repo" --arg sha "$sha" '
        map(select(.merge_commit_sha == $sha and .merged_at != null
            and .base.ref == "main" and .base.repo.full_name == $repo
            and .head.repo.full_name == $repo))
        | select(length == 1) | .[0].head | [.sha, .ref] | @tsv' <<<"$prs") || return 1
    [[ "$head" =~ ^[0-9a-f]{40}$ ]] || return 1
    head_tree="$(git rev-parse "$head^{tree}")" || return 1
    main_tree="$(git rev-parse "$sha^{tree}")" || return 1
    [[ "$head_tree" == "$main_tree" ]] || return 1

    runs="$(gh api "repos/$repo/actions/workflows/ci.yml/runs?event=pull_request&head_sha=$head&per_page=100")" || return 1
    read -r run_id attempt < <(jq -er --arg repo "$repo" --arg head "$head" --arg branch "$branch" '
        [.workflow_runs[] | select(.event == "pull_request" and .path == ".github/workflows/ci.yml"
            and .head_sha == $head and .head_branch == $branch
            and .head_repository.full_name == $repo and .repository.full_name == $repo)]
        | max_by(.id) | select(.status == "completed" and .conclusion == "success")
        | [.id, .run_attempt] | @tsv' <<<"$runs") || return 1
    [[ "$run_id" =~ ^[0-9]+$ && "$attempt" =~ ^[0-9]+$ ]] || return 1

    # A rerun of one shard cannot borrow its sibling from an earlier attempt.
    jobs="$(gh api "repos/$repo/actions/runs/$run_id/attempts/$attempt/jobs?per_page=100")" || return 1
    jq -e --arg head "$head" --argjson run "$run_id" --argjson attempt "$attempt" '
        .jobs as $jobs | all("1/2", "2/2"; . as $shard
            | [$jobs[] | select(.name == "Fast Validation — Commander journeys \($shard)")] as $matches
            | ($matches | length == 1)
              and ($matches[0] | .run_id == $run and .run_attempt == $attempt and .head_sha == $head
                  and .status == "completed" and .conclusion == "success"
                  and .runner_group_name == "GitHub Actions" and .labels == ["ubuntu-latest"]
                  and any(.steps[]; .name == "Run Commander journeys shard \($shard)"
                      and .status == "completed" and .conclusion == "success")))' <<<"$jobs" >/dev/null || return 1

    printf 'journeys-prior-url=%s/%s/actions/runs/%s\n' "$GITHUB_SERVER_URL" "$repo" "$run_id" >>"$GITHUB_OUTPUT"
}

if [[ "${GITHUB_EVENT_NAME:-}:${GITHUB_REF:-}" == push:refs/heads/main ]]; then
    reuse_journeys || echo "No qualifying pull request proof for both Commander shards; running the journeys normally."
fi
