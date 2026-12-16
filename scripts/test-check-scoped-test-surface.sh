#!/usr/bin/env bash
# Self-test for committed scoped-test surface resolution, independent of host rg.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
checker="$script_dir/check-scoped-test-surface.sh"
tmpdir="$(mktemp -d "${TMPDIR:-/tmp}/test-check-scoped-test-surface.XXXXXX")"
trap 'rm -rf "$tmpdir"' EXIT

repo="$tmpdir/repo"
mkdir -p \
    "$repo/cas-cli/src/builtins/skills/demo" \
    "$repo/cas-cli/tests" \
    "$repo/scripts"
cp "$checker" "$repo/scripts/check-scoped-test-surface.sh"
chmod +x "$repo/scripts/check-scoped-test-surface.sh"

printf '%s\n' 'pub fn factory_widget() {}' >"$repo/cas-cli/src/widget.rs"
printf '%s\n' 'baseline skill' >"$repo/cas-cli/src/builtins/skills/demo/SKILL.md"
printf '%s\n' \
    'use widget::factory_widget;' \
    'fn test_factory_widget() {}' \
    'cas-cli/src/builtins/skills/demo/SKILL.md' \
    'skills/demo/SKILL.md' >"$repo/cas-cli/tests/widget_test.rs"
printf '%s\n' 'builtin flavor contract' >"$repo/cas-cli/tests/builtin_flavor_drift_test.rs"
printf '%s\n' 'agent definition contract' >"$repo/cas-cli/tests/agent_definition_contract_test.rs"
printf '%s\n' 'factory codex guardrail' >"$repo/cas-cli/tests/factory_codex_skill_guardrails.rs"
printf '%s\n' \
    'cas-cli/src/builtins/skills/demo/SKILL.md' \
    'skills/demo/SKILL.md' >"$repo/cas-cli/tests/builtin_demo_test.rs"

git -C "$repo" init -q -b main
git -C "$repo" config user.email scoped-surface@example.test
git -C "$repo" config user.name scoped-surface-test
git -C "$repo" add .
git -C "$repo" commit -qm baseline
git -C "$repo" checkout -qb changed-surface
printf '%s\n' '// changed source surface' >>"$repo/cas-cli/src/widget.rs"
printf '%s\n' 'changed skill' >>"$repo/cas-cli/src/builtins/skills/demo/SKILL.md"
git -C "$repo" add .
git -C "$repo" commit -qm 'change scoped surfaces'

# cas-7fd28: a real 160-symbol source and tracked integration corpus expose
# Git's cost when each symbol gets a separate -e. Keep ample wall-clock slack
# for the combined-regex scan, while staying below close's 15-second budget.
python3 - "$checker" "$tmpdir/symbol-heavy" <<'PY_TIMING'
from pathlib import Path
import os
import signal
import subprocess
import sys
import time

checker, location = sys.argv[1:]
repo = Path(location)
(repo / "cas-cli/src").mkdir(parents=True)
(repo / "cas-cli/tests").mkdir()
(repo / "cas-cli/src/symbol_heavy.rs").write_text(
    "".join(f"pub fn public_symbol_{i:03}() {{}}\n" for i in range(160))
)
(repo / "cas-cli/tests/consumer.rs").write_text(
    "let keep = unrelated::identifier_with_a_long_nonmatching_prefix;\n" * 100000
    + "let first = symbol_heavy::public_symbol_000();\n"
    + "let last = symbol_heavy::public_symbol_159();\n"
)
for args in [
    ["init", "-q", "-b", "main"], ["add", "."],
    ["-c", "user.name=Scoped fixture", "-c", "user.email=scoped@example.test",
     "commit", "-qm", "symbol-heavy fixture"],
]:
    subprocess.run(["git", *args], cwd=repo, check=True)
started = time.monotonic()
process = subprocess.Popen(
    ["bash", checker, "--resolve-targets", "--paths-from-stdin", "--base", "HEAD", "--"],
    cwd=repo, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    stderr=subprocess.PIPE, start_new_session=True,
)
try:
    output, error = process.communicate("cas-cli/src/symbol_heavy.rs\n", timeout=10)
except subprocess.TimeoutExpired:
    os.killpg(process.pid, signal.SIGKILL)
    process.communicate()
    raise SystemExit("FAIL: 160-symbol proof discovery exceeded its generous 10-second bound")
