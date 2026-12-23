#!/usr/bin/env python3
"""Run the script-tier tests a lane's changes touch (no build).

`make -C cas-cli test-ci-tiers` runs every script test and takes several
minutes, so merge admission runs the live crate guard plus entries whose subject changed:

- `scripts/test-<stem>.*` itself changed, or
- a file named `scripts/<stem>.*` changed (e.g. `scripts/check-foo.py`, its
  fixture `scripts/check-foo.json`), for the test `scripts/test-<stem>.*`, or
- an additional input in SCRIPT_INPUTS changed, for its registered script test.
- a non-script input in NAMED changed, for its one named assertion.
- either terminal-qa runner copy changed, for `terminal-qa.test.mjs`.
- a registered input in PROVISIONED_INPUTS changed, for its provisioned suite.

Entries in HEAVY take longer than lane admission's budget allows (about 90 s
for every fast row together). They are reported as deferred to the full
`ci-script-tests` row, which the integration sweep and the cut still run.
Provisioned suites run in the existing scoped validation job on changed
inputs. The source-built terminal suite also runs after the full-lane build.
The integration tier uses --all --scope-base to keep its other checks while
running visual-QA tool fixtures only for their registered inputs. Plain --all
and the Makefile assembly target remain exhaustive; an unknown scope base
retains every fixture.

With --compare, each failed case is rerun on the base commit (--base or
--scope-base) in its own checkout, with that commit's scripts. A case that
fails there too is reported by name and holds nothing. A case that passes
there, or doesn't exist there, fails the run, and so does a comparison that
can't run (cas-5642).

Exit 0 when every selected test passes, 1 when one fails, 2 when the tier
list or the diff cannot be read.
"""

from __future__ import annotations

import argparse
import collections
import contextlib
from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait
import os
from fnmatch import fnmatchcase
from pathlib import Path
import re
import shlex
import signal
import subprocess
import sys
import tempfile
import time

MAKEFILE = "cas-cli/Makefile"
# Lines of a failing suite's output repeated after the summary (cas-5365).
FAILURE_TAIL_LINES = 60
# A failed case by its unittest name, with any subtest parameters.
FAILED_CASE = re.compile(r"(?:FAIL|ERROR): (\w+) \(__main__\.([\w.]+)\)(.*)")
WHOLE_SUITE = "(whole suite)"
# Failed cases may rerun on the base for this long; a landing may grow by a minute at most.
COMPARE_SECONDS = 50
TARGET = "test-ci-tiers:"
CRATE_GUARD = "scripts/check-crate-architecture.py"
# Measured on the factory host (2026-10-10, idle): each takes over 20 s alone,
# more than lane admission can spend on one row. PROVISIONED_INPUTS below
# records the separate path-scoped cohort added after those measurements.
HEAVY = {
    "scripts/test-codemap-latency-receipt.sh": 126,
    "scripts/test-fast-release-rows.py": 70,
    "scripts/test-worker-memory.py": 21,
}
# cas-eac2: hub-web/package.json scripts set worker-memory admission weights.
# cas-2077 changed one and first failed in the merge queue (4 GiB != 2 GiB);
# this one assertion pins that contract in 0.001 s. The full suite stays HEAVY.
NAMED = {
    **{path: "python3 scripts/test-ci-test-impact.py" for path in (
        "scripts/ci-test-impact.py", "scripts/test-ci-test-impact.py")},
    "scripts/cleanup-merged-epics.sh": "python3 scripts/test-resolve-ci-base.py",
    "scripts/release-cache-key.py": "./scripts/test-find-release-prebuild.sh",
    **{path: "python3 scripts/test-journey-selection.py" for path in (
        "scripts/journeys-for-diff.py", "scripts/test-journey-selection.py")},
    **{path: "python3 scripts/test-accounting-journals.py" for path in (
        "cas-cli/src/builtins/skills/cas-html-reports/scripts/accounting-journals.py",
        "cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-journals.json",
        "cas-cli/src/builtins/skills/cas-html-reports/references/examples/accounting-chart.json")},
    "scripts/cassy-actions-job-completed.sh": "bash scripts/test-cassy-actions-cache-job-lock.sh",
    "ops/install-light-lanes-5-8.sh": "bash scripts/test-cassy-actions-runner-registration.sh",
    "scripts/install-cassy-actions-runner.sh": "bash scripts/test-cassy-actions-runner-registration.sh",
    "hub-web/package.json": "python3 scripts/test-worker-memory.py "
                            "AdmissionTests.test_cas_4cb9_weights_follow_shell_and_actual_package_scripts",
}
SCRIPT_INPUTS = {
    "scripts/test-check-crate-architecture.py": (
        "scripts/crate-architecture-policy.toml", "scripts/rust_test_source.py"),
    "scripts/test-ci-archive-measure.py": (".github/workflows/ci.yml",),
    "scripts/test-doc-fragments.py": (
        "scripts/generated-docs-refresh.re", "scripts/generated-docs-refresh.examples.tsv"),
}
POLICY_TEST = "scripts/ci_tiers/test-policy.py"
TERMINAL_QA_TEST = "scripts/terminal-qa.test.mjs"
TERMINAL_QA_BUILTIN = "cas-cli/src/builtins/skills/cas-cli-craft/scripts/terminal-qa.mjs"

