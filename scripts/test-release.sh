#!/usr/bin/env bash
set -euo pipefail
# A git hook (the pre-push fast rows) exports GIT_DIR and friends. A fixture
# `git init` would then reinitialise the real repository (cas-f95b), so drop
# every repository-local git variable before touching a fixture repository.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars)

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/test-release.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

pass=0
fail=0
ok() { printf 'ok   %s\n' "$1"; pass=$((pass + 1)); }
bad() { printf 'FAIL %s\n' "$1"; fail=$((fail + 1)); }
check() { if eval "$1"; then ok "$2"; else bad "$2"; fi; }

mkdir -p "$tmp/bin"
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"${FAKE_GH_LOG:?}"
state="${FAKE_GH_STATE:?}"
case "$1 $2" in
  "repo view") echo example/repo ;;
  "release view") exit 1 ;;
  "release create") ;;
  "workflow run")
    # FAKE_MOVE_MAIN_ON_DISPATCH: another delivery lands on main (a changed tree)
    # right after the cut's own dispatch, as cas-0ba7 did on Dec 9.
    if [[ -n "${FAKE_MOVE_MAIN_ON_DISPATCH:-}" && ! -f "$state/moved-on-dispatch" ]]; then
        touch "$state/moved-on-dispatch"
        blob="$(printf 'main moved while the release waited\n' | git -C "$FAKE_MOVE_MAIN_ON_DISPATCH" hash-object -w --stdin)"
        tree="$(git -C "$FAKE_MOVE_MAIN_ON_DISPATCH" ls-tree main | awk -v b="$blob" '$4 == "app.txt" { $3 = b } { printf "%s %s %s\t%s\n", $1, $2, $3, $4 }' | git -C "$FAKE_MOVE_MAIN_ON_DISPATCH" mktree)"
        git -C "$FAKE_MOVE_MAIN_ON_DISPATCH" update-ref refs/heads/main "$(git -C "$FAKE_MOVE_MAIN_ON_DISPATCH" commit-tree "$tree" -p main -m 'main moves after the cut dispatch')"
    fi
    all="$*"; ref="${all#*--ref }"; ref="${ref%% *}"
    runs="$(cat "$state/prebuild-runs" 2>/dev/null || echo '[]')"
    id=$((901 + $(jq length <<<"$runs")))
    jq -c --argjson id "$id" --arg sha "$(git ls-remote origin "refs/heads/$ref" | cut -f1)" \
        '. + [{id: $id, head_sha: $sha, conclusion: null}]' <<<"$runs" >"$state/prebuild-runs.new"
    mv "$state/prebuild-runs.new" "$state/prebuild-runs"
    echo '{"jobs":[{"name":"Prebuild Linux x86_64","conclusion":null,"steps":[{"name":"Build","conclusion":null},{"name":"Upload artifact","conclusion":null}]}]}' >"$state/jobs-$id.json" ;;
  "api --paginate")
    # check-release-pr-admission.sh reads the jobs of a main-push run that built.
    echo '{"name":"Fast Validation — suite archive build","conclusion":"success"}'
    echo '{"name":"Fast Validation","conclusion":"success","steps":[]}' ;;
  "api repos/"*)
    if [[ "$2" == repos/example/repo/actions/workflows/ci.yml/runs\?head_sha=* ]]; then
      # Every main commit built, unless FAKE_BUILT_AT names the only one that did.
      sha="${2#*head_sha=}"; sha="${sha%%&*}"
      if [[ -n "${FAKE_MOVE_MAIN_IN:-}" && ! -f "$state/moved" ]]; then
        touch "$state/moved"
        git -C "$FAKE_MOVE_MAIN_IN" update-ref refs/heads/main "$(git -C "$FAKE_MOVE_MAIN_IN" commit-tree 'main^{tree}' -p main -m 'main moves after admission')"
      fi
      [[ -n "${FAKE_BUILT_AT:-}" && "$sha" != "$FAKE_BUILT_AT" ]] || echo 4242
    elif [[ "$2" == repos/example/repo/actions/workflows/release-prebuild.yml/runs\?* ]]; then
      # The real API filters by head_sha; runs a test preloads without one match any.
      sha="${2#*head_sha=}"; [[ "$sha" != "$2" ]] && sha="${sha%%&*}" || sha=""
      jq -c --arg sha "$sha" '{workflow_runs: [.[] | select($sha == "" or .head_sha == null or .head_sha == $sha)]}' \
          <<<"$(cat "$state/prebuild-runs" 2>/dev/null || echo '[]')" | jq -r "${!#}"
    elif [[ "$2" == repos/example/repo/actions/runs/*/jobs ]]; then
      id="${2#*/runs/}"
      jq -r "${!#}" "$state/jobs-${id%/jobs}.json"
    elif [[ "$2" == "repos/example/repo/actions/runs?head_sha=$(git rev-parse origin/main)&per_page=100" ]]; then
      if [[ -f "$state/main-runs" ]]; then cat "$state/main-runs"; else echo '[{"workflow_runs":[]}]'; fi
    elif [[ "$2" == */pulls ]]; then echo '{}'
    elif [[ "${FAKE_MAIN_CI:-green}" == missing ]]; then echo '[{"check_runs":[]}]'
    else
      sha="${2#*/commits/}"
      sha="${sha%%/*}"
      if [[ "$sha" == "$(git rev-parse origin/main)" ]]; then
        if [[ -f "$state/main-checks" ]]; then
          if [[ "$2" == *'filter=all'* ]]; then cat "$state/main-checks"; else jq '.[0:1]' "$state/main-checks"; fi
          exit
        fi
        result="${FAKE_MAIN_CI:-success}"
      elif [[ -f "$state/pending" ]]; then
        rm "$state/pending"
        result=pending
      else
        result="${FAKE_CANDIDATE_CHECK:-success}"
      fi
      jq -cn --arg sha "$sha" --arg result "$result" \
        '[{check_runs:[{name:"Fast Validation",head_sha:$sha,status:(if $result == "pending" then "in_progress" else "completed" end),conclusion:(if $result == "pending" then null elif $result == "green" then "success" else $result end)}]}]'
    fi ;;
  "pr list") [[ -f "$state/pr" ]] && cat "$state/pr" || true ;;
  "pr create") echo 77 >"$state/pr"; echo https://example.test/pull/77 ;;
  "pr edit") ;;
  "pr ready") rm "$state/draft" ;;
  "pr merge")
    if [[ -f "$state/draft" ]]; then
      echo 'GraphQL: Pull request is a draft (enablePullRequestAutoMerge)' >&2
      exit 1
    fi
    if [[ -n "${FAKE_UPDATE_RESTRICTED:-}" && " $* " != *' --admin '* ]]; then
      echo 'the base branch policy prohibits the merge' >&2
      exit 1
    fi
    [[ "${FAKE_MERGE_EXIT:-0}" == 0 ]] && touch "$state/admitted"
    exit "${FAKE_MERGE_EXIT:-0}" ;;
  "pr checks") cat "${FAKE_PR_CHECKS_JSON:?}" ;;
  "api graphql")
    [[ "${*: -2:1}" == --jq ]] || exit 1
    jq -n --argjson draft "$(test -f "$state/draft" && echo true || echo false)" \
      --argjson admitted "$(test -f "$state/admitted" && echo true || echo false)" \
      --argjson queue "${FAKE_QUEUE_ENABLED:-true}" \
      --argjson auto "${FAKE_AUTO_MERGE:-false}" \
      --argjson required "${FAKE_REQUIRED_CHECKS:-[\"Fast Validation\"]}" '
        {data: {repository: {pullRequest: {
          state: (if $admitted and ($queue | not) then "MERGED" else "OPEN" end),
          isDraft: $draft, isMergeQueueEnabled: $queue,
          autoMergeRequest: (if $auto and ($admitted | not) then {enabledAt: "2026-12-07T00:00:00Z"} else null end),
          mergeQueueEntry: (if $admitted and $queue then {state: "QUEUED"} else null end),
          baseRef: {refUpdateRule: null, rules: {pageInfo: {hasNextPage: false}, nodes:
            (if $required == [] then [{parameters: null}] else
              [{parameters: {requiredStatusChecks: ($required | map({context: .}))}}] end)}}
        }}}}' | jq -c "${!#}" ;;
  *) echo "unexpected fake gh invocation: $*" >&2; exit 2 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

