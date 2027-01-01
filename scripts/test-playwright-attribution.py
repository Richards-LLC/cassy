#!/usr/bin/env python3
"""Exercise Playwright failure attribution against local fixtures."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("impact", HERE / "playwright-attribution.py")
impact = importlib.util.module_from_spec(spec)
spec.loader.exec_module(impact)


class WebAttributionTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.put(".gitignore", "output/\n")
        self.git("init", "-q")
        self.git("config", "user.email", "test@example.com")
        self.git("config", "user.name", "Test")
        self.commit()
        self.base = self.git("rev-parse", "HEAD")

    def put(self, path, text):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "fixture")

    def test_web_attribution_timeout_keeps_early_receipt_and_fails_closed(self):
        failure = {"package": "playwright", "binary": "a.journey.ts", "test": "works", "project": "journeys", "signature": "x"}
        destination = self.root / "output/attribution.json"
        def expired(*args, **kwargs):
            self.assertEqual(json.loads(destination.read_text())["unresolved"], [failure])
            raise subprocess.TimeoutExpired(args[0], 1)
        with patch.object(impact.subprocess, "check_call", side_effect=expired):
            self.assertNotEqual(impact.web_attribute(self.root, self.base, [failure], destination, {}), 0)
        receipt = json.loads(destination.read_text())
        self.assertEqual((receipt["status"], receipt["inherited"], receipt["caused"], receipt["unresolved"]),
                         ("unresolved", [], [], [failure]))

    def test_web_results_maps_symlinked_root_spec_paths_into_the_checkout(self):
        # cas-6c9e: macOS /var -> private/var. Playwright's rootDir keeps the
        # symlinked spelling while spec files are relative to the real path.
        (self.root / "private/var/checkout/hub-web/e2e").mkdir(parents=True)
        (self.root / "var").symlink_to("private/var")
        checkout = self.root / "var/checkout"
        spec_file = self.root.resolve() / "private/var/checkout/hub-web/e2e/a.journey.ts"
        spec_file.touch()
        root_dir = checkout / "hub-web/e2e"
        report = {"config": {"rootDir": str(root_dir)}, "suites": [{"title": "a.journey.ts", "specs": [{
            "file": os.path.relpath(spec_file, root_dir), "title": "works", "tests": [{
                "expectedStatus": "passed", "projectId": "journeys",
                "results": [{"status": "failed", "errors": [{"message": "boom"}]}]}]}]}]}
        [row] = impact.web_results(checkout, report)
        self.assertEqual(row["binary"], "hub-web/e2e/a.journey.ts")

    def test_web_replays_isolate_receipt_owners_and_compare_real_failures(self):
        self.put("web/playwright", "")
        self.put("output/stale/receipt-owner.json", "desktop-light")
        stale = self.root / "output/stale/receipt-owner.json"
        receipt_roots = set()

        def report(output, message):
            return {"config": {"projects": [{"id": "journeys", "outputDir": str(output)}]},
                    "suites": [{"title": "a.journey.ts", "specs": [{"file": "a.journey.ts", "title": "works",
                        "tests": [{"expectedStatus": "passed", "projectId": "journeys", "results": [
                            {"status": "failed", "errors": [{"message": message}]}]}]}]}]}

        def run(args, _phase, _log, env, cwd):
            output = Path(args[args.index("--output") + 1])
            receipts = Path(env.get("JOURNEY_RECEIPTS", Path(env.get("JOURNEY_OUTPUT", cwd / "results")) / "journeys"))
            receipt_roots.add(receipts)
            owner = receipts / "receipt-owner.json"
            message = f"snapshot mismatch: {output}/frame.png"
            try:
                receipts.mkdir(parents=True, exist_ok=True)
                with owner.open("x") as handle:
                    handle.write("journeys")
            except FileExistsError:
                if owner.read_text() != "journeys":
                    message = "receipt collision"
            Path(env["PLAYWRIGHT_JSON_OUTPUT_FILE"]).write_text(json.dumps(report(output, message)))
            return 1

        initial = self.root / "output/initial"
        [failure] = impact.web_results(self.root, report(initial, f"snapshot mismatch: {initial}/frame.png"))
        destination = self.root / "output/attribution.json"
        settings = {"package": "web", "executable": "web/playwright"}
        with patch.dict(os.environ, {"JOURNEY_RECEIPTS": str(stale.parent)}):
            for phase in ("base", "head"):
                result = impact.replay_web(self.root, [failure], settings, destination, phase, run)
                self.assertEqual(result, {impact.failure_key(failure)})
        self.assertEqual(len(receipt_roots), 2)
        self.assertEqual(stale.read_text(), "desktop-light")


if __name__ == "__main__":
    unittest.main()
