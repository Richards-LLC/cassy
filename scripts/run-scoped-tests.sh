#!/usr/bin/env bash
#
# Mechanical guard against silent-success test runs (cas-a967 / GH #173).
#
# On 2026-08-07 three independent test invocations in this repo exited 0 while
# executing ZERO tests. A worker judging green by exit code shipped unverified
# work three times in one task:
#
#   1. `cargo test -p cas-cli --lib <filter>` — the crate is named `cas`, not
#      `cas-cli`. cargo errors, but a compound command wrapper swallowed it.
#   2. `cargo test --lib -p cas <filter>` with a RELATIVE $ZIG path from a
#      worktree — ghostty_vt_sys's build script panics. Build scripts run with
#      cwd set to the crate directory, so `.context/zig/zig` resolves against
#      the wrong root and is never found.
#   3. `cargo test --lib -p cas some_module::tests::` where the real module is
#      `some_module::additive_only_tests::` — cargo printed, verbatim,
#      "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3929
#      filtered out" and exited 0.
#
# rule-173 covers the discipline half (trust the "test result:" line and its
# passed count, quote counts in close notes). This script is the mechanical
# half, so honesty does not depend on discipline alone.
#
# THE VERDICT. A run passes only if all three hold:
#
#   a. cargo itself exited 0, AND
#   b. at least one test-harness summary line was emitted (a run that never
#      reached the harness — unresolved package, build-script panic, link
#      failure — proves nothing, even if something upstream swallowed the
#      exit code), AND
#   c. the total passed count is greater than zero (an all-filtered run is a
#      failure to run, not a pass).
#
# (b) is the load-bearing one. (a) alone is exactly the check that failed
# three times; a wrapper, a `&&` chain or a backgrounded pipeline can drop a
# nonzero status, but none of them can invent a "test result:" line.
#
# Both harness formats are understood: `cargo test`'s "test result: ok. N
# passed" and `cargo nextest run`'s "Summary [...] N tests run: M passed".
#
# Usage — every argument other than `--proof` is passed through to cargo:
#
#   scripts/run-scoped-tests.sh -p cas-hub --lib
#   scripts/run-scoped-tests.sh --proof -p cas --lib my_module
#   scripts/run-scoped-tests.sh --proof -p cas --test integration_cli
#   scripts/run-scoped-tests.sh --lib -- --nocapture
#
# To leave out one known-broken test from a --proof run, use nextest's filter
# expression (or the libtest-style `-- --skip`; the surface check reads both as
# exclusions, not module filters):
#
#   scripts/run-scoped-tests.sh --proof -p cas --lib -E 'not test(=path::to::broken_test)'
#   make -C cas-cli test-scoped SCOPED_ARGS='-p cas --lib my_module'
#
# Scope it, as always: a full `cargo test` here links ~64 test binaries.
#
# Environment:
#   CARGO         cargo binary to invoke (default: cargo)
#   CARGO_CMD     subcommand: "nextest run" (default) or "test"
#   SCOPED_TEST_LOG
#                 path to keep the captured run log (default: a temp file).
#                 With --proof, the log also records the exact command, HEAD,
#                 base, platform, and cargo exit for supervisor base-red
#                 comparisons. Place both logs under the task's durable
#                 artifacts directory and use the same SCOPED_PROOF_BASE and
#                 command in base and delivery checkouts.
#   SCOPED_PROOF_BASE
#                 git ref for the committed-diff proof baseline (default:
#                 SCOPED_PROOF_TARGET_BRANCH merge-base, then origin/main,
#                 main, then HEAD^)
#   SCOPED_PROOF_TARGET_BRANCH
#                 declared WorkTarget branch. When SCOPED_PROOF_BASE is unset,
#                 the surface checker uses merge-base(HEAD, this branch).
#   SCOPED_PROOF_RECEIPT
#                 durable path for the proof receipt. --proof writes an
#                 exact-tip, content-addressed receipt after both the test and
#                 surface checks pass (default: <git-common-dir>/cas/
#                 scoped-proof/<head>.receipt). Cite its short
#                 `SCOPED_PROOF_RECEIPT: id=… path=…` line in a task note when
#                 the full targets line exceeds the note limit; close reads
#                 and verifies the file.
#
# Exit codes: 0 = genuinely green with a nonzero passed count,
#             1 = the run failed, executed nothing, or `--proof` missed a
#                 committed source/test surface.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CARGO="${CARGO:-cargo}"
CARGO_CMD="${CARGO_CMD:-nextest run}"

# `--proof` is deliberately opt-in. Workers need fast, narrow filters while
# developing; the committed-diff check belongs to the final receipt they quote
# at handoff, where an incomplete surface must fail loudly instead of reading
# as a green proof.
proof_mode=0
proof_args=()
for arg in "$@"; do
    if [[ "$arg" == "--proof" ]]; then
        proof_mode=1
    else
        proof_args+=("$arg")
    fi