cat >"$tmp/bin/cas" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"${FAKE_CAS_LOG:?}"
[[ -z "${FAKE_CROWN_REFUSED:-}" || "$1 $2 $3" != 'factory crown require' ]] || exit 75
[[ -z "${FAKE_SENSOR_BROKEN:-}" || "$1" != scorecard ]] || { echo 'scorecard: 1 sensor(s) BROKEN' >&2; exit 76; }
[[ "$1 $2" == 'gates record-refusal' ]]
EOF
chmod +x "$tmp/bin/cas"
export CAS_BIN="$tmp/bin/cas" FAKE_CAS_LOG="$tmp/cas.log"
unset CAS_ROOT

export GH_BIN="$tmp/bin/gh"
export FAKE_GH_LOG="$tmp/gh.log"
export FAKE_GH_STATE="$tmp/state"
export RELEASE_DATE=2026-10-15
export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=Test GIT_COMMITTER_EMAIL=test@example.com
mkdir -p "$FAKE_GH_STATE"
export FAKE_PR_CHECKS_JSON="$tmp/checks-green.json"
echo '[{"name":"Scoped Validation (fast)","bucket":"pass","link":"https://example.test/actions/runs/1/job/11"},{"name":"Scoped Validation (factory/PR)","bucket":"skipping","link":"https://example.test/actions/runs/1/job/12"}]' >"$FAKE_PR_CHECKS_JSON"

crates=(cas-types cas-search cas-store cas-core cas-mcp)

write_tree() {
    local root="$1" version="$2" crate
    mkdir -p "$root/cas-cli" "$root/scripts" "$root/docs/release-notes" "$root/.claude"
    echo base-map >"$root/.claude/CODEMAP.md"
    printf '[package]\nname = "cas"\nversion = "%s"\n\n[dependencies]\nserde = "1"\n' "$version" \
        >"$root/cas-cli/Cargo.toml"
    {
        printf 'version = 4\n\n'
        printf '[[package]]\nname = "cas"\nversion = "%s"\n\n' "$version"
        for crate in "${crates[@]}"; do
            mkdir -p "$root/crates/$crate"
            printf '[package]\nname = "%s"\nversion = "%s"\n' "$crate" "$version" >"$root/crates/$crate/Cargo.toml"
            printf '[[package]]\nname = "%s"\nversion = "%s"\n\n' "$crate" "$version"
        done
        printf '[[package]]\nname = "cas-diffs"\nversion = "0.1.0"\n'
    } >"$root/Cargo.lock"
    cat >"$root/CHANGELOG.md" <<EOF2
# Changelog

## [Unreleased]

### Fixed — Releases

- **Release preparation** — Prepare from main.

## [$version] - 2026-10-14

- The base release.
EOF2
    cp "$script_dir/release.sh" "$script_dir/release_changelog.py" "$script_dir/release-train-announce.py" "$script_dir/github_queue_health.py" "$script_dir/github-queue-health.graphql" "$script_dir/classify-ci-diff.sh" "$script_dir/doc-fragments.py" "$script_dir/find-release-prebuild.sh" "$script_dir/release-files.sh" "$script_dir/check-release-pr-admission.sh" "$root/scripts/"
    # Real, dependency-free npm boundary: the fixture build embeds the crate
    # version just as Commander's Vite config does. No npm/Git calls are mocked.
    mkdir -p "$root/hub-web/dist"
    printf 'base styles\n' >"$root/hub-web/dist/app.css"
    printf '{"name":"release-web-fixture","version":"1.0.0","private":true,"scripts":{"build":"node build.cjs"}}\n' >"$root/hub-web/package.json"
    printf '{"name":"release-web-fixture","version":"1.0.0","lockfileVersion":3,"packages":{"":{"name":"release-web-fixture","version":"1.0.0"}}}\n' >"$root/hub-web/package-lock.json"
    cat >"$root/hub-web/build.cjs" <<'JS'
const fs = require('node:fs');
const version = /^version = "([^"]+)"/m.exec(fs.readFileSync('../cas-cli/Cargo.toml', 'utf8'))[1];
const sources = fs.readdirSync('..').filter(name => name.endsWith('.txt')).sort().map(name => ({ name, content: fs.readFileSync(`../${name}`, 'utf8') }));
fs.mkdirSync('dist', { recursive: true });
fs.writeFileSync('dist/app.js', `const version = "${version}";\nconst sources = ${JSON.stringify(sources)};\n`);
JS
    echo base >"$root/app.txt"
    (cd "$root/hub-web" && node build.cjs)
}

write_valid_draft() {
    local path="$1" name="${1##*/}"
    name="${name%.md}" # a file name in the body would trip the hub's unattached-file rule
    cat >"$path" <<'EOF2'
```text
*Live on production — User — Cassy v{{VERSION}}*
Was: DRAFT_NAME release notes were harder to use. → Now: this release is easier to use.
```

```text
• *Clearer flow* — The release is easier to follow.
```

```text
*Live on production — Dev — Cassy v{{VERSION}}*
Was: release prep lacked one check. → Now: release prep runs it before the PR.
```

```text
• *Release check* — The release cut validates the draft before publishing.
```
EOF2
    sed "s/DRAFT_NAME/$name/" "$path" > "$path.tmp" && mv "$path.tmp" "$path"
}

