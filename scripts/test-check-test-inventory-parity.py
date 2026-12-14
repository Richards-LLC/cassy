#!/usr/bin/env python3
"""Exercise the inventory CLI with nextest JSON fixtures, without building Rust."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("check-test-inventory-parity.py")


def listing(suites, root="/checkout", version="9.99.0"):
    # TestList::to_summary flattens binary fields into each suite. Cargo's
    # package ID and executable path vary by checkout and build.
    result = {"rust-build-meta": {"target-directory": f"{root}/target"},
              "test-count": 0, "rust-suites": {}}
    for binary, cases in suites.items():
        package, _, target = binary.partition("::")
        result["rust-suites"][binary] = {
            "package-name": package,
            "binary-id": binary,
            "binary-name": target.rsplit("/", 1)[-1] or package,
            "package-id": f"path+file://{root}/{package}#{package}@{version}",
            "binary-path": f"{root}/target/debug/deps/{binary}-{version}",
            "status": "listed",
            "testcases": {
                name: {"kind": "test", "ignored": ignored, "filter-match": (
                    {"status": "mismatch", "reason": "ignored"} if ignored else {"status": "matches"}
                )}
                for name, ignored in cases.items()
            },
        }
        result["test-count"] += len(cases)
    return result


class InventoryParityTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def run_cli(self, *args, stdin=None):
        return subprocess.run([sys.executable, str(SCRIPT), *args], input=stdin,
                              capture_output=True, text=True)

    def put(self, name, data):
        path = self.root / name
        path.write_text(json.dumps(data), encoding="utf-8")
        return str(path)

    def capture(self, name, suites):
        path = str(self.root / name)
        run = self.run_cli("snapshot", "--output", path, stdin=json.dumps(listing(suites)))
        self.assertEqual(run.returncode, 0, run.stderr)
        return path

    def compare(self, baseline, candidate, *options, expected):
        run = self.run_cli("compare", "--baseline", baseline, "--candidate", candidate,
                           "--format", "json", *options)
        self.assertEqual(run.returncode, expected, run.stderr or run.stdout)
        diff = json.loads(run.stdout)
        self.assertEqual(diff["passed"], expected == 0)
        return diff

    def test_snapshot_is_stable_and_exact_parity_passes(self):
        suites = {"cas": {"cli::tests::parse": False, "cli::tests::slow": True},
                  "cas::integration_cli": {"cli::tests::parse": False},
                  "cas::bin/cas": {"cli::tests::parse": False}}
        baseline = self.capture("baseline", suites)
        changed = dict(reversed(list(suites.items())))
        changed["cas"] = dict(reversed(list(suites["cas"].items())))
        source = self.put("nextest-list", listing(changed, "/new-checkout", "9.99.1"))
        run = self.run_cli("snapshot", "--input", source)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(run.stdout, Path(baseline).read_text(encoding="utf-8"))
        inventory = json.loads(run.stdout)
        self.assertEqual(set(inventory["tests"]), {
            "cas#cli::tests::parse", "cas#cli::tests::slow", "cas::integration_cli#cli::tests::parse",
            "cas::bin/cas#cli::tests::parse",
        })
        self.assertEqual(inventory["tests"]["cas#cli::tests::slow"], {
            "package": "cas", "binary": "cas", "test_name": "cli::tests::slow", "ignored": True,
        })
        candidate = self.put("candidate", inventory)
        run = self.run_cli("compare", "--baseline", baseline, "--candidate", candidate)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertTrue(run.stdout.startswith("## "))

    def test_net_positive_count_still_reports_missing_test(self):
        baseline = self.capture("baseline", {"cas": {"kept": False, "gone": False}})
        candidate = self.capture("candidate", {"cas": {"kept": False, "new_1": False, "new_2": False}})
        diff = self.compare(baseline, candidate, expected=1)
        self.assertGreater(diff["candidate_count"], diff["baseline_count"])
        self.assertEqual(diff["missing"], ["cas#gone"])
        self.assertEqual(diff["added"], ["cas#new_1", "cas#new_2"])

    def test_relocations_must_be_one_to_one(self):
        baseline = self.capture("baseline", {"cas": {"old_1": False, "old_2": True, "kept": False}})
        candidate = self.capture("candidate", {
            "cas": {"kept": False}, "cas-core::api": {"new_1": False, "new_2": True, "spare": False},
        })
        valid = {"cas#old_1": "cas-core::api#new_1", "cas#old_2": "cas-core::api#new_2"}
        path = self.put("relocations", valid)
        diff = self.compare(baseline, candidate, "--relocations", path, expected=0)
        self.assertEqual(diff["relocations"], valid)
        self.assertEqual(diff["added"], ["cas-core::api#spare"])
        for reason, mapping in (
            ("missing target", {**valid, "cas#old_2": "cas-core::api#absent"}),
            ("duplicate target", {**valid, "cas#old_2": "cas-core::api#new_1"}),
            ("target already accounts for a surviving test", {**valid, "cas#old_2": "cas#kept"}),
            ("source survived", {**valid, "cas#kept": "cas-core::api#spare"}),
            ("source never existed", {**valid, "cas#absent": "cas-core::api#spare"}),
        ):
            with self.subTest(reason=reason):
                path = self.put("relocations", mapping)
                diff = self.compare(baseline, candidate, "--relocations", path, expected=1)
                self.assertTrue(diff["relocation_errors"])

        duplicate_source = self.root / "duplicate-source"
        duplicate_source.write_text('{"cas#old_1": "duplicate", ' + json.dumps(valid)[1:], encoding="utf-8")
        run = self.run_cli("compare", "--baseline", baseline, "--candidate", candidate,
                           "--relocations", str(duplicate_source))
        self.assertEqual(run.returncode, 2, run.stderr or run.stdout)

    def test_newly_ignored_tests_require_an_allowlist_even_when_relocated(self):
        baseline = self.capture("baseline", {"cas": {"direct": False, "old": False, "enabled": True}})
        candidate = self.capture("candidate", {
            "cas": {"direct": True, "enabled": False}, "cas-core": {"moved": True},
        })
        path = self.put("relocations", {"cas#old": "cas-core#moved"})
        diff = self.compare(baseline, candidate, "--relocations", path, expected=1)
        expected = ["cas#direct", "cas-core#moved"]
        self.assertEqual(diff["newly_ignored"], expected)
        allow = self.put("allow-ignored", expected)
        diff = self.compare(baseline, candidate, "--relocations", path, "--allow-ignored", allow, expected=0)
        self.assertEqual(diff["allowed_ignored"], expected)

    def test_snapshot_rejects_incomplete_inventory(self):
        skipped = listing({"cas": {}})
        skipped["rust-suites"]["cas"]["status"] = "skipped-default-filter"
        truncated = listing({"cas": {"some_test": False}})
        truncated["test-count"] = 2
        unknown_ignore = listing({"cas": {"some_test": None}})
        for data in (skipped, truncated, unknown_ignore):
            with self.subTest(data=data):
                run = self.run_cli("snapshot", stdin=json.dumps(data))
                self.assertEqual(run.returncode, 2, run.stderr or run.stdout)
                self.assertEqual(run.stdout, "")


if __name__ == "__main__":
    unittest.main()
