#!/usr/bin/env python3
"""Exercise the scorecard CLI with GNU, BSD and CI archive timing fixtures."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().with_name("compare-compile-scorecard.py")
GIB = 1024 ** 3


class ScorecardTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def cli(self, *args, status=0):
        result = subprocess.run([sys.executable, str(SCRIPT), *map(str, args)], capture_output=True, text=True)
        self.assertEqual(result.returncode, status, result.stderr)
        return result

    def file(self, name, content):
        path = self.root / name
        path.write_text(content)
        return path

    def run_card(self, name, commit, seconds=10, gib=2, *, os="linux", arch="aarch64",
                 runner="reference", profile="test", target="workspace-archive", population="cold", extra=(),
                 archive=False):
        if archive:
            log = f"Wall seconds: {seconds:.6f}\nPeak RSS (GiB): {gib}\nExit status: 0\n"
        elif os == "linux":
            minutes, second = divmod(seconds, 60)
            hours, minute = divmod(minutes, 60)
            clock = f"{int(hours)}:{int(minute):02}:{second:05.2f}" if hours else f"{int(minute)}:{second:05.2f}"
            log = (
                '\tCommand being timed: "cargo nextest archive"\n'
                f"\tElapsed (wall clock) time (h:mm:ss or m:ss): {clock}\n"
                f"\tMaximum resident set size (kbytes): {int(gib * GIB / 1024)}\n"
                "\tExit status: 0\n"
            )
        else:
            log = (f"       {seconds:.2f} real         0.01 user         0.00 sys\n"
                   f"          {int(gib * GIB)}  maximum resident set size\n"
                   f"          {int(2 * gib * GIB)}  peak memory footprint\n")
        source = self.file(f"{name}.time", log)
        card = self.root / f"{name}.json"
        self.cli("parse", source, "--commit", commit, "--os", os, "--arch", arch, "--runner", runner,
                 "--profile", profile, "--target", target, "--population", population, "--json-out", card, *extra)
        return card

    def compare(self, baseline, candidate, *args, status=0):
        score = self.root / "score.json"
        result = self.cli("compare", "--baseline", *baseline, "--candidate", *candidate,
                          "--json-out", score, *args, status=status)
        return json.loads(score.read_text()), result.stdout

    def test_gnu_kib_and_bsd_bytes_are_equal_in_gib(self):
        for os in ("linux", "darwin"):
            with self.subTest(os=os):
                card = json.loads(self.run_card(os, "base", 3723.25, 1.5, os=os).read_text())
                self.assertEqual((card["peak_rss_gib"], card["wall_seconds"]), (1.5, 3723.25))
                self.assertEqual((card["commit"], card["host_os"], card["host_arch"], card["profile"], card["population"]),
                                 ("base", os, "aarch64", "test", "cold"))

    def test_unmatched_scope_never_contributes_to_a_delta(self):
        baseline = self.run_card("baseline", "base")
        variants = [
            self.run_card("darwin", "wave", os="darwin"),
            self.run_card("warm", "wave", population="dep-warm"),
            self.run_card("incremental", "wave", population="incremental"),
            self.run_card("arch", "wave", arch="x86_64"),
            self.run_card("runner", "wave", runner="hosted"),
            self.run_card("profile", "wave", profile="release-fast"),
            self.run_card("target", "wave", target="cas-bin"),
        ]
        score, md = self.compare([baseline], variants, "--fail-on-regression", status=2)
        self.assertEqual(len(score["groups"]), 8)
        self.assertTrue(all(group["median_wall_delta_seconds"] is None for group in score["groups"]))
        self.assertIn("Baseline only", md)
        self.assertIn("Candidate only", md)
        matched = self.run_card("matched", "wave", seconds=9)
        score, _ = self.compare([baseline], [*variants, matched], "--fail-on-regression")
        deltas = [group["median_wall_delta_seconds"] for group in score["groups"] if group["baseline"]]
        self.assertEqual(deltas, [-1])

    def test_ci_archive_runs_aggregate_and_keep_rustc_and_cargo_target_identities(self):
        sample = {"package": "cas", "target_kind": "lib", "crate_name": "cas", "test": True,
                  "wall_seconds": 182.41, "peak_rss_gib": 12.37, "cache_hit": False, "exit_status": 0}
        invocations = self.file("old.jsonl", json.dumps(sample) + "\n")
        new_rows = [
            {**sample, "peak_rss_gib": 10.37},
            {**sample, "peak_rss_gib": None, "wall_seconds": 0.2, "cache_hit": True},
            {**sample, "peak_rss_gib": None, "cache_hit": None},
            {**sample, "peak_rss_gib": 1.0, "test": False},
            {**sample, "peak_rss_gib": 50.0, "exit_status": 1},
        ]
        new_invocations = self.file("new.jsonl", "\n".join(map(json.dumps, new_rows)))
        units = [dict(name="cas", version="0.1.0", target=target, mode=mode, duration=duration)
                 for target, mode, duration in [("", "build", 7), ("", "test", 6), ("bin:cas", "build", 4),
                                                ("test:integration_cli", "test", 8)]]
        html = self.file("cargo-timing.html", f"<script>\nconst UNIT_DATA = {json.dumps(units)};\n</script>")
        baseline = self.run_card("old", "base", extra=("--invocations", invocations, "--cargo-timings", html))
        candidate = [self.run_card(f"new-{i}", "wave", seconds, gib, archive=True,
                                   extra=("--invocations", new_invocations, "--cargo-timings", html))
                     for i, (seconds, gib) in enumerate([(9.25, 2.125), (10.5, 3.25), (60.75, 7.125)])]
        markdown = self.root / "score.md"
        score, _ = self.compare([baseline], candidate, "--max-rss-gib", 16, "--markdown-out", markdown)
        group, = score["groups"]
        measured = group["candidate"]
        self.assertEqual((measured["runs"], measured["median_wall_seconds"], measured["median_peak_rss_gib"],
                          measured["max_peak_rss_gib"], group["largest_candidate_rss_gib"]),
                         (3, 10.5, 3.25, 7.125, 10.37))
        self.assertEqual(measured["outliers"], [{"run": 3, "source": str(self.root / "new-2.time"),
                                                 "metrics": ["wall_seconds", "peak_rss_gib"]}])
        rustc = {(row["target"]["test"], row["target"]["cache_hit"]): row
                 for row in group["targets"] if row["target"]["source"] == "rustc"}
        self.assertAlmostEqual(rustc[(True, False)]["max_rss_delta_gib"], -2.0)
        self.assertEqual(rustc[(True, False)]["candidate"]["median_wall_seconds"], 182.41)
        self.assertIsNone(rustc[(True, True)]["candidate"]["max_peak_rss_gib"])
        self.assertIsNone(rustc[(True, None)]["candidate"]["max_peak_rss_gib"])
        self.assertEqual(rustc[(False, False)]["candidate"]["max_peak_rss_gib"], 1.0)
        cargo = {(row["target"]["target"], row["target"]["mode"]): row["candidate"]["median_wall_seconds"]
                 for row in group["targets"] if row["target"]["source"] == "cargo"}
        self.assertEqual(cargo, {("", "build"): 7, ("", "test"): 6, ("bin:cas", "build"): 4,
                                 ("test:integration_cli", "test"): 8})
        rendered = markdown.read_text()
        self.assertIn("RSS Δ (GiB)", rendered)
        self.assertIn("cas/cas (lib --test, cache hit)", rendered)
        score, _ = self.compare([baseline], candidate, "--max-rss-gib", 10, "--fail-on-regression", status=1)
        self.assertTrue(score["groups"][0]["rss_limit_exceeded"])

    def test_ci_archive_log_rejects_invalid_status_and_measurements(self):
        valid = "Wall seconds: 9.250000\nPeak RSS (GiB): 2.125\nExit status: 0\n"
        for field, value, invalid_values in (
            ("Exit status", "0", ("+1", "-9", "unknown", None)),
            ("Peak RSS (GiB)", "2.125", ("unavailable", "NaN", "-1", None)),
            ("Wall seconds", "9.250000", ("unknown", "inf", "-1", None)),
        ):
            for invalid in invalid_values:
                with self.subTest(field=field, invalid=invalid):
                    replacement = "" if invalid is None else f"{field}: {invalid}\n"
                    log = self.file("run1.time", valid.replace(f"{field}: {value}\n", replacement))
                    result = self.cli("parse", log, "--commit", "wave", "--os", "linux", "--arch", "x86_64",
                                      "--profile", "test", "--target", "workspace-archive", "--population", "cold",
                                      status=2)
                    self.assertIn(field.lower(), result.stderr.lower())

    def test_ci_archive_log_with_success_fields_and_signal_is_rejected(self):
        log = self.file("run1.time", "Command terminated by signal 9\n"
                        "Wall seconds: 9.25\nPeak RSS (GiB): 2.125\nExit status: 0\n")
        self.cli("parse", log, "--commit", "wave", "--os", "linux", "--arch", "x86_64",
                 "--profile", "test", "--target", "workspace-archive", "--population", "cold", status=2)

    def test_regression_thresholds_and_whole_job_headroom(self):
        base, warm = [self.run_card(f"base-{population}", "base", population=population)
                      for population in ("cold", "incremental")]
        for name, seconds, rss, job_peak, population, flag, rss_flag, headroom in [
            ("boundary", 11, 8, 8, "cold", False, False, "pass"),
            ("wall", 11.01, 8, 8.5, "cold", True, False, "below minimum"),
            ("rss", 10, 8.25, None, "cold", False, True, "unavailable"),
            ("incremental", 12, 8, None, "incremental", False, False, "unavailable"),
        ]:
            with self.subTest(name=name):
                extra = ("--physical-ram-gib", 10)
                if job_peak is not None:
                    extra += ("--job-peak-rss-gib", job_peak)
                card = self.run_card(name, "wave", seconds, rss, population=population, extra=extra)
                baseline = [warm if population == "incremental" else base]
                score, _ = self.compare(baseline, [card], "--fail-on-regression", status=int(flag or rss_flag))
                row, = score["groups"]
                self.assertEqual((row["cold_wall_regression"], row["rss_limit_exceeded"],
                                  row["candidate_headroom"]["status"]), (flag, rss_flag, headroom))
                if flag:
                    self.compare(baseline, [card])


if __name__ == "__main__":
    unittest.main()
