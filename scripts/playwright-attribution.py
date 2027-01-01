#!/usr/bin/env python3
"""Attribute Playwright failures by replaying them on the base and delivery."""
import argparse
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import time
import tempfile
from pathlib import Path


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root, text=True).strip()


def write(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + "\n")


def failure_key(failure):
    identity = failure["package"], failure["binary"], failure["test"]
    return identity + (failure["project"], failure["signature"]) if "signature" in failure else identity


def web_results(root, report):
    """Runtime identities and failure fingerprints, independent of checkout paths."""
    if report.get("errors"):
        raise ValueError("Playwright runner errors cannot be attributed")
    root = root.resolve()
    configuration = report.get("config", {})
    report_root = root / configuration.get("rootDir", str(root))
    output_dirs = {project["id"]: project.get("outputDir") for project in configuration.get("projects", [])}
    rows = []
    def visit(suites, ancestry=()):
        for suite in suites:
            names = ancestry + (suite["title"],) if ancestry or suite.get("column", 0) else ancestry
            for spec in suite.get("specs", []):
                # Playwright writes spec paths with Node's lexical path.relative
                # from an unresolved rootDir to the real file. Join them lexically
                # too; resolving `..` through a symlink (macOS /var) doubles /private.
                path = str(Path(os.path.normpath(report_root / spec["file"])).resolve().relative_to(root))
                for test in spec["tests"]:
                    attempts = test["results"]
                    if test.get("expectedStatus") != "passed" or len(attempts) != 1 or attempts[0].get("retry", 0):
                        raise ValueError("Playwright skipped, retried or expected-failing result")
                    result = attempts[0]
                    status = result["status"]
                    if status not in ("passed", "failed", "timedOut"):
                        raise ValueError("Playwright did not execute the requested test")
                    errors = result.get("errors", [result["error"]] if result.get("error") else [])
                    project = test.get("projectId", test.get("projectName", ""))
                    output_dir = output_dirs.get(project)
                    messages = [strip_ansi(error.get("message", "")) for error in errors]
                    if output_dir:
                        messages = [message.replace(output_dir, "<playwright-output>") for message in messages]
                    messages = [message.replace(str(root), "<repo>") for message in messages]
                    if status != "passed" and not any(messages):
                        raise ValueError("Playwright failure has no comparable error")
                    rows.append({"package": "playwright", "binary": path,
                                 "test": " ".join((*names, spec["title"])),
                                 "project": project,
                                 "signature": hashlib.sha256(json.dumps([status, messages]).encode()).hexdigest(),
                                 "errors": messages,
                                 "passed": status == "passed"})
            visit(suite.get("suites", []), names)
    visit(report["suites"])
    if not rows:
        raise ValueError("Playwright executed zero tests")
    return rows


def replay_web(checkout, failures, settings, destination, phase, run):
    """Only replay the failing identities."""
    package = checkout / settings["package"]
    executable = checkout / settings["executable"]
    if phase == "base":
        install = package
        while not (install / "package-lock.json").is_file() and install != checkout:
            install = install.parent
        if (install / "package-lock.json").is_file():
            if run(["npm", "ci"], "build_seconds", Path(destination).with_suffix(".npm.log"), dict(os.environ), cwd=install):
                raise RuntimeError("base npm install failed")
        if not executable.is_file():
            raise RuntimeError("base Playwright executable unavailable")
    at_revision = set()
    for index, failure in enumerate(failures):
        report = Path(destination).with_suffix(f".{phase}-{index}.json")
        output = report.with_suffix(".output")
        log = report.with_suffix(".log")
        args = [str(executable), "test"]
        if settings.get("config"):
            args += ["--config", str(checkout / settings["config"])]
        args += ["--repeat-each", "1", "--retries", "0", "--workers", "1", "--max-failures", "0", "--reporter=json",
                 "--output", str(output), "--grep", r"(?:^|\s)" + re.escape(failure["test"]) + "$",
                 re.escape(str(checkout / failure["binary"]))]
        if failure["project"]:
            args += ["--project", failure["project"]]
        env = dict(os.environ, CI="1", PLAYWRIGHT_JSON_OUTPUT_FILE=str(report), JOURNEY_OUTPUT=str(output))
        env.pop("JOURNEY_RECEIPTS", None)
        status = run(args, "test_seconds" if phase == "base" else "head_test_seconds", log, env, cwd=package)
        rows = web_results(checkout, json.loads(report.read_text()))
        selected = [row for row in rows if (row["binary"], row["test"], row["project"]) ==
                    (failure["binary"], failure["test"], failure["project"])]
        if len(selected) != 1 or bool(status) != (not selected[0]["passed"]):
            raise RuntimeError("Playwright replay did not prove the requested identity and outcome")
        at_revision.update(failure_key(row) for row in selected if not row["passed"])
    return at_revision


