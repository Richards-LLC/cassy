#!/usr/bin/env bash
# Behavioral fixtures for scripts/check-release-pr-admission.sh: a real git
# history and a fake gh that serves the main-push runs and their jobs. The job
# shapes are the three real ones: a run that built, a run that reused an
# exact-tree receipt (run 47149256511) and a docs-only run with no gate job.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="$repo_root/scripts/check-release-pr-admission.sh"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/test-check-release-pr-admission.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
pass=0
fail=0
mkdir -p "$tmp/bin" "$tmp/api/runs" "$tmp/api/jobs"
cat >"$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
args="$*"
case "$args" in
    *'/actions/workflows/ci.yml/runs?head_sha='*)
        [[ -z "${FAKE_API_DOWN:-}" ]] || exit 1
        sha="${args#*head_sha=}"; sha="${sha%%&*}"
        [[ ! -f "$FAKE_API/runs/$sha" ]] || cat "$FAKE_API/runs/$sha" ;;
    *'/actions/runs/'*'/jobs?'*)
        id="${args#*actions/runs/}"; id="${id%%/*}"
        jq -c '.[]' "$FAKE_API/jobs/$id" ;;
    *) echo "unexpected gh call: $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$tmp/bin/gh"

built='[{"name":"Fast Validation — suite archive build","conclusion":"success"},{"name":"Fast Validation","conclusion":"success","steps":[]}]'
reused='[{"name":"Fast Validation","conclusion":"success","steps":[{"name":"Report successful merge-queue validation reused by this main push","conclusion":"success"}]}]'
deferred='[{"name":"Fast Validation","conclusion":"success","steps":[{"name":"Admit a pull request that is not a release PR","conclusion":"success"}]}]'
docs_only='[{"name":"Docs Lint","conclusion":"success"}]'

git init -q "$tmp/repo"
cd "$tmp/repo"
git config user.email t@example.com
git config user.name t
mkdir -p cas-cli/src docs changelog.d
printf 'version = "1.0.0"\n[dependencies]\nserde = "1"\n' >cas-cli/Cargo.toml
printf 'fn main() {}\n' >cas-cli/src/a.rs
commit() { git add -A && git commit -q -m "$1" && git rev-parse HEAD; }
code_one="$(commit code)"
printf 'more\n' >cas-cli/src/a.rs
code_two="$(commit "more code")"
printf 'notes\n' >docs/x.md
docs_tip="$(commit docs)"
# Main moves on after the cut; nothing has validated this commit yet.
printf 'later\n' >cas-cli/src/b.rs
moved_main="$(commit "main moves on")"

# Release PRs branch from a main commit; each case builds its head on <base>.
release_head() {
    local base="$1"; shift
    git checkout -q -B release/v1.0.1 "$base"
    "$@"
    commit release
}
edit_manifest() {
    sed "$1" cas-cli/Cargo.toml >cas-cli/Cargo.toml.new && mv cas-cli/Cargo.toml.new cas-cli/Cargo.toml
}
version_bump() { mkdir -p changelog.d; edit_manifest 's/^version = "1.0.0"/version = "1.0.1"/'; printf 'entry\n' >changelog.d/cas-1.md; }
dependency_bump() { edit_manifest 's/^serde = "1"/serde = "2"/'; }
code_edit() { printf 'sneaky\n' >cas-cli/src/a.rs; version_bump; }
report_of() { version_bump; mkdir -p docs/release-reports; printf 'report\n' >"docs/release-reports/v$1.md"; }

# check <name> <expected rc> <expected text in output> <base> <head> [env...]
# An empty <head> asks about the base alone, as release.sh does before it cuts.
check() {
    local name="$1" want="$2" text="$3" base="$4" head="$5" out rc=0
    shift 5
    out="$(env PATH="$tmp/bin:$PATH" GITHUB_REPOSITORY=o/r FAKE_API="$tmp/api" "$@" "$script" "$base" ${head:+"$head"} 2>&1)" || rc=$?
    if [[ "$rc" == "$want" && "$out" == *"$text"* ]]; then
        pass=$((pass + 1)); echo "ok   $name"
    else
        fail=$((fail + 1)); echo "FAIL $name: rc=$rc (want $want), wanted '$text' in: $out"
    fi
}
serve() { printf '%s\n' "$2" >"$tmp/api/runs/$1"; printf '%s\n' "$3" >"$tmp/api/jobs/$2"; }

serve "$code_one" 11 "$built"
serve "$code_two" 12 "$reused"
serve "$docs_tip" 13 "$docs_only"

head="$(release_head "$code_two" version_bump)"
check "a release-only PR cut from a main commit that built is admitted" 0 "Release PR admitted" "$code_two" "$head"
head_on_docs="$(release_head "$docs_tip" version_bump)"
check "a docs-only main tip is covered by the last run that built" 0 "Release PR admitted" "$docs_tip" "$head_on_docs"
check "a base whose only run reused a receipt counts as built" 0 "run 12" "$code_two" "$head"
check "a cut that built stays admitted after main moves on (PR #2835)" 0 "run 12" "$moved_main" "$head"

check "release.sh's base-only ask refuses a main that never built, naming the latest that did (the Dec 9 cut)" 1 "the latest that did is ${code_two:0:10}" "$moved_main" ""
check "the base-only ask admits a main that built, without a PR head" 0 "built in run 12" "$code_two" ""

serve "$code_two" 12 "$deferred"
check "a green run that only admitted the PR never counts as built" 1 "cas-cli/src/a.rs" "$code_two" "$head"
serve "$code_two" 12 "$reused"
rm "$tmp/api/runs/$code_two"
check "a cut with no successful run is refused naming that cut, not main's newer tip" 1 "${code_two:0:10}" "$moved_main" "$head"
check "an unreadable Actions API fails closed" 1 "cannot read Fast Validation runs" "$code_two" "$head" FAKE_API_DOWN=1
serve "$code_two" 12 "$reused"

bad="$(release_head "$code_two" code_edit)"
check "a release PR that edits code is refused and names the file" 1 "not release files: cas-cli/src/a.rs" "$code_two" "$bad"
earlier="$(release_head "$code_two" report_of 1.0.0)"
check "an earlier version's report is not a release file for this cut (cas-89b7)" 1 "not release files: docs/release-reports/v1.0.0.md" "$code_two" "$earlier"
own="$(release_head "$code_two" report_of 1.0.1)"
check "the cut's own report is a release file" 0 "Release PR admitted" "$code_two" "$own"
dep="$(release_head "$code_two" dependency_bump)"
check "a manifest change beyond version lines is refused" 1 "cas-cli/Cargo.toml (not only version lines)" "$code_two" "$dep"

echo "$pass passed, $fail failed"
[[ "$fail" == 0 ]]