git init --quiet --bare -b main "$tmp/origin.git"
git init --quiet -b main "$tmp/seed"
write_tree "$tmp/seed" 9.99.0
git -C "$tmp/seed" add -A
git -C "$tmp/seed" commit --quiet -m base
git -C "$tmp/seed" remote add origin "$tmp/origin.git"
git -C "$tmp/seed" push --quiet origin main
git -C "$tmp/seed" tag -a v9.99.0 -m v9.99.0
git -C "$tmp/seed" push --quiet origin v9.99.0

run() { (cd "$1" && shift && ./scripts/release.sh "$@"); }
fixture() {
    git clone --quiet "$tmp/origin.git" "$1"
    write_valid_draft "$tmp/notes.md"
    export FAKE_GH_STATE="$1/.git/fake-gh"
    mkdir -p "$FAKE_GH_STATE"
    : >"$FAKE_GH_LOG"
    : >"$FAKE_CAS_LOG"
}

worktrees() { git -C "$1" worktree list --porcelain | grep -c '^worktree '; }

fixture "$tmp/dry"
mkdir -p "$tmp/dry/docs/release-reports"
printf 'carried report\n' >"$tmp/dry/docs/release-reports/v9.99.0.md"
before="$(git -C "$tmp/dry" rev-parse HEAD)"
tree_before="$(git -C "$tmp/dry" status --porcelain)"
run "$tmp/dry" --dry-run --hotfix --notes "$tmp/notes.md" >"$tmp/dry.log" 2>&1 || { cat "$tmp/dry.log"; exit 1; }
check '[[ "$(git -C "$tmp/dry" branch --show-current)" == main && "$(git -C "$tmp/dry" rev-parse HEAD)" == "$before" && "$(git -C "$tmp/dry" status --porcelain)" == "$tree_before" && "$(worktrees "$tmp/dry")" == 1 ]]' 'dry run leaves the invoking checkout on main with no new files'
check '[[ "$(git -C "$tmp/dry" rev-parse release/v9.99.1^)" == "$before" ]] && ! git -C "$tmp/dry" cat-file -e release/v9.99.1:docs/release-reports/v9.99.0.md 2>/dev/null' 'dry run keeps the release commit on its branch without an earlier version'"'"'s report'

fixture "$tmp/default-draft"
git -C "$tmp/default-draft" switch --quiet -c release/v9.99.1
status=0
run "$tmp/default-draft" --dry-run --hotfix >"$tmp/missing-draft.log" 2>&1 || status=$?
draft="$(run "$tmp/default-draft" --next-version --hotfix | sed -n 's/^draft=//p')"
mkdir -p "$(dirname "$tmp/default-draft/$draft")"
write_valid_draft "$tmp/default-draft/$draft"
run "$tmp/default-draft" --dry-run --hotfix >"$tmp/default-draft.log" 2>&1 || { cat "$tmp/default-draft.log"; exit 1; }
check '[[ "$status" == 1 && "$(git -C "$tmp/default-draft" rev-parse HEAD^)" == "$(git -C "$tmp/default-draft" rev-parse origin/main)" ]] && git -C "$tmp/default-draft" cat-file -e "HEAD:$draft"' 'a release branch accepts a newly written draft at the previewed path after refusing a missing draft'

# cas-a199a (the Dec 9 cut): the cut waited out a browser walk and opened a PR before
# its Fast Validation refused a main nothing had built. The refusal comes first.
fixture "$tmp/unbuilt"
built="$(git -C "$tmp/unbuilt" rev-parse HEAD)"
printf 'merged, never built\n' >"$tmp/unbuilt/app.txt"
git -C "$tmp/unbuilt" commit --quiet -am 'main moves on'
git -C "$tmp/unbuilt" push --quiet origin main
status=0
FAKE_BUILT_AT="$built" run "$tmp/unbuilt" --hotfix --notes "$tmp/notes.md" >"$tmp/unbuilt.log" 2>&1 || status=$?
check '[[ "$status" != 0 ]] && grep -Fq "the latest that did is ${built:0:10}" "$tmp/unbuilt.log" && ! git -C "$tmp/unbuilt" show-ref --verify --quiet refs/heads/release/v9.99.1 && ! grep -Eq "^(pr|workflow) " "$FAKE_GH_LOG"' 'a main base with no built Fast Validation run is refused before anything is prepared, naming the latest that built'
git -C "$tmp/origin.git" update-ref refs/heads/main "$built"

# Main moves between the admission answer and the cut: the release rests on the
# commit that was admitted, not on a main nobody asked about.
fixture "$tmp/moves"
admitted="$(git -C "$tmp/moves" rev-parse HEAD)"
status=0
FAKE_MOVE_MAIN_IN="$tmp/origin.git" run "$tmp/moves" --hotfix --notes "$tmp/notes.md" >"$tmp/moves.log" 2>&1 || status=$?
moved="$(git -C "$tmp/origin.git" rev-parse main)"
check '[[ "$status" == 0 && "$moved" != "$admitted" && "$(git -C "$tmp/moves" rev-parse release/v9.99.1^)" == "$admitted" ]] && ! git -C "$tmp/moves" merge-base --is-ancestor "$moved" release/v9.99.1' 'main moving after admission does not change what the release rests on'
git -C "$tmp/origin.git" update-ref refs/heads/main "$admitted"
git -C "$tmp/origin.git" update-ref -d refs/heads/release/v9.99.1