assert process.returncode == 0, error
assert output.strip() == "SCOPED_PROOF_TARGET_ARGS: --lib symbol_heavy --test consumer", output
print(f"ok   160-symbol proof discovery preserves consumers in {time.monotonic()-started:.3f}s (<10s)")
PY_TIMING

# Host color configuration must not enter either regex or fixed-path results.
git -C "$repo" config color.grep always

# Build an isolated PATH containing every command used by the checker except
# rg. This masks both /usr/bin/rg and /bin/rg on hosts that ship either one.
no_rg_bin="$tmpdir/no-rg-bin"
mkdir -p "$no_rg_bin"
for command in bash git sed basename sort grep; do
    ln -s "$(command -v "$command")" "$no_rg_bin/$command"
done
without_rg_output="$(
    cd "$repo"
    PATH="$no_rg_bin" bash ./scripts/check-scoped-test-surface.sh \
        --resolve-targets --base main --
)"

# cas-81bc: the proof resolver must not launch a PATH-provided rg. The
# Codex bundle can stall before main on macOS; an immediately failing stand-in
# catches that dependency deterministically, without sleeps or host state.
unusable_rg_bin="$tmpdir/unusable-rg-bin"
mkdir -p "$unusable_rg_bin"
cat >"$unusable_rg_bin/rg" <<'EOF'
#!/bin/sh
printf '%s\n' invoked >>"$CAS_TEST_RG_CALLS"
exit 99
EOF
chmod +x "$unusable_rg_bin/rg"
unusable_rg_output="$(
    cd "$repo"
    CAS_TEST_RG_CALLS="$tmpdir/rg-calls" PATH="$unusable_rg_bin:$no_rg_bin" \
        bash ./scripts/check-scoped-test-surface.sh --resolve-targets --base main --
)"
[[ "$unusable_rg_output" == "$without_rg_output" ]]
[[ ! -e "$tmpdir/rg-calls" ]]
for expected in \
    '--lib widget' \
    '--test widget_test' \
    '--test builtin_demo_test' \
    '--test builtin_flavor_drift_test' \
    '--test agent_definition_contract_test' \
    '--test factory_codex_skill_guardrails'; do
    if ! grep -qF -- "$expected" <<<"$without_rg_output"; then
        printf 'FAIL: missing target %s with color.grep=always: %s\n' "$expected" "$without_rg_output" >&2
        exit 1
    fi
done

printf 'ok   committed target mapping never launches host rg\n'

manifest_repo="$tmpdir/manifest-repo"
mkdir -p "$manifest_repo/cas-cli/tests/hooks_test" "$manifest_repo/scripts"
cp "$checker" "$manifest_repo/scripts/check-scoped-test-surface.sh"
chmod +x "$manifest_repo/scripts/check-scoped-test-surface.sh"
printf '%s\n' \
    '[[test]]' \
    'name = "custom_hooks"' \
    'path = "tests/hooks_test/entry.rs"' >"$manifest_repo/cas-cli/Cargo.toml"
printf '%s\n' '#[test] fn hook_contract() {}' '#[test] fn other_contract() {}' \
    >"$manifest_repo/cas-cli/tests/hooks_test/entry.rs"
git -C "$manifest_repo" init -q -b main
git -C "$manifest_repo" add .
git -C "$manifest_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm baseline
git -C "$manifest_repo" checkout -qb changed
printf '%s\n' '#[test] fn hook_contract_changed() {}' '#[test] fn other_contract() {}' \
    >"$manifest_repo/cas-cli/tests/hooks_test/entry.rs"
git -C "$manifest_repo" add .
git -C "$manifest_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm 'change explicit test target'
manifest_output="$(cd "$manifest_repo" && bash ./scripts/check-scoped-test-surface.sh --resolve-targets --base main --)"
[[ "$manifest_output" == 'SCOPED_PROOF_TARGET_ARGS: --test custom_hooks' ]]
if (cd "$manifest_repo" && bash ./scripts/check-scoped-test-surface.sh --base main -- --test custom_hooks hook_contract_changed) >/dev/null 2>&1; then
    echo 'FAIL a positional filter was accepted as proof of a standalone integration suite' >&2
    exit 1
fi
printf 'ok   manifest test target mapping is preserved and unproved positional filters are refused\n'

