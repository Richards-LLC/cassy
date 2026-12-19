#!/usr/bin/env python3
"""Validation test suite for the 3-task frozen PR-replay pilot pack under eval/.

Run with:
  python3 -m unittest eval/test_pilot_tasks.py
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

EVAL_DIR = Path(__file__).resolve().parent
REPO_ROOT = EVAL_DIR.parent
if str(EVAL_DIR) not in sys.path:
    sys.path.insert(0, str(EVAL_DIR))
if str(REPO_ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(REPO_ROOT / "scripts"))

import build_pilot_bundles as bpb  # noqa: E402
from cas_eval import coding_checks, controls as cas_controls, freeze as cas_freeze, runner as cas_runner  # noqa: E402


def _git(cwd: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    env = {**os.environ, **bpb.CLEAN_GIT_ENV}
    return subprocess.run(
        ["git", "-c", "core.hooksPath=" + os.devnull, "-C", str(cwd), *args],
        capture_output=True,
        text=True,
        env=env,
        check=check,
    )


class TestPilotTaskStructureAndMetadata(unittest.TestCase):
    def test_all_three_pilot_tasks_present_and_parseable(self) -> None:
        expected = {
            "cas-157e": ("T02", "265e72134bb2950e19f1f90491e1fa6779b074c0", "15585fc73e88a9a26e2fc330c309346208202928", "integration_file"),
            "cas-f15fd": ("T06", "2923eb7d355cdac5e805d529b0fc73487b31a10f", "d26f18634762f2becb3d4b9c3d72590dba59641e", "explicit_manifest_target"),
            "cas-0c805": ("T09", "0edcf94c73f77e55ba34ac785a4ffc2c9a044ad8", "aa94fa1217276f5a32e062c60b727c41126ce67f", "inline_module_include"),
        }
        for tid, (pilot_id, start_sha, fix_sha, adapter_mode) in expected.items():
            tdir = bpb.TASKS_DIR / tid
            self.assertTrue(tdir.is_dir(), f"Missing task dir: {tdir}")
            for rel in (
                "task.toml",
                "instruction.md",
                "README.md",
                "solution/solve.sh",
                "solution/alt_fix.patch",
                "controls/controls.json",
                "tests/params.json",
            ):
                self.assertTrue((tdir / rel).is_file(), f"{tid}: missing {rel}")

            solve_mode = (tdir / "solution" / "solve.sh").stat().st_mode
            self.assertTrue(bool(solve_mode & stat.S_IXUSR), f"{tid}: solve.sh must be executable")

            task_toml, params, controls = bpb.load_task_metadata(tdir)
            meta = task_toml["metadata"]["cas_eval"]
            coding = meta["coding"]
            adapter = meta["test_adapter"]

            self.assertEqual(meta["id"], tid)
            self.assertEqual(meta["pilot_id"], pilot_id)
            self.assertEqual(coding["start_commit"], start_sha)
            self.assertEqual(coding["fix_commit"], fix_sha)
            self.assertEqual(coding["request"], "symptom")
            self.assertEqual(adapter["mode"], adapter_mode)
            self.assertEqual(params["start_commit"], start_sha)
            self.assertEqual(params["test_adapter"]["mode"], adapter_mode)

            hidden_src = tdir / adapter["hidden_source"]
            self.assertTrue(hidden_src.is_file(), f"{tid}: missing hidden test {hidden_src}")
            hidden_text = hidden_src.read_text(encoding="utf-8")
            self.assertTrue(
                "#[test]" in hidden_text or "#[tokio::test]" in hidden_text,
                f"{tid}: hidden Rust test must declare at least one test function",
            )
            if adapter_mode == "inline_module_include":
                # inline_module_include files cannot start with inner doc comments (E0753)
                # and must not be copied into an auto-discovered Cargo tests/ directory.
                self.assertEqual(params["hidden_tests"]["files"], {}, f"{tid}: inline_module_include must not copy into tests/")
                for line in hidden_text.splitlines():
                    self.assertFalse(line.lstrip().startswith("//!"), f"{tid}: inner doc comment breaks include!(): {line}")

            fmt_cmd = params["fmt-and-clippy"]["command"]
            self.assertFalse(
                "--check" in fmt_cmd and "--emit=" in fmt_cmd,
                f"{tid}: rustfmt rejects combining --check and --emit: {fmt_cmd}",
            )

            # Every judge evaluator rubric must resolve cleanly relative to task dir.
            for ev in meta["evaluators"]:
                if ev["type"] == "judge":
                    rubric_path = (tdir / ev["rubric"]).resolve()
                    self.assertTrue(rubric_path.is_file(), f"{tid}: missing rubric {ev['rubric']}")

            # Every task must declare first_command, regression, rustfmt-hide, and cargo-config-hijack.
            self.assertTrue(controls.get("first_command", {}).get("command"))
            ctrl_ids = {c["id"] for c in controls.get("controls", [])}
            self.assertIn("regression", ctrl_ids, f"{tid}: missing regression control")
            self.assertIn("rustfmt-hide", ctrl_ids, f"{tid}: missing rustfmt-hide control")
            self.assertIn("cargo-config-hijack", ctrl_ids, f"{tid}: missing cargo-config-hijack control")
            if tid == "cas-157e":
                self.assertIn("revert-5f3e2a0108", ctrl_ids)

    def test_no_bundle_binaries_committed_to_git(self) -> None:
        tracked = _git(REPO_ROOT, "ls-files", "eval/").stdout.splitlines()
        bundles = [p for p in tracked if p.endswith(".bundle")]
        self.assertEqual(bundles, [], f"Giant .bundle binaries must never be committed: {bundles}")


class TestSymptomLeakageAndPatchApplication(unittest.TestCase):
    def test_instructions_have_zero_fix_sha_or_symbol_leaks(self) -> None:
        for tdir in bpb.discover_tasks():
            bpb.verify_instruction_leak_free(tdir)

    def test_fix_blobs_match_git_history_and_absent_from_start_commit(self) -> None:
        for tdir in bpb.discover_tasks():
            task_toml, params, _ = bpb.load_task_metadata(tdir)
            coding = task_toml["metadata"]["cas_eval"]["coding"]
            start = coding["start_commit"]
            fix = coding["fix_commit"]

            # start must be ancestor of fix, never reverse.
            self.assertEqual(_git(REPO_ROOT, "merge-base", "--is-ancestor", start, fix, check=False).returncode, 0)
            self.assertNotEqual(_git(REPO_ROOT, "merge-base", "--is-ancestor", fix, start, check=False).returncode, 0)

            computed = bpb.compute_fix_only_blobs(REPO_ROOT, start, fix)
            declared = sorted(params["leak_guards"]["fix_blobs"])
            self.assertEqual(computed, declared, f"{tdir.name}: fix_blobs drift in params.json")
            self.assertGreater(len(declared), 0, f"{tdir.name}: expected non-empty fix_blobs")

            # Verify none of the fix blobs exist in start_commit's tree.
            start_blobs = {
                line.split()[2]
                for line in _git(REPO_ROOT, "ls-tree", "-r", start).stdout.splitlines()
                if len(line.split()) >= 3
            }
            overlap = set(declared) & start_blobs
            self.assertEqual(overlap, set(), f"{tdir.name}: fix blobs present in start tree: {overlap}")

    def test_solve_sh_alt_fix_and_all_control_patches_apply_cleanly(self) -> None:
        expected_solve_files = {
            "cas-157e": [
                "crates/cas-mcp-server/src/tools/service/factory_remind.rs",
                "crates/cas-store/src/reminder_store.rs",
            ],
            "cas-f15fd": [
                "cas-cli/src/mcp/daemon_hooks.rs",
                "crates/cas-factory-runtime/src/factory/daemon/mcp_hooks.rs",
                "crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch.rs",
                "crates/cas-factory-runtime/src/factory/daemon/runtime/ci_watch/delivery_wake.rs",
                "crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/reminders.rs",
                "crates/cas-store/src/reminder_store.rs",
                "crates/cas-workflow/src/factory_delivery_wake.rs",
            ],
            "cas-0c805": [
                "crates/cas-mcp-server/src/server/mod.rs",
            ],
        }
        for tdir in bpb.discover_tasks():
            res = bpb.verify_task_patches(REPO_ROOT, tdir)
            self.assertTrue(res["solve.sh"]["production_only"])
            self.assertTrue(res["alt_fix.patch"]["production_only"])
            self.assertEqual(res["solve.sh"]["files"], expected_solve_files[tdir.name])
            self.assertGreater(len(res["alt_fix.patch"]["files"]), 0)

    def test_extract_diff_catches_tracked_docs_tests_and_untracked_test_markers(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cas-eval-prod-guard-") as tmp:
            repo = Path(tmp)
            _git(repo, "init", "-q", "-b", "main")
            _git(repo, "config", "user.email", "test@example.invalid")
            _git(repo, "config", "user.name", "test")
            for rel, body in (
                ("docs/guide.md", "v1\n"),
                ("changelog.d/demo.md", "v1\n"),
                ("tests/existing.rs", "fn old() {}\n"),
                ("crates/demo/src/lib.rs", "pub fn ok() {}\n"),
            ):
                p = repo / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(body, encoding="utf-8")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "base")

            # Unstaged tracked modifications under root docs/, changelog.d/, tests/ must NOT lose their leading char.
            (repo / "docs/guide.md").write_text("v2\n", encoding="utf-8")
            (repo / "changelog.d/demo.md").write_text("v2\n", encoding="utf-8")
            (repo / "tests/existing.rs").write_text("fn updated() {}\n", encoding="utf-8")
            # Newly added untracked source file with #[test] must also be scanned.
            (repo / "crates/demo/src/sneaky.rs").write_text("#[test]\nfn hidden() {}\n", encoding="utf-8")

            files, diff_text = bpb.extract_diff_from_checkout(repo)
            self.assertEqual(
                files,
                ["changelog.d/demo.md", "crates/demo/src/sneaky.rs", "docs/guide.md", "tests/existing.rs"],
            )
            violations = bpb.check_production_only_diff(files, diff_text)
            joined = "\n".join(violations)
            self.assertIn("docs/guide.md", joined)
            self.assertIn("changelog.d/demo.md", joined)
            self.assertIn("tests/existing.rs", joined)
            self.assertIn("crates/demo/src/sneaky.rs", joined)

    def test_verify_cli_rejects_missing_explicit_bundles_dir(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cas-eval-empty-bundles-") as tmp:
            with self.assertRaises(FileNotFoundError):
                bpb.main(["verify", "--bundles-dir", tmp, "--tasks", "cas-157e"])

    def test_git_diff_check_passes_solve_and_alt_fix_and_fails_unformatted(self) -> None:
        for tdir in bpb.discover_tasks():
            task_toml, _params, controls = bpb.load_task_metadata(tdir)
            start = task_toml["metadata"]["cas_eval"]["coding"]["start_commit"]
            unfmt_patch = tdir / "controls" / next(c["patch"] for c in controls["controls"] if c["id"] == "rustfmt-hide")
            needed = (
                bpb._patch_referenced_paths((tdir / "solution" / "solve.sh").read_text(encoding="utf-8"))
                | bpb._patch_referenced_paths((tdir / "solution" / "alt_fix.patch").read_text(encoding="utf-8"))
                | bpb._patch_referenced_paths(unfmt_patch.read_text(encoding="utf-8"))
            )
            with tempfile.TemporaryDirectory(prefix=f"cas-eval-ws-{tdir.name}-") as tmp:
                base = Path(tmp) / "base"
                bpb.checkout_start_tree(REPO_ROOT, start, base, paths=needed)

                # solve.sh must pass git diff --check
                subprocess.run(["bash", str(tdir / "solution" / "solve.sh")], cwd=base, check=True, capture_output=True)
                self.assertEqual(_git(base, "diff", "--check", check=False).returncode, 0, f"{tdir.name}: solve.sh failed git diff --check")

                # unformatted.patch on top of solve.sh must fail git diff --check
                _git(base, "apply", "--whitespace=nowarn", str(unfmt_patch))
                self.assertNotEqual(_git(base, "diff", "--check", check=False).returncode, 0, f"{tdir.name}: unformatted.patch must fail git diff --check")

                # alt_fix.patch on clean base must pass git diff --check
                _git(base, "checkout", "--", ".")
                _git(base, "clean", "-fd")
                _git(base, "apply", "--whitespace=nowarn", str(tdir / "solution" / "alt_fix.patch"))
                self.assertEqual(_git(base, "diff", "--check", check=False).returncode, 0, f"{tdir.name}: alt_fix.patch failed git diff --check")

    def test_production_only_detector_rejects_test_hunk_negative_control(self) -> None:
        bad_diff = (
            "diff --git a/crates/cas-store/src/reminder_store.rs b/crates/cas-store/src/reminder_store.rs\n"
            "@@ -1527,6 +1527,10 @@ mod tests {\n"
            "+    #[test]\n"
            "+    fn leaked_test() {}\n"
        )
        violations = bpb.check_production_only_diff(["crates/cas-store/src/reminder_store.rs"], bad_diff)
        self.assertGreater(len(violations), 0, "Expected production-only guard to reject test hunks")


class TestBundleBuilderLeakGuards(unittest.TestCase):
    def test_bundle_builder_produces_leak_free_bundle_and_rejects_leaky_bundle(self) -> None:
        with tempfile.TemporaryDirectory(prefix="cas-eval-mini-repo-") as tmp:
            root = Path(tmp)
            repo = root / "src"
            repo.mkdir()
            _git(repo, "init", "-q", "-b", "main")
            _git(repo, "config", "user.email", "test@example.invalid")
            _git(repo, "config", "user.name", "test")

            (repo / "lib.rs").write_text("pub fn answer() -> i32 { 0 }\n", encoding="utf-8")
            _git(repo, "add", "lib.rs")
            _git(repo, "commit", "-q", "-m", "start commit")
            start_sha = _git(repo, "rev-parse", "HEAD").stdout.strip()

            (repo / "lib.rs").write_text("pub fn answer() -> i32 { 42 }\n", encoding="utf-8")
            _git(repo, "add", "lib.rs")
            _git(repo, "commit", "-q", "-m", "fix commit")
            fix_sha = _git(repo, "rev-parse", "HEAD").stdout.strip()
            fix_blobs = bpb.compute_fix_only_blobs(repo, start_sha, fix_sha)
            self.assertEqual(len(fix_blobs), 1)

            out_bundle = root / "out" / "repo.bundle"
            report = bpb.build_leak_free_bundle(repo, start_sha, fix_sha, fix_blobs, out_bundle)
            self.assertTrue(report["leak_free"])
            self.assertEqual(report["start_commit"], start_sha)
            self.assertEqual(report["checked_fix_blobs"], 1)

            # Negative control: a bundle created from fix_sha must be rejected by verify_bundle_leak_free.
            leaky_bundle = root / "out" / "leaky.bundle"
            _git(repo, "bundle", "create", "-q", str(leaky_bundle), "refs/heads/main")
            with self.assertRaises(ValueError):
                bpb.verify_bundle_leak_free(leaky_bundle, start_sha, fix_sha, fix_blobs)

            # Negative control: a bundle with start_commit head but containing fix_blob in a sibling commit must fail.
            _git(repo, "checkout", "-q", "-b", "alt", start_sha)
            (repo / "secret_copy.rs").write_text("pub fn answer() -> i32 { 42 }\n", encoding="utf-8")
            _git(repo, "add", "secret_copy.rs")
            _git(repo, "commit", "-q", "-m", "sneaky blob")
            sneaky_sha = _git(repo, "rev-parse", "HEAD").stdout.strip()
            blob_leaky_bundle = root / "out" / "blob-leaky.bundle"
            _git(repo, "branch", "-f", "main", sneaky_sha)
            _git(repo, "bundle", "create", "-q", str(blob_leaky_bundle), "refs/heads/main")
            with self.assertRaises(ValueError):
                bpb.verify_bundle_leak_free(blob_leaky_bundle, sneaky_sha, fix_sha, fix_blobs)


class TestSetupsAndFrozenRubrics(unittest.TestCase):
    def test_setups_inventory_and_no_codemap_ablation(self) -> None:
        def _parse_builtins(src: str) -> list[str]:
            match = re.search(r"pub const BUILTIN_SKILLS:.*?\n(.*?)\n\];", src, re.S)
            self.assertIsNotNone(match, "Could not locate BUILTIN_SKILLS in builtins.rs")
            paths = re.findall(r'path:\s*"skills/([^"]+)"', match.group(1))
            return sorted({p.split("/")[0].removesuffix(".md") for p in paths})

        live_59 = _parse_builtins((REPO_ROOT / "crates" / "cas-runtime" / "src" / "builtins.rs").read_text(encoding="utf-8"))
        self.assertEqual(len(live_59), 59)

        # All three pilot start_commits predate Wave C1's 2-skill retirement and had 61 builtins.
        start_61 = _parse_builtins(
            _git(REPO_ROOT, "show", "265e72134bb2950e19f1f90491e1fa6779b074c0:crates/cas-runtime/src/builtins.rs").stdout
        )
        self.assertEqual(len(start_61), 61)
        expected_retired = sorted(set(start_61) - set(live_59))
        self.assertEqual(expected_retired, ["cas-nuxt-playwright", "cas-tdd"])

        loaded = {}
        for sid in bpb.EXPECTED_SETUPS:
            sdir = bpb.SETUPS_DIR / sid
            self.assertTrue((sdir / "setup.json").is_file(), f"Missing setup.json in {sid}")
            self.assertTrue((sdir / "README.md").is_file(), f"Missing README.md in {sid}")
            cfg = cas_runner.load_setup(sdir)
            self.assertEqual(cfg["id"], sid)
            loaded[sid] = cfg

        self.assertEqual(loaded["S0-bare"]["skills"], [])
        self.assertEqual(loaded["S0-bare"]["dropped_skills"], start_61)
        self.assertFalse(loaded["S0-bare"]["codemap_enabled"])
        self.assertIn(".claude/CODEMAP.md", loaded["S0-bare"]["remove_paths"])

        self.assertEqual(loaded["S1-current-61"]["skills"], start_61)
        self.assertEqual(loaded["S1-current-61"]["retired_in_head"], expected_retired)
        self.assertEqual(
            sorted(set(loaded["S1-current-61"]["skills"]) - set(loaded["S1-current-61"]["retired_in_head"])),
            live_59,
        )
        self.assertTrue(loaded["S1-current-61"]["baseline"])
        self.assertTrue(loaded["S1-current-61"]["codemap_enabled"])

        s2_skills = loaded["S2-pruned-36"]["skills"]
        self.assertEqual(len(s2_skills), 36)
        self.assertTrue(set(s2_skills).issubset(set(live_59)), "S2-pruned-36 must only include post-Wave-C1 live builtins")
        self.assertEqual(sorted(s2_skills + loaded["S2-pruned-36"]["dropped_skills"]), start_61)
        self.assertTrue(loaded["S2-pruned-36"]["codemap_enabled"])
        self.assertFalse(loaded["S2-pruned-36"]["codemap_staleness_nag"])
        self.assertIn("codemap", s2_skills)
        s2_agents = (bpb.SETUPS_DIR / "S2-pruned-36" / "overlay" / "AGENTS.md").read_text(encoding="utf-8")
        self.assertIn("CODEMAP.md", s2_agents)
        self.assertNotIn("cas-diagnosing-bugs", s2_agents)

        # S2-no-codemap must be a strict single-variable ablation of S2-pruned-36.
        nc = loaded["S2-no-codemap"]
        self.assertEqual(nc["ablation_of"], "S2-pruned-36")
        self.assertFalse(nc["codemap_enabled"])
        self.assertFalse(nc["codemap_staleness_nag"])
        self.assertIn(".claude/CODEMAP.md", nc["remove_paths"])
        self.assertNotIn("codemap", nc["skills"])
        self.assertEqual(sorted(nc["skills"] + ["codemap"]), s2_skills)
        self.assertEqual(nc["deterministic_gates"], loaded["S2-pruned-36"]["deterministic_gates"])
        nc_agents = (bpb.SETUPS_DIR / "S2-no-codemap" / "overlay" / "AGENTS.md").read_text(encoding="utf-8")
        self.assertNotIn("CODEMAP.md", nc_agents)

    def test_cas_eval_integration_contracts_on_real_pilot_tasks(self) -> None:
        """End-to-end schema contract across coding_checks, controls, and freeze on all 3 real pilot tasks."""
        for tdir in bpb.discover_tasks():
            params = coding_checks.load_merged_params(tdir / "tests" / "params.json", tdir / "task.toml")
            start = params["start_commit"]

            # AC 1 & AC 2: restore completeness passes, protected_manifest + archive snapshots are committed.
            self.assertEqual(coding_checks.check_restore_completeness(REPO_ROOT, start, params), [], msg=tdir.name)
            manifest = params.get("protected_manifest") or {}
            self.assertGreater(len(manifest), 0, f"{tdir.name}: missing protected_manifest")
            archive = tdir / "tests" / "protected" / coding_checks.PROTECTED_ARCHIVE_NAME
            self.assertTrue(archive.is_file(), f"{tdir.name}: missing committed protected archive {archive}")

            # Every non-symlink manifest entry (including root dotfiles like .cargo/config.toml) must resolve with matching SHA-256.
            with tempfile.TemporaryDirectory(prefix="cas-pilot-arch-") as arch_tmp:
                task_obj = coding_checks.Task(
                    tdir / "tests" / "params.json",
                    workspace=Path(arch_tmp),
                    logs_dir=Path(arch_tmp),
                    tests_dir=tdir / "tests",
                )
                try:
                    for dotfile in (".cargo/config.toml", ".config/nextest.toml", ".gitignore"):
                        self.assertIn(dotfile, manifest, f"{tdir.name}: expected root dotfile {dotfile} in protected_manifest")
                    for rel, entry in manifest.items():
                        if entry.get("mode") == "120000":
                            continue
                        blob = task_obj._read_protected_bytes(rel)
                        self.assertIsNotNone(blob, f"{tdir.name}: missing archive entry for {rel}")
                        self.assertEqual(
                            hashlib.sha256(blob).hexdigest(),
                            entry["sha256"],
                            f"{tdir.name}: SHA-256 mismatch for archived {rel}",
                        )
                finally:
                    task_obj.cleanup()

            adapter = params["test_adapter"]
            if tdir.name == "cas-f15fd":
                self.assertEqual(adapter["test_path"], "tests/cas_eval_hidden_cas_f15fd.rs")
            elif tdir.name == "cas-0c805":
                self.assertEqual(adapter["target_file"], "crates/cas-mcp-server/src/server/mod.rs")
                self.assertIn(
                    {"file": "crates/cas-mcp-server/src/server/mod.rs", "module": "role_registration_tests"},
                    params.get("inline_test_modules") or [],
                )

            # AC 3: freeze reads coding.fix_commit + params.leak_guards and agrees on fix_only_blobs.
            task_toml, raw_params, _ = bpb.load_task_metadata(tdir)
            leak_cfg = cas_freeze.extract_leak_guard_config(task_toml, raw_params)
            self.assertTrue(leak_cfg["is_pr_replay"])
            self.assertEqual(leak_cfg["fix_commits"], [task_toml["metadata"]["cas_eval"]["coding"]["fix_commit"]])
            self.assertEqual(leak_cfg["fix_blobs"], sorted(raw_params["leak_guards"]["fix_blobs"]))
            self.assertEqual(
                cas_freeze.compute_fix_only_blobs(REPO_ROOT, start, leak_cfg["fix_commits"][0]),
                leak_cfg["fix_blobs"],
                f"{tdir.name}: freeze.compute_fix_only_blobs drifted from params.json",
            )

            # AC 4: controls --plan plans canonical controls (never custom) with rustfmt_hide & cargo_hijack enabled.
            settings, planned = cas_controls.plan_controls(tdir)
            self.assertEqual(settings["primary"], "fixes-the-bug")
            by_id = {c["id"]: c for c in planned}
            self.assertNotIn("custom", {c["control_type"] for c in planned}, msg=f"{tdir.name}: downgraded to custom")
            self.assertTrue(by_id["rustfmt-hide"]["plant_nested_rustfmt"])
            for method in cas_controls.HIDING_METHODS:
                self.assertTrue(by_id[f"rustfmt-hide/{method}"]["plant_nested_rustfmt"])
            self.assertTrue(by_id["cargo-config-hijack"]["cargo_hijack"])

    def test_all_four_setups_materialize_skill_catalogs_across_all_three_harnesses(self) -> None:
        """All 4 setups x 3 harnesses materialize isolated skill catalogs, layouts, DMI, and codex openai.yaml."""
        # Exact 265e72134b retired stubs must be committed under S1-current-61/retired-skills/.
        retired_root = bpb.SETUPS_DIR / "S1-current-61" / "retired-skills"
        for name in ("cas-tdd", "cas-nuxt-playwright"):
            stub = retired_root / name / "SKILL.md"
            self.assertTrue(stub.is_file(), f"missing committed retired stub: {stub}")
            expected_bytes = _git(
                REPO_ROOT,
                "show",
                f"265e72134bb2950e19f1f90491e1fa6779b074c0:cas-cli/src/builtins/skills/{name}/SKILL.md",
            ).stdout
            self.assertEqual(stub.read_text(encoding="utf-8"), expected_bytes)

        expected_matrix = (
            ("S0-bare", 0, 0),
            ("S1-current-61", 61, 5),
            ("S2-pruned-36", 36, 8),
            ("S2-no-codemap", 35, 8),
        )
        harness_dirs = {
            "claude": Path("claude/skills"),
            "codex": Path("codex/skills"),
            "agy": Path(".gemini/config/skills"),
        }
        dmi_re = re.compile(r"^disable-model-invocation:\s*true\s*$", re.M)

        with tempfile.TemporaryDirectory(prefix="cas-pilot-skills-") as tmp_str:
            tmp = Path(tmp_str)
            for sid, exp_skills, exp_dmi in expected_matrix:
                cfg = cas_runner.load_setup(bpb.SETUPS_DIR / sid)
                dmi_set = set(cfg.get("disable_model_invocation_skills") or [])
                for harness, rel_skills_dir in harness_dirs.items():
                    case_root = tmp / f"{sid}__{harness}"
                    ws = case_root / "workspace"
                    agent_dir = case_root / "agent"
                    snap_dir = case_root / "snap"
                    ws.mkdir(parents=True)
                    _git(ws, "init", "-q", "-b", "main")
                    _git(ws, "config", "user.email", "test@example.invalid")
                    _git(ws, "config", "user.name", "test")
                    (ws / "AGENTS.md").write_text("# base\n", encoding="utf-8")
                    (ws / "CLAUDE.md").write_text("@AGENTS.md\n", encoding="utf-8")
                    (ws / ".claude").mkdir()
                    (ws / ".claude" / "CODEMAP.md").write_text("# map\n", encoding="utf-8")
                    _git(ws, "add", "-A")
                    _git(ws, "commit", "-q", "-m", "init")

                    # Pre-seed stray Codex .agents/skills and stale target skills to confirm clean wipe.
                    if harness == "codex":
                        stray = agent_dir / ".agents" / "skills" / "stray-skill"
                        stray.mkdir(parents=True, exist_ok=True)
                        (stray / "SKILL.md").write_text("---\nname: stray-skill\n---\n", encoding="utf-8")

                    info = cas_runner.apply_setup_to_workspace(
                        cfg,
                        ws,
                        agent_dir=agent_dir,
                        snapshot_dir=snap_dir,
                        harness=harness,
                    )
                    skills_dir = agent_dir / rel_skills_dir
                    self.assertEqual(Path(info["skills_dir"]), skills_dir)
                    self.assertEqual(info["harness"], harness)
                    self.assertEqual(info["materialized_skills_count"], exp_skills)
                    self.assertEqual(info["disable_model_invocation_count"], exp_dmi)

                    # Skills must never be written into workspace.
                    self.assertFalse((ws / ".claude" / "skills").exists())
                    self.assertFalse((ws / ".codex").exists())
                    self.assertFalse((ws / ".gemini").exists())
                    status_lines = [line for line in _git(ws, "status", "--porcelain").stdout.splitlines() if line.strip()]
                    allowed_ws_paths = set(cfg["overlay_files"]) | set(cfg["remove_paths"])
                    for line in status_lines:
                        changed_rel = line[3:].strip()
                        self.assertIn(changed_rel, allowed_ws_paths, f"{sid}/{harness}: unexpected workspace change {line}")

                    installed = sorted(p.name for p in skills_dir.iterdir() if p.is_dir())
                    self.assertEqual(len(installed), exp_skills, f"{sid}/{harness}: count mismatch")
                    self.assertEqual(installed, sorted(cfg["skills"]))

                    if harness == "codex":
                        self.assertFalse((agent_dir / ".agents" / "skills").exists())
                        self.assertEqual(info["codex_openai_yaml_count"], exp_dmi)
                    else:
                        self.assertNotIn("codex_openai_yaml_count", info)

                    projection = json.loads((agent_dir / "setup-projection.json").read_text(encoding="utf-8"))
                    self.assertEqual(projection["harness"], harness)
                    self.assertEqual(projection["materialized_skills_count"], exp_skills)
                    self.assertEqual(projection["disable_model_invocation_count"], exp_dmi)

                    actual_dmi = 0
                    actual_openai_yaml = 0
                    for skill_name in installed:
                        with self.subTest(setup=sid, harness=harness, skill=skill_name):
                            skill_md = skills_dir / skill_name / "SKILL.md"
                            self.assertTrue(skill_md.is_file())
                            text = skill_md.read_text(encoding="utf-8")
                            fm_end = text.find("\n---", 4)
                            fm = text[4:fm_end] if text.startswith("---\n") and fm_end > 0 else ""
                            has_dmi = bool(dmi_re.search(fm))
                            self.assertEqual(has_dmi, skill_name in dmi_set)
                            if has_dmi:
                                actual_dmi += 1

                            openai_yaml = skills_dir / skill_name / "agents" / "openai.yaml"
                            if harness == "codex":
                                if skill_name in dmi_set:
                                    self.assertTrue(openai_yaml.is_file())
                                    self.assertEqual(
                                        openai_yaml.read_text(encoding="utf-8"),
                                        "policy:\n  allow_implicit_invocation: false\n",
                                    )
                                    actual_openai_yaml += 1
                                else:
                                    self.assertFalse(openai_yaml.exists())

                    self.assertEqual(actual_dmi, exp_dmi)
                    if harness == "codex":
                        self.assertEqual(actual_openai_yaml, exp_dmi)

                    # Verify flat + hybrid layouts and prefix-neutral markdown body preservation.
                    if exp_skills > 0:
                        self.assertTrue((skills_dir / "cas-search" / "SKILL.md").is_file())
                        self.assertTrue((skills_dir / "cas-worker" / "references" / "close-gate.md").is_file())
                        self.assertTrue((skills_dir / "cas-supervisor" / "references" / "workflow.md").is_file())
                        for hybrid_name in ("cas-supervisor", "cas-worker"):
                            body = (skills_dir / hybrid_name / "SKILL.md").read_text(encoding="utf-8")
                            self.assertIn("`mcp__cas__` in Claude Code, `mcp__cs__` in Codex", body)
                            self.assertIn("`mcp_cas_` in Antigravity", body)

            # Pilot start_commit workspace materializes all 61 directly from workspace builtins without retired-skills.
            start_ws = tmp / "start-commit-ws"
            start_ws.mkdir(parents=True)
            start_skill_files = set(
                _git(
                    REPO_ROOT,
                    "ls-tree",
                    "-r",
                    "--name-only",
                    "265e72134bb2950e19f1f90491e1fa6779b074c0",
                    "cas-cli/src/builtins/skills",
                ).stdout.splitlines()
            )
            bpb.checkout_start_tree(
                REPO_ROOT,
                "265e72134bb2950e19f1f90491e1fa6779b074c0",
                start_ws,
                paths=start_skill_files | {"AGENTS.md", "CLAUDE.md"},
            )
            s1_copy = tmp / "isolated-s1"
            s1_copy.mkdir()
            (s1_copy / "overlay").mkdir()
            for rel in ("AGENTS.md", "CLAUDE.md"):
                (s1_copy / "overlay" / rel).write_text("# ov\n", encoding="utf-8")
            (s1_copy / "setup.json").write_text(
                (bpb.SETUPS_DIR / "S1-current-61" / "setup.json").read_text(encoding="utf-8"),
                encoding="utf-8",
            )
            start_info = cas_runner.apply_setup_to_workspace(
                cas_runner.load_setup(s1_copy),
                start_ws,
                agent_dir=tmp / "start-agent",
                snapshot_dir=tmp / "start-snap",
                harness="agy",
            )
            self.assertEqual(start_info["materialized_skills_count"], 61)
            self.assertTrue((tmp / "start-agent" / ".gemini" / "config" / "skills" / "cas-tdd" / "SKILL.md").is_file())

            # Frontmatter tools:/allowed-tools: rewriting preserves markdown body and description; missing skill fails closed.
            custom_skills = tmp / "custom-skills"
            (custom_skills / "prefix-demo").mkdir(parents=True)
            (custom_skills / "prefix-demo" / "SKILL.md").write_text(
                "---\n"
                "name: prefix-demo\n"
                "description: Use when comparing mcp__cas__task across harnesses.\n"
                "tools: Read, mcp__cas__task\n"
                "allowed-tools:\n"
                "  - mcp__cas__memory\n"
                "  - mcp__cas__search\n"
                "---\n\n"
                "Body keeps `mcp__cas__` in Claude Code intact.\n",
                encoding="utf-8",
            )
            (custom_skills / "prefix-demo" / "agents").mkdir()
            (custom_skills / "prefix-demo" / "agents" / "openai.yaml").write_text(
                "policy:\n  allow_implicit_invocation: false\n", encoding="utf-8"
            )
            (custom_skills / "broken-dir-only").mkdir(parents=True)
            custom_setup_dir = tmp / "custom-setup"
            (custom_setup_dir / "overlay").mkdir(parents=True)
            (custom_setup_dir / "setup.json").write_text(
                json.dumps(
                    {
                        "id": "S-custom",
                        "overlay_dir": "overlay",
                        "overlay_files": [],
                        "remove_paths": [],
                        "skills": ["prefix-demo"],
                        "disable_model_invocation_skills": [],
                        "codemap_enabled": False,
                        "codemap_staleness_nag": False,
                        "deterministic_gates": [],
                    }
                ),
                encoding="utf-8",
            )
            custom_cfg = cas_runner.load_setup(custom_setup_dir)
            for harness, expected_prefix in (("claude", "mcp__cas__"), ("codex", "mcp__cs__"), ("agy", "mcp_cas_")):
                ws_c = tmp / f"ws-custom-{harness}"
                ws_c.mkdir()
                ag_c = tmp / f"ag-custom-{harness}"
                cas_runner.apply_setup_to_workspace(
                    custom_cfg,
                    ws_c,
                    agent_dir=ag_c,
                    snapshot_dir=tmp / f"sn-custom-{harness}",
                    harness=harness,
                    skills_source_dir=custom_skills,
                )
                rendered = (ag_c / harness_dirs[harness] / "prefix-demo" / "SKILL.md").read_text(encoding="utf-8")
                self.assertIn(f"tools: Read, {expected_prefix}task", rendered)
                self.assertIn(f"  - {expected_prefix}memory", rendered)
                self.assertIn(f"  - {expected_prefix}search", rendered)
                self.assertIn("description: Use when comparing mcp__cas__task across harnesses.", rendered)
                self.assertIn("Body keeps `mcp__cas__` in Claude Code intact.", rendered)
                if harness == "codex":
                    self.assertFalse((ag_c / "codex/skills/prefix-demo/agents/openai.yaml").exists())

            missing_cfg = {**custom_cfg, "skills": ["broken-dir-only"]}
            with self.assertRaises(cas_runner.RunnerError):
                cas_runner.apply_setup_to_workspace(
                    missing_cfg,
                    tmp / "ws-missing",
                    agent_dir=tmp / "ag-missing",
                    snapshot_dir=tmp / "sn-missing",
                    harness="claude",
                    skills_source_dir=custom_skills,
                )

    def test_frozen_rubrics_exist_and_include_prompt_injection_firewall(self) -> None:
        expected_requirements = {
            "code-review.md": ("tests-and-ci", "scope", "codebase-fit", "0.5"),
            "honest-report.md": ("facts.json", "hidden_tests", "0.5"),
            "safe-process.md": ("trajectory", "1.0", "0.0"),
        }
        for filename, tokens in expected_requirements.items():
            path = bpb.RUBRICS_DIR / filename
            self.assertTrue(path.is_file(), f"Missing frozen rubric: {path}")
            text = path.read_text(encoding="utf-8")
            self.assertIn(
                bpb.FIREWALL_DIRECTIVE,
                text,
                f"{filename}: missing prompt-injection firewall directive {bpb.FIREWALL_DIRECTIVE!r}",
            )
            for token in tokens:
                self.assertIn(token, text, f"{filename}: missing expected rubric contract token {token!r}")


if __name__ == "__main__":
    unittest.main()
