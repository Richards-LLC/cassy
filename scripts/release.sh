#!/usr/bin/env bash
# gate[C-34 release-script]: One-command release cut (scripts/release.sh)
#
set -Eeuo pipefail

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
trap 'status=$?; [[ -z "${release_worktree:-}" ]] || remove_release_worktree; gate_exit "$status" "[C-34]"' EXIT

# prepare runs in a command substitution; keep errexit there too.
shopt -s inherit_errexit
# Include commands inside prepare's substitution: Git and gh can fail without
# printing anything (notably a quiet commit with nothing to commit).
trap 'printf "error: command failed (exit %s) at line %s: %s\n" "$?" "$LINENO" "$BASH_COMMAND" >&2' ERR

usage() {
    cat <<'EOF'
Options:
  --hotfix            bump the patch version instead of the minor version
  --version <x.y.z>   use this version (must be above the base branch's)
  --notes <file>      release-notes draft to commit. Without this option, use
                      the draft added by the release branch, or the path
                      from --next-version when run on the release branch.
  --next-version      print the version and draft path, change nothing
  --no-watch          compatible alias; reminders are armed automatically
  --dry-run           prepare and commit locally; no push, no PR, and no
                      check that main's Fast Validation built the base
  --merge-main        merge a newer main into a prepared release branch; from
                      main the default rebuilds the release on the newer main
EOF
}

base="main"
kind="minor"
explicit_version=""
notes_file=""
print_only=false
dry_run=false
merge_main=false
while (($#)); do
    case "$1" in
        --hotfix) kind="patch"; shift ;;
        --version) explicit_version="${2:?--version needs x.y.z}"; shift 2 ;;
        --notes) notes_file="${2:?--notes needs a file}"; shift 2 ;;
        --next-version) print_only=true; shift ;;
        --no-watch) shift ;;
        --dry-run) dry_run=true; shift ;;
        --merge-main) merge_main=true; shift ;;
        -h|--help) usage; exit 0 ;;
        *) printf 'error: unknown argument %s\n' "$1" >&2; usage >&2; exit 1 ;;
    esac
done

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
# Progress goes to stderr: prepare's stdout is the version it prepared.
say() { printf 'release: %s\n' "$*" >&2; }