# A prepared release branch keeps the main it was cut from, and that main alone
# must have built. With nothing of its own it is merged up to the newest main
# (sync_with_base), so the newest main must have built before the version bump.
for own in nothing a-commit; do
    fixture "$tmp/branch-$own"
    built="$(git -C "$tmp/branch-$own" rev-parse HEAD)"
    git -C "$tmp/branch-$own" switch --quiet -c release/v9.99.1
    if [[ "$own" == a-commit ]]; then
        printf 'prepared\n' >"$tmp/branch-$own/prepared.txt"
        git -C "$tmp/branch-$own" add prepared.txt
        git -C "$tmp/branch-$own" commit --quiet -m 'prepared'
    fi
    git -C "$tmp/branch-$own" switch --quiet main
    printf 'merged, never built\n' >"$tmp/branch-$own/app.txt"
    git -C "$tmp/branch-$own" commit --quiet -am 'main moves on'
    git -C "$tmp/branch-$own" push --quiet origin main
    git -C "$tmp/branch-$own" switch --quiet release/v9.99.1
    before="$(git -C "$tmp/branch-$own" rev-parse HEAD)"
    status=0
    FAKE_BUILT_AT="$built" run "$tmp/branch-$own" --hotfix --notes "$tmp/notes.md" >"$tmp/branch-$own.log" 2>&1 || status=$?
    if [[ "$own" == nothing ]]; then
        check '[[ "$status" != 0 && "$(git -C "$tmp/branch-nothing" rev-parse HEAD)" == "$before" ]] && grep -Fq "the latest that did is ${built:0:10}" "$tmp/branch-nothing.log" && ! grep -Eq "^(pr|workflow) " "$FAKE_GH_LOG"' 'a release branch that would merge an unbuilt newer main is refused before the merge and the version bump'
    else
        check '[[ "$status" == 0 ]] && grep -q "^pr create " "$FAKE_GH_LOG" && git -C "$tmp/branch-a-commit" merge-base --is-ancestor "$built" release/v9.99.1' 'a prepared release branch keeps its built cut when a newer main has not built'
    fi
    git -C "$tmp/origin.git" update-ref refs/heads/main "$built"
    git -C "$tmp/origin.git" update-ref -d refs/heads/release/v9.99.1
done

fixture "$tmp/crown"
status=0
FAKE_CROWN_REFUSED=1 run "$tmp/crown" --dry-run --hotfix --notes "$tmp/notes.md" >"$tmp/crown.log" 2>&1 || status=$?
check '[[ "$status" != 0 ]] && ! git -C "$tmp/crown" show-ref --verify --quiet refs/heads/release/v9.99.1' 'a supervisor without the project crown cannot cut a release'

fixture "$tmp/sensor"
status=0
FAKE_SENSOR_BROKEN=1 run "$tmp/sensor" --dry-run --hotfix --notes "$tmp/notes.md" >"$tmp/sensor.log" 2>&1 || status=$?
check '[[ "$status" != 0 ]] && ! git -C "$tmp/sensor" show-ref --verify --quiet refs/heads/release/v9.99.1' 'release prep refuses while a ledger sensor is broken'

fixture "$tmp/release"
echo '[{"id":899,"conclusion":"success"},{"id":900,"conclusion":"success"}]' >"$FAKE_GH_STATE/prebuild-runs"
echo '{"jobs":[{"name":"Prebuild Linux x86_64","conclusion":"success","steps":[{"name":"Upload artifact","conclusion":"skipped"}]}]}' >"$FAKE_GH_STATE/jobs-899.json"
echo '{"jobs":[{"name":"Prebuild Linux x86_64","conclusion":"skipped","steps":[]},{"name":"Prebuild macOS ARM64","conclusion":"success","steps":[{"name":"Upload artifact","conclusion":"success"}]}]}' >"$FAKE_GH_STATE/jobs-900.json"
main="$(git -C "$tmp/release" rev-parse HEAD)"
mkdir -p "$tmp/release/docs/release-reports"
printf 'earlier report\n' >"$tmp/release/docs/release-reports/v9.99.0.md"
printf 'carried report\n' >"$tmp/release/docs/release-reports/v9.99.1.md"
printf 'refreshed map\n' >"$tmp/release/.claude/CODEMAP.md"
run "$tmp/release" --hotfix --notes "$tmp/notes.md" >"$tmp/release.log" 2>&1 || { cat "$tmp/release.log"; exit 1; }
check '[[ "$(git -C "$tmp/release" branch --show-current)" == main ]] && [[ "$(git -C "$tmp/release" rev-parse HEAD)" == "$main" ]] && [[ "$(git -C "$tmp/release" rev-parse release/v9.99.1^)" == "$main" ]]' 'release commit starts from exact green main and the checkout stays on it'
prepared_version="$(git -C "$tmp/release" show release/v9.99.1:cas-cli/Cargo.toml | python3 -c 'import sys,tomllib;print(tomllib.loads(sys.stdin.read())["package"]["version"])')"
check '[[ "$prepared_version" == 9.99.1 ]] && git -C "$tmp/release" show release/v9.99.1:hub-web/dist/app.js | grep -q 9.99.1' 'version and embedded Commander assets agree'
check '[[ "$(git -C "$tmp/origin.git" rev-parse refs/heads/release/v9.99.1)" == "$(git -C "$tmp/release" rev-parse release/v9.99.1)" ]] && grep -q "^pr create --base main --head release/v9.99.1 " "$FAKE_GH_LOG" && [[ "$(grep -c "^pr merge " "$FAKE_GH_LOG")" == 1 ]]' 'release branch pushed and admitted through main queue once'
check '[[ "$(grep -c "^workflow run release-prebuild.yml -R example/repo --ref release/v9.99.1 -f platform=linux$" "$FAKE_GH_LOG")" == 1 ]]' 'the Linux prebuild is dispatched on the pushed tip once, even after a successful seed-only and macOS-only run of that tip'
check '[[ "$(cat "$tmp/release/.git/cas/release-branch")" == release/v9.99.1 ]]' 'worker guards get the computed release branch'
check '[[ "$(git -C "$tmp/release" show release/v9.99.1:docs/release-reports/v9.99.1.md)" == "carried report" && "$(git -C "$tmp/release" show release/v9.99.1:.claude/CODEMAP.md)" == "refreshed map" ]] && [[ -z "$(git -C "$tmp/release" status --porcelain --untracked-files=no)" && "$(worktrees "$tmp/release")" == 1 ]]' 'published release carries the cut'"'"'s report and codemap and leaves the checkout clean'
check '! git -C "$tmp/release" cat-file -e release/v9.99.1:docs/release-reports/v9.99.0.md 2>/dev/null && [[ "$(git -C "$tmp/release" status --porcelain --untracked-files=all)" == "?? docs/release-reports/v9.99.0.md" && "$(<"$tmp/release/docs/release-reports/v9.99.0.md")" == "earlier report" ]] && grep -q "^release: leaving 1 file(s) that are not release files for v9.99.1 in place: docs/release-reports/v9.99.0.md" "$tmp/release.log"' 'an earlier version'"'"'s report stays in the checkout, out of the release commit, and the cut says so'
prepared="$(git -C "$tmp/release" rev-parse release/v9.99.1)"
run "$tmp/release" --hotfix --notes "$tmp/notes.md" >"$tmp/retry.log" 2>&1 || { cat "$tmp/retry.log"; exit 1; }
check '[[ "$(git -C "$tmp/release" rev-parse release/v9.99.1)" == "$prepared" ]] && [[ "$(grep -c "^pr merge " "$FAKE_GH_LOG")" == 1 && "$(grep -c "^workflow run " "$FAKE_GH_LOG")" == 1 ]]' 'prepared retry neither commits, enqueues nor dispatches the prebuild twice'
printf 'merged after the cut\n' >"$tmp/release/app.txt"
git -C "$tmp/release" commit --quiet -am 'main moves on'
git -C "$tmp/release" push --quiet origin main
run "$tmp/release" --hotfix --merge-main --notes "$tmp/notes.md" >"$tmp/merge-main.log" 2>&1 || { cat "$tmp/merge-main.log"; exit 1; }
check '[[ "$(git -C "$tmp/release" rev-parse release/v9.99.1^1)" == "$prepared" && "$(git -C "$tmp/release" rev-parse release/v9.99.1^2)" == "$(git -C "$tmp/release" rev-parse main)" ]]' '--merge-main merges the newer main'
git -C "$tmp/release" push --quiet origin "$(git -C "$tmp/release" commit-tree 'main^{tree}' -p main -m 'main moves again'):refs/heads/main"
git -C "$tmp/release" pull --quiet --ff-only origin main
run "$tmp/release" --hotfix >"$tmp/moved.log" 2>&1 || { cat "$tmp/moved.log"; exit 1; }
rebuilt="release/v9.99.1"
check '[[ "$(git -C "$tmp/release" rev-parse $rebuilt^)" == "$(git -C "$tmp/release" rev-parse main)" && "$(git -C "$tmp/origin.git" rev-parse refs/heads/$rebuilt)" == "$(git -C "$tmp/release" rev-parse $rebuilt)" && "$(git -C "$tmp/release" rev-parse $rebuilt)" != "$prepared" ]] && [[ "$(grep -c "^release: $rebuilt was cut from main " "$tmp/moved.log")" == 1 && "$(grep -c "^pr create " "$FAKE_GH_LOG")" == 1 ]] && grep -q "^release: updated PR #77 to v9.99.1" "$tmp/moved.log"' 'prepared retry after main moves rebuilds the release on the new main, publishes it, says so once and updates the same PR'
check '[[ "$(git -C "$tmp/release" show $rebuilt:docs/release-reports/v9.99.1.md)" == "carried report" && "$(git -C "$tmp/release" show $rebuilt:.claude/CODEMAP.md)" == "refreshed map" ]] && git -C "$tmp/release" show $rebuilt:docs/release-notes/2026-10-15-v9.99.1-slack.md | grep -q 9.99.1 && ! git -C "$tmp/release" cat-file -e $rebuilt:docs/release-reports/v9.99.0.md 2>/dev/null' 'the rebuilt release keeps its draft, carried report and codemap without --notes'
git -C "$tmp/release" push --quiet origin "$(git -C "$tmp/release" commit-tree 'main^{tree}' -p main -m 'main moves a third time'):refs/heads/main"
git -C "$tmp/release" pull --quiet --ff-only origin main
run "$tmp/release" --hotfix --dry-run >"$tmp/dry-rebuild.log" 2>&1 || { cat "$tmp/dry-rebuild.log"; exit 1; }
run "$tmp/release" --hotfix >"$tmp/dry-publish.log" 2>&1 || { cat "$tmp/dry-publish.log"; exit 1; }
check '[[ "$(git -C "$tmp/release" rev-parse $rebuilt^)" == "$(git -C "$tmp/release" rev-parse main)" && "$(git -C "$tmp/origin.git" rev-parse refs/heads/$rebuilt)" == "$(git -C "$tmp/release" rev-parse $rebuilt)" ]] && grep -q "^release: updated PR #77 to v9.99.1" "$tmp/dry-publish.log"' 'a dry-run rebuild followed by a normal run still updates the published branch and PR'