# cas-rule: rule-176 scope: "(3) Remove steps before adding them. A new check must fit an existing stage budget or replace something."
def web_attribute(root, base, failures, destination, web):
    """Replay failed journeys at the merge base, and fail closed on incomplete work."""
    started = time.monotonic()
    # A bound for the whole replay, never permission to inherit a missing test.
    deadline = started + 20 * 60
    failures = list({failure_key(f): f for f in failures}.values())
    result = {"base": base, "inherited": [], "caused": [], "unattributed": [], "unresolved": failures,
              "status": "pending", "timings": {}}
    def save():
        result["elapsed_seconds"] = time.monotonic() - started
        write(destination, result)
    save()  # Durable even if preparation is interrupted.
    def remaining():
        return max(0.001, deadline - time.monotonic())
    def timed_command(command, phase, log, env, cwd):
        phase_start = time.monotonic()
        try:
            with open(log, "a") as handle:
                process = subprocess.Popen(command, cwd=cwd, env=env, stdout=handle, stderr=subprocess.STDOUT, start_new_session=True)
                handlers = {}
                def stop(signum, _frame):
                    # Worker cancellation must reach the replay's owned group,
                    # including npm/browser descendants in their own session.
                    if process.poll() is None:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait()
                    raise RuntimeError(f"web replay interrupted by signal {signum}")
                for signum in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
                    handlers[signum] = signal.signal(signum, stop)
                try:
                    return process.wait(timeout=remaining())
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
                    raise
                finally:
                    for signum, handler in handlers.items():
                        signal.signal(signum, handler)
        finally:
            result["timings"][phase] = time.monotonic() - phase_start
            save()
    with tempfile.TemporaryDirectory(prefix="cas-web-base-") as temporary:
        work = Path(temporary) / "checkout"
        try:
            if not base:
                raise RuntimeError("base unresolved")
            preparation = time.monotonic()
            try:
                subprocess.check_call(["git", "worktree", "add", "--detach", str(work), base], cwd=root, timeout=remaining())
                subprocess.check_call(["git", "submodule", "update", "--init", "--recursive"], cwd=work, timeout=remaining())
            finally:
                result["timings"]["worktree_seconds"] = time.monotonic() - preparation
                save()
            at_base = replay_web(work, failures, web, destination, "base", timed_command)
            result["inherited"] = [f for f in failures if failure_key(f) in at_base]
            passed_at_base = [f for f in failures if failure_key(f) not in at_base]
            if passed_at_base:
                # cas-ae6ae: one failure here and one pass at base is not causal proof.
                at_head = replay_web(root, passed_at_base, web, destination, "head", timed_command)
                result["caused"] = [f for f in passed_at_base if failure_key(f) in at_head]
                result["unattributed"] = [f for f in passed_at_base if failure_key(f) not in at_head]
            result["unresolved"] = []
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, RuntimeError) as error:
            result["error"] = str(error)
            print(f"Web attribution: unresolved: {error}", file=sys.stderr)
        finally:
            try:
                subprocess.run(["git", "worktree", "remove", "--force", str(work)], cwd=root, capture_output=True, timeout=15)
            except (OSError, subprocess.SubprocessError) as error:
                result["cleanup_error"] = str(error)
    result["status"] = ("unresolved" if result["unresolved"] else "caused" if result["caused"]
                        else "unattributed" if result["unattributed"] else "inherited")
    save()
    for label, reason in [("inherited", f"fails at base {base[:12]} too"), ("caused", "fails again here, passes or is absent at base"),
                          ("unattributed", "passed on a rerun here and at base; not proof this delivery caused it"),
                          ("unresolved", "no answer from the base")]:
        for failure in result[label]:
            print(f"Web attribution: {label} ({reason}): {failure['binary']} {failure['test']}")
    # An unattributed failure still happened: it stays red, under an honest label.
    return 1 if result["caused"] or result["unattributed"] or result["unresolved"] else 0


def strip_ansi(text):
    return re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", text)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--web-report", required=True)
    parser.add_argument("--web-run", required=True)
    parser.add_argument("--base-sha", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    root = Path(git(Path.cwd(), "rev-parse", "--show-toplevel"))
    report = json.loads(Path(args.web_report).read_text())
    failures = [row for row in web_results(root, report) if row.pop("passed") is False]
    if not failures:
        raise ValueError("failed Playwright command has no attributable test failures")
    return web_attribute(root, args.base_sha, failures, Path(args.out), json.loads(Path(args.web_run).read_text()))


if __name__ == "__main__":
    sys.exit(main())