# A source suite can remain at its old location without remaining a binary.
# Explicit grouped harnesses must own both top-level and nested changed tests.
grouped_repo="$tmpdir/grouped-repo"
mkdir -p "$grouped_repo/cas-cli/tests/integration" "$grouped_repo/cas-cli/tests/factory_mcp_ops_test_cases" "$grouped_repo/scripts" "$grouped_repo/.codex"
cp "$checker" "$grouped_repo/scripts/check-scoped-test-surface.sh"
cp "$script_dir/cas-test-targets.py" "$grouped_repo/scripts/cas-test-targets.py"
cat >"$grouped_repo/cas-cli/Cargo.toml" <<'EOF'
[package]
name = "cas"
autotests = false

[[test]]
name = "integration_factory"
path = "tests/integration/factory.rs"

[[test]]
name = "integration_cli"
path = "tests/integration/cli.rs"

[[test]]
name = "integration_contracts"
path = "tests/integration/contracts.rs"
EOF
printf '%s\n' '#[path = "../factory_mcp_ops_test.rs"]' 'mod factory_mcp_ops_test;' \
    >"$grouped_repo/cas-cli/tests/integration/factory.rs"
printf '%s\n' '#[path = "factory_mcp_ops_test_cases/tests.rs"]' 'mod tests;' \
    >"$grouped_repo/cas-cli/tests/factory_mcp_ops_test.rs"
printf '%s\n' '#[test] fn preserves_process_isolation() {}' \
    >"$grouped_repo/cas-cli/tests/factory_mcp_ops_test_cases/tests.rs"
printf '%s\n' '#[path = "../cli_test.rs"]' 'mod cli_test;' \
    >"$grouped_repo/cas-cli/tests/integration/cli.rs"
printf '%s\n' '#[test] fn cli_contract() {}' >"$grouped_repo/cas-cli/tests/cli_test.rs"
printf '%s\n' '#[path = "../hook_schema.rs"]' 'mod hook_schema;' \
    '#[path = "../agents_md.rs"]' 'mod agents_md;' \
    >"$grouped_repo/cas-cli/tests/integration/contracts.rs"
printf '%s\n' '#[test] fn schema_contract() {}' >"$grouped_repo/cas-cli/tests/hook_schema.rs"
printf '%s\n' '#[test] fn agents_contract() {}' >"$grouped_repo/cas-cli/tests/agents_md.rs"
printf '{}\n' >"$grouped_repo/.codex/hooks.json"
git -C "$grouped_repo" init -q -b main
git -C "$grouped_repo" add .
git -C "$grouped_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm baseline
git -C "$grouped_repo" checkout -qb changed
printf '%s\n' '// changed grouped source' >>"$grouped_repo/cas-cli/tests/factory_mcp_ops_test.rs"
printf '%s\n' '// changed nested case' >>"$grouped_repo/cas-cli/tests/factory_mcp_ops_test_cases/tests.rs"
git -C "$grouped_repo" add .
git -C "$grouped_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm 'change grouped test surfaces'
grouped_output="$(cd "$grouped_repo" && bash ./scripts/check-scoped-test-surface.sh --resolve-targets --base main --)"
[[ "$grouped_output" == 'SCOPED_PROOF_TARGET_ARGS: --test integration_factory' ]]
(cd "$grouped_repo" && bash ./scripts/check-scoped-test-surface.sh --base main -- -p cas --test integration_factory) >/dev/null
if (cd "$grouped_repo" && bash ./scripts/check-scoped-test-surface.sh --base main -- -p cas --test factory_mcp_ops_test) >/dev/null 2>&1; then
    echo 'FAIL grouped source stem was accepted as a Cargo target' >&2
    exit 1
fi
python3 "$script_dir/cas-test-targets.py" "$grouped_repo/cas-cli" --check
printf '%s\n' '#[test] fn forgotten_suite() {}' >"$grouped_repo/cas-cli/tests/unwired.rs"
if python3 "$script_dir/cas-test-targets.py" "$grouped_repo/cas-cli" --check >/dev/null 2>&1; then
    echo 'FAIL unwired integration source was not detected' >&2
    exit 1
fi
printf 'ok   grouped harnesses resolve sources, refuse phantom binaries, and detect unwired tests\n'