# These suites need provisioned tools or exceed fast-row admission's budget.
# The existing scoped validation job runs just their changed inputs on PRs/pushes;
# test-ci-tiers retains every command for assembly. Directory globs include
# fixture additions/deletions, not just the runner's similarly named script.
VISUAL_INPUTS = (
    "scripts/visual-qa.mjs",
    "cas-cli/src/builtins/skills/cas-ui-craft/scripts/visual-qa.mjs",
    "hub-web/package.json", "hub-web/package-lock.json",
)
COHORT_INPUTS = ("scripts/ci-script-tests-for-diff.py", "cas-cli/Makefile",
                 ".github/actions/run-script-suite-tests/*")
# Workflow step inputs for this selector (ci.yml, run-script-suite-tests).
JOB_INPUTS = ('BASE_SHA', 'FULL_SET')
PROVISIONED_INPUTS = {
    "scripts/test-cas-image-generate.sh": (
        "cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh",),
    "scripts/test-check-changelog-lint.sh": (
        "scripts/check-changelog-lint.sh", "scripts/markdownlint.py", "CHANGELOG.md",
        ".markdownlint-cli2.jsonc", "package.json", "package-lock.json"),
    "scripts/test-codex-cargo-admission.py": (".codex/hooks.json",),
    "scripts/test-factory-client-terminal.py": (
        "crates/cas-factory-runtime/src/factory/client.rs", "crates/cas-factory-runtime/src/factory/session.rs",
        "crates/cas-sessions/src/session.rs",
        "crates/cas-delivery/src/factory_wire/*.rs", "cas-cli/src/cli/factory/mod.rs",
        "Cargo.lock", "Cargo.toml", "cas-cli/Cargo.toml"),
    "scripts/test-journey-bundles.py": ("scripts/journey-bundles.py",),
    "scripts/test-opencode-slack-policy.mjs": ("crates/cas-mux/src/opencode_plugin/index.mjs",),
    "scripts/test-release-breakup-contracts.py": (
        "scripts/release.sh", "scripts/bootstrap-zig.sh", "scripts/ci_tiers/README.md",
        "scripts/ci_tiers/policy.py", "scripts/ci_tiers/requirements.txt",
        ".github/workflows/release.yml", ".github/workflows/release-prebuild.yml",
        "Cargo.toml", "crates/*/Cargo.toml", "cas-cli/Cargo.toml", "cas-cli/build.rs", "crates/cas-hub/build.rs", "crates/cas-factory-ops/build.rs",
        "cas-cli/src/lib.rs", "crates/cas-hub/src/server.rs", "crates/cas-hub/src/chunk_assets.rs", "crates/cas-factory-ops/src/gates/mod.rs",
        "cas-cli/tests/builtin_archive_portability_test.rs", "cas-cli/tests/integration/*.rs",
        "hub-web/dist/*"),
    "scripts/test-release-budget-breach.py": (
        "scripts/release-metrics.py", "scripts/release-budget-breach.py",
        "scripts/release-stage-budgets.json", "scripts/release-portable.sh",
        "scripts/release-latency-receipt.sh", "scripts/release-train-announce.py"),
    "scripts/test-release-report-post.py": (
        "scripts/release-report-post.py", "docs/release-reports/v3.19.0.pdf",
        "docs/release-reports/v3.20.0.pdf"),
    "scripts/test-release-report.py": (
        "cas-cli/src/builtins/skills/cas-release-report/scripts/render.py",
        "crates/cas-delivery/src/deliverable/assets/*", "docs/release-reports/2026-09-08-v3.19.0.md",
        "cas-cli/src/builtins/skills/design-spec/references/design-tokens.json",
        "docs/design/*", "DESIGN.md"),
    "scripts/test-verified-web-runners.mjs": (
        "hub-web/scripts/run-verified-tests.mjs", "hub-web/package.json", "hub-web/package-lock.json"),
    "scripts/test_factory_model_history.py": ("scripts/factory-model-history.py",),
    **{f"scripts/visual-qa{suffix}.test.mjs": VISUAL_INPUTS + fixtures for suffix, fixtures in {
        "": ("scripts/visual-qa-fixtures/*",
             "hub-web/visual-qa-allowlist.json",
             "cas-cli/src/builtins/skills/cas-ui-craft/references/exemplars/*"),
        "-enter-transition": ("scripts/visual-qa-fixtures/enter-transition.html",),
        "-entrypoint": ("scripts/visual-qa-fixtures/clean.html", "hub-web/scripts/visual-qa.mjs"),
        "-readiness": ("scripts/visual-qa-fixtures/loading-only.html", "scripts/visual-qa-fixtures/ranking.after.png"),
        "-secrets": ("scripts/visual-qa-fixtures/clean.html",),
    }.items()},
}
WEB_TESTS = {"scripts/test-verified-web-runners.mjs"} | {
    path for path in PROVISIONED_INPUTS if path.startswith("scripts/visual-qa")
}
VISUAL_TOOL_TESTS = {path for path in PROVISIONED_INPUTS if path.startswith("scripts/visual-qa")}