remote_only="$(git -C "$tmp/origin.git" commit-tree "$rebuilt^{tree}" -p "$(git -C "$tmp/origin.git" rev-parse main~1)" -m 'remote only')"
git -C "$tmp/origin.git" update-ref "refs/heads/$rebuilt" "$remote_only"
status=0
run "$tmp/release" --hotfix >"$tmp/remote-only.log" 2>&1 || status=$?
check '[[ "$status" != 0 && "$(git -C "$tmp/origin.git" rev-parse refs/heads/$rebuilt)" == "$remote_only" ]] && grep -q "^error: origin/$rebuilt is at $remote_only " "$tmp/remote-only.log"' 'a push with no rebuild refuses a divergent remote release branch, names its tip and keeps its commit'

for surface in backend commander; do
    fixture "$tmp/$surface"
    git init --quiet --bare -b main "$tmp/$surface-origin.git"
    git -C "$tmp/$surface" remote set-url origin "$tmp/$surface-origin.git"
    mkdir -p "$tmp/$surface/changelog.d" "$tmp/$surface/hub-web/src"
    printf '### Fixed — Releases\n\n- **Delivery** — Release input.\n' >"$tmp/$surface/changelog.d/cas-beef.md"
    if [[ "$surface" == backend ]]; then
        printf 'backend change\n' >"$tmp/$surface/app.txt"
    else
        printf 'document.title = "Commander";\n' >"$tmp/$surface/hub-web/src/main.ts"
    fi
    git -C "$tmp/$surface" add -A
    git -C "$tmp/$surface" commit --quiet -m "fix(cas-beef): release delivery"
    git -C "$tmp/$surface" push --quiet origin main
    status=0
    FAKE_QUEUE_ENABLED=false FAKE_REQUIRED_CHECKS='[]' run "$tmp/$surface" --hotfix --notes "$tmp/notes.md" >"$tmp/$surface.log" 2>&1 || status=$?
    if [[ "$surface" == backend ]]; then
        backend_head="$(git -C "$tmp/$surface" rev-parse release/v9.99.1)"
        check '[[ "$status" == 0 && -f "$FAKE_GH_STATE/pr" && "$(grep "^pr merge " "$FAKE_GH_LOG")" == "pr merge 77 --merge --match-head-commit $backend_head" ]] && ! grep -Fq "api repos/example/repo/commits/$backend_head/" "$FAKE_GH_LOG"' 'backend release opens and merges a PR without waiting when no checks are required'
    else
        check '[[ "$status" != 0 ]] && ! git -C "$tmp/$surface-origin.git" show-ref --verify --quiet refs/heads/release/v9.99.1 && ! grep -Eq "^pr (create|merge) " "$FAKE_GH_LOG"' 'Commander release still requires batch-QA admission before publication'
    fi
done

for result in failure missing; do
    fixture "$tmp/$result"
    before="$(git -C "$tmp/$result" rev-parse HEAD)"
    status=0
    FAKE_MAIN_CI="$result" run "$tmp/$result" --dry-run --hotfix --notes "$tmp/notes.md" >"$tmp/$result.log" 2>&1 || status=$?
    check '[[ "$status" == 0 ]] && [[ "$(git -C "$tmp/$result" rev-parse release/v9.99.1^)" == "$before" ]] && ! grep -Eq "^pr (create|merge) " "$FAKE_GH_LOG"' "$result main CI allows local release preparation"