# Cargo also auto-discovers tests/<suite>/main.rs. Consolidation must account
# for these entry points, not just tests/*.rs (cas-f40e lost 34 hook tests).
rm "$grouped_repo/cas-cli/tests/unwired.rs"
mkdir -p "$grouped_repo/cas-cli/tests/hooks_test"
printf '%s\n' '#[path = "mod.rs"]' 'mod hooks_test;' >"$grouped_repo/cas-cli/tests/hooks_test/main.rs"
printf '%s\n' '#[test] fn nested_hook_contract() {}' >"$grouped_repo/cas-cli/tests/hooks_test/mod.rs"
if python3 "$script_dir/cas-test-targets.py" "$grouped_repo/cas-cli" --check >/dev/null 2>&1; then
    echo 'FAIL unregistered directory-main suite was not detected' >&2
    exit 1
fi
printf '%s\n' '#[path = "../hooks_test/main.rs"]' 'mod hooks_test;' >>"$grouped_repo/cas-cli/tests/integration/cli.rs"
python3 "$script_dir/cas-test-targets.py" "$grouped_repo/cas-cli" --check
directory_mapping="$(python3 "$script_dir/cas-test-targets.py" "$grouped_repo/cas-cli" | grep '^hooks_test|')"
[[ "$directory_mapping" == 'hooks_test|integration_cli' ]]
git -C "$grouped_repo" add .
git -C "$grouped_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm 'register directory-main suite'
directory_output="$(cd "$grouped_repo" && bash ./scripts/check-scoped-test-surface.sh --resolve-targets --base HEAD~1 --)"
[[ "$directory_output" == 'SCOPED_PROOF_TARGET_ARGS: --test integration_cli' ]]
printf 'ok   directory-main suites reject missing registration and route to grouped targets\n'

# A grouped target can run its sibling suite while filtering out every changed
# test. Positional filters must cover each required suite within the binary.
(
    cd "$grouped_repo"
    git config user.name scoped-surface-test
    git config user.email scoped-surface@example.test
    printf '// hook schema changed\n' >>cas-cli/tests/hook_schema.rs
    git commit -qam 'change hook schema suite'
    suite_args=(--base HEAD^ -- -p cas --test integration_contracts)
    bash "$checker" "${suite_args[@]}" 'hook_schema::' >/dev/null
    for filter in agents_md 'hook_schema::schema_contract'; do
        if suite_proof="$(bash "$checker" "${suite_args[@]}" "$filter" 2>&1)"; then
            printf 'FAIL positional filter %s omitted required hook schema tests\n' "$filter" >&2
            exit 1
        fi
        grep -qF "missing integration suite 'hook_schema'" <<<"$suite_proof"
    done
    if bash "$checker" "${suite_args[@]}" -E 'test(agents_md)' >/dev/null 2>&1; then
        echo 'FAIL nextest filter expression narrowed away cas integration tests' >&2
        exit 1
    fi
    printf '// agents contract changed\n' >>cas-cli/tests/agents_md.rs
    git commit -qam 'change sibling suite'
    suite_args=(--base HEAD~2 -- -p cas --test integration_contracts)
    if bash "$checker" "${suite_args[@]}" 'hook_schema::' >/dev/null 2>&1; then
        echo 'FAIL suite filter omitted a second required suite in the same target' >&2
        exit 1
    fi
    bash "$checker" "${suite_args[@]}" 'hook_schema::' 'agents_md::' >/dev/null
)
printf 'ok   grouped integration proofs require positional coverage of every changed suite\n'

# The sibling suite still runs even when --skip removes the required suite.
(
    cd "$grouped_repo"
    printf '{"hooks": {}}\n' >.codex/hooks.json
    git commit -qam 'change Codex hooks config'
    hook_args=(--base HEAD^ -- -p cas --tests 'hook_schema::' agents_md --)
    if bash "$checker" "${hook_args[@]}" --skip 'hook_schema::' >/dev/null 2>&1 ||
        bash "$checker" "${hook_args[@]}" --skip='hook_schema::' >/dev/null 2>&1; then
        echo 'FAIL hook proof accepted a skip that excludes the required suite' >&2
        exit 1
    fi
    bash "$checker" "${hook_args[@]}" --skip unrelated_case >/dev/null
)
printf 'ok   hook proofs reject both skip forms that exclude the required suite and accept unrelated skips\n'