def requirements(selected: list[tuple[str, str]]) -> dict[str, bool]:
    tests = {test for test, _ in selected}
    return {
        "needed": bool(tests),
        "web": bool(tests & WEB_TESTS),
        "browser": any(test.startswith("scripts/visual-qa") for test in tests),
        "pdf": "scripts/test-release-report.py" in tests,
        "yaml": "scripts/test-release-breakup-contracts.py" in tests,
        "lint": "scripts/test-check-changelog-lint.sh" in tests,
    }


def tier_commands(repo: Path) -> list[str]:
    """The test-ci-tiers recipe; empty for a checkout without the tier."""
    if not (repo / MAKEFILE).is_file():
        return []
    commands, inside = [], False
    for line in (repo / MAKEFILE).read_text().splitlines():
        if line.startswith(TARGET):
            inside = True
            continue
        if inside:
            if not line.startswith("\t"):
                break
            commands.append(line.strip().removeprefix("cd .. && "))
    return commands


def test_script(command: str) -> str | None:
    for token in shlex.split(command):
        token = token.removeprefix("./")
        if token == CRATE_GUARD or re.fullmatch(
                r"scripts/(?:test[-_][\w.-]+|(?:terminal|visual)-qa[\w.-]*\.test\.mjs)", token):
            return token
    return None


def changed_paths(repo: Path, base: str) -> list[str]:
    out = subprocess.run(["git", "-C", str(repo), "diff", "--name-only", "--no-renames", base],
                         capture_output=True, text=True)
    if out.returncode:
        raise ValueError(f"cannot diff scripts against {base}: {out.stderr.strip()}")
    return [line for line in out.stdout.splitlines() if line]


def stem(path: str) -> str:
    name = Path(path).name
    return name.split(".", 1)[0]