done
for scenario in queue-green queue-with-failure no-queue-proof; do
    fixture "$tmp/$scenario"
    before="$(git -C "$tmp/$scenario" rev-parse HEAD)"
    jq -n --arg sha "$before" --arg scenario "$scenario" '
      def check($suite; $name; $status; $conclusion):
        {head_sha: $sha, check_suite: {id: $suite}, name: $name, status: $status, conclusion: $conclusion};
      [{check_runs: [check(1; "Merge queue proof / Full-set gate"; "completed"; "success"),
                    check(2; "Fast Validation"; "completed"; "cancelled"),
                    check(3; "Fast Validation"; "in_progress"; null)]}]
      + if $scenario == "queue-with-failure" then
          [{check_runs: [check(3; "Fast Validation"; "completed"; "failure")]}]
        else [] end
    ' >"$FAKE_GH_STATE/main-checks"
    jq -n --arg sha "$before" --arg scenario "$scenario" '
      def run($suite; $path; $event; $status; $conclusion):
        {head_sha: $sha, check_suite_id: $suite, path: $path, event: $event, status: $status, conclusion: $conclusion};
      [{workflow_runs: [run(1; ".github/workflows/full-validation.yml";
                            (if $scenario == "no-queue-proof" then "workflow_dispatch" else "merge_group" end);
                            "completed"; "success"),
                        run(2; ".github/workflows/ci.yml"; "push"; "completed"; "cancelled"),
                        run(3; ".github/workflows/ci.yml"; "push"; "in_progress"; null)]}]
    ' >"$FAKE_GH_STATE/main-runs"
    status=0
    run "$tmp/$scenario" --dry-run --hotfix --notes "$tmp/notes.md" >"$tmp/$scenario.log" 2>&1 || status=$?
    check '[[ "$status" == 0 ]] && [[ "$(git -C "$tmp/$scenario" rev-parse release/v9.99.1^)" == "$before" ]]' "$scenario allows local release preparation"
done
fixture "$tmp/source"
git -C "$tmp/source" checkout --quiet -b factory/source
status=0
run "$tmp/source" --hotfix --notes "$tmp/notes.md" >"$tmp/source.log" 2>&1 || status=$?
check '[[ "$status" != 0 ]] && ! grep -Eq "^pr (create|merge) " "$FAKE_GH_LOG"' 'delivery branch cannot cut a release'

fixture "$tmp/on-branch"
git init --quiet --bare -b main "$tmp/on-branch-origin.git"
git -C "$tmp/on-branch" push --quiet "$tmp/on-branch-origin.git" main
git -C "$tmp/on-branch" remote set-url origin "$tmp/on-branch-origin.git"
git -C "$tmp/on-branch" switch --quiet -c release/v9.99.1
draft="$(run "$tmp/on-branch" --next-version --hotfix | sed -n 's/^draft=//p')"
mkdir -p "$tmp/on-branch/$(dirname "$draft")" "$tmp/on-branch/docs/release-reports"
write_valid_draft "$tmp/on-branch/$draft"
printf 'earlier report\n' >"$tmp/on-branch/docs/release-reports/v9.99.0.md"
run "$tmp/on-branch" --dry-run --hotfix >"$tmp/on-branch.log" 2>&1 || { cat "$tmp/on-branch.log"; exit 1; }
check '! git -C "$tmp/on-branch" cat-file -e HEAD:docs/release-reports/v9.99.0.md 2>/dev/null && [[ "$(git -C "$tmp/on-branch" status --porcelain --untracked-files=all)" == "?? docs/release-reports/v9.99.0.md" ]]' 'a cut from a release branch leaves an earlier version'"'"'s report untracked and out of the commit'
git -C "$tmp/on-branch" push --quiet origin "$(git -C "$tmp/on-branch" commit-tree 'origin/main^{tree}' -p origin/main -m 'main moves on'):refs/heads/main"
run "$tmp/on-branch" --dry-run --hotfix --merge-main >"$tmp/on-branch-merge.log" 2>&1 || { cat "$tmp/on-branch-merge.log"; exit 1; }
check '[[ "$(grep -Em1 "^release: (leaving|merging)" "$tmp/on-branch-merge.log")" == "release: leaving 1 file(s) that are not release files for v9.99.1 in place: docs/release-reports/v9.99.0.md" ]] && grep -q "^release: merging origin/main into release/v9.99.1" "$tmp/on-branch-merge.log"' 'the notice for a report left in place comes before main merges into a prepared release branch'

fixture "$tmp/queue-refusal"
status=0
FAKE_MERGE_EXIT=1 run "$tmp/queue-refusal" --version 9.99.2 --notes "$tmp/notes.md" >"$tmp/queue-refusal.log" 2>&1 || status=$?
check '[[ "$status" != 0 ]] && git -C "$tmp/queue-refusal" rev-parse --verify --quiet refs/heads/release/v9.99.2 >/dev/null' 'queue refusal preserves prepared branch for retry'
run "$tmp/queue-refusal" --version 9.99.2 --notes "$tmp/notes.md" >"$tmp/queue-retry.log" 2>&1 || { cat "$tmp/queue-retry.log"; exit 1; }
check '[[ "$(git -C "$tmp/queue-refusal" rev-list --count origin/main..release/v9.99.2)" == 1 ]]' 'queue retry reuses the version commit'

fixture "$tmp/draft"
echo 77 >"$FAKE_GH_STATE/pr"
touch "$FAKE_GH_STATE/draft" "$FAKE_GH_STATE/pending"
printf '#!/usr/bin/env bash\nexit 0\n' >"$tmp/bin/sleep"
chmod +x "$tmp/bin/sleep"
status=0
FAKE_QUEUE_ENABLED=false FAKE_UPDATE_RESTRICTED=1 PATH="$tmp/bin:$PATH" run "$tmp/draft" --version 9.99.3 --notes "$tmp/notes.md" >"$tmp/draft.log" 2>&1 || status=$?
draft_head="$(git -C "$tmp/draft" rev-parse release/v9.99.3)"
head_checks="api repos/example/repo/commits/$draft_head/check-runs?per_page=100 --paginate --slurp"
admission="$(grep -E "^pr (create|ready|merge) |^api repos/example/repo/commits/$draft_head/" "$FAKE_GH_LOG" || true)"
check '[[ "$status" == 0 && "$admission" == "$(printf "%s\n" "pr ready 77" "$head_checks" "$head_checks" "pr merge 77 --admin --merge --match-head-commit $draft_head")" ]]' 'update-restricted ruleset with no merge queue: reused draft waits for a green required check on its exact head, then merges as admin'