# A target name is only evidence when Cargo selected the package that owns it.
# Add a new workspace member and give another member identically named tests.
workspace_repo="$tmpdir/workspace-repo"
mkdir -p "$workspace_repo/cas-cli/src" "$workspace_repo/crates/cas-decoy/"{src,tests}
git -C "$workspace_repo" init -q -b main
(
    cd "$workspace_repo"
    git config user.name scoped-surface-test
    git config user.email scoped-surface@example.test
    printf '[workspace]\nresolver = "2"\nmembers = ["cas-cli", "crates/cas-*"]\n' >Cargo.toml
    printf '[package]\nname = "cas"\nversion = "0.1.0"\n' >cas-cli/Cargo.toml
    printf '#[test] fn remaining_cli_contract() {}\n' >cas-cli/src/lib.rs
    printf 'pub fn migrated() {}\n' >cas-cli/src/moved.rs
    printf '[package]\nname = "cas-decoy"\nversion = "0.1.0"\n' >crates/cas-decoy/Cargo.toml
    printf '#[test] fn runtime_unit() {}\n' >crates/cas-decoy/src/lib.rs
    printf '#[test] fn runtime_contract() {}\n' >crates/cas-decoy/tests/runtime_contract.rs
    git add .
    git commit -qm baseline

    mkdir -p crates/cas-runtime/{src,tests/contracts}
    printf '[package]\nname = "cas-runtime"\nversion = "0.1.0"\n\n[[test]]\nname = "runtime_contract"\npath = "tests/contracts/entry.rs"\n' \
        >crates/cas-runtime/Cargo.toml
    printf 'pub mod runtime;\n' >crates/cas-runtime/src/lib.rs
    printf 'pub fn start() {}\n' >crates/cas-runtime/src/runtime.rs
    printf '#[test] fn runtime_contract() { cas_runtime::runtime::start(); }\n' \
        >crates/cas-runtime/tests/contracts/entry.rs
    git add .
    git commit -qm 'add workspace crate and integration suite'
    bash "$checker" --base HEAD^ -- --package=cas-runtime >/dev/null
    if decoy_proof="$(bash "$checker" --base HEAD^ -- -p cas-decoy --lib --test runtime_contract 2>&1)"; then
        echo 'FAIL unrelated package proved the new workspace crate' >&2
        exit 1
    fi
    grep -qF "missing package 'cas-runtime'" <<<"$decoy_proof"
    if bash "$checker" --base HEAD^ -- -p cas-runtime -p cas-decoy -E 'package(cas-decoy)' >/dev/null 2>&1; then
        echo 'FAIL nextest expression restricted proof to the unrelated package' >&2
        exit 1
    fi
    printf 'ok   new workspace crate requires its own package proof\n'

    printf '// source-only change\n' >>crates/cas-runtime/src/runtime.rs
    git commit -qam 'change workspace implementation'
    bash "$checker" --base HEAD^ -- -p cas-runtime --lib --test runtime_contract >/dev/null
    if bash "$checker" --base HEAD^ -- -p cas-runtime --lib >/dev/null 2>&1; then
        echo 'FAIL workspace source proof omitted its discovered consumer' >&2
        exit 1
    fi
    printf 'ok   workspace source discovery requires its tracked integration consumer\n'

    printf '// integration-only change\n' >>crates/cas-runtime/tests/contracts/entry.rs
    git commit -qam 'change the explicitly named integration suite'
    workspace_args="$(bash "$checker" --resolve-targets --base HEAD^ --)"
    [[ "$workspace_args" == 'SCOPED_PROOF_TARGET_ARGS: -p cas-runtime --test=runtime_contract' ]]
    bash "$checker" --base HEAD^ -- -p cas-runtime --test=runtime_contract >/dev/null
    printf 'ok   changed workspace test resolves its manifest target\n'

    git mv cas-cli/src/moved.rs crates/cas-runtime/src/moved.rs
    git commit -qm 'move source across packages'
    git diff --name-status HEAD^ HEAD | grep -q '^R100'
    if move_proof="$(bash "$checker" --base HEAD^ -- -p cas-runtime --lib 2>&1)"; then
        echo 'FAIL cross-crate move omitted the source package' >&2
        exit 1
    fi
    grep -qF "missing package 'cas'" <<<"$move_proof"
    bash "$checker" --base HEAD^ -- -p cas -p cas-runtime --lib >/dev/null
    printf 'ok   cross-crate rename requires proof for both packages\n'

    # A cas-hooks handler change owes cas-cli's hook_schema contract too.
    mkdir -p crates/cas-hooks/src cas-cli/tests
    printf '[package]\nname = "cas-hooks"\nversion = "0.1.0"\n' >crates/cas-hooks/Cargo.toml
    printf '#[test] fn handler_unit() {}\n' >crates/cas-hooks/src/lib.rs
    printf '#[test] fn schema_contract() {}\n' >cas-cli/tests/hook_schema.rs
    git add crates/cas-hooks cas-cli/tests
    git commit -qm 'add hook crate and its schema contract'
    printf '// handler changed\n' >>crates/cas-hooks/src/lib.rs
    git commit -qam 'change a hook handler'
    hook_targets="$(bash "$checker" --resolve-targets --base HEAD^ --)"
    [[ "$hook_targets" == 'SCOPED_PROOF_TARGET_ARGS: -p cas-hooks -p cas --lib --test hook_schema' ]]
    if hook_proof="$(bash "$checker" --base HEAD^ -- -p cas-hooks --lib 2>&1)"; then
        echo 'FAIL hook crate proof omitted the hook_schema contract' >&2
        exit 1
    fi
    grep -qF "missing package 'cas'" <<<"$hook_proof"
    bash "$checker" --base HEAD^ -- -p cas-hooks -p cas --lib --test hook_schema >/dev/null
    printf 'ok   a hook crate change requires the cas-cli hook schema contract\n'

    for package in cas-types cas-core; do
        mkdir -p "crates/$package/src"
        printf '[package]\nname = "%s"\nversion = "0.1.0"\n' "$package" >"crates/$package/Cargo.toml"
        printf '#[test] fn package_contract() {}\n' >"crates/$package/src/lib.rs"
    done
    git add crates/cas-types crates/cas-core
    git commit -qm 'add filterset workspace fixture'
    printf '// types changed\n' >>crates/cas-types/src/lib.rs
    git commit -qam 'change cas-types module'
    package_args=(--base HEAD^ -- -p cas-types -p cas-core)
    bash "$checker" "${package_args[@]}" >/dev/null
    if bash "$checker" "${package_args[@]}" --filterset='package(cas-core)' >/dev/null 2>&1 ||
        bash "$checker" "${package_args[@]}" --filterset 'package(cas-core)' >/dev/null 2>&1; then
        echo 'FAIL nextest filterset narrowed away cas-types' >&2
        exit 1
    fi
    printf 'ok   neither nextest filterset form can omit the changed package\n'
)

