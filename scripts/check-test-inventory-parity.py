#!/usr/bin/env python3
"""Snapshot nextest's full JSON test list and check test parity after a move.

Capture baseline and candidate with the same platform, features and workspace
selection, without test filters. IDs are <nextest binary-id>#<test name>, for
example cas#cli::tests::parse or cas::integration_cli#cloud::parse.
"""
import argparse
import json
from pathlib import Path
import sys


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key {key!r}")
        result[key] = value
    return result


def read_json(path):
    if path == "-":
        return json.load(sys.stdin, object_pairs_hook=unique_object)
    return json.loads(Path(path).read_text(encoding="utf-8"), object_pairs_hook=unique_object)


def json_object(value, label):
    if not isinstance(value, dict):
        raise ValueError(f"{label} must be a JSON object")
    return value


def test_id(record):
    package, binary, name = (record[field] for field in ("package", "binary", "test_name"))
    if not all(isinstance(part, str) and part for part in (package, binary, name)):
        raise ValueError("package, binary and test_name must be non-empty strings")
    if "#" in binary or (binary != package and not binary.startswith(package + "::")):
        raise ValueError(f"invalid nextest binary ID {binary!r} for package {package!r}")
    if type(record["ignored"]) is not bool:
        raise ValueError(f"{binary}#{name}: ignored must be a boolean")
    return f"{binary}#{name}"


def snapshot(data):
    tests = {}
    for binary, suite in json_object(data["rust-suites"], "rust-suites").items():
        suite = json_object(suite, binary)
        status = suite.get("status", "listed")
        if status != "listed":
            raise ValueError(f"{binary}: suite status is {status!r}; capture an unfiltered nextest list")
        if suite["binary-id"] != binary:
            raise ValueError(f"{binary}: suite key differs from its binary-id")
        for name, case in json_object(suite["testcases"], f"{binary} testcases").items():
            record = {
                "package": suite["package-name"],
                "binary": binary,
                "test_name": name,
                "ignored": case["ignored"],
            }
            tests[test_id(record)] = record
    count = data["test-count"]
    if type(count) is not int or count != len(tests):
        raise ValueError(f"nextest test-count {count!r} differs from {len(tests)} listed tests")
    return {"tests": tests}


def read_inventory(path):
    tests = json_object(read_json(path)["tests"], "tests")
    for key, record in tests.items():
        if key != test_id(record):
            raise ValueError(f"{path}: inventory key {key!r} differs from its test ID")
    return tests


def compare(baseline, candidate, relocations, allow_ignored):
    missing = baseline.keys() - candidate.keys()
    added = candidate.keys() - baseline.keys()
    moved = {}
    targets = set()
    errors = []
    for old, new in sorted(relocations.items()):
        if not isinstance(new, str) or not new:
            errors.append(f"{old}: relocation target must be a non-empty test ID")
        elif new in targets:
            errors.append(f"{old}: duplicate relocation target {new}")
        elif old not in missing:
            errors.append(f"{old}: relocation source must be a missing baseline test")
        elif new not in added:
            errors.append(f"{old}: relocation target {new} must be a new candidate test")
        else:
            moved[old] = new
            targets.add(new)

    matched = baseline.keys() & candidate.keys()
    newly_ignored = set()
    for old in matched | moved.keys():
        new = moved.get(old, old)
        if not baseline[old]["ignored"] and candidate[new]["ignored"]:
            newly_ignored.add(new)

    missing -= moved.keys()
    regressions = newly_ignored - allow_ignored
    return {
        "passed": not (missing or regressions or errors),
        "baseline_count": len(baseline),
        "candidate_count": len(candidate),
        "missing": sorted(missing),
        "added": sorted(added - targets),
        "relocations": moved,
        "newly_ignored": sorted(regressions),
        "allowed_ignored": sorted(newly_ignored & allow_ignored),
        "relocation_errors": errors,
    }


def markdown(diff):
    status = "PASS" if diff["passed"] else "FAIL"
    lines = [f"## Test inventory parity — {status}", "",
             f"Baseline: {diff['baseline_count']} tests. Candidate: {diff['candidate_count']} tests."]
    for title, items in (
        ("Missing tests", diff["missing"]),
        ("Newly ignored tests", diff["newly_ignored"]),
        ("Invalid relocations", diff["relocation_errors"]),
        ("Relocated tests", [f"{old} → {new}" for old, new in diff["relocations"].items()]),
        ("Allowed ignored tests", diff["allowed_ignored"]),
        ("Added tests", diff["added"]),
    ):
        if items:
            lines.extend(["", f"### {title} ({len(items)})", "", *(f"- {item}" for item in items)])
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    capture = commands.add_parser("snapshot", help="normalize cargo nextest list --message-format json")
    capture.add_argument("--input", default="-", help="nextest JSON file (default: stdin)")
    capture.add_argument("--output", default="-", help="snapshot JSON file (default: stdout)")
    check = commands.add_parser("compare", help="check the candidate against a baseline snapshot")
    check.add_argument("--baseline", required=True)
    check.add_argument("--candidate", required=True)
    check.add_argument("--relocations", help="JSON object mapping missing baseline IDs to new candidate IDs")
    check.add_argument("--allow-ignored", help="JSON array of candidate IDs allowed to become ignored")
    check.add_argument("--format", choices=("markdown", "json"), default="markdown")
    args = parser.parse_args()

    try:
        if args.command == "snapshot":
            data = snapshot(read_json(args.input))
            output = json.dumps(data, indent=2, sort_keys=True) + "\n"
            if args.output == "-":
                sys.stdout.write(output)
            else:
                Path(args.output).write_text(output, encoding="utf-8")
            return 0

        relocations = json_object(read_json(args.relocations), "relocations") if args.relocations else {}
        allow_ignored = read_json(args.allow_ignored) if args.allow_ignored else []
        if not isinstance(allow_ignored, list) or not all(isinstance(key, str) and key for key in allow_ignored):
            raise ValueError("allow-ignored must be a JSON array of test IDs")
        diff = compare(read_inventory(args.baseline), read_inventory(args.candidate),
                       relocations, set(allow_ignored))
        print(json.dumps(diff, indent=2, sort_keys=True) if args.format == "json" else markdown(diff))
        return 0 if diff["passed"] else 1
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(2, f"{parser.prog}: invalid input: {error}\n")


if __name__ == "__main__":
    sys.exit(main())
