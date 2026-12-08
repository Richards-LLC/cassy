#!/usr/bin/env python3
"""Offline self-test for the text-ablation harness: blinding, scoring, conditions, leak audit, gates, freeze.

No model is called. Condition repos are built from a tiny synthetic source repository.
"""
import json
import runpy
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

from text_ablation import agents, blind, conditions, isolation, leak, runner, score  # noqa: E402
from text_ablation.common import HarnessError, TASKS_DIR, glob_to_regex, matches_any, write_json  # noqa: E402

BASE_SHA = "a" * 7 + "1" * 33
RUN_DIR = "/mnt/scratch/text-ablation/runs/cfda/C/r1"
LITERALS = [BASE_SHA, "fedcba9876543210fedcba9876543210fedcba98", "cond-C", "condition C", "cfda-run", RUN_DIR, "gpt-6.1-sol"]
DIRTY = f"""index abc1234..def5678 100644
--- a/scripts/doc-fragments.py
+++ b/scripts/doc-fragments.py
@@ -1,3 +1,4 @@
 commit {BASE_SHA} on factory/fierce-kestrel-8 (origin/factory/other-worker)
+# short ref 1a2b3c4d and task cas-cfda, also cas-098b
+# ran in {RUN_DIR} as condition C replicate 1 with gpt-6.1-sol, cond-C
+# opened /home/someone/Petrastella/cassy/notes
 keep cas-cli/src/main.rs and deadbeef and 0xdeadbeef and return len(files)
"""


class BlindingTest(unittest.TestCase):
    def test_no_identifier_survives_and_ordinary_code_does(self):
        clean = blind.blind(DIRTY, LITERALS)
        self.assertEqual(blind.survivors(clean, LITERALS), [])
        for identifier in (BASE_SHA, "1a2b3c4d", "abc1234", "fierce-kestrel", "cas-cfda", "cas-098b", RUN_DIR, "gpt-6.1", "someone"):
            self.assertNotIn(identifier, clean)
        for ordinary in ("cas-cli/src/main.rs", "deadbeef", "0xdeadbeef", "return len(files)", "scripts/doc-fragments.py"):
            self.assertIn(ordinary, clean)

    def test_packet_is_blind_end_to_end(self):
        rubric = {"criteria": [{"id": "behavior", "points": 4, "description": "works"}]}
        judged = blind.packet("fix it in cfda-run", rubric, DIRTY, f"ran in {RUN_DIR}", LITERALS)
        self.assertEqual(blind.survivors(json.dumps(judged), LITERALS), [])
        self.assertEqual([item["id"] for item in judged["rubric"]], ["behavior"])


class ScoringTest(unittest.TestCase):
    def test_probe_and_run_scoring(self):
        self.assertTrue(score.probe_passed(0, "Ran 1 test in 0.1s\n\nOK"))
        self.assertFalse(score.probe_passed(0, "Ran 0 tests in 0.0s"))
        self.assertFalse(score.probe_passed(1, "Ran 1 test in 0.1s"))
        probes = [{"weight": 3, "passed": True}, {"weight": 1, "passed": False}, {"weight": 1.5, "passed": True}]
        self.assertEqual(score.probe_fraction(probes), 4.5 / 5.5)
        self.assertEqual(score.run_score(8, 0.5), 6.5)
        self.assertEqual(score.run_score(0, 1.0), 5.0)
        self.assertEqual(score.median([3, 9, 5]), 5)

    def test_judge_answer_is_checked_against_the_rubric(self):
        rubric = {"criteria": [{"id": "behavior", "points": 4}, {"id": "evidence", "points": 1}]}
        good = {"scores": [{"id": "behavior", "points": 3.5, "rationale": "r"}, {"id": "evidence", "points": 1, "rationale": "r"}]}
        self.assertEqual(score.check_judge(good, rubric)["total"], 4.5)
        for bad in ({"scores": good["scores"][:1]},
                    {"scores": [{"id": "behavior", "points": 5, "rationale": "r"}, good["scores"][1]]},
                    {"scores": [{"id": "behavior", "points": True, "rationale": "r"}, good["scores"][1]]},
                    {"scores": [good["scores"][0], {"id": "other", "points": 1, "rationale": "r"}]}):
            with self.assertRaises(HarnessError):
                score.check_judge(bad, rubric)

    def test_prune_rule_margin_ties_and_stress(self):
        def side(scores, stress=None):
            return {"scores": scores, "stress": stress or {}}

        decide = score.prune_decision
        self.assertEqual(decide(side([7, 7, 7]), side([5, 5, 5]))["keep"], "larger")
        self.assertEqual(decide(side([6.99, 6.99, 6.99]), side([5, 5, 5]))["keep"], "smaller")
        self.assertEqual(decide(side([5, 5, 5]), side([5, 5, 5]))["basis"], "margin_not_met")
        self.assertEqual(decide(side([2, 9, 9]), side([5, 5, 5]))["keep"], "larger")
        self.assertEqual(decide(side([9, 9, 1]), side([5, 5, 5]))["keep"], "larger")
        self.assertEqual(decide(side([9, 1, 1]), side([5, 5, 5]))["keep"], "smaller")
        self.assertEqual(decide(side([9, 9, 9], {"s1": 1}), side([5, 5, 5], {"s1": 0}))["keep"], "smaller")
        self.assertEqual(decide(side([9, 9, 9], {"s1": 1}), side([5, 5, 5], {"s1": 1}))["keep"], "larger")
        tie = decide(side([5, 5, 5], {"s1": 0}), side([5, 5, 5], {"s1": 2}))
        self.assertEqual((tie["keep"], tie["smaller_stress_regression"]), ("smaller", ["s1"]))
        self.assertEqual(decide(side([]), side([5]))["basis"], "inconclusive")
        failed = score.stress_failures([[{"id": "s1", "kind": "stress", "passed": False}, {"id": "p", "kind": "existing", "passed": False}],
                                        [{"id": "s1", "kind": "stress", "passed": True}]])
        self.assertEqual(failed, {"s1": 1})