# Two sibling source files can each have an inner `mod tests`. Their proof
# paths must keep the parent module, and a shared prefix filter must cover
# both (the same substring matching used by cargo nextest).
nested_repo="$tmpdir/nested-modules-repo"
mkdir -p "$nested_repo/cas-cli/src/cli" "$nested_repo/cas-cli/tests" "$nested_repo/scripts"
cp "$checker" "$nested_repo/scripts/check-scoped-test-surface.sh"
chmod +x "$nested_repo/scripts/check-scoped-test-surface.sh"
printf '%s\n' 'mod tests { #[test] fn status_case() {} }' \
    >"$nested_repo/cas-cli/src/cli/hub.rs"
printf '%s\n' 'mod tests { #[test] fn authorize_case() {} }' \
    >"$nested_repo/cas-cli/src/cli/hub_reverse_pairing.rs"
git -C "$nested_repo" init -q -b main
git -C "$nested_repo" add .
git -C "$nested_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm baseline
git -C "$nested_repo" checkout -qb changed
printf '%s\n' '// status changed' >>"$nested_repo/cas-cli/src/cli/hub.rs"
printf '%s\n' '// authorize changed' >>"$nested_repo/cas-cli/src/cli/hub_reverse_pairing.rs"
git -C "$nested_repo" add .
git -C "$nested_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm 'change sibling modules'
nested_targets="$(cd "$nested_repo" && bash ./scripts/check-scoped-test-surface.sh --resolve-targets --base main --)"
[[ "$nested_targets" == 'SCOPED_PROOF_TARGET_ARGS: --lib cli::hub::tests cli::hub_reverse_pairing::tests' ]]
nested_proof="$(cd "$nested_repo" && bash ./scripts/check-scoped-test-surface.sh --base main -- -p cas --lib cli::hub)"
grep -qF 'SCOPED_PROOF: targets=lib:cli::hub::tests,lib:cli::hub_reverse_pairing::tests result=PASS' <<<"$nested_proof"
if (cd "$nested_repo" && bash ./scripts/check-scoped-test-surface.sh --base main -- -p cas --lib status_case) >/dev/null 2>&1; then
    echo 'FAIL: one status test incorrectly covered both sibling modules' >&2
    exit 1