def select(commands: list[str], changed: list[str]) -> list[tuple[str, str]]:
    selected = []
    for command in commands:
        test = test_script(command)
        if not test:
            continue
        subject = stem(test).removeprefix("test-")
        terminal_qa_related = test == TERMINAL_QA_TEST and any(
            path.startswith("scripts/terminal-qa") or path == TERMINAL_QA_BUILTIN for path in changed
        )
        mktemp_lint_related = test == "scripts/test-script-mktemp.py" and any(
            path.startswith("scripts/") for path in changed
        )
        boundary_related = (test == "scripts/test-model-boundary.py" and (
            "cas-cli/src/builtins/skills/cas-qa-craft/scripts/model-boundary.py" in changed
        )) or (test == "scripts/test-walk-kit.mjs" and (
            "cas-cli/src/builtins/skills/cas-qa-craft/scripts/walk-kit.mjs" in changed
        ))
        boundary_related = boundary_related or (test == "scripts/test-test-audit.py" and any(
            path.startswith(("cas-cli/src/builtins/skills/cas-test-audit/", "scripts/fixtures/test-audit/"))
            for path in changed))
        provisioned_related = test in PROVISIONED_INPUTS and any(
            fnmatchcase(path, pattern) for path in changed
            for pattern in (*PROVISIONED_INPUTS[test], *COHORT_INPUTS))
        # Registered suites have an explicit input closure: basename matches
        # outside scripts/ must not select an unrelated suite.
        stem_related = test not in PROVISIONED_INPUTS and any(
            path.startswith("scripts/") and stem(path) in {subject, stem(test)} for path in changed)
        extra_related = any(path in changed for path in SCRIPT_INPUTS.get(test, ()))
        if (test == CRATE_GUARD or test in changed or stem_related or extra_related or provisioned_related
                or terminal_qa_related or boundary_related or mktemp_lint_related):
            selected.append((test, command))
    # Several inputs may name one command; run it once, under its first identity.
    seen: set[str] = set()
    return [(test, command) for test, command in
            selected + [(path, NAMED[path]) for path in sorted(NAMED) if path in changed]
            if not (command in seen or seen.add(command))]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    comparison = parser.add_mutually_exclusive_group(required=True)
    comparison.add_argument("--base")
    comparison.add_argument("--all", action="store_true", help="select the exhaustive assembly tier")
    parser.add_argument("--scope-base", help="with --all, scope visual-QA tool fixtures to changed inputs; unknown bases retain all")
    parser.add_argument("--compare", action="store_true",
                        help="fail only for cases that don't already fail on the base commit")
    parser.add_argument("--policy", action="store_true", help=f"also run {POLICY_TEST}")
    parser.add_argument("--repo", default=".")
    parser.add_argument("--only", help="restrict changed-input selection to one tier test path")
    parser.add_argument("--dry-run", action="store_true", help="print the selection only")
    parser.add_argument("--jobs", type=int, choices=range(1, 5), default=4,
                        help="maximum concurrent suites (default: 4); browser suites never overlap")
    parser.add_argument("--provisioned", action="store_true", help="run only the provisioned CI cohort, including slow suites")
    parser.add_argument("--github-output", type=Path, help="write selected tool requirements and exit without running tests")
    args = parser.parse_args()
    if args.scope_base and not args.all:
        parser.error("--scope-base requires --all")
    repo = Path(args.repo).resolve()
    try:
        commands = tier_commands(repo)
        if args.only and args.only not in {test_script(command) for command in commands} | NAMED.keys():
            raise ValueError(f"unknown tier test: {args.only}")
        selected = ([(test_script(command), command) for command in commands if test_script(command)]
                    if args.all else select(commands, changed_paths(repo, args.base)))
        if args.scope_base:
            try:
                changed = {test for test, _ in select(commands, changed_paths(repo, args.scope_base))}
            except ValueError as error:
                print(f"ci-script-tests: {error}; retaining every visual-QA tool fixture", file=sys.stderr)
            else:
                selected = [(test, command) for test, command in selected
                            if test not in VISUAL_TOOL_TESTS or test in changed]
        if args.provisioned:
            selected = [(test, command) for test, command in selected if test in PROVISIONED_INPUTS]
        if args.only:
            selected = [(test, command) for test, command in selected if test == args.only]
        if args.policy:
            selected.append((POLICY_TEST, f"python3 {POLICY_TEST}"))
    except (OSError, ValueError) as error:
        print(f"ci-script-tests-changed: {error}", file=sys.stderr)
        return 2
    if args.github_output:
        with args.github_output.open("a") as output:
            for name, needed in requirements(selected).items():
                print(f"{name}={str(needed).lower()}", file=output)
        return 0
    if not selected:
        print("ci-script-tests-changed: no script test covers this lane's changes")
        return 0
    # The calling job's selection inputs are not test inputs: a suite that
    # inherits FULL_SET or BASE_SHA classifies its fixtures as the outer run.
    env = {key: value for key, value in os.environ.items() if key not in JOB_INPUTS}
    runnable = []
    for test, command in selected:
        if test in PROVISIONED_INPUTS and not (args.provisioned or args.all or args.only):
            print(f"ci-script-tests-changed: DEFERRED {test} to the path-scoped CI validation step")
            continue
        if test in HEAVY and not args.all:
            print(f"ci-script-tests-changed: DEFERRED {test} (~{HEAVY[test]}s) to the full "
                  f"ci-script-tests row")
            continue
        if args.dry_run:
            print(f"ci-script-tests-changed: would run {command}")
            continue
        runnable.append((test, command))
    failed = run_suites(runnable, repo, env, args.jobs)
    if failed:
        # cas-5365: later suites push a failure's output out of the gate's row
        # tail, so repeat each failing suite's last lines after the summary.
        print(f"ci-script-tests-changed: failed: {', '.join(test for test, *_ in failed)}")
        for test, _, tail, _ in failed:
            print(f"ci-script-tests-changed: last {len(tail)} output lines of {test}:")
            sys.stdout.writelines(tail)
        sys.stdout.flush()
        if args.compare:
            return compare_with_base(failed, repo, env, args.base or args.scope_base, args.jobs)
        return 1
    return 0