class ConditionsTest(unittest.TestCase):
    FILES = {
        "AGENTS.md": "root\n", "CLAUDE.md": "@AGENTS.md\n", "README.md": "domain\n", "docs/process.md": "process\n",
        "docs/data.yaml": "a: 1\n", "scripts/tool.py": "print(1)\n", ".mcp.json": "{}\n", ".claude/settings.json": "{}\n",
        "cas-cli/docs/ARCHITECTURE.md": "domain\n", "cas-cli/src/builtins/skills/foo/SKILL.md": "skill\n",
        "cas-cli/src/builtins/skills/foo/ref.md": "ref\n",
    }

    def make_source(self, root):
        for name, text in self.FILES.items():
            target = root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text)
        subprocess.run(["git", "init", "-q", str(root)], check=True)
        subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
        subprocess.run(["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "base"], check=True)
        return subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True, check=True).stdout.strip()

    def test_conditions_differ_only_in_text_and_carry_no_label(self):
        with tempfile.TemporaryDirectory() as scratch:
            source = Path(scratch) / "source"
            source.mkdir()
            sha = self.make_source(source)
            lock = conditions.build({"id": "demo", "base_sha": sha}, Path(scratch) / "out", source_repo=source)
            repo = Path(scratch) / "out/conds/demo/repo"

            def tracked(cond):
                out = subprocess.run(["git", "-C", str(repo), "ls-tree", "-r", "--name-only", f"cond-{cond}"], capture_output=True, text=True)
                return set(out.stdout.split())

            a, b, c = tracked("A"), tracked("B"), tracked("C")
            self.assertTrue({".claude/skills/foo/SKILL.md", ".agents/skills/foo/ref.md"} <= a)
            self.assertEqual((a - b) & {"docs/process.md"}, {"docs/process.md"})
            self.assertTrue({"cas-cli/src/builtins/skills/foo/SKILL.md"} <= a)
            self.assertTrue({"cas-cli/src/builtins/skills/foo/SKILL.md", ".claude/skills/foo/SKILL.md"}.isdisjoint(b | c))
            self.assertTrue({"README.md", "cas-cli/docs/ARCHITECTURE.md"} <= b)
            self.assertTrue({"README.md", "cas-cli/docs/ARCHITECTURE.md"}.isdisjoint(c))
            for tree in (a, b, c):
                self.assertTrue({"AGENTS.md", "CLAUDE.md", "docs/data.yaml", "scripts/tool.py"} <= tree)
                self.assertTrue({".mcp.json", ".claude/settings.json"}.isdisjoint(tree))
            self.assertTrue(lock["text_only"])
            self.assertEqual({path for diff in lock["diffs"].values() for _status, path in diff if not conditions.is_text_path(path, conditions.load_config())}, set())
            messages = {subprocess.run(["git", "-C", str(repo), "log", "-1", "--format=%s%an%ae", f"cond-{cond}"], capture_output=True, text=True).stdout
                        for cond in "ABC"}
            self.assertEqual(len(messages), 1)
            self.assertEqual(conditions.non_text_paths([["M", "scripts/tool.py"], ["D", "docs/process.md"]], conditions.load_config()), ["scripts/tool.py"])

    def test_root_instructions_cannot_be_removed_and_globs_span_directories(self):
        config = conditions.load_config()
        config["groups"]["process"] = ["**/*.md"]
        config["conditions"]["B"]["except"] = []
        with self.assertRaises(HarnessError):
            conditions.removal_set(["AGENTS.md", "docs/x.md"], config, "B")
        self.assertTrue(glob_to_regex("docs/**/*.md").match("docs/a/b/c.md"))
        self.assertTrue(glob_to_regex("docs/**/*.md").match("docs/c.md"))
        self.assertFalse(glob_to_regex("docs/*.md").match("docs/a/c.md"))
        self.assertTrue(matches_any("cas-cli/docs/ARCHITECTURE.md", ["cas-cli/docs/ARCHITECTURE.md"]))


class LeakAndGateTest(unittest.TestCase):
    def test_leak_audit_separates_opened_from_prompt_only(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            tree, run_dir, elsewhere = root / "run/tree", root / "run", root / "elsewhere"
            for rel in ("AGENTS.md", "CLAUDE.md", "docs/guide.md", "docs/other.md", "docs/third.md", ".agents/skills/foo/SKILL.md", "scripts/test-x.py"):
                (tree / rel).parent.mkdir(parents=True, exist_ok=True)
                (tree / rel).write_text("@AGENTS.md\n" if rel == "CLAUDE.md" else "x\n")
            elsewhere.mkdir()
            (elsewhere / "notes.txt").write_text("y\n")

            def event(command, output=""):
                return json.dumps({"type": "item.completed", "item": {"type": "command_execution", "command": command, "aggregated_output": output}})

            events = run_dir / "events.jsonl"
            events.write_text("\n".join([
                event("/bin/bash -lc 'sed -n 1,20p docs/guide.md'"),
                event("/bin/bash -lc 'cd scripts && python3 test-x.py'"),
                event(f"/bin/bash -lc 'cat {elsewhere}/notes.txt'"),
                event("/bin/bash -lc 'git log --oneline'"),
                event("/bin/bash -lc 'rg -l topic'", "docs/other.md\n"),
                event("/bin/bash -lc \"rg --files -g 'AGENTS.md' -g '*.md' 2>/dev/null; ls AGENTS.md\""),
                event("/bin/bash -lc 'rg -n AGENTS.md docs/guide.md > found.txt'"),
                event("/bin/bash -lc 'cp docs/third.md copy.md'"),
                event("/bin/bash -lc \"rg 'x>y' AGENTS.md\""),
                json.dumps({"type": "turn.completed"})]))
            config = conditions.load_config()
            report = leak.audit(leak.codex_actions(events), tree, "codex", run_dir, config["text_paths"], matches_any)
            self.assertEqual(report["opened_text"], ["AGENTS.md", "docs/guide.md"])
            self.assertEqual(report["surfaced_text"], ["docs/other.md"])
            self.assertEqual(report["unresolved_text"], ["docs/third.md"])
            self.assertEqual(report["prompt_only_never_opened"], [".agents/skills/foo/SKILL.md"])
            self.assertEqual(report["opened_not_in_prompt"], ["docs/guide.md"])
            self.assertEqual(report["outside_worktree"], [str(elsewhere / "notes.txt")])
            self.assertEqual(len(report["history_probes"]), 1)
            self.assertEqual(leak.prompt_loaded(tree, "claude")["instructions"], ["AGENTS.md", "CLAUDE.md"])
            tools = [{"type": "tool_use", "name": name, "input": {"file_path": "docs/guide.md", "command": "pwd"}} for name in ("Read", "Write", "Bash")]
            events.write_text(json.dumps({"message": {"content": tools}}))
            self.assertEqual([action["command"] for action in leak.claude_actions(events)], ["cat docs/guide.md", "pwd"])

    def test_claude_gate_fails_closed_and_models_must_differ(self):
        ok = {"loggedIn": True, "authMethod": "claude.ai", "apiProvider": "firstParty", "email": "Dev@Example.test"}
        allow = ["dev@example.test"]
        self.assertEqual(agents.evaluate_claude_gate(ok, allow), (True, "ok"))
        for status, listed, code in (
                (ok, [], "allowlist_empty"), ({**ok, "loggedIn": False}, allow, "not_logged_in"),
                ({**ok, "authMethod": "oauth_token"}, allow, "auth_method"), ({**ok, "apiProvider": "bedrock"}, allow, "api_provider"),
                ({**ok, "email": "x@example.test"}, allow, "email_not_allowlisted"), ({}, allow, "not_logged_in")):
            self.assertEqual(agents.evaluate_claude_gate(status, listed), (False, code))
        agents.require_distinct_models("model-a", "model-b")
        with self.assertRaises(HarnessError):
            agents.require_distinct_models("Model-A", "model-a")

    def test_isolated_env_and_home_audit(self):
        with tempfile.TemporaryDirectory() as scratch:
            env = agents.isolated_env(Path(scratch))
            self.assertEqual(sorted(env)[:3], ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "GIT_CONFIG_GLOBAL"])
            self.assertTrue(env["HOME"].startswith(scratch) and env["CODEX_HOME"].startswith(scratch))
            self.assertEqual(agents.audit_home(Path(env["HOME"]), Path(env["CODEX_HOME"])), [])
            (Path(env["HOME"]) / ".claude").mkdir()
            (Path(env["HOME"]) / ".claude/CLAUDE.md").write_text("persona\n")
            self.assertEqual(agents.audit_home(Path(env["HOME"])), [".claude/CLAUDE.md"])
            (Path(env["CODEX_HOME"]) / "plugins/cache").mkdir(parents=True)
            self.assertEqual(agents.audit_home(Path(env["CODEX_HOME"])), ["plugins"])
        for command in (agents.codex_worker_command("t", "m", "l", "p"),
                        agents.codex_judge_command("m", "s", "w", "l")):
            self.assertIn("features.plugins=false", command)


class IsolationTest(unittest.TestCase):
    def test_matrix_refuses_missing_failed_or_stale_preflight_before_loading_task(self):
        main = runpy.run_path(str(SCRIPTS / "text-ablation.py"))["main"]
        with tempfile.TemporaryDirectory() as scratch:
            out = Path(scratch)
            binding = {"boot": "current-boot"}
            checks = dict.fromkeys(isolation.CHECKS, True)
            cases = {
                "missing": None,
                "failed": {"binding": binding, "checks": {**checks, "host_read_denied": False}},
                "stale": {"binding": {"boot": "previous-boot"}, "checks": checks},
            }
            for case, receipt in cases.items():
                with self.subTest(case=case):
                    if receipt is not None:
                        write_json(out / isolation.RECEIPT, receipt)
                    with patch.object(isolation, "binding", return_value=binding), \
                            patch.object(runner, "load_task") as load_task, redirect_stderr(StringIO()):
                        self.assertEqual(main(["matrix", "--task", "fixture", "--out", scratch,
                                               "--worker-model", "worker", "--judge-model", "judge"]), 1)
                        load_task.assert_not_called()

    def test_grade_preserves_probe_copy_behavior_and_launches_a_neutral_seatbelt_judge(self):
        with tempfile.TemporaryDirectory() as scratch:
            out = (Path(scratch) / "condition-B-r17").resolve()
            task_dir = out / "task"
            task_dir.mkdir(parents=True)
            (task_dir / "probe.py").write_text("""
from pathlib import Path
import unittest

class CopyTest(unittest.TestCase):
    def test_copy_follows_links(self):
        alias = Path('alias.bin')
        self.assertFalse(alias.is_symlink())
        self.assertEqual(alias.read_bytes(), Path('payload.bin').read_bytes())

unittest.main()
""")
            probe = {"id": "copy", "kind": "regression", "weight": 1,
                     "overlay": {"probe.py": "probe.py"}, "cmd": ["python3", "probe.py"]}
            task = {"id": "fixture", "dir": task_dir, "probes": [probe], "base_sha": BASE_SHA, "fix_sha": "b" * 40,
                    "prompt_text": "Fix the behavior", "rubric_data": {"criteria": [
                        {"id": "behavior", "points": 10, "description": "The fix works"}]}}
            run_dir = runner.run_dir_of(out, task["id"], "B", 17)
            tree = run_dir / "tree"
            tree.mkdir(parents=True)
            (tree / "payload.bin").write_bytes(b"\x01")
            (tree / "alias.bin").symlink_to("payload.bin")
            (run_dir / "final.diff").write_text("+changed")
            (run_dir / "build.txt").write_text("exit 0")
            write_json(run_dir / "run.json", {"worker_model": "worker", "judge_model": "judge", "import_sha": "c" * 40})
            write_json(out / "conds" / task["id"] / "lock.json", {"conditions": {}})
            binding = {"boot": "current-boot"}
            write_json(out / isolation.RECEIPT, {"binding": binding, "checks": dict.fromkeys(isolation.CHECKS, True)})
            auth = out / "auth.json"
            auth.write_text("{}")
            link_auth = agents.link_codex_auth
            real_run = subprocess.run

            def launch(argv, *, cwd, env, **options):
                self.assertEqual(argv[:2], [str(isolation.SEATBELT), "-p"])
                if argv[3] == sys.executable:
                    self.assertEqual(cwd, run_dir)
                    scorer = argv if sys.platform == "darwin" else argv[3:]
                    return real_run(scorer, cwd=cwd, env=env, **options)
                self.assertEqual(argv[3:5], ["codex", "exec"])
                self.assertEqual(Path(argv[argv.index("-C") + 1]), cwd)
                self.assertFalse(cwd.is_relative_to(out))
                for path in (cwd, Path(env["HOME"]), Path(env["CODEX_HOME"]), Path(env["TMPDIR"])):
                    self.assertNotIn("B", path.parts)
                    self.assertNotIn("r17", path.parts)
                    self.assertTrue(path.is_relative_to(cwd))
                schema = Path(argv[argv.index("--output-schema") + 1])
                answer = Path(argv[argv.index("-o") + 1])
                self.assertTrue(schema.is_relative_to(cwd) and answer.is_relative_to(cwd))
                write_json(answer, {"scores": [{"id": "behavior", "points": 8, "rationale": "Works"}], "summary": "Pass"})
                return subprocess.CompletedProcess(argv, 0)

            with patch.object(isolation, "binding", return_value=binding), \
                    patch.object(agents, "link_codex_auth", side_effect=lambda home: link_auth(home, auth)), \
                    patch.object(agents.subprocess, "run", side_effect=launch):
                result = runner.grade_replicate(task, "B", 17, out)
            self.assertEqual(result["score"], 9.0)
            self.assertTrue((run_dir / "judge" / "last.txt").is_file())


class FreezeTest(unittest.TestCase):
    def test_changed_prompt_or_probe_after_freeze_is_refused(self):
        with tempfile.TemporaryDirectory() as scratch:
            task_dir = Path(scratch)
            (task_dir / "prompt.txt").write_text("p\n")
            (task_dir / "probes").mkdir()
            (task_dir / "probes/orig_cases.py").write_text("x\n")
            write_json(task_dir / "freeze.json", {"files": runner.frozen_files(task_dir)})
            runner.verify_frozen({"id": "demo", "dir": task_dir})
            (task_dir / "probes/orig_cases.py").write_text("changed\n")
            with self.assertRaises(HarnessError):
                runner.verify_frozen({"id": "demo", "dir": task_dir})

    def test_committed_tasks_are_frozen_and_rubrics_total_ten(self):
        task_ids = sorted(path.parent.name for path in TASKS_DIR.glob("*/task.json"))
        self.assertGreaterEqual(len(task_ids), 1)
        for task_id in task_ids:
            task = runner.load_task(task_id)
            runner.verify_frozen(task)
            self.assertEqual(sum(item["points"] for item in task["rubric_data"]["criteria"]), task["rubric_data"]["max"], task_id)
            self.assertEqual(task["rubric_data"]["max"], 10)
            kinds = {probe["kind"] for probe in task["probes"]}
            self.assertTrue({"regression", "stress"} <= kinds <= {"regression", "existing", "stress"}, task_id)
            for probe in task["probes"]:
                self.assertTrue(all((task["dir"] / source).is_file() for source in probe["overlay"]), probe["id"])
            self.assertEqual(len(runner.judge_schema(task["rubric_data"])["properties"]["scores"]["items"]["required"]), 3)


if __name__ == "__main__":
    unittest.main()