fixture "$tmp/auto-merge-no-queue"
echo 77 >"$FAKE_GH_STATE/pr"
status=0
FAKE_QUEUE_ENABLED=false FAKE_AUTO_MERGE=true FAKE_UPDATE_RESTRICTED=1 run "$tmp/auto-merge-no-queue" --version 9.99.5 --notes "$tmp/notes.md" >"$tmp/auto-merge-no-queue.log" 2>&1 || status=$?
auto_head="$(git -C "$tmp/auto-merge-no-queue" rev-parse release/v9.99.5)"
check '[[ "$status" == 0 ]] && grep -Fq "api repos/example/repo/commits/$auto_head/" "$FAKE_GH_LOG" && [[ "$(grep "^pr merge " "$FAKE_GH_LOG")" == "pr merge 77 --admin --merge --match-head-commit $auto_head" ]] && [[ "$(grep -c "^workflow run " "$FAKE_GH_LOG")" == 1 ]]' 'an auto-merge request without a merge queue is not admission: the required head is checked and merged as admin, with the cut'"'"'s one prebuild dispatch'

# cas-ed41 (the Dec 9 cut): main moved after the cut dispatched its prebuild, so the merge
# commit's tree was one no prebuild had built and Linux compiled cold after the merge.
# The tree the merge will produce is built before the merge, on a branch the release
# run adopts it from by tree. The common path above dispatches exactly once.
fixture "$tmp/main-moves-before-merge"
cut_main="$(git -C "$tmp/main-moves-before-merge" rev-parse HEAD)"
status=0
FAKE_MOVE_MAIN_ON_DISPATCH="$tmp/origin.git" FAKE_QUEUE_ENABLED=false FAKE_UPDATE_RESTRICTED=1 \
    run "$tmp/main-moves-before-merge" --version 9.99.8 --notes "$tmp/notes.md" >"$tmp/main-moves-before-merge.log" 2>&1 || status=$?
moved_main="$(git -C "$tmp/origin.git" rev-parse main)"
cut_head="$(git -C "$tmp/origin.git" rev-parse refs/heads/release/v9.99.8)"
merge_ref=refs/heads/release-merge/v9.99.8
check '[[ "$status" == 0 && "$moved_main" != "$cut_main" && "$(git -C "$tmp/origin.git" rev-parse "$merge_ref^1")" == "$moved_main" && "$(git -C "$tmp/origin.git" rev-parse "$merge_ref^2")" == "$cut_head" && "$(git -C "$tmp/origin.git" rev-parse "$merge_ref^{tree}")" == "$(git -C "$tmp/origin.git" merge-tree --write-tree "$moved_main" "$cut_head")" ]]' 'a main that moved after the cut gets a branch holding the tree the release PR will merge to'
moved_log="$(grep -nE '^(workflow run|pr merge) ' "$FAKE_GH_LOG" | cut -d: -f2-)"
check '[[ "$moved_log" == "$(printf "%s\n" "workflow run release-prebuild.yml -R example/repo --ref release/v9.99.8 -f platform=linux" "workflow run release-prebuild.yml -R example/repo --ref release-merge/v9.99.8 -f platform=linux" "pr merge 77 --admin --merge --match-head-commit $cut_head")" ]]' 'the merge-tree Linux prebuild is dispatched before the PR merges, the cut one stays'
git -C "$tmp/origin.git" update-ref refs/heads/main "$cut_main"
git -C "$tmp/origin.git" update-ref -d refs/heads/release/v9.99.8
git -C "$tmp/origin.git" update-ref -d "$merge_ref" 2>/dev/null || true

fixture "$tmp/required-check-failure"
status=0
FAKE_QUEUE_ENABLED=false FAKE_CANDIDATE_CHECK=failure run "$tmp/required-check-failure" --version 9.99.4 --notes "$tmp/notes.md" >"$tmp/required-check-failure.log" 2>&1 || status=$?
failed_head="$(git -C "$tmp/required-check-failure" rev-parse release/v9.99.4)"
check '[[ "$status" == 1 && -f "$FAKE_GH_STATE/pr" ]] && grep -Fq "api repos/example/repo/commits/$failed_head/" "$FAKE_GH_LOG" && ! grep -q "^pr merge " "$FAKE_GH_LOG"' 'failed required check prevents a direct merge'

# cas-7cb0c: the supervisor's draft sits untracked in the checkout; the cut commits
# it, and the merged release must still fast-forward that checkout (G-110). A draft
# the cut rewrote ({{VERSION}} left in it) differs from the committed copy and stays.
for notes in identical differing; do
    fixture "$tmp/$notes-draft"
    git init --quiet --bare -b main "$tmp/$notes-draft-origin.git"
    git -C "$tmp/$notes-draft" push --quiet "$tmp/$notes-draft-origin.git" main
    git -C "$tmp/$notes-draft" remote set-url origin "$tmp/$notes-draft-origin.git"
    draft="docs/release-notes/2026-10-15-v9.99.6-slack.md"
    mkdir -p "$tmp/$notes-draft/docs/release-notes"
    write_valid_draft "$tmp/$notes-draft/$draft"
    [[ "$notes" == differing ]] || sed -i 's/{{VERSION}}/9.99.6/g' "$tmp/$notes-draft/$draft"
    cp "$tmp/$notes-draft/$draft" "$tmp/$notes-draft.local"
    run "$tmp/$notes-draft" --version 9.99.6 --notes "$draft" >"$tmp/$notes-draft.log" 2>&1 || { cat "$tmp/$notes-draft.log"; exit 1; }
    git -C "$tmp/$notes-draft-origin.git" update-ref refs/heads/main refs/heads/release/v9.99.6
    status=0
    git -C "$tmp/$notes-draft" pull --ff-only >"$tmp/$notes-draft-pull.log" 2>&1 || status=$?
    if [[ "$notes" == identical ]]; then
        check '[[ "$status" == 0 && -z "$(git -C "$tmp/identical-draft" status --porcelain)" ]] && git -C "$tmp/identical-draft" ls-files --error-unmatch "$draft" >/dev/null' 'an untracked notes draft the release commit holds unchanged no longer blocks the fast-forward onto the merged release'
    else
        check '[[ "$status" != 0 ]] && grep -Fq "$draft" "$tmp/differing-draft-pull.log" && cmp -s "$tmp/differing-draft.local" "$tmp/differing-draft/$draft"' 'a notes draft that differs from the committed copy is kept, and the fast-forward refuses naming it'
    fi
done