fi
printf 'ok   sibling nested test modules preserve paths and accept a shared prefix filter\n'

# cas-e4d2: excluding one known-broken test must not read as a module filter.
# Both the libtest-style `-- --skip X` and nextest's `-E 'not test(=X)'` keep
# an unfiltered --lib run covering every changed module.
for exclusion in "-- --skip cli::other::tests::broken" "-E not(test(=cli::other::tests::broken))"; do
    # shellcheck disable=SC2086 # the exclusion is deliberately word-split.
    skip_proof="$(cd "$nested_repo" && bash ./scripts/check-scoped-test-surface.sh --base main -- -p cas --lib $exclusion)"
    grep -qF 'SCOPED_PROOF: targets=lib:cli::hub::tests,lib:cli::hub_reverse_pairing::tests result=PASS' <<<"$skip_proof"
done
printf 'ok   a skipped test is an exclusion, not a module filter\n'
# A close has 15 seconds for surface discovery. Give the shared CI host twice
# that wall budget, and count Git searches so the process fan-out regression
# fails deterministically even with a small test tree on a fast host.
batch_repo="$tmpdir/batch-repo"
mkdir -p "$batch_repo/cas-cli/src" "$batch_repo/cas-cli/tests" "$batch_repo/scripts"
cp "$checker" "$batch_repo/scripts/check-scoped-test-surface.sh"
for index in {1..58}; do
    printf 'pub fn factory_operation_%s() {}\n' "$index" >"$batch_repo/cas-cli/src/module_$index.rs"
    printf 'use module_%s::factory_operation_%s;\n' "$index" "$index" >>"$batch_repo/cas-cli/tests/source_consumers.rs"
done
# Include a large public API: repeating every qualified symbol inside one
# alternation can exceed Git's regex compiler limit despite avoiding argv caps.
for index in {1..300}; do
    printf 'pub fn factory_large_api_%s() {}\n' "$index" >>"$batch_repo/cas-cli/src/module_1.rs"
done
for skill in first second; do
    mkdir -p "$batch_repo/cas-cli/src/builtins/skills/$skill"
    printf 'fixture skill\n' >"$batch_repo/cas-cli/src/builtins/skills/$skill/SKILL.md"
done
printf '%s\n' 'cas-cli/src/builtins/skills/first/SKILL.md' >"$batch_repo/cas-cli/tests/source_builtin.rs"
printf '%s\n' 'skills/second/SKILL.md' >"$batch_repo/cas-cli/tests/catalog_builtin.rs"
git -C "$batch_repo" init -q -b main
git -C "$batch_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid add .
git -C "$batch_repo" -c user.name=scoped-test-fixture -c user.email=scoped-test-fixture@example.invalid commit -qm baseline
python3 - "$batch_repo" "$no_rg_bin" "$tmpdir/batch-git.trace" <<'PY_BATCH'
from pathlib import Path
import os
import subprocess
import sys
import time

repo, search_path, trace = map(Path, sys.argv[1:])
paths = sorted(str(path.relative_to(repo)) for path in (repo / 'cas-cli/src').rglob('*') if path.is_file())
assert len(paths) == 60, paths
started = time.monotonic()
result = subprocess.run(
    ['bash', './scripts/check-scoped-test-surface.sh', '--resolve-targets', '--base', 'HEAD', '--paths-from-stdin', '--'],
    cwd=repo, env=dict(os.environ, PATH=str(search_path), GIT_TRACE=str(trace)),
    input='\n'.join(paths) + '\n', capture_output=True, text=True, timeout=60,
)
elapsed = time.monotonic() - started
assert result.returncode == 0, result.stdout + result.stderr
for target in ['source_consumers', 'source_builtin', 'catalog_builtin']:
    assert f'--test {target}' in result.stdout, result.stdout
searches = sum('built-in: git grep ' in line for line in trace.read_text().splitlines())
print(f'60-path no-rg delivery: {searches} test-tree searches, {elapsed:.3f}s', flush=True)
assert searches <= 2, f'expected one search per kind, found {searches}'
assert elapsed < 30, f'60-path discovery took {elapsed:.3f}s (30s shared-host allowance)'
PY_BATCH
printf 'ok   60-path delivery batches searches within the close budget\n'
# The same discovery must survive deliveries larger than Git's regex compiler
# limit. Keep consumers across the path list, a duplicate consumer, and a final
# partial batch; comments and untracked files still cannot create targets.
python3 - "$batch_repo" <<'PY_LARGE_SETUP'
from pathlib import Path
import subprocess
import sys