def compare_with_base(failed, repo, env, base, jobs) -> int:
    """0 when every failed case already fails on the base commit, else 1."""
    label = base[:10] if base else "commit"
    deadline = time.monotonic() + COMPARE_SECONDS
    try:
        with base_checkout(repo, base, deadline) as checkout, ThreadPoolExecutor(max_workers=jobs) as pool:
            # The base's tests must not read this change's files.
            base_env = {key: value.replace(str(repo), str(checkout)) for key, value in env.items()}
            on_base = list(pool.map(lambda item: base_failures(item, checkout, base_env, deadline), failed))
    except (OSError, subprocess.SubprocessError) as error:
        detail = str(getattr(error, "stderr", None) or error).strip()
        on_base = [detail or type(error).__name__] * len(failed)
    held = False
    for (test, _, _, cases), known in zip(failed, on_base):
        if isinstance(known, str):
            held = True
            report("error", f"{test} failed, and the comparison with the base {label} did not run: {known}")
            continue
        for case in cases:
            if case in known:
                report("warning", f"{test} {case} already fails on the base {label}, so it doesn't hold this change")
            else:
                held = True
                report("error", f"{test} {case} fails here and not on the base {label}")
    return int(held)


def report(level, text):
    # release-gate.sh shows a passing row's NOTICE lines, so a lane names these too.
    print(f"{'NOTICE' if level == 'warning' else 'ci-script-tests-changed'}: {text}")
    if os.environ.get("GITHUB_ACTIONS") == "true":
        text = text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
        print(f"::{level} title=Script test::{text}")
    sys.stdout.flush()


@contextlib.contextmanager
def base_checkout(repo, base, deadline):
    def git(*args):
        return subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "-C", str(repo), *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    if not base:
        raise OSError("this run has no base commit")
    commit = git("rev-parse", "--verify", f"{base}^{{commit}}")
    if commit == git("rev-parse", "HEAD"):
        raise OSError("the base is the tested commit itself")
    with tempfile.TemporaryDirectory(prefix="ci-script-base-",
                                     dir=os.environ.get("RUNNER_TEMP") or None) as scratch:
        checkout = Path(scratch).resolve() / "base"
        try:
            git("worktree", "add", "--quiet", "--detach", str(checkout), commit)
            for package in (".", "hub-web"):
                install_modules(repo / package, checkout / package, deadline)
            yield checkout
        finally:
            subprocess.run(["git", "-C", str(repo), "worktree", "remove", "--force", str(checkout)],
                           capture_output=True)


def install_modules(source, target, deadline):
    """Give the base this job's npm packages, or its own when its lockfile differs."""
    if not (source / "node_modules").is_dir() or not (target / "package-lock.json").is_file():
        return
    if (source / "package-lock.json").read_bytes() != (target / "package-lock.json").read_bytes():
        subprocess.run(["npm", "ci", "--no-audit", "--no-fund"], cwd=target, check=True,
                       capture_output=True, text=True, timeout=max(0, deadline - time.monotonic()))
        return
    # A real directory of links: .gitignore's `node_modules/` skips no symlink.
    (target / "node_modules").mkdir()
    for entry in (source / "node_modules").iterdir():
        (target / "node_modules" / entry.name).symlink_to(entry)