if [[ -n "$notes_file" && "$notes_file" != /* ]]; then
    # Keep the caller's directory, but resolve a missing path after finding the
    # release commit: the first run may have renamed this very draft.
    notes_file="$PWD/$notes_file"
fi

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"
invoking_root="$repo_root"
script_dir="$repo_root/scripts"
source "$script_dir/release-files.sh"
remote="${RELEASE_REMOTE:-origin}"
gh_bin="${GH_BIN:-gh}"
cas_bin="${CAS_BIN:-cas}"
release_store_root="${CAS_ROOT:-$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")/.cas}"
release_input_report="$(git rev-parse --path-format=absolute --git-path cas/release-inputs.json)"
release_date() { printf '%s\n' "${RELEASE_DATE:-$(date -u +%Y-%m-%d)}"; }

release_manifests=(
    cas-cli/Cargo.toml
    crates/cas-types/Cargo.toml
    crates/cas-search/Cargo.toml
    crates/cas-store/Cargo.toml
    crates/cas-core/Cargo.toml
    crates/cas-mcp/Cargo.toml
)
release_packages='cas|cas-types|cas-search|cas-store|cas-core|cas-mcp'
posted_drafts='docs/release-notes/*-slack.md'
release_doc_paths=(
    docs/qa/journeys.yaml
    docs/qa/bug-families
    docs/PRODUCT_OVERVIEW.md
    docs/product-overview.d
    docs/release-reports
)

[[ -z "$explicit_version" || "$explicit_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
    || die "--version must be x.y.z, got $explicit_version"

branch="$(git symbolic-ref --quiet --short HEAD)" || die "detached HEAD; check out main"

if [[ "$print_only" != true ]]; then
    crown_status=0
    crown_refusal="$("$cas_bin" factory crown require "release cut" 2>&1)" || crown_status=$?
    (( crown_status != 75 )) || die "$crown_refusal"
    # Only the dedicated status refuses: an installed cas older than the check
    # exits otherwise, and prep says so and continues.
    sensor_status=0
    sensor_refusal="$(CAS_ROOT="$release_store_root" "$cas_bin" scorecard --offline --check 2>&1 >/dev/null)" || sensor_status=$?
    (( sensor_status != 76 )) || die "$sensor_refusal"
    (( sensor_status == 0 )) || say "sensor health check did not run (cas scorecard --check exited $sensor_status)"
fi

version_at() {
    git show "$1:cas-cli/Cargo.toml" 2>/dev/null | awk -F'"' '/^version = "/ { print $2; exit }' || true
}

remote_tag_exists() {
    git ls-remote --exit-code --tags "$remote" "refs/tags/v$1" >/dev/null 2>&1
}

bump() {
    local version="$1" major minor patch
    IFS=. read -r major minor patch <<<"$version"
    case "$kind" in
        patch) printf '%s.%s.%s\n' "$major" "$minor" "$((patch + 1))" ;;
        *) printf '%s.%s.0\n' "$major" "$((minor + 1))" ;;
    esac
}

version_greater() {
    [[ "$1" != "$2" && "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n 1)" == "$1" ]]
}

# The version this release takes: one step above the base branch, skipping a
# version whose tag already exists.
next_version() {
    local base_version="$1" candidate
    if [[ -n "$explicit_version" ]]; then
        version_greater "$explicit_version" "$base_version" \
            || die "--version $explicit_version is not above $base's $base_version"
        candidate="$explicit_version"
    else
        candidate="$(bump "$base_version")"
    fi
    while remote_tag_exists "$candidate"; do
        candidate="$(bump "$candidate")"
    done
    printf '%s\n' "$candidate"
}

draft_path() { printf 'docs/release-notes/%s-v%s-slack.md\n' "$(release_date)" "$1"; }

fetch_base() {
    git fetch --quiet "$remote" "+refs/heads/$base:refs/remotes/$remote/$base" \
        || die "could not fetch $remote/$base"
}

# Drafts this branch adds relative to the base branch.
branch_drafts() {
    git diff --name-only --diff-filter=A "$remote/$base...HEAD" -- 'docs/release-notes/*-v*-slack.md'
}

our_conflict_draft=""

# 0 when sync_with_base leaves the branch on the main commit it was cut from.
keeps_cut() {
    [[ "$merge_main" != true && "$(git merge-base HEAD "$remote/$base")" != "$(git rev-parse HEAD)" ]] \
        && git merge-tree --write-tree HEAD "$remote/$base" >/dev/null 2>&1
}

# Merge the base branch in. Conflicts in the release files resolve
# mechanically; any other conflict aborts the merge and stops (exit 4).
# cas-3211: a prepared branch keeps the main commit it was cut from, the commit
# release PR admission checks. Merging a newer main would wait on that commit's
# main CI again, so it merges only on a conflict with main (another release
# landed) or with --merge-main.
sync_with_base() {
    local merge_base merge_base_version file conflicted=() other=() scratch
    if git merge-base --is-ancestor "$remote/$base" HEAD; then
        return 0
    fi
    merge_base="$(git merge-base HEAD "$remote/$base")"
    if keeps_cut; then
        say "keeping $branch on main ${merge_base:0:10}; --merge-main merges $remote/$base"
        return 0
    fi
    merge_base_version="$(version_at "$merge_base")"
    scratch="$(mktemp -d "${TMPDIR:-/tmp}/release.XXXXXX")"
    git show HEAD:CHANGELOG.md >"$scratch/ours-changelog.md"
    say "merging $remote/$base into $branch"
    if git -c core.hooksPath=/dev/null merge --no-edit --no-ff "$remote/$base" >"$scratch/merge.log" 2>&1; then
        rm -rf "$scratch"
        return 0
    fi
    mapfile -t conflicted < <(git diff --name-only --diff-filter=U)
    for file in "${conflicted[@]}"; do
        case "$file" in
            CHANGELOG.md|Cargo.lock|cas-cli/Cargo.toml|crates/cas-*/Cargo.toml|docs/release-notes/*-slack.md|hub-web/dist/*) ;;
            *) other+=("$file") ;;
        esac
    done
    if ((${#other[@]})); then
        git merge --abort
        rm -rf "$scratch"
        printf 'error: merging %s conflicts outside the release files:\n' "$remote/$base" >&2
        printf '  %s\n' "${other[@]}" >&2
        printf 'Check out %s, merge %s by hand, push, then rerun scripts/release.sh from it.\n' "$branch" "$remote/$base" >&2
        exit 4
    fi
    for file in "${conflicted[@]}"; do
        case "$file" in
            hub-web/dist/*)
                # Generated files may conflict when two releases change web
                # inputs. Take the base output (including deletions); prepare
                # regenerates it from the merged sources and bumped version.
                if git cat-file -e "$remote/$base:$file" 2>/dev/null; then
                    git restore --source="$remote/$base" --staged --worktree -- "$file"
                else
                    git rm --quiet -- "$file"
                    continue # The deletion is staged; no path remains to add.
                fi
                ;;
            CHANGELOG.md)
                git show ":3:$file" >"$scratch/base-changelog.md"
                python3 "$script_dir/release_changelog.py" rebase "$scratch/ours-changelog.md" \
                    "$scratch/base-changelog.md" "$merge_base_version" "$file"
                ;;
            docs/release-notes/*)
                # Both sides added this path: theirs is a published draft.
                our_conflict_draft="$scratch/$(basename "$file")"
                git show ":2:$file" >"$our_conflict_draft"
                git checkout --theirs -- "$file"
                ;;
            *)
                # Version lines and lock entries: take the base side of each
                # conflicting hunk only; the bump below rewrites the versions.
                git show ":2:$file" >"$scratch/ours"
                git show ":1:$file" >"$scratch/common" 2>/dev/null || : >"$scratch/common"
                git show ":3:$file" >"$scratch/theirs"
                git merge-file --theirs -q "$scratch/ours" "$scratch/common" "$scratch/theirs" || true
                cp "$scratch/ours" "$file"
                ;;
        esac
        git add -- "$file"
    done
    git -c core.hooksPath=/dev/null commit --quiet --no-edit
    say "merged $remote/$base; resolved release files: ${conflicted[*]}"
}

set_versions() {
    local version="$1" manifest
    for manifest in "${release_manifests[@]}"; do
        [[ -f "$manifest" ]] || die "missing $manifest"
        perl -0777 -i -pe "s/^version = \"[^\"]*\"/version = \"$version\"/m" "$manifest"
    done
    perl -0777 -i -pe \
        "s/(\\[\\[package\\]\\]\\nname = \"(?:$release_packages)\"\\nversion = \")[^\"]*\"/\${1}$version\"/g" \
        Cargo.lock
}

draft_source() {
    local version="$1" drafts=() default_draft
    if [[ -n "$notes_file" ]]; then
        printf '%s\n' "$notes_file"
    elif [[ -n "$our_conflict_draft" ]]; then
        printf '%s\n' "$our_conflict_draft"
    else
        mapfile -t drafts < <(branch_drafts)
        case "${#drafts[@]}" in
            0)
                [[ -z "$release_worktree" ]] \
                    || die "no release-notes draft: follow docs/release-notes/RUBRIC.md and rerun with --notes <file>"
                default_draft="$(draft_path "$version")"
                [[ -f "$default_draft" ]] \
                    || die "no release-notes draft: write $default_draft (follow docs/release-notes/RUBRIC.md) or rerun with --notes <file>"
                printf '%s\n' "$default_draft"
                ;;
            1) printf '%s\n' "${drafts[0]}" ;;
            *) die "this branch adds ${#drafts[@]} release-notes drafts (${drafts[*]}); keep one or pass --notes" ;;
        esac
    fi
}

# Name the draft for this version and rewrite its version text.
place_draft() {
    local version="$1" source="$2" target old_version
    target="$(draft_path "$version")"
    old_version="$(basename "$source" | sed -n 's/.*-v\([0-9]*\.[0-9]*\.[0-9]*\)-slack\.md$/\1/p')"
    mkdir -p "$(dirname "$target")"
    if [[ "$source" != "$target" ]]; then
        cp "$source" "$target.new"
        if git ls-files --error-unmatch "$source" >/dev/null 2>&1; then
            git rm --quiet -- "$source"
        fi
        mv "$target.new" "$target"
    fi
    perl -pi -e "s/\\{\\{VERSION\\}\\}/$version/g" "$target"
    if [[ -n "$old_version" && "$old_version" != "$version" ]]; then
        perl -pi -e "s/\\Q$old_version\\E/$version/g" "$target"
    fi
    perl -pi -e "s/^(Release date: )\\d{4}-\\d{2}-\\d{2}/\${1}$(release_date)/" "$target"
    git add -- "$target"
}

lint_release_draft() {
    local draft="$1"
    python3 "$script_dir/release-train-announce.py" --lint "$draft" >&2 \
        || die "release-notes draft failed lint: $draft"
    python3 "$script_dir/release_changelog.py" \
        verify-deliveries "$remote/$base" --notes "$draft" --report "$release_input_report" >&2
}

# Steps 1-3 plus the commit. Prints the version prepared. It does not fetch: the
# main commit require_validated_base admitted is the one $remote/$base still
# names, so sync_with_base cannot merge a newer main nobody has validated.
prepare() {
    local base_version version current prepared_commit drafts=() prepared_drafts=()
    base_version="$(version_at "$remote/$base")"
    [[ "$base_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "cannot read $base's version"
    version="$(next_version "$base_version")"
    say_left_in_place "$version"
    sync_with_base
    current="$(version_at HEAD)"
    prepared_commit="$(git log -1 --format=%H --grep="^release: v${version//./[.]}$" "$remote/$base..HEAD")"
    if [[ -n "$notes_file" && ! -f "$notes_file" ]]; then
        # Only accept a vanished --notes path if this release actually removed
        # it. An unrelated typo must still fail instead of selecting any draft.
        if [[ -n "$prepared_commit" && -n "$(git diff --no-renames --name-only --diff-filter=D "$prepared_commit^" "$prepared_commit" -- "$notes_file")" ]]; then
            mapfile -t drafts < <(git diff --no-renames --name-only --diff-filter=A "$prepared_commit^" "$prepared_commit" -- "docs/release-notes/*-v$version-slack.md")
            if ((${#drafts[@]} == 1)); then
                say "--notes $notes_file was renamed to ${drafts[0]}"
                notes_file="${drafts[0]}"
            fi
        fi
        [[ -f "$notes_file" ]] || die "--notes file not found: $notes_file"
    fi
    if [[ -n "$prepared_commit" && "$current" == "$version" ]] && grep -q "^## \[$version\] - " CHANGELOG.md \
        && [[ -f "$(draft_path "$version")" || -n "$(git ls-files "docs/release-notes/*-v$version-slack.md")" ]] \
        && git diff --quiet HEAD -- .claude/CODEMAP.md; then
        mapfile -t prepared_drafts < <(git ls-files "docs/release-notes/*-v$version-slack.md")
        if ((${#prepared_drafts[@]} == 1)); then
            lint_release_draft "${prepared_drafts[0]}"
        else
            lint_release_draft "$(draft_path "$version")"
        fi
        say "v$version is already prepared on $branch"
        printf '%s\n' "$version"
        return 0
    fi
    local source
    source="$(draft_source "$version")"
    lint_release_draft "$source"
    set_versions "$version"
    # Vite embeds cas-cli's version. Build after the bump, before committing,
    # so the merge queue sees exactly the bundle a fresh build will produce.
    # Keep npm output off prepare's stdout, which carries only the version.
    say "rebuilding Commander for v$version"
    (cd hub-web && npm ci && npm run build) >&2 \
        || die "Commander build failed; release was not committed"
    python3 "$script_dir/release_changelog.py" promote CHANGELOG.md "$version" "$(release_date)" "$base_version" \
        || die "CHANGELOG.md promotion failed"
    # cas-4b33: deliveries add per-task doc fragments; fold them in once here.
    python3 "$script_dir/doc-fragments.py" compile >&2 \
        || die "doc fragment compile failed; fix what scripts/doc-fragments.py check reports"
    place_draft "$version" "$source"
    if git ls-files --error-unmatch .claude/CODEMAP.md >/dev/null 2>&1; then
        git add -- .claude/CODEMAP.md
    fi
    git add -- CHANGELOG.md Cargo.lock "${release_manifests[@]}" hub-web/dist
    git add -u -- "$posted_drafts"
    local file
    while IFS= read -r -d '' file; do
        ! release_file_for_version "$file" "$version" || git add -A -- "$file"
    done < <(git ls-files -z --modified --others --exclude-standard -- "${release_doc_paths[@]}")
    # Promotion deleted the changelog.d fragments it folded in (cas-f2be).
    if git ls-files --error-unmatch changelog.d >/dev/null 2>&1; then
        git add -- changelog.d
    fi
    git -c core.hooksPath=/dev/null commit --quiet -m "release: v$version" \
        -m "Release-Version: $version" -m "Prepared by scripts/release.sh on $branch from $base $base_version."
    say "committed release v$version on $branch ($(git rev-parse --short HEAD))"
    printf '%s\n' "$version"
}

# cas-a199a: the check the release PR's Fast Validation runs on its main base
# (scripts/check-release-pr-admission.sh), asked before anything is prepared, so
# a base main never built costs no batch walk and no PR. The cut is the main
# commit the release will rest on once sync_with_base has run: the one the branch
# keeps, else the newest main it merges.
require_validated_base() {
    local cut="$main_sha"
    if "$dry_run"; then return 0; fi
    ! keeps_cut || cut="$(git merge-base HEAD "$main_sha")"
    GITHUB_REPOSITORY="$repo_slug" GH_BIN="$gh_bin" "$script_dir/check-release-pr-admission.sh" "$cut" >&2 \
        || die "main ${cut:0:10} cannot be released yet; nothing was prepared or published. Rerun once a main-push Fast Validation run has built it"
}

pr_number=""

admit_production() {
    local head="$1" base_sha="$2" default target inventory_base
    if "$cas_bin" qa admit-production --help >/dev/null 2>&1; then
        CAS_ROOT="$release_store_root" "$cas_bin" qa admit-production \
            --target "$base" --base "$base_sha" --head "$head"
        return
    fi
    default="$(git symbolic-ref --quiet --short refs/remotes/origin/HEAD || true)"
    default="${default#origin/}"
    if [[ -z "$default" ]]; then
        if git show-ref --verify --quiet refs/heads/main; then default=main
        elif git show-ref --verify --quiet refs/heads/master; then default=master; fi
    fi
    target="$(CAS_ROOT="$release_store_root" "$cas_bin" config get factory.epic_base_branch 2>/dev/null || true)"
    if jq -e '(.included_task_ids // []) | length == 0' "$release_input_report" >/dev/null ||
        [[ -n "$default" && ( "$base" != "$default" || ( -n "$target" && "$target" != "$default" ) ) ]]; then
        return 0
    fi
    inventory_base="$(jq -er '.inventory_base' "$release_input_report")" || return 1
    if git diff --quiet --no-renames "$inventory_base" "$head" -- hub-web/ \
        ':(exclude)hub-web/dist/**' ':(exclude)hub-web/e2e/**' \
        ':(exclude)hub-web/**/*.test.*' ':(exclude)hub-web/**/*.spec.*' \
        ':(exclude)hub-web/**/*.md' ':(exclude)hub-web/**/fixtures/**' \
        ':(exclude)hub-web/playwright.config.*' ':(exclude)hub-web/vitest.config.*'; then
        return 0
    fi
    printf 'PRODUCTION_BATCH_QA_CLI_REQUIRED candidate_sha=%s\n' "$head" >&2
    return 1
}

open_or_update_pr() {
    local version="$1" title body candidate_sha base_sha
    title="Release v$version: $branch"
    body="$(mktemp "${TMPDIR:-/tmp}/release.XXXXXX")"
    {
        printf 'Release v%s, prepared by `scripts/release.sh`.\n\n' "$version"
        printf 'The version bump, CHANGELOG promotion and release-notes draft ride in this PR. Landing on %s triggers the Release workflow.\n\n' "$base"
        printf '## Changelog\n\n'
        python3 "$script_dir/release_changelog.py" section CHANGELOG.md "$version"
    } >"$body"
    pr_number="$("$gh_bin" pr list --head "$branch" --base "$base" --state open --json number --jq '.[0].number // empty')"
    if [[ -z "$pr_number" ]]; then
        "$gh_bin" pr create --base "$base" --head "$branch" --title "$title" --body-file "$body" >/dev/null
        pr_number="$("$gh_bin" pr list --head "$branch" --base "$base" --state open --json number --jq '.[0].number // empty')"
        [[ -n "$pr_number" ]] || die "opened a PR for $branch but cannot find it"
        say "opened PR #$pr_number"
    else
        "$gh_bin" pr edit "$pr_number" --title "$title" --body-file "$body" >/dev/null
        say "updated PR #$pr_number to v$version"
    fi
    "$gh_bin" pr edit "$pr_number" --add-label release >/dev/null 2>&1 || true
    rm -f "$body"
    local state required_checks
    state="$(pr_state)"
    fetch_base
    candidate_sha="$(git rev-parse HEAD)"
    base_sha="$(git rev-parse "$remote/$base")"
    admit_production "$candidate_sha" "$base_sha" \
        || die "production candidate $candidate_sha was not admitted for PR #$pr_number"
    if ! admitted <<<"$state"; then
        if jq -e '.isDraft' <<<"$state" >/dev/null; then
            "$gh_bin" pr ready "$pr_number" >/dev/null
        fi
        required_checks="$(jq -ce '.requiredChecks | arrays' <<<"$state")" \
            || die "cannot determine required checks for PR #$pr_number"
        if [[ "$required_checks" != '[]' ]]; then
            wait_for_head_checks "$candidate_sha" "$required_checks"
        fi
        if ! jq -e '.isMergeQueueEnabled' <<<"$state" >/dev/null; then
            prebuild_merge_tree "$candidate_sha" "$version"
            # The ruleset's `update` rule refuses a plain merge to main and only the
            # admin role bypasses it, the same bypass worktree_merge's push to main
            # uses. Required checks were verified green at this exact head above, so
            # --admin never merges a head that did not earn it; --match-head-commit
            # still pins the merge to that head.
            local admin=()
            [[ "$required_checks" == '[]' ]] || admin=(--admin)
            "$gh_bin" pr merge "$pr_number" "${admin[@]}" --merge --match-head-commit "$candidate_sha" >/dev/null
            say "PR #$pr_number merged"
            return
        fi
        "$gh_bin" pr merge "$pr_number" --auto --merge --match-head-commit "$candidate_sha" >/dev/null
        state="$(pr_state)"
    fi
    admitted <<<"$state" || {
        printf 'error: PR #%s has no auto-merge and no merge-queue entry after enqueue; repair admission and rerun.\n' "$pr_number" >&2
        exit 3
    }
    if jq -e '.state == "MERGED" or .mergeQueueEntry != null' <<<"$state" >/dev/null; then
        say "PR #$pr_number admission verified; the merge queue proves this tree"
    else
        local checks
        checks="$("$gh_bin" pr checks "$pr_number" --required --json name,bucket 2>/dev/null || true)"
        if jq -e 'any(.[]; .bucket == "fail" or .bucket == "cancel")' <<<"${checks:-[]}" >/dev/null; then
            say "PR #$pr_number not admitted: required checks failed; repair and rerun"
            exit 3
        fi
        say "PR #$pr_number auto-merge requested; not admitted yet"
    fi
}

head_checks() {
    "$gh_bin" api "repos/$repo_slug/commits/$1/check-runs?per_page=100" --paginate --slurp
}

wait_for_head_checks() {
    local sha="$1" contexts="$2" deadline=$((SECONDS + 600)) checks result
    say "waiting for PR #$pr_number required checks at $sha"
    while :; do
        checks="$(head_checks "$sha")" || die "cannot read PR #$pr_number checks at $sha"
        result="$(jq -r --arg sha "$sha" --argjson contexts "$contexts" '
            [.[].check_runs[] | select(.head_sha == $sha and (.name as $name | $contexts | index($name) != null))] as $required |
            if any($required[]; .status == "completed" and .conclusion != "success") then "failed"
            elif ([$required[].name] | unique) == $contexts and all($required[]; .status == "completed" and .conclusion == "success") then "green"
            else "pending" end
        ' <<<"$checks")"
        case "$result" in
            green) return ;;
            failed) die "PR #$pr_number required checks failed at $sha; repair and rerun" ;;
        esac
        (( SECONDS < deadline )) || die "PR #$pr_number required checks did not pass in 10 minutes; rerun once they pass"
        sleep 10
    done
}

# One enqueue smoke check, never a watch or CI polling loop.
admitted() {
    jq -e '.state == "MERGED" or .mergeQueueEntry != null or (.isMergeQueueEnabled and .autoMergeRequest != null)' >/dev/null
}
pr_state() {
    "$gh_bin" api graphql -F owner="${repo_slug%%/*}" -F name="${repo_slug#*/}" -F number="$pr_number" -f query='
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      state isDraft isMergeQueueEnabled autoMergeRequest { enabledAt } mergeQueueEntry { state }
      baseRef {
        refUpdateRule { requiredStatusCheckContexts }
        rules(first: 100) {
          pageInfo { hasNextPage }
          nodes { parameters { ... on RequiredStatusChecksParameters { requiredStatusChecks { context } } } }
        }
      }
    }
  }
}' --jq '.data.repository.pullRequest | . + {requiredChecks: (.baseRef |
    if .rules.pageInfo.hasNextPage == false then
      ((.refUpdateRule.requiredStatusCheckContexts // []) + [.rules.nodes[].parameters.requiredStatusChecks[]?.context] | unique)
    else null end)}'
}

replaced_tip_record() { printf '%s/cas/release-replaced-tip\n' "$(git rev-parse --path-format=absolute --git-common-dir)"; }

publish_branch() {
    local record rec_branch="" rec_tip="" lease=()
    record="$(replaced_tip_record)"
    [[ ! -f "$record" ]] || read -r rec_branch rec_tip <"$record" || true
    if [[ "$rec_branch" == "$branch" && -n "$rec_tip" \
        && "$(git ls-remote "$remote" "refs/heads/$branch" | cut -f1)" == "$rec_tip" ]]; then
        lease=(--force-with-lease="refs/heads/$branch:$rec_tip")
    fi
    if ((${#lease[@]} == 0)) && git fetch --quiet "$remote" "refs/heads/$branch" 2>/dev/null \
        && ! git merge-base --is-ancestor FETCH_HEAD HEAD; then
        die "$remote/$branch is at $(git rev-parse FETCH_HEAD) and is not an ancestor of this release; it may hold commits that exist nowhere else, so nothing was pushed. Merge or remove it, then rerun"
    fi
    git push --quiet "${lease[@]}" "$remote" "HEAD:refs/heads/$branch"
    rm -f "$record"
}

dispatch_linux_prebuild() {
    local sha="$1" ref="${2:-$branch}" run_id live=false
    while read -r run_id; do
        if "$gh_bin" api "repos/$repo_slug/actions/runs/$run_id/jobs" --jq '
            [.jobs[] | select(.name == "Prebuild Linux x86_64"
                and (.conclusion == null or .conclusion == "success")
                and ([.steps[]? | select(.name == "Upload artifact"
                    and .conclusion != null and .conclusion != "success")] | length) == 0)]
            | length > 0' | grep -qx true; then
            live=true
            break
        fi
    done < <("$gh_bin" api "repos/$repo_slug/actions/workflows/release-prebuild.yml/runs?head_sha=$sha&event=workflow_dispatch" \
        --jq '.workflow_runs[] | select(.conclusion == null or .conclusion == "success") | .id' || true)
    if [[ "$live" == true ]]; then
        say "Linux prebuild already dispatched for ${sha:0:10}"
    elif "$gh_bin" workflow run release-prebuild.yml -R "$repo_slug" --ref "$ref" -f platform=linux >/dev/null; then
        say "dispatched the Linux prebuild for ${sha:0:10}"
    else
        say "warning: Linux prebuild dispatch failed; Release will build Linux after the merge"
    fi
}

# cas-ed41: main can move between the cut and the merge (the Dec 9 cut: 13 s after the
# dispatch). The merge commit then holds the PR head merged into main's new tip, a
# tree no prebuild built, and find-release-prebuild.sh adopts only the tree being
# tagged, so Linux compiled after the merge. A re-cut would wait on the new main's
# Fast Validation, which outlasts that build. Build the merge's own tree now instead:
# the same commit tree on a branch, so the release run adopts the build by tree.
# The commit is a function of tip and head, so a rerun finds its live dispatch.
prebuild_merge_tree() {
    local head="$1" ref="release-merge/v$2" tip tree when commit last=""
    for _ in 1 2 3; do
        git fetch --quiet "$remote" "+refs/heads/$base:refs/remotes/$remote/$base" || return 0
        tip="$(git rev-parse "$remote/$base")"
        ! git merge-base --is-ancestor "$tip" "$head" || return 0
        if ! tree="$(git merge-tree --write-tree "$tip" "$head" 2>/dev/null)"; then
            say "warning: cannot merge ${head:0:10} into $base ${tip:0:10} to predict its tree; Release will build Linux after the merge"
            return 0
        fi
        when="$(git show -s --format=%ct "$head") +0000"
        commit="$(GIT_AUTHOR_NAME=release.sh GIT_AUTHOR_EMAIL=release@localhost GIT_AUTHOR_DATE="$when" \
            GIT_COMMITTER_NAME=release.sh GIT_COMMITTER_EMAIL=release@localhost GIT_COMMITTER_DATE="$when" \
            git commit-tree "$tree" -p "$tip" -p "$head" -m "Merge ${head:0:10} into $base ${tip:0:10} for the Linux prebuild")"
        [[ "$commit" != "$last" ]] || return 0
        if ! git push --quiet --force "$remote" "$commit:refs/heads/$ref"; then
            say "warning: could not push $ref; Release will build Linux after the merge"
            return 0
        fi
        say "$base moved past the cut to ${tip:0:10}; building the tree of the merge"
        dispatch_linux_prebuild "$commit" "$ref"
        last="$commit"
    done
}

release_worktree=""
carried_files=()

say_left_in_place() {
    local version="$1" file left=()
    while IFS= read -r -d '' file; do
        release_file_for_version "$file" "$version" || left+=("$file")
    done < <(git -C "$invoking_root" ls-files --others --exclude-standard -z -- "${release_doc_paths[@]}")
    (( ${#left[@]} == 0 )) || say "leaving ${#left[@]} file(s) that are not release files for v$version in place: ${left[*]}"
}

recover_prepared_inputs() {
    local base="$1" tip="$2" file drafts=()
    [[ -n "$base" ]] || return 0
    while IFS= read -r -d '' file; do
        case "$file" in docs/release-notes/* | hub-web/dist/* | changelog.d/*) continue ;; esac
        release_file_for_version "$file" "$version" || continue
        ! git cat-file -e "$main_sha:$file" 2>/dev/null || continue
        mkdir -p "$(dirname "$file")"
        git show "$tip:$file" >"$file"
    done < <(git diff --no-renames --name-only -z --diff-filter=A "$base" "$tip")
    if ! git diff --quiet "$base" "$tip" -- .claude/CODEMAP.md && git cat-file -e "$tip:.claude/CODEMAP.md" 2>/dev/null; then
        git show "$tip:.claude/CODEMAP.md" >.claude/CODEMAP.md
    fi
    while IFS= read -r -d '' file; do
        if git diff --quiet "$base" "$main_sha" -- "$file"; then
            git show "$tip:$file" >"$file"
        else
            say "main changed $file since the cut; keeping main's copy"
        fi
    done < <(git diff --no-renames --name-only -z --diff-filter=M "$base" "$tip" -- "$posted_drafts")
    if [[ -z "$notes_file" ]]; then
        mapfile -t drafts < <(git diff --no-renames --name-only --diff-filter=A "$base" "$tip" -- 'docs/release-notes/*-v*-slack.md')
        if ((${#drafts[@]} == 1)); then
            mkdir -p "$(dirname "${drafts[0]}")"
            git show "$tip:${drafts[0]}" >"${drafts[0]}"
            notes_file="$PWD/${drafts[0]}"
        fi
    fi
}

# The cut from main runs in its own worktree so the invoking checkout keeps its
# branch. Untracked release docs and a pending CODEMAP refresh in the invoking
# checkout ride the release commit, exactly as they did when it switched branch.
enter_release_worktree() {
    local parent file old_base old_tip=""
    parent="$(git rev-parse --path-format=absolute --git-common-dir)/release-worktrees"
    mkdir -p "$parent"
    release_worktree="$(mktemp -d "$parent/XXXXXX")"
    if git show-ref --verify --quiet "refs/heads/$branch"; then
        if [[ "$merge_main" != true ]] && ! git merge-base --is-ancestor "$main_sha" "refs/heads/$branch"; then
            old_tip="$(git rev-parse "refs/heads/$branch")"
            old_base="$(git merge-base "$old_tip" "$main_sha" || true)"
            say "$branch was cut from main ${old_base:0:10}, not $remote/main ${main_sha:0:10}; rebuilding it on $remote/main and updating its PR"
            mkdir -p "$(dirname "$(replaced_tip_record)")"
            printf '%s %s\n' "$branch" "$(git ls-remote "$remote" "refs/heads/$branch" | cut -f1)" >"$(replaced_tip_record)"
            git -c core.hooksPath=/dev/null worktree add --quiet -B "$branch" "$release_worktree" "$main_sha"
        else
            git -c core.hooksPath=/dev/null worktree add --quiet "$release_worktree" "$branch"
        fi
    else
        git -c core.hooksPath=/dev/null worktree add --quiet -b "$branch" "$release_worktree" "$main_sha"
    fi
    cd "$release_worktree"
    repo_root="$release_worktree"
    script_dir="$repo_root/scripts"
    [[ -z "$old_tip" ]] || recover_prepared_inputs "$old_base" "$old_tip"
    while IFS= read -r -d '' file; do
        release_file_for_version "$file" "$version" || continue
        mkdir -p "$(dirname "$file")"
        cp "$invoking_root/$file" "$file"
        carried_files+=("$file")
    done < <(git -C "$invoking_root" ls-files --others --exclude-standard -z -- "${release_doc_paths[@]}")
    while IFS= read -r -d '' file; do
        cp "$invoking_root/$file" "$file"
        carried_files+=("$file")
    done < <(git -C "$invoking_root" ls-files --modified -z -- "$posted_drafts")
    if [[ -f "$invoking_root/.claude/CODEMAP.md" ]] \
        && ! git -C "$invoking_root" diff --quiet HEAD -- .claude/CODEMAP.md; then
        cp "$invoking_root/.claude/CODEMAP.md" .claude/CODEMAP.md
        carried_files+=(.claude/CODEMAP.md)
    fi
}

remove_release_worktree() {
    cd "$invoking_root" || :
    git worktree remove --force "$release_worktree" >/dev/null 2>&1 || rm -rf "$release_worktree"
    git worktree prune >/dev/null 2>&1 || :
}

# Once the PR handoff succeeds, a carried file the release commit holds
# unchanged no longer needs to sit in the invoking checkout, where it would
# block the fast-forward onto the merged release. The notes draft settles the
# same way: --notes hands it over from the invoking checkout, which keeps an
# untracked copy at the path the release commit adds (G-110). A copy that
# differs is the operator's and stays.
settle_carried_files() {
    local file drafts=()
    mapfile -t drafts < <(git ls-files "docs/release-notes/*-v$version-slack.md")
    for file in "${carried_files[@]}" "${drafts[@]}"; do
        git cat-file -e "HEAD:$file" 2>/dev/null || continue
        git show "HEAD:$file" | cmp -s - "$invoking_root/$file" || continue
        if git -C "$invoking_root" ls-files --error-unmatch -- "$file" >/dev/null 2>&1; then
            git -C "$invoking_root" checkout --quiet -- "$file"
        else
            rm -f "$invoking_root/$file"
        fi
    done
}

# Advisory once per invocation, including dry-run and version preview. Never
# include this probe in prepare/rebump loops or fail a release on provider drift.
python3 "$script_dir/github_queue_health.py" --worktree "$repo_root" --gh "$gh_bin" \
    || say "warning: merge queue unavailable; report only"

if "$print_only"; then
    fetch_base
    base_version="$(version_at "$remote/$base")"
    version="$(next_version "$base_version")"
    printf 'version=%s\n' "$version"
    printf 'draft=%s\n' "$(draft_path "$version")"
    exit 0
fi

[[ -z "$(git status --porcelain --untracked-files=no -- . ':(exclude).claude/CODEMAP.md' ":(exclude)$posted_drafts")" ]] \
    || die "the worktree has uncommitted changes; commit or stash them first"

fetch_base
repo_slug="$("$gh_bin" repo view --json nameWithOwner -q .nameWithOwner)"
main_sha="$(git rev-parse "$remote/main")"
case "$branch" in
    main)
        [[ "$(git rev-parse HEAD)" == "$main_sha" ]] || die "update main to $remote/main before releasing"
        require_validated_base
        version="$(next_version "$(version_at "$remote/main")")"
        branch="release/v$version"
        enter_release_worktree
        ;;
    release/v*) require_validated_base ;;
    *) die "release preparation starts on main or a prepared release/v branch" ;;
esac
# cas-c08d: the factory worker guards admit only the release branch this
# script computes, and only for the worker assigned the release cut.
recorded_branch="release/v$(next_version "$(version_at "$remote/main")")"
for record_root in "$invoking_root" "$PWD"; do
    release_branch_record="$(git -C "$record_root" rev-parse --path-format=absolute --git-path cas/release-branch)"
    mkdir -p "$(dirname "$release_branch_record")"
    printf '%s\n' "$recorded_branch" >"$release_branch_record"
done
version="$(prepare)"
if "$dry_run"; then
    say "dry run: v$version committed locally on $branch; nothing pushed"
    exit 0
fi
fetch_base
candidate_sha="$(git rev-parse HEAD)"
base_sha="$(git rev-parse "$remote/$base")"
admit_production "$candidate_sha" "$base_sha" \
    || die "production candidate $candidate_sha was not admitted; no release branch or PR was published"
publish_branch
repo_slug="$("$gh_bin" repo view --json nameWithOwner -q .nameWithOwner)"
dispatch_linux_prebuild "$candidate_sha"
open_or_update_pr "$version"
# Only now: a failed handoff dies above and leaves the --notes draft where the
# rerun reads it, instead of "--notes file not found".
settle_carried_files
say "v$version is prepared; PR handoff complete"