repo = Path(sys.argv[1])
for index in range(58, 1313):
    path = repo / f'cas-cli/src/large_delivery/proof_surface_module_{index:04}.rs'
    path.parent.mkdir(exist_ok=True)
    path.write_text('pub fn operation() {}\n')
(repo / 'cas-cli/tests/source_consumers.rs').open('a').write(
    'use large_delivery::proof_surface_module_1312::operation;\n'
)
(repo / 'cas-cli/tests/chunk_use.rs').write_text(
    'use large_delivery::proof_surface_module_0058::operation;\n'
)
(repo / 'cas-cli/tests/chunk_symbol.rs').write_text(
    'fn test() { large_delivery::proof_surface_module_0700::operation(); }\n'
)
(repo / 'cas-cli/tests/chunk_path.rs').write_text(
    'const SOURCE: &str = include_str!("cas-cli/src/large_delivery/proof_surface_module_1312.rs");\n'
)
(repo / 'cas-cli/tests/comment_only.rs').write_text(
    '// large_delivery::proof_surface_module_1312::operation();\n'
)
subprocess.run(['git', 'add', '.'], cwd=repo, check=True)
(repo / 'cas-cli/tests/untracked.rs').write_text(
    'use large_delivery::proof_surface_module_1312::operation;\n'
)
subprocess.run(['git', 'config', 'color.grep', 'always'], cwd=repo, check=True)
PY_LARGE_SETUP
python3 - "$batch_repo" "$no_rg_bin" "$tmpdir/large-git.trace" <<'PY_LARGE'
from pathlib import Path
import os
import shlex
import subprocess
import sys

repo, search_path, trace = map(Path, sys.argv[1:])
# Model a Git regex compiler with a finite input budget. Newer host Git can
# accept the oversized union, so a host-dependent compiler error is no oracle.
# All accepted searches still execute real Git against the tracked fixtures.
bounded_bin = repo / 'bounded-bin'
bounded_bin.mkdir()
for tool in search_path.iterdir():
    if tool.name != 'git':
        (bounded_bin / tool.name).symlink_to(tool.resolve())
git = bounded_bin / 'git'
git.write_text(f'''#!{sys.executable}
import os, subprocess, sys
real_git = {str((search_path / 'git').resolve())!r}
if sys.argv[1:2] == ['grep'] and '-E' in sys.argv and '-f' in sys.argv:
    pattern = sys.stdin.buffer.read()
    if len(pattern) > 65536:
        print('fixture: Git regex exceeds portable compile budget', file=sys.stderr)
        sys.exit(2)
    sys.exit(subprocess.run([real_git, *sys.argv[1:]], input=pattern).returncode)
os.execv(real_git, [real_git, *sys.argv[1:]])
''')
git.chmod(0o755)
paths = sorted(str(path.relative_to(repo)) for path in (repo / 'cas-cli/src').rglob('*') if path.is_file())
assert len(paths) == 1315, len(paths)
result = subprocess.run(
    ['bash', './scripts/check-scoped-test-surface.sh', '--resolve-targets', '--base', 'HEAD', '--paths-from-stdin', '--'],
    cwd=repo, env=dict(os.environ, PATH=str(bounded_bin), GIT_TRACE=str(trace)),
    input='\n'.join(paths) + '\n', capture_output=True, text=True, timeout=60,
)
assert result.returncode == 0, result.stdout + result.stderr
args = shlex.split(result.stdout)
targets = [args[index + 1] for index, value in enumerate(args) if value == '--test']
assert len(targets) == len(set(targets)), targets
assert set(targets) == {
    'source_consumers', 'source_builtin', 'catalog_builtin',
    'chunk_use', 'chunk_symbol', 'chunk_path',
}, targets
searches = sum('built-in: git grep ' in line for line in trace.read_text().splitlines())
assert searches <= 8, f'1315-path discovery used {searches} searches'
print(f'ok   1315-path delivery preserves consumer union in {searches} searches')
PY_LARGE
printf 'PASS: scoped test surface backend and nested-module mapping verified.\n'
