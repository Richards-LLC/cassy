#!/usr/bin/env python3
"""The archive-build measurement shim reports and never changes the build result."""
import json
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parent / "ci-archive-measure.py"
FAKE_CARGO = """#!/usr/bin/env bash
echo "$*" >>"$CALLS"
if [[ "$1 $2" == "nextest archive" ]]; then
  mkdir -p target/cargo-timings
  printf '%s' "$TIMING_HTML" >target/cargo-timings/cargo-timing.html
  if [[ -n "${BREAK_TIMING_LOG:-}" ]]; then
    mkdir "$BREAK_TIMING_LOG" || exit "$?"
  fi
  if [[ "${RUN_RUSTC:-}" == 1 ]]; then
    compiler=("$RUSTC" --crate-name cas --test --emit=dep-info,link "src/with spaces.rs")
    if [[ -n "$RUSTC_WRAPPER" ]]; then
      compiler=("$RUSTC_WRAPPER" "${compiler[@]}")
    fi
    CARGO_PKG_NAME=cas "${compiler[@]}" || exit "$?"
  fi
fi
exit "${CARGO_STATUS:-0}"
"""
FAKE_SCCACHE = """#!/usr/bin/env bash
compiler="$1"
shift
"$compiler" --crate-name cas --print=file-names || exit "$?"
"$compiler" --crate-name cas --emit dep-info || exit "$?"
if [[ "$CACHE_HIT" != 1 ]]; then
  exec "$compiler" "$@"
fi
"""
FAKE_RUSTC = """#!/usr/bin/env python3
import json
import os
import sys
args = sys.argv[1:]
if "--print=file-names" not in args and args[-2:] != ["--emit", "dep-info"]:
    with open(os.environ["RUSTC_CALLS"], "a") as handle:
        print(json.dumps(args), file=handle)
    if os.environ.get("BREAK_RUSTC_LOG") == "1":
        destination = os.environ["CAS_ARCHIVE_RUSTC_JSONL"]
        if not os.path.isdir(destination):
            os.unlink(destination)
            os.mkdir(destination)
    sys.exit(int(os.environ.get("RUSTC_STATUS", "0")))
"""


def timing_html(units):
    return f"<script>\nconst UNIT_DATA = {json.dumps(units)};\nconst X = 1;\n</script>"


class ArchiveMeasureTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.work, self.temp = root / "work", root / "runner-temp"
        for path in (self.work, self.temp, root / "bin"):
            path.mkdir()
        self.calls, self.summary, self.github_path = root / "calls", root / "summary", root / "path"
        self.rustc_calls, self.rustc_log = root / "rustc-calls", root / "rustc.jsonl"
        for name, script in (("cargo", FAKE_CARGO), ("rustc", FAKE_RUSTC), ("sccache", FAKE_SCCACHE)):
            executable = root / "bin" / name
            executable.write_text(script)
            executable.chmod(0o755)
        self.env = {**os.environ, "CARGO_TARGET_DIR": "", "RUNNER_TEMP": str(self.temp), "GITHUB_PATH": str(self.github_path),
                    "GITHUB_STEP_SUMMARY": str(self.summary), "CALLS": str(self.calls),
                    "RUSTC": str(root / "bin/rustc"), "RUSTC_WRAPPER": "",
                    "RUSTC_WORKSPACE_WRAPPER": "", "RUSTC_CALLS": str(self.rustc_calls),
                    "CAS_ARCHIVE_RUSTC_JSONL": "", "LC_ALL": "C"}
        subprocess.run(["python3", "-I", str(SCRIPT), "install"], env=self.env, check=True)
        shim = self.github_path.read_text().strip()
        self.env["PATH"] = f"{shim}:{root / 'bin'}:{os.environ['PATH']}"

    def recorded(self):
        return [line.split() for line in self.calls.read_text().splitlines()]

    def cargo(self, *args, **env):
        return subprocess.run(["cargo", *args], cwd=self.work, env={**self.env, **env}, capture_output=True, text=True)

    def test_archive_is_timed_and_reported_with_the_builds_own_status(self):
        # Cargo emits "todo" for compile modes and keeps the harness
        # distinction in its target description.
        units = [{"name": "cas", "version": "0.1.0", "target": target, "mode": mode, "duration": seconds}
                 for target, mode, seconds in [
                     ("", "todo", 7.25),
                     (" lib (test)", "todo", 6.5),
                     (' bin "cas"', "todo", 5.0),
                     (' test "cli_test" (test)', "todo", 4.0),
                     (" build script (run)", "run-custom-build", 0.5),
                 ]]
        result = self.cargo("nextest", "archive", "--workspace", "--archive-file", "a.tar.zst",
                            CARGO_STATUS="17", TIMING_HTML=timing_html(units))
        self.assertEqual(result.returncode, 17)
        self.assertEqual(self.recorded(), [["nextest", "archive", "--timings", "--workspace", "--archive-file", "a.tar.zst"]])
        summary = self.summary.read_text()
        self.assertIn("| cas 0.1.0 | 23.2 |", summary)
        self.assertEqual([line for line in summary.splitlines() if line.startswith("| cas 0.1.0 |")][1:], [
            "| cas 0.1.0 | lib |  | 7.25 |",
            "| cas 0.1.0 | lib (test) |  | 6.50 |",
            '| cas 0.1.0 | bin "cas" |  | 5.00 |',
            '| cas 0.1.0 | test "cli_test" (test) |  | 4.00 |',
            "| cas 0.1.0 | build script (run) | run-custom-build | 0.50 |",
        ])
        if sys.platform in ("linux", "darwin") and hasattr(os, "wait4"):
            self.assertRegex(summary, r"peak RSS of the largest process: \*\*\d+\.\d{2} GiB\*\*")
        self.assertTrue((self.temp / "archive-measure/run1.time").is_file())
        self.assertTrue((self.temp / "archive-measure/run1-cargo-timing.html").is_file())
        self.assertFalse((self.work / "target/cargo-timings").exists(), "reports must not pile up in the cached target dir")

    def test_other_cargo_calls_pass_through_and_a_bad_report_changes_nothing(self):
        self.assertEqual(self.cargo("build", "-p", "cas").returncode, 0)
        invalid_html = "not a cargo report"
        out = self.temp / "archive-measure"
        for number, status in enumerate((0, 17), 1):
            with self.subTest(status=status):
                time_log = out / f"run{number}.time"
                result = self.cargo("nextest", "archive", TIMING_HTML=invalid_html, CARGO_STATUS=str(status),
                                    RUN_RUSTC="1", BREAK_RUSTC_LOG="1", BREAK_TIMING_LOG=str(time_log),
                                    CAS_ARCHIVE_RUSTC_JSONL=str(self.rustc_log))
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertTrue(time_log.is_dir())
                self.assertTrue(self.rustc_log.with_name(f"run{number}-{self.rustc_log.name}").is_dir())
                self.assertEqual((out / f"run{number}-cargo-timing.html").read_text(), invalid_html)
        self.assertEqual(self.recorded(), [["build", "-p", "cas"], ["nextest", "archive", "--timings"],
                                          ["nextest", "archive", "--timings"]])
        self.assertGreater(self.summary.stat().st_size, 0)

    @unittest.skipUnless(sys.platform == "linux" and Path("/dev/full").exists(), "requires Linux /dev/full")
    def test_gnu_time_output_failure_preserves_child_exit_status(self):
        timed_run = runpy.run_path(str(SCRIPT))["timed_run"]
        for status in (0, 17):
            with self.subTest(status=status):
                command = [sys.executable, "-c", f"raise SystemExit({status})", "long-argument" * 1000]
                # GNU time sees ENOSPC. Bound the old implementation's read from the device.
                with open("/dev/full", "r+b") as log, patch.object(log, "read", return_value=b""):
                    with patch("tempfile.TemporaryFile", return_value=log):
                        code, _ = timed_run(command, self.env)
                self.assertEqual(code, status)

    def test_rustc_wrapper_records_only_compilations_and_preserves_cache_and_status(self):
        args = ["--crate-name", "cas", "--test", "--emit=dep-info,link", "src/with spaces.rs"]
        cases = (("", False, 17), ("sccache", False, 19), ("sccache", True, 0))
        for wrapper, hit, status in cases:
            with self.subTest(wrapper=wrapper, hit=hit):
                result = self.cargo("nextest", "archive", RUN_RUSTC="1", RUSTC_WRAPPER=wrapper,
                                    RUSTC_STATUS=str(status if not hit else 29), CACHE_HIT=str(int(hit)),
                                    CAS_ARCHIVE_RUSTC_JSONL=str(self.rustc_log))
                self.assertEqual(result.returncode, status, result.stderr)
        for number, (_, hit, status) in enumerate(cases, 1):
            with self.subTest(number=number):
                log = self.rustc_log.with_name(f"run{number}-{self.rustc_log.name}")
                row = json.loads(log.read_text())
                self.assertEqual(
                    {key: row[key] for key in ("package", "target_kind", "crate_name", "test", "cache_hit", "exit_status")},
                    {"package": "cas", "target_kind": "lib", "crate_name": "cas", "test": True,
                     "cache_hit": hit, "exit_status": status},
                )
                self.assertGreater(row["wall_seconds"], 0)
                if hit:
                    self.assertIsNone(row["peak_rss_gib"])
                elif sys.platform in ("linux", "darwin") and hasattr(os, "wait4"):
                    self.assertGreater(row["peak_rss_gib"], 0)
                self.assertTrue((self.temp / f"archive-measure/run{number}-cargo-timing.html").is_file())
        self.assertFalse(self.rustc_log.exists())
        self.assertEqual([json.loads(line) for line in self.rustc_calls.read_text().splitlines()], [args, args])

    def test_rss_converts_linux_kib_and_macos_bytes_to_gib(self):
        peak_rss_gib = runpy.run_path(str(SCRIPT))["peak_rss_gib"]
        for platform, max_rss in (("linux", 1572864), ("darwin", 1610612736)):
            with self.subTest(platform=platform):
                self.assertEqual(peak_rss_gib(max_rss, platform), 1.5)


if __name__ == "__main__":
    unittest.main()