def base_failures(failure, checkout, env, deadline):
    """The cases that fail on the base, or a string saying why that is unknown."""
    test, command, _, cases = failure
    script = checkout / (test_script(command) or test)
    if not script.is_file():
        return set()
    # Name the failed cases where the suite is a plain unittest program; other
    # suites take no case names, so they run whole.
    targets = {case.split(" ", 1)[0] for case in cases}
    if (WHOLE_SUITE not in cases and command == f"python3 {script.relative_to(checkout)}"
            and re.search(r"^\s+unittest\.main\((?:verbosity=\d)?\)$", script.read_text(), re.M)):
        command = shlex.join(["python3", str(script.relative_to(checkout)), *sorted(targets)])
    log = checkout.parent / f"{script.name}.log"
    returncode, _ = run_logged(command, checkout, env, log,
                               timeout=max(0, deadline - time.monotonic()))
    if returncode is None:
        return f"the base rerun passed its {COMPARE_SECONDS} s limit"
    if returncode < 0 or returncode in (126, 127):
        return f"exit {returncode}"
    with log.open(errors="replace") as output:
        return set(failed_cases(output)) if returncode else set()


def failed_cases(lines):
    """Failed unittest cases as `Class.test (subtest)`, or the whole suite when it names none."""
    cases = {}
    for line in lines:
        if match := FAILED_CASE.match(line):
            name, path, subtest = match.groups()
            # Before Python 3.11 the parentheses hold only the class.
            if name.startswith("test") and not path.endswith(f".{name}"):
                path = f"{path}.{name}"
            cases[path + subtest.rstrip()] = None
    return list(cases) or [WHOLE_SUITE]


def run_logged(command, repo, env, log, timeout=None):
    """Keep output on disk, and give fixed temporary filenames a suite-local root."""
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="ci-script-suite-") as scratch, log.open("w") as output:
        suite = subprocess.Popen(command, shell=True, cwd=repo,
                                 env={**env, "TMPDIR": scratch, "TMP": scratch, "TEMP": scratch},
                                 stdout=output, stderr=subprocess.STDOUT, start_new_session=timeout is not None)
        try:
            returncode = suite.wait(timeout)
        except subprocess.TimeoutExpired:
            os.killpg(suite.pid, signal.SIGKILL)
            suite.wait()
            returncode = None
    return returncode, time.monotonic() - started


def run_suites(selected, repo, env, jobs):
    if not selected:
        return []
    # cas-a2a8: logs live outside the checkout; a log under the repo dirties
    # fixture checkouts that suites push from (the fast-rows pre-push refusal).
    with tempfile.TemporaryDirectory(prefix="ci-script-suite-logs-",
                                     dir=os.environ.get("RUNNER_TEMP") or None) as logs:
        return _run_suites(selected, repo, env, jobs, Path(logs))


def _run_suites(selected, repo, env, jobs, logs):
    pending, running, failed = list(selected), {}, {}
    # Browser launchers use their own profiles and ephemeral ports, but serializing
    # this cohort also avoids competing browser processes and shared web tooling.
    def resource(test):
        return "browser" if test in WEB_TESTS else None

    with ThreadPoolExecutor(max_workers=jobs) as pool:
        while pending or running:
            busy = {resource(test) for test, _, _ in running.values()} - {None}
            for test, command in pending[:]:
                if len(running) == jobs:
                    break
                key = resource(test)
                if key in busy:
                    continue
                log = logs / f"{Path(test).name}.log"
                running[pool.submit(run_logged, command, repo, env, log)] = (test, command, log)
                pending.remove((test, command))
                if key:
                    busy.add(key)
            done, _ = wait(running, return_when=FIRST_COMPLETED)
            for future in done:
                test, command, log = running.pop(future)
                returncode, took = future.result()
                tail = collections.deque(maxlen=FAILURE_TAIL_LINES)
                # Replay a complete suite at once so concurrent output cannot
                # split test lines or hide the failing suite's final diagnostic.
                with log.open(errors="replace") as output:
                    for line in output:
                        sys.stdout.write(line)
                        tail.append(line if line.endswith('\n') else line + '\n')
                status = "PASS" if returncode == 0 else f"FAIL (exit {returncode})"
                print(f"ci-script-tests-changed: {status} {command} ({took:.1f}s)", flush=True)
                if returncode:
                    with log.open(errors="replace") as output:
                        failed[test] = (test, command, list(tail), failed_cases(output))
    return [failed[test] for test, _ in selected if test in failed]


if __name__ == "__main__":
    sys.exit(main())
