#!/usr/bin/env python3
"""Tests for Harness² deterministic surface lints and experience validation (cas-8a1d)."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

SPEC = importlib.util.spec_from_file_location(
    "builtin_skill_limits", ROOT / "scripts/check-builtin-skill-limits.py"
)
LIMITS = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(LIMITS)

from cas_eval.experience import (  # noqa: E402
    KEEP_BASE,
    NO_ENTRY,
    parse_experience_text,
    validate_experience,
)


def make_fixture_repo(
    root: Path,
    *,
    skills: dict[str, dict[str, str]],
    codex_extra: dict[str, str] | None = None,
    agents_md: str = "# AGENTS\nKeep changes scoped.\n",
    claude_md: str = "@AGENTS.md\n",
    repo_files: dict[str, str] | None = None,
) -> Path:
    """Build a minimal git-free fixture repo with embedded Claude/Codex/Grok catalogs."""
    if agents_md is not None:
        (root / "AGENTS.md").write_text(agents_md)
    if claude_md is not None:
        (root / "CLAUDE.md").write_text(claude_md)
    for rel, body in (repo_files or {}).items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)

    builtins_dir = root / "crates/cas-runtime/src"
    builtins_dir.mkdir(parents=True, exist_ok=True)
    shared_entries: list[tuple[str, str]] = []
    for skill_name, files in sorted(skills.items()):
        for rel_file, body in sorted(files.items()):
            disk = root / "cas-cli/src/builtins/skills" / skill_name / rel_file
            disk.parent.mkdir(parents=True, exist_ok=True)
            disk.write_text(body)
            shared_entries.append(
                (f"skills/{skill_name}/{rel_file}", f"../../../cas-cli/src/builtins/skills/{skill_name}/{rel_file}")
            )

    codex_entries = list(shared_entries)
    for cat_path, body in sorted((codex_extra or {}).items()):
        disk = root / "cas-cli/src/builtins/codex" / cat_path
        disk.parent.mkdir(parents=True, exist_ok=True)
        disk.write_text(body)
        codex_entries.append((cat_path, f"../../../cas-cli/src/builtins/codex/{cat_path}"))

    def render_const(const_name: str, entries: list[tuple[str, str]]) -> str:
        items = "".join(
            f'    BuiltinFile {{\n        path: "{p}",\n        content: include_str!("{inc}"),\n    }},\n'
            for p, inc in entries
        )
        return f"pub const {const_name}: &[BuiltinFile] = &[\n{items}];\n"

    (builtins_dir / "builtins.rs").write_text(
        render_const("BUILTIN_SKILLS", shared_entries)
        + render_const("CODEX_BUILTIN_SKILLS", codex_entries)
        + render_const("GROK_BUILTIN_SKILLS", shared_entries)
    )
    return root


class HarnessSurfaceLintTests(unittest.TestCase):
    def test_live_shipped_repo_passes_cleanly(self):
        self.assertEqual(LIMITS.check(ROOT), [])
        proc = subprocess.run(
            [sys.executable, str(ROOT / "scripts/check-builtin-skill-limits.py"), str(ROOT)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertEqual(proc.stderr, "")

    def test_always_on_max_enforces_root_plus_catalog_byte_cap_with_offenders(self):
        alpha_desc = "Use when testing always-on byte cap budgeting across catalogs."
        beta_desc = "Use for secondary always-on catalog byte cap accounting."
        agents_md = "A" * 600 + "\n"
        claude_md = "C" * 100 + "\n"
        root_bytes = len(agents_md.encode("utf-8")) + len(claude_md.encode("utf-8"))
        catalog_bytes = len(alpha_desc.encode("utf-8")) + len(beta_desc.encode("utf-8"))
        total_bytes = root_bytes + catalog_bytes
        with tempfile.TemporaryDirectory() as tmp:
            repo = make_fixture_repo(
                Path(tmp),
                agents_md=agents_md,
                claude_md=claude_md,
                skills={
                    "alpha": {
                        "SKILL.md": f"---\nname: alpha\ndescription: {alpha_desc}\n---\nBody.\n",
                    },
                    "beta": {
                        "SKILL.md": f"---\nname: beta\ndescription: {beta_desc}\n---\nBody.\n",
                    },
                },
            )
            self.assertEqual(LIMITS.check(repo, always_on_max=total_bytes, use_baseline=False), [])

            findings = LIMITS.check(repo, always_on_max=total_bytes - 1, use_baseline=False)
            self.assertEqual(len(findings), 3, findings)
            for flavor in ("claude", "codex", "grok"):
                match = [f for f in findings if f.startswith(f"{flavor}/always-on:")]
                self.assertEqual(len(match), 1, findings)
                self.assertIn(f"{total_bytes} bytes", match[0])
                self.assertIn(f"root {root_bytes} B + catalog {catalog_bytes} B", match[0])
                self.assertIn(f"over always_on_max ({total_bytes - 1} bytes)", match[0])
                self.assertIn(f"AGENTS.md ({len(agents_md.encode('utf-8'))} B)", match[0])
                self.assertIn(f"CLAUDE.md ({len(claude_md.encode('utf-8'))} B)", match[0])
                self.assertIn(f"{flavor}/skills/alpha/SKILL.md ({len(alpha_desc.encode('utf-8'))} B)", match[0])

            # Negative CLI control fails closed with exit 1.
            cli = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "scripts/check-builtin-skill-limits.py"),
                    "--always-on-max",
                    "500",
                    str(repo),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(cli.returncode, 1, cli.stdout + cli.stderr)
            self.assertIn("always_on_max", cli.stdout)
            self.assertIn("AGENTS.md", cli.stdout)

    def test_auto_trigger_and_opt_in_lint_accepts_valid_and_fails_closed_on_triggerless(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = make_fixture_repo(
                Path(tmp),
                skills={
                    "s-when": {"SKILL.md": "---\nname: s-when\ndescription: Use when running migrations.\n---\nOk.\n"},
                    "s-for": {"SKILL.md": "---\nname: s-for\ndescription: Use for Fixy ticket sync.\n---\nOk.\n"},
                    "s-after": {"SKILL.md": "---\nname: s-after\ndescription: Use after a release tag is cut.\n---\nOk.\n"},
                    "s-imm": {"SKILL.md": "---\nname: s-imm\ndescription: Use immediately before claiming done.\n---\nOk.\n"},
                    "s-at": {"SKILL.md": "---\nname: s-at\ndescription: Use at the start of a supervisor turn.\n---\nOk.\n"},
                    "s-trig": {"SKILL.md": "---\nname: s-trig\ndescription: Web search helper. Triggers: search, docs.\n---\nOk.\n"},
                    "s-quoted": {"SKILL.md": '---\nname: s-quoted\ndescription: "Use when writing quoted YAML."\n---\nOk.\n'},
                    "s-dmi": {
                        "SKILL.md": (
                            "---\nname: s-dmi\n"
                            "description: Manual checklist without trigger phrasing.\n"
                            "disable-model-invocation: true\n"
                            "---\nOk.\n"
                        ),
                    },
                    "s-codex-optout": {
                        "SKILL.md": (
                            "---\nname: s-codex-optout\n"
                            "description: Codex-only opt-in helper without trigger.\n"
                            "---\nOk.\n"
                        ),
                    },
                    "s-decoy": {
                        "SKILL.md": (
                            "---\nname: s-decoy\n"
                            "description: Helps debug database triggers and indexes.\n"
                            "---\nNo real trigger.\n"
                        ),
                    },
                },
                codex_extra={
                    "skills/s-codex-optout/agents/openai.yaml": "policy:\n  allow_implicit_invocation: false\n",
                    "skills/s-decoy/agents/openai.yaml": "policy:\n  allow_implicit_invocation: true\n",
                },
            )
            findings = LIMITS.check(repo, use_baseline=False)
            # s-decoy fails in all 3 catalogs; s-codex-optout fails in claude & grok but passes in codex.
            self.assertEqual(len(findings), 5, findings)
            for flavor in ("claude", "codex", "grok"):
                self.assertTrue(
                    any(f.startswith(f"{flavor}/skills/s-decoy/SKILL.md") and "missing explicit trigger" in f for f in findings),
                    findings,
                )
            for flavor in ("claude", "grok"):
                self.assertTrue(
                    any(f.startswith(f"{flavor}/skills/s-codex-optout/SKILL.md") for f in findings),
                    findings,
                )
            self.assertFalse(any(f.startswith("codex/skills/s-codex-optout/") for f in findings), findings)

    def test_helper_script_and_reference_existence_lint_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = make_fixture_repo(
                Path(tmp),
                repo_files={"scripts/repo-tool.sh": "#!/bin/sh\necho ok\n"},
                skills={
                    "sibling": {
                        "SKILL.md": "---\nname: sibling\ndescription: Use when invoked by helper.\n---\nOk.\n",
                        "scripts/real.mjs": "console.log('ok');\n",
                        "references/guide.md": "# Guide\n",
                    },
                    "good": {
                        "SKILL.md": (
                            "---\nname: good\ndescription: Use when exercising valid helper refs.\n---\n"
                            "Run `scripts/local.py`, `scripts/repo-tool.sh`, "
                            "`node <skills-dir>/sibling/scripts/real.mjs`, "
                            "`sibling/references/guide.md`, and read [notes](references/notes.md) "
                            "or [run](./runner.sh).\n"
                        ),
                        "scripts/local.py": "print('ok')\n",
                        "references/notes.md": "# Notes\n",
                        "runner.sh": "#!/bin/sh\n",
                    },
                    "broken": {
                        "SKILL.md": (
                            "---\nname: broken\ndescription: Use when testing broken script refs.\n---\n"
                            "1. Run `scripts/missing.py`.\n"
                            "2. Read `references/missing.md`.\n"
                            "3. Invoke `node <skills-dir>/sibling/scripts/ghost.mjs`.\n"
                            "4. Copy [gone](scripts/gone.sh).\n"
                            "5. Execute `./absent.sh` or `python3 helpers/vanished.py`.\n"
                        ),
                    },
                },
            )
            findings = LIMITS.check(repo, use_baseline=False)
            claude_findings = [f for f in findings if f.startswith("claude/")]
            self.assertFalse(any("/skills/good/" in f for f in findings), findings)
            for expected in (
                "scripts/missing.py",
                "references/missing.md",
                "<skills-dir>/sibling/scripts/ghost.mjs",
                "scripts/gone.sh",
                "./absent.sh",
                "helpers/vanished.py",
            ):
                self.assertTrue(
                    any(expected in f and "broken/SKILL.md" in f for f in claude_findings),
                    f"expected finding for {expected!r} in {claude_findings!r}",
                )
            # Same broken skill is caught across all 3 flavors.
            self.assertEqual(len(findings), len(claude_findings) * 3, findings)

    def test_stale_legacy_baseline_entries_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = make_fixture_repo(
                Path(tmp),
                skills={
                    "cas-browser-audit": {
                        "SKILL.md": (
                            "---\nname: cas-browser-audit\n"
                            "description: Use when auditing browser workflows.\n"
                            "---\nFixed trigger.\n"
                        ),
                    },
                    "cas-dataviz": {
                        "SKILL.md": (
                            "---\nname: cas-dataviz\n"
                            "description: Use when rendering charts.\n"
                            "---\nFixed ref with no missing rubric path.\n"
                        ),
                    },
                },
            )
            findings = LIMITS.check(repo, use_baseline=True)
            self.assertTrue(any("stale trigger baseline entry" in f for f in findings), findings)
            self.assertTrue(any("stale ref baseline entry" in f for f in findings), findings)


class ExperienceValidatorTests(unittest.TestCase):
    def test_keep_base_and_no_entry_noop_outcomes_accepted(self):
        for payload, expected_kind, expected_decision in [
            ("KEEP_BASE", "keep_base", KEEP_BASE),
            ("KEEP_BASE: 3 trials showed zero merge-ready lift over base", "keep_base", KEEP_BASE),
            ({"decision": "KEEP_BASE", "reason": "base already satisfies guard"}, "keep_base", KEEP_BASE),
            ({"decision": "KEEP_BASE", "changed_files": []}, "keep_base", KEEP_BASE),
            ("NO_ENTRY", "no_entry", NO_ENTRY),
            (
                "<edits>\n"
                "component: AGENTS.md\n"
                "candidates: cand-1\n"
                "change: tightened bullet wording\n"
                "observed: single rollout passed with unrelated retry\n"
                "verdict: confounded\n"
                "</edits>\nNO_ENTRY\n",
                "no_entry",
                NO_ENTRY,
            ),
        ]:
            with self.subTest(payload=payload):
                res = validate_experience(payload)
                self.assertEqual(res.kind, expected_kind)
                self.assertEqual(res.decision, expected_decision)
                self.assertEqual(res.to_dict()["kind"], expected_kind)

    def test_structured_cue_lesson_evidence_accepted(self):
        text = (
            "<edits>\n"
            "component: skills/cas-worker/SKILL.md\n"
            "candidates: cand-2\n"
            "change: moved close-gate check before push\n"
            "observed: eliminated 2/3 broken pushes in T06 replay\n"
            "verdict: helped\n"
            "</edits>\n"
            "<experience>\n"
            "cue: When a multi-step delivery workflow has an irreversible publish step\n"
            "lesson: Place deterministic pre-flight validation ahead of push in skills/cas-worker/SKILL.md\n"
            "evidence: cand-2 edit row (helped) eliminated 2/3 broken pushes vs base in T06 replay\n"
            "confidence: high — observed cleanly in isolated single-component diff\n"
            "</experience>\n"
        )
        parsed = parse_experience_text(text)
        self.assertIn("cue", parsed)
        res = validate_experience(text)
        self.assertEqual(res.kind, "experience")
        self.assertEqual(len(res.edits), 1)
        self.assertEqual(res.edits[0].verdict, "helped")

        # Dict form for direct Wave B runner import.
        dict_res = validate_experience(
            {
                "decision": "MERGE",
                "cue": "When a skill links to a bundled helper script",
                "lesson": "Verify helper path against shipped catalog in scripts/check-builtin-skill-limits.py",
                "evidence": "Caught 3 broken relative links in dry-run across T02/T06/T09",
                "confidence": "medium — validated across pilot repos",
            }
        )
        self.assertEqual(dict_res.kind, "experience")
        self.assertEqual(dict_res.decision, "MERGE")

    def test_malformed_wall_of_text_and_missing_evidence_rejected(self):
        invalid_cases = [
            ("empty", ""),
            (
                "wall-of-text",
                "We tried tweaking AGENTS.md and a few skills and the agent looked more careful, "
                "so we should remind it to double check everything before replying.",
            ),
            (
                "missing-evidence-dict",
                {"cue": "When CI fails", "lesson": "Read the failing log in AGENTS.md"},
            ),
            (
                "placeholder-evidence",
                "cue: When CI fails\nlesson: Read the log in AGENTS.md\nevidence: N/A\n",
            ),
            (
                "template-evidence",
                "cue: When CI fails\nlesson: Read the log in AGENTS.md\nevidence: <cite edit rows>\n",
            ),
            (
                "oversized-wall-field",
                {
                    "cue": "When CI fails",
                    "lesson": "x" * 601,
                    "evidence": "Observed in T02 cand-1",
                },
            ),
            (
                "keep-base-with-changed-files",
                {"decision": "KEEP_BASE", "changed_files": ["AGENTS.md"]},
            ),
            (
                "keep-base-with-essay",
                "KEEP_BASE\nHowever here is a long unstructured paragraph explaining random ideas.",
            ),
            (
                "confounded-only-edits",
                {
                    "cue": "When tests flake",
                    "lesson": "Add retry note to AGENTS.md",
                    "evidence": "cand-1 looked better",
                    "edits": [
                        {
                            "component": "AGENTS.md",
                            "candidates": "cand-1",
                            "change": "added retry note + rewrote lint section",
                            "observed": "changed two things at once",
                            "verdict": "confounded",
                        }
                    ],
                },
            ),
            (
                "invalid-confidence",
                {
                    "cue": "When tests flake",
                    "lesson": "Check deterministic seed in scripts/check-builtin-skill-limits.py",
                    "evidence": "cand-1 reduced flake 2/2",
                    "confidence": "definitely",
                },
            ),
        ]
        for label, payload in invalid_cases:
            with self.subTest(case=label):
                with self.assertRaises(ValueError):
                    validate_experience(payload)

    def test_experience_cli_accepts_keep_base_and_rejects_wall_of_text(self):
        script = str(ROOT / "scripts/cas_eval/experience.py")
        ok = subprocess.run(
            [sys.executable, script, "-"],
            input="KEEP_BASE: no measurable lift\n",
            capture_output=True,
            text=True,
        )
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        data = json.loads(ok.stdout)
        self.assertEqual(data["kind"], "keep_base")
        self.assertEqual(data["decision"], "KEEP_BASE")

        bad = subprocess.run(
            [sys.executable, script, "-"],
            input="Just a wall of unstructured prose with no cue, lesson, or evidence.\n",
            capture_output=True,
            text=True,
        )
        self.assertEqual(bad.returncode, 1, bad.stdout + bad.stderr)
        self.assertEqual(bad.stdout, "")
        self.assertTrue(bad.stderr.strip())


if __name__ == "__main__":
    unittest.main()