fixture "$tmp/posted-draft"
git init --quiet --bare -b main "$tmp/posted-draft-origin.git"
git -C "$tmp/posted-draft" remote set-url origin "$tmp/posted-draft-origin.git"
posted="docs/release-notes/2026-10-14-v9.99.0-slack.md"
posted_other="docs/release-notes/2026-10-13-v9.98.0-slack.md"
mkdir -p "$tmp/posted-draft/docs/release-notes"
for draft in "$posted" "$posted_other"; do
    write_valid_draft "$tmp/posted-draft/$draft"
    printf 'Linux x86_64 SHA-256: `{{LINUX_SHA256}}`\n' >>"$tmp/posted-draft/$draft"
done
git -C "$tmp/posted-draft" add "$posted" "$posted_other"
git -C "$tmp/posted-draft" commit --quiet -m 'draft the base release notes'
git -C "$tmp/posted-draft" push --quiet origin main
sed -i 's/{{LINUX_SHA256}}/0123456789abcdef/; s/{{VERSION}}/9.99.0/g' "$tmp/posted-draft/$posted" "$tmp/posted-draft/$posted_other"
cp "$tmp/posted-draft/$posted" "$tmp/posted-draft.posted"
printf 'edited by hand\n' >"$tmp/posted-draft/app.txt"
status=0
run "$tmp/posted-draft" --version 9.99.9 --notes "$tmp/notes.md" >"$tmp/posted-draft-dirty.log" 2>&1 || status=$?
git -C "$tmp/posted-draft" checkout --quiet -- app.txt
check '[[ "$status" != 0 ]] && grep -Fq "the worktree has uncommitted changes" "$tmp/posted-draft-dirty.log" && ! git -C "$tmp/posted-draft" show-ref --verify --quiet refs/heads/release/v9.99.9' 'a modified file that is not a release notes draft still refuses the cut'
status=0
run "$tmp/posted-draft" --version 9.99.9 --notes "$tmp/notes.md" >"$tmp/posted-draft.log" 2>&1 || status=$?
check '[[ "$status" == 0 ]] && git -C "$tmp/posted-draft" show "release/v9.99.9:$posted" | cmp -s - "$tmp/posted-draft.posted" && [[ -z "$(git -C "$tmp/posted-draft" status --porcelain)" ]]' 'a filled, posted draft left modified in the checkout rides the next release commit and leaves the checkout clean'
printf 'merged after the posted cut\n' >"$tmp/posted-draft/app.txt"
printf 'edited on main\n' >>"$tmp/posted-draft/$posted_other"
git -C "$tmp/posted-draft" commit --quiet -am 'main moves on'
git -C "$tmp/posted-draft" push --quiet origin main
run "$tmp/posted-draft" --version 9.99.9 --notes "$tmp/notes.md" >"$tmp/posted-draft-rebuild.log" 2>&1 || { cat "$tmp/posted-draft-rebuild.log"; exit 1; }
check '[[ "$(git -C "$tmp/posted-draft" rev-parse release/v9.99.9^)" == "$(git -C "$tmp/posted-draft" rev-parse main)" ]] && git -C "$tmp/posted-draft" show "release/v9.99.9:$posted" | cmp -s - "$tmp/posted-draft.posted"' 'rebuilding the release on a newer main keeps the posted draft'
check '[[ "$(git -C "$tmp/posted-draft" show "release/v9.99.9:$posted_other")" == "$(git -C "$tmp/posted-draft" show "main:$posted_other")" ]] && grep -Fq "main changed $posted_other since the cut" "$tmp/posted-draft-rebuild.log"' 'a posted draft main also changed keeps main'"'"'s copy and the rebuild names it'
git -C "$tmp/posted-draft-origin.git" update-ref refs/heads/main refs/heads/release/v9.99.9
git -C "$tmp/posted-draft" pull --quiet --ff-only >"$tmp/posted-draft-pull.log" 2>&1 || { cat "$tmp/posted-draft-pull.log"; exit 1; }
check 'cmp -s "$tmp/posted-draft.posted" "$tmp/posted-draft/$posted"' 'the merged release lands the posted draft on main'

# cas-7cb0c: a PR handoff that fails after the branch is pushed must leave the
# untracked --notes draft in the checkout, so rerunning the same command works.
fixture "$tmp/handoff-retry"
draft="docs/release-notes/2026-10-15-v9.99.7-slack.md"
mkdir -p "$tmp/handoff-retry/docs/release-notes"
write_valid_draft "$tmp/handoff-retry/$draft"
sed -i 's/{{VERSION}}/9.99.7/g' "$tmp/handoff-retry/$draft"
status=0
FAKE_MERGE_EXIT=1 run "$tmp/handoff-retry" --version 9.99.7 --notes "$draft" >"$tmp/handoff-retry.log" 2>&1 || status=$?
check '[[ "$status" != 0 ]] && git -C "$tmp/handoff-retry" ls-remote --exit-code origin refs/heads/release/v9.99.7 >/dev/null && [[ -f "$tmp/handoff-retry/$draft" ]]' 'a failed PR handoff leaves the untracked notes draft in the checkout'
status=0
run "$tmp/handoff-retry" --version 9.99.7 --notes "$draft" >"$tmp/handoff-retry2.log" 2>&1 || status=$?
check '[[ "$status" == 0 && ! -e "$tmp/handoff-retry/$draft" ]]' 'rerunning the same --notes command after a failed handoff finishes and then settles the draft'

git -C "$tmp/release" checkout --quiet main
git -C "$tmp/release" merge --quiet --no-ff -m 'queue landing' release/v9.99.1
git -C "$tmp/release" push --quiet origin main
landed="$(git -C "$tmp/release" rev-parse HEAD)"
export FAKE_GH_STATE="$tmp/release/.git/fake-gh"
mkdir -p "$tmp/assets"
printf 'linux fixture\n' >"$tmp/assets/cas-x86_64-unknown-linux-gnu.tar.gz"
printf 'macos fixture\n' >"$tmp/assets/cas-aarch64-apple-darwin.tar.gz"
(cd "$tmp/release" && GITHUB_REPOSITORY=example/repo "$script_dir/release-publish.sh" \
    --version 9.99.1 --sha "$landed" --assets "$tmp/assets" --notes-out "$tmp/published.md") >"$tmp/publish.log" 2>&1 || { cat "$tmp/publish.log"; exit 1; }
check '[[ "$(git -C "$tmp/origin.git" rev-parse "refs/tags/v9.99.1^{}")" == "$landed" ]] && grep -q "^release create v9.99.1 " "$FAKE_GH_LOG"' 'publisher tags and publishes the landed main commit'

printf '\n%s passed, %s failed\n' "$pass" "$fail"
test "$fail" -eq 0