done
set -- "${proof_args[@]}"

if [[ $# -eq 0 ]]; then
    echo "error: refusing to run unscoped." >&2
    echo "Pass the edited package, e.g. scripts/run-scoped-tests.sh -p cas-hub --lib" >&2
    echo "Use --tests for integration tests. Run each local package separately." >&2
    exit 1
fi

# nextest's positional filter is a literal substring match, not a regex. A
# regex-looking final argument therefore costs a full build only to hit the
# zero-test guard below. Do not warn for `-E`: that is nextest's explicit
# expression syntax and is the suggested escape hatch for real regexes.
scope_filter="${!#}"
regex_filter=0
if [[ " $* " != *" -E "* && " $* " != *" --filter-expr "* ]]; then
    for metachar in '(' ')' '|' '[' ']' '+' '*' '?' '^' '$' '\\'; do
        if [[ "${scope_filter}" == *"${metachar}"* ]]; then
            regex_filter=1
            break
        fi
    done
fi

if [[ "${regex_filter}" -eq 1 ]]; then
    echo "WARNING: nextest filters are substring matches, not regexes — your pattern contains regex syntax: ${scope_filter}" >&2
    echo "         Use a shared literal substring, or nextest's -E expression syntax for regex matching." >&2
    echo >&2
fi

# ---------------------------------------------------------------------------
# Preflight: shape 2, caught before the build rather than after it.
#
# The build script resolves $ZIG with cwd = the crate directory, so a relative
# path that works from the repo root silently fails to resolve from a
# worktree. Failing here costs a second; failing in the build script costs a
# compile and produces a panic buried in cargo's "Caused by:" block.
# ---------------------------------------------------------------------------
if [[ -n "${ZIG:-}" ]]; then
    if [[ "${ZIG}" != /* ]]; then
        echo "FAIL: \$ZIG is a relative path: ${ZIG}" >&2
        echo >&2
        echo "Build scripts run with cwd set to the crate directory, not the repo root," >&2
        echo "so a relative ZIG resolves against the wrong directory and ghostty_vt_sys's" >&2
        echo "build script panics. This is GH #173 shape 2. Export an absolute path:" >&2
        echo "  export ZIG=\"${REPO_ROOT}/.context/zig/zig\"" >&2
        exit 1
    fi
    if [[ ! -x "${ZIG}" ]]; then
        echo "FAIL: \$ZIG is set to ${ZIG}, which is not an executable file." >&2
        echo "Run ./scripts/bootstrap-zig.sh, or unset ZIG to fall back to PATH." >&2
        exit 1
    fi
fi

if [[ -n "${SCOPED_TEST_LOG:-}" ]]; then
    log="${SCOPED_TEST_LOG}"
    : >"${log}"
    clean_log="$(mktemp "${TMPDIR:-/tmp}/run-scoped-tests.XXXXXX")"
    trap 'rm -f "${clean_log}"' EXIT
else
    log="$(mktemp "${TMPDIR:-/tmp}/run-scoped-tests.XXXXXX")"
    clean_log="$(mktemp "${TMPDIR:-/tmp}/run-scoped-tests.XXXXXX")"
    trap 'rm -f "${log}" "${clean_log}"' EXIT
fi

# A failed --proof run cannot emit a PASS receipt. Keep its exact invocation
# and revision in the durable raw log so a supervisor can compare the same
# scoped command at the delivery base and head when the base is already red.
if [[ "${proof_mode}" -eq 1 && -n "${SCOPED_TEST_LOG:-}" ]]; then
    scoped_run_head="$(git -C "${REPO_ROOT}" rev-parse HEAD)"
    printf 'SCOPED_RUN: version=1 head=%s base=%s runner=%s platform=%s/%s command=scripts/run-scoped-tests.sh --proof %s\n' \
        "${scoped_run_head}" "${SCOPED_PROOF_BASE:-}" "${CARGO_CMD// /_}" \
        "$(uname -s)" "$(uname -m)" "$*" >>"${log}"
fi

echo "Running: ${CARGO} ${CARGO_CMD} $*"
echo

# Interleave stderr into the captured log: the build-script panic and the
# package-spec error both arrive on stderr, and the verdict below reads them.
python3 "${REPO_ROOT}/scripts/proof_target.py" run "${REPO_ROOT}" -- "${CARGO}" ${CARGO_CMD} "$@" 2>&1 | tee -a "${log}"
cargo_status="${PIPESTATUS[0]}"
if [[ "${proof_mode}" -eq 1 && -n "${SCOPED_TEST_LOG:-}" ]]; then
    printf 'SCOPED_RUN_RESULT: cargo_exit=%s\n' "${cargo_status}" >>"${log}"
fi

# Cargo and nextest color their summary text in CI. Keep the requested raw log
# intact, but make every verdict parse against one ANSI-free view so a green
# colorized run is judged the same way as a green plain-text run.
sed -E $'s/\x1b\\[[0-9;]*[A-Za-z]//g' "${log}" >"${clean_log}"

# ---------------------------------------------------------------------------
# Verdict
# ---------------------------------------------------------------------------

# `cargo test`: "test result: ok. 524 passed; 0 failed; ..."
cargo_test_summaries="$(grep -c '^test result:' "${clean_log}" 2>/dev/null || true)"
cargo_test_passed="$(
    sed -n 's/^test result: [a-zA-Z]*\. \([0-9]\{1,\}\) passed.*/\1/p' "${clean_log}" 2>/dev/null |
        awk '{ total += $1 } END { print total + 0 }'
)"

# `cargo nextest run`: "Summary [ 1.234s] 524 tests run: 524 passed, 0 skipped"
nextest_summaries="$(grep -cE '^ *Summary +\[.*\] +[0-9]+ tests? run:' "${clean_log}" 2>/dev/null || true)"
nextest_passed="$(
    sed -n 's/^ *Summary \{1,\}\[.*\] *[0-9]\{1,\} tests\{0,1\} run: \([0-9]\{1,\}\) passed.*/\1/p' "${clean_log}" 2>/dev/null |
        awk '{ total += $1 } END { print total + 0 }'
)"

summaries=$((cargo_test_summaries + nextest_summaries))
passed=$((cargo_test_passed + nextest_passed))

filtered="$(
    sed -n 's/^test result:.* \([0-9]\{1,\}\) filtered out.*/\1/p' "${clean_log}" 2>/dev/null |
        awk '{ total += $1 } END { print total + 0 }'
)"

echo
echo "--- scoped-test guard (GH #173) ---"

fail() {
    echo "FAIL: $1" >&2
    shift
    for line in "$@"; do
        echo "      ${line}" >&2
    done
    exit 1
}

# (a) cargo's own status. Diagnose the two shapes that produce it, because the
#     real error is buried far above the tail a reader usually sees.
if [[ "${cargo_status}" -ne 0 ]]; then
    detail=()
    if grep -q 'did not match any packages\|package ID specification' "${clean_log}" 2>/dev/null; then
        detail+=("The package name did not resolve. In this workspace the binary crate")
        detail+=("is \`cas\` (directory cas-cli/) — \`-p cas-cli\` matches nothing. GH #173 shape 1.")
    fi
    if grep -q 'failed to run custom build command' "${clean_log}" 2>/dev/null; then
        detail+=("A build script failed — no test binary was ever produced, so nothing ran.")
        detail+=("If it is ghostty_vt_sys, check \$ZIG is an absolute path. GH #173 shape 2.")
    fi
    if [[ "${cargo_status}" -eq 4 && "${summaries}" -gt 0 && "${passed}" -eq 0 && "${regex_filter}" -eq 1 ]]; then
        detail+=("nextest filters are substring matches, not regexes — your pattern contains regex syntax: \`${scope_filter}\`.")
        detail+=("Use a shared literal substring, or nextest's -E expression syntax for regex matching.")
    fi
    fail "the test run exited ${cargo_status}." "${detail[@]}"
fi

# (b) Did a test harness actually report? An exit code can be swallowed by a
#     wrapper or a pipeline; a summary line cannot be faked into existence.
if [[ "${summaries}" -eq 0 ]]; then
    fail "cargo exited 0 but no test harness ever reported." \
        "Not one \"test result:\" or nextest \"Summary\" line was emitted, so no test" \
        "binary ran to completion. An exit code of 0 here means the failure was" \
        "swallowed upstream (build-script panic, unresolved package, link error)" \
        "— it does not mean the tests passed. GH #173 shapes 1 and 2."
fi

# (c) Did anything actually execute?
if [[ "${passed}" -eq 0 ]]; then
    detail=(
        "${filtered} test(s) were filtered out — the filter matched nothing, so this run" \
        "verified nothing. \"test result: ok\" with a passed count of 0 is a" \
        "failure to run, not a pass. Check the module path: a stale filter like" \
        "\`mod::tests::\` silently matches zero tests when the module was renamed" \
        "(e.g. to \`mod::additive_only_tests::\`). GH #173 shape 3."
    )
    if [[ "${regex_filter}" -eq 1 ]]; then
        detail+=(
            "nextest filters are substring matches, not regexes — your pattern contains regex syntax: \`${scope_filter}\`." \
            "Use a shared literal substring, or nextest's -E expression syntax for regex matching."
        )
    fi
    fail "0 tests passed across ${summaries} harness summary line(s)." "${detail[@]}"
fi

echo "PASS: ${passed} test(s) passed across ${summaries} harness summary line(s)."
if [[ "${filtered}" -gt 0 ]]; then
    echo "      (${filtered} filtered out by the scope — expected for a scoped run.)"
fi
echo "Quote that passed count in your close note (rule-173)."

if [[ "${proof_mode}" -eq 1 ]]; then
    proof_checker_args=()
    if [[ -n "${SCOPED_PROOF_BASE:-}" ]]; then
        proof_checker_args+=(--base "${SCOPED_PROOF_BASE}")
    fi
    proof_output="$(cd "${REPO_ROOT}" && "${REPO_ROOT}/scripts/check-scoped-test-surface.sh" "${proof_checker_args[@]}" -- "$@" 2>&1)"
    proof_status=$?
    printf '%s\n' "${proof_output}"
    if [[ "${proof_status}" -ne 0 ]]; then
        echo "FAIL: --proof surface validation rejected this test receipt." >&2
        exit 1
    fi
    proof_base="${SCOPED_PROOF_BASE:-}"
    if [[ -z "${proof_base}" && -n "${SCOPED_PROOF_TARGET_BRANCH:-}" ]]; then
        proof_base="${SCOPED_PROOF_TARGET_BRANCH}"
    fi
    if [[ -z "${proof_base}" ]]; then
        if git -C "${REPO_ROOT}" rev-parse --verify --quiet origin/main >/dev/null; then
            proof_base=origin/main
        elif git -C "${REPO_ROOT}" rev-parse --verify --quiet main >/dev/null; then
            proof_base=main
        else
            proof_base=HEAD^
        fi
    fi
    proof_merge_base="$(git -C "${REPO_ROOT}" merge-base "${proof_base}" HEAD)"
    printf 'SCOPED_PROOF: command=scripts/run-scoped-tests.sh --proof'
    printf ' %q' "$@"
    printf ' result=PASS base=%s head=%s\n' "${proof_merge_base}" "$(git -C "${REPO_ROOT}" rev-parse HEAD)"

    # Keep the receipt intentionally line-oriented and shell-safe. The release
    # train rechecks every field against the current branch and the shared
    # classifier; the digest only proves the fields were not edited after the
    # proof runner wrote them.
    if [[ -z "${SCOPED_PROOF_RECEIPT:-}" ]]; then
        proof_common_dir="$(git -C "${REPO_ROOT}" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)"
        if [[ -n "${proof_common_dir}" ]]; then
            SCOPED_PROOF_RECEIPT="${proof_common_dir}/cas/scoped-proof/$(git -C "${REPO_ROOT}" rev-parse HEAD).receipt"
        fi
    elif [[ "${SCOPED_PROOF_RECEIPT}" != /* ]]; then
        SCOPED_PROOF_RECEIPT="${PWD}/${SCOPED_PROOF_RECEIPT}"
    fi
    if [[ -n "${SCOPED_PROOF_RECEIPT:-}" ]]; then
        proof_head="$(git -C "${REPO_ROOT}" rev-parse HEAD)"
        proof_changed_files="$(git -C "${REPO_ROOT}" diff --name-only "${proof_merge_base}" HEAD | sed '/^$/d' | wc -l | tr -d '[:space:]')"
        proof_targets="$(printf '%s\n' "${proof_output}" | sed -n 's/^SCOPED_PROOF: targets=//p' | sed -E 's/[[:space:]]+result=PASS.*$//' | tail -1)"
        proof_payload="version=1\nresult=PASS\nhead_sha=${proof_head}\nbase_sha=${proof_merge_base}\nchanged_files=${proof_changed_files}\ntargets=${proof_targets}\nworktree=${REPO_ROOT}"
        proof_id="sp-$(printf '%b\n' "${proof_payload}" | python3 -c 'import hashlib, sys; print(hashlib.sha256(sys.stdin.buffer.read()).hexdigest())')"
        proof_receipt_dir="$(dirname "${SCOPED_PROOF_RECEIPT}")"
        mkdir -p "${proof_receipt_dir}"
        proof_receipt_tmp="${SCOPED_PROOF_RECEIPT}.tmp.$$"
        {
            printf '%b\n' "${proof_payload}"
            printf 'receipt_id=%s\n' "${proof_id}"
        } >"${proof_receipt_tmp}"
        mv -f "${proof_receipt_tmp}" "${SCOPED_PROOF_RECEIPT}"
        printf 'SCOPED_PROOF_RECEIPT: id=%s path=%s\n' "${proof_id}" "${SCOPED_PROOF_RECEIPT}"
    fi
else
    echo "      Iteration receipt only. Add --proof for committed-diff surface validation at handoff."
fi
