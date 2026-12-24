#!/usr/bin/env python3
"""Exercise fast admission against real Git trees and real no-build checks."""

import os
import re
import json
import sys
from pathlib import Path
import shutil
import shlex
import sqlite3
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))


def _pinned_linter():
    """The repository's one markdownlint-cli2 (scripts/markdownlint.py), or None.

    Fixture repositories have no node_modules, so their markdown-lint row runs
    the real root's pinned linter through the MARKDOWNLINT_CLI2 seam instead of
    a PATH or npx-cache lookup that a scrubbed HOME cannot see (cas-a677).
    """
    result = subprocess.run([sys.executable, str(ROOT / "scripts/markdownlint.py"), "--resolve"],
                            capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 and result.stdout.strip() else None


LINTER = _pinned_linter()
if LINTER:
    os.environ["MARKDOWNLINT_CLI2"] = LINTER
# The journey-catalog row's registry upkeep needs a Cassy validator; keep the
# fixture rows hermetic (cas-4b33): no CAS_BIN and an installer that fails.
os.environ.pop("CAS_BIN", None)
os.environ["CAS_VALIDATOR_INSTALLER"] = "/nonexistent/cas-install.sh"
REGISTRY = """version: 1
updated: '2026-11-11'
surfaces: ['hub-web/src/**']
journeys:
  - id: J1
    status: live
    seeded: true
    entry: {url: /signup, trigger: Open}
    owners: ['hub-web/src/signup.ts']
    traffic: {share_pct: null, basis: fixture}
"""


EXAMPLE_SKILL = "---\nname: example\ndescription: Use when exercising the fixture contract.\n---\nfixture contract\n"
VIOLET_SKILL = "---\nname: violet\ndescription: Use when posting to Slack.\n---\nShort body.\n"
WORKFLOW_FIXTURE = "on: push\njobs:\n  fixture:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo safe\n"


def catalog(name):
    entries = "".join(
        f'    BuiltinFile {{\n        path: "skills/{skill}/SKILL.md",\n'
        f'        content: include_str!("builtins/skills/{skill}/SKILL.md"),\n    }},\n'
        for skill in ("example", "violet"))
    return f"pub const {name}: &[BuiltinFile] = &[\n{entries}];\n"


BUILTINS_RS = "".join(catalog(name) for name in ("BUILTIN_SKILLS", "CODEX_BUILTIN_SKILLS", "GROK_BUILTIN_SKILLS"))
JOURNEY_CATALOG = """# Journeys

## Commander

- **Surface-wide:** `hub-web/src/**`

### HUB-J1 · Open a conversation

- **Entry:** the list
- **Goal:** read a thread
- **Touches:** `hub-web/src/list.ts`
- **Suite:** `hub-web/e2e/journeys/example.journey.ts`
- **Gaps:** none

**Steps**

1. Tap the row — the thread opens

**Expected experience**

- The thread shows at once.

**Edge paths**

- An empty list.
"""
JOURNEY_SPEC = "test('HUB-J1 open a conversation', async () => {\n  await test.step('Tap the row', async () => {});\n});\n"
MIGRATIONS_RS = "mod m001_first;\n\npub static MIGRATIONS: &[Migration] = &[\n    m001_first::MIGRATION,\n];\n"


def command(repo, *args, **kwargs):
    if (repo / "cargo-tripwire").exists() and "env" not in kwargs:
        kwargs["env"] = dict(os.environ, CARGO=str(repo / "cargo-tripwire"))
    if "env" in kwargs and (repo / ".git/audit-bin/cas").exists():
        env = kwargs["env"]
        if env.get("PATH") == os.environ["PATH"]:
            kwargs["env"] = dict(env, PATH=f"{repo}/.git/audit-bin:" + env["PATH"])
    return subprocess.run(args, cwd=repo, capture_output=True, text=True, **kwargs)


class FastRows(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.repo = Path(self.scratch.name) / "repo"
        self.repo.mkdir()
        self.write(".gitignore", "/cargo-called\n")
        for helper in ("release-gate.sh", "release_scratch.py", "release-portable.sh", "release-test-env.sh", "release-integration-gates.py", "cas-test-targets.py",
                       "check-workflow-run-interpolation.py", "check-changed-markdown.py", "markdownlint.py",
                       "check-builtin-doc-hygiene.py", "check-design-paths.py", "builtin-doc-hygiene.json",
                       "check-test-env.py", "rust_test_source.py",
                       "journeys-for-diff.py", "check-builtin-skill-limits.py",
                       "check-migration-registry.py", "check-communication-slos.py", "ci-script-tests-for-diff.py", "check-call-shapes.py", "check-assignee-matching.py", "check-agent-role-reads.py", "check-removed-terms.py",
                       "mcp-call-surface.json", "fast-rows-pre-push.sh", "worker-run.sh", "release-train-announce.py", "classify-web-inputs.py",
                       "release-diary-thread.py", "doc-fragments.py", "check-workflow-job-graph.py", "check-doc-identifiers.py",
                       "ci-retry.sh", "ci_download.py"):
            self.write("scripts/" + helper, (ROOT / "scripts" / helper).read_text())
        for source_dir in ("scripts/fixtures/communication-slos", "crates/cas-store/src/communication_slo"):
            for source in (ROOT / source_dir).glob("*.sql"):
                self.write(source_dir + "/" + source.name, source.read_text())
        (self.repo / "scripts/fast-rows-pre-push.sh").chmod(0o755)
        self.write("scripts/ci_tiers/test-policy.py", "raise SystemExit(0)\n")
        self.write("scripts/test-env-baseline.json", '{"version":1,"violations":[],"exceptions":[]}\n')
        self.write("scripts/doc-identifiers.json", '{"docs": ["AGENTS.md"], "shipped": [], "shipped_roots": [], "rust": []}\n')
        self.write("scripts/cli-command-surface.json", '{"commands": {}}\n')
        self.write("cas-cli/src/builtins/skills/example/SKILL.md", EXAMPLE_SKILL)
        self.write("cas-cli/src/builtins/skills/violet/SKILL.md", VIOLET_SKILL)
        self.write("cas-cli/src/builtins.rs", BUILTINS_RS)
        self.write("docs/qa/journeys.md", JOURNEY_CATALOG)
        self.write("docs/qa/journeys.yaml", REGISTRY)
        self.write("hub-web/src/signup.ts", "signup\n")
        self.write("docs/design/example.brief.md", "# Example\n\nEvidence: <artifacts>/cas-1234/report.json; isolated project/home/config.\n")
        self.write("hub-web/e2e/journeys/example.journey.ts", JOURNEY_SPEC)
        self.write("cas-cli/src/migration/migrations/m001_first.rs", "pub const MIGRATION: Migration = Migration {\n    id: 1,\n};\n")
        self.write("cas-cli/src/migration/migrations/mod.rs", MIGRATIONS_RS)
        self.write(".markdownlint-cli2.jsonc", (ROOT / ".markdownlint-cli2.jsonc").read_text())
        for crate in ("cas-cli", "crates/cas-types", "crates/cas-search", "crates/cas-store", "crates/cas-core", "crates/cas-mcp"):
            self.write(crate + "/Cargo.toml", '[package]\nname = "fixture"\nversion = "9.99.7"\nautotests = false\n')
        with (self.repo / "cas-cli/Cargo.toml").open("a") as stream:
            stream.write('[[test]]\nname = "sample"\npath = "tests/sample.rs"\n')
        self.write("cas-cli/tests/sample.rs", "#[test]\nfn sample() {}\n")
        self.write("CHANGELOG.md", (
            "## [Unreleased]\n\n### Added — Fixture\n\n"
            "- **Fixture entry** — Example release note.\n\n"
            "## [9.99.7] - 2026-09-30\n\n- Fixture.\n"
        ))
        skill = "cas-cli/src/builtins/skills/cas-cut-release/"
        self.write(skill + "SKILL.md", (ROOT / (skill + "SKILL.md")).read_text())
        self.write(skill + "references/failure-log.md", "- **version-literals** — fixture\n")
        self.write("scripts/release.sh", (ROOT / "scripts/release.sh").read_text())
        self.write(".github/workflows/fixture.yml", WORKFLOW_FIXTURE)
        self.write("cargo-tripwire", '#!/bin/sh\necho called >> cargo-called\nexit 99\n')
        (self.repo / "cargo-tripwire").chmod(0o755)
        for args in (("init", "-q", "-b", "target"), ("config", "user.email", "test@example.invalid"),
                     ("config", "user.name", "Test")):
            self.assertEqual(command(self.repo, "git", *args).returncode, 0)
        # Rows import Python helpers at any moment, so like the real repository
        # the fixture ignores bytecode; here, no test's .gitignore can undo it.
        self.write(".git/info/exclude", "__pycache__/\n")
        self.commit()
        self.base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write(".git/audit-bin/cas", f'''#!/bin/sh
case "$*" in
    --version) echo "cas 9.99.7 ({self.base[:9]} 2026-09-30)" ;;
    'gates audit --help') exit 0 ;;
    'gates audit --root . --base '*)
        echo "$*" > .git/audit-call
        if [ -f .git/gap ]; then cat .git/gap >&2; exit 1; fi
        echo "gate audit: no gaps across 400 registered checks" ;;
    *) exit 1 ;;
esac
''')
        (self.repo / ".git/audit-bin/cas").chmod(0o755)

    def write(self, path, body):
        target = self.repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(body)

    def commit(self):
        self.assertEqual(command(self.repo, "git", "add", ".").returncode, 0)
        result = command(self.repo, "git", "commit", "--allow-empty", "-qm", "fixture")
        self.assertEqual(result.returncode, 0, result.stderr)

    def fast(self):
        env = dict(os.environ, CARGO=str(self.repo / "cargo-tripwire"),
                   CAS_RELEASE_GATE_LOG_DIR=str(self.repo / ".git" / "gate-rows"),
                   CAS_RELEASE_GATE_CACHE_DIR=str(self.repo / ".git" / "gate-cache"))
        result = command(self.repo, "bash", "scripts/release-gate.sh", "--fast-rows",
                         "--base", self.base, env=env)
        self.assertFalse((self.repo / "cargo-called").exists(), result.stdout + result.stderr)
        return result


    def test_design_docs_reject_absolute_home_paths(self):
        self.write("docs/design/example.brief.md",
                   "# Example\n\nEvidence: /home/alice/.cas/artifacts/cas-1234/report.json\n"
                   "and /Users/bob/.cas/artifacts/cas-1234/report.json\n"
                   "and /root/.cas/artifacts/cas-1234/report.json\n")
        result = self.fast()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("FAIL markdown-lint", result.stdout)
        self.assertIn("docs/design/example.brief.md:3", result.stdout)
        self.assertIn("docs/design/example.brief.md:4", result.stdout)
        self.assertIn("docs/design/example.brief.md:5", result.stdout)


    def test_complete_set_without_cargo(self):
        result = self.fast()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for row in ("failure-log", "version-literals", "changelog-and-versions", "release-script",
                    "release-notes-shell-injection", "test-targets",
                    "markdown-lint", "test-shape", "test-env", "builtin-doc-hygiene", "doc-identifiers",
                    "journey-catalog", "builtin-skill-limits", "migration-registry",
                    "ci-script-tests-changed", "fixture-paths-src", "builtin-projections-src",
                    "call-shapes", "release-notes-draft", "workflow-job-graph", "gate-audit"):
            if row == "test-shape":
                self.assertIn("SKIP test-shape", result.stdout)
            else:
                self.assertIn("PASS " + row, result.stdout)
        self.assertNotIn("PASS workspace-tests", result.stdout)
        row_dir = self.repo / ".git" / "gate-rows"
        self.assertIn("test-env", (row_dir / "plan.txt").read_text().splitlines())
        self.assertNotIn("test-shape", (row_dir / "plan.txt").read_text().splitlines())

    def test_gate_audit_refuses_gaps_unless_ci_audits_a_skewed_checker_cas_47b6(self):
        engine = "cas-cli/gate_audit_refusals.rs"
        self.write(engine, "// normalize relocated sites\n")
        self.commit()
        installer = self.repo / ".git/install.sh"
        installer.write_text('install -m 755 .git/audit-bin/cas "$CAS_INSTALL_DIR/cas"\n')
        env = dict(PATH="/usr/bin:/bin", CAS_VALIDATOR_INSTALLER=str(installer))
        clean = self.fast_from(self.base, **env)
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
        self.assertEqual((self.repo / ".git/audit-call").read_text().strip(),
                         "gates audit --root . --base " + self.base)
        site = "crates/cas-mcp-server/src/tools/core/workflow/verification_tools.rs:902"
        flag = "CAS_SKIP_FACTORY_TOOLING"
        gaps = (f"[ERROR] mechanical gate audit gaps:\n{site} cas_verification_add: uncoded authority refusal\n"
                f"scripts/example.sh:1 unclassified {flag}\n")
        self.write(".git/gap", gaps)
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        for ref in ("factory/lane", "epic/lane"):
            with self.subTest(ref=ref):
                # The clean run above left a reusable same-tip receipt.
                self.receipt()[1].unlink()
                pushed = command(self.repo, "bash", "scripts/fast-rows-pre-push.sh", "origin", "unused",
                                 input=f"refs/heads/target {head} refs/heads/{ref} {self.base}\n",
                                 env=dict(os.environ, CARGO=str(self.repo / "cargo-tripwire"), **env))
                self.assertEqual(pushed.returncode, 0, pushed.stderr)
                for shown in ("NOTICE", site, engine, "scripts/example.sh:1"):
                    self.assertIn(shown, pushed.stderr)
        checker = self.repo / ".git/audit-bin/cas"
        skewed = checker.read_text()
        for reason, build, output in (("same sources", head[:9], gaps), ("unverifiable build", "unknown", gaps),
                                      ("no gap report", self.base[:9], "[ERROR] scan crashed\n")):
            with self.subTest(reason=reason):
                checker.write_text(skewed.replace(self.base[:9], build))
                self.write(".git/gap", output)
                self.assertIn("FAIL gate-audit", self.fast_from(self.base, **env).stdout)
        checker.write_text(skewed)
        self.write(".git/gap", gaps)
        # The merge queue does not select the audit without Rust outside tests/.
        self.write("scripts/example.sh", "true\n")
        self.write("cas-cli/src/cli/tests/example.rs", "// test only\n")
        self.commit()
        refused = self.fast_from(head, **env)
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        receipt = self.receipt()[1].read_text()
        for detail in (site, engine, "CAS_BIN", "scripts/example.sh:1",
                       "gates record-override", f"gate-audit[{flag}]:"):
            self.assertIn(detail, receipt)
        unchanged = "echo gate audit: nothing the scan audits changed since"
        checker.write_text(f"#!/bin/sh\n{unchanged} {self.base}\n")
        unaffected = self.fast_from(self.base, **env)
        self.assertEqual(unaffected.returncode, 0, unaffected.stdout + unaffected.stderr)
        for response in ("exit 0", "echo SKIPPED", "echo SKIP gate-audit", "echo unrelated",
                         f"{unchanged} HEAD", f"{unchanged} {self.base} >&2", None):
            with self.subTest(response=response):
                if response:
                    checker.write_text(f"#!/bin/sh\n{response}\n")
                else:
                    checker.unlink()
                result = self.fast_from(self.base, **env)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("FAIL gate-audit", result.stdout)

    def test_changelog_row_requires_a_titled_unreleased_entry(self):
        self.write("CHANGELOG.md", (
            "## [Unreleased]\n\n### Fixed\n\n- Generic note.\n\n"
            "## [9.99.7] - 2026-09-30\n\n- Fixture.\n"
        ))
        self.commit()
        missing_title = self.fast()
        self.assertNotEqual(missing_title.returncode, 0, missing_title.stdout + missing_title.stderr)
        self.assertIn("FAIL changelog-and-versions", missing_title.stdout)
        self.assertIn("CHANGELOG.md:3", missing_title.stdout)

        self.write("CHANGELOG.md", (
            "## [Unreleased]\n\n### Fixed — Fixture\n\n"
            "- **Fixture entry** — Restored a titled release note.\n\n"
            "## [9.99.7] - 2026-09-30\n\n- Fixture.\n"
        ))
        self.commit()
        restored = self.fast()
        self.assertEqual(restored.returncode, 0, restored.stdout + restored.stderr)
        self.assertIn("PASS changelog-and-versions", restored.stdout)

        # cas-f2be: a changelog.d fragment is held to the same format.
        self.write("changelog.d/README.md", "### Fixed — <area>\n\n- **Title** — What changed.\n")
        self.write("changelog.d/cas-0001.md", "### Fixed — Fixture\n\n- **Wrapped title** —\n  Description.\n")
        self.commit()
        bad_fragment = self.fast()
        self.assertIn("FAIL changelog-and-versions", bad_fragment.stdout)
        self.assertIn("changelog.d/cas-0001.md:3", self.receipt()[1].read_text())
        self.write("changelog.d/cas-0001.md", "### Fixed — Fixture\n\n- **Fragment entry** — It is titled.\n")
        self.commit()
        self.assertIn("PASS changelog-and-versions", self.fast().stdout)

        for category, accepted in (("Documentation", True), ("Tests", True), ("Bogus", False)):
            with self.subTest(category=category):
                self.write("CHANGELOG.md", (
                    f"## [Unreleased]\n\n### {category} — Fixture\n\n"
                    "- **Fixture entry** — Describe the fixture change.\n\n"
                    "## [9.99.7] - 2026-09-30\n\n- Fixture.\n"
                ))
                self.commit()
                result = self.fast()
                if accepted:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn("PASS changelog-and-versions", result.stdout)
                else:
                    self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn("FAIL changelog-and-versions", result.stdout)

    def receipt(self):
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        return head, self.repo / ".git" / "cas" / "fast-rows" / f"{head}.pass"

    def test_a_clean_pass_writes_the_same_tip_receipt_a_park_requires_cas_12ab(self):
        result = self.fast()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        head, path = self.receipt()
        self.assertTrue(path.exists(), result.stdout)
        _, verdict, proven_head, proven_base, *_ = path.read_text().split()
        self.assertEqual((verdict, proven_head, proven_base), ("PASS", head, f"base={self.base}"))
        self.assertIn(str(path), result.stdout)

    def test_a_failed_or_dirty_run_writes_no_pass_receipt_cas_12ab(self):
        self.write("docs/bad.md", "# Bad\n## Missing blank lines\nbody\n")
        self.commit()
        failed = self.fast()
        self.assertNotEqual(failed.returncode, 0)
        # cas-7bce: the failure receipt names rows and fixes, never PASS.
        head, path = self.receipt()
        self.assertFalse(path.exists() and path.read_text().startswith(f"fast-rows: PASS {head} "), failed.stdout)
        (self.repo / "docs/bad.md").unlink()
        self.commit()
        self.write("CHANGELOG.md", (self.repo / "CHANGELOG.md").read_text() + "\n- Uncommitted.\n")
        dirty = self.fast()
        self.assertEqual(dirty.returncode, 0, dirty.stdout + dirty.stderr)
        self.assertFalse(self.receipt()[1].exists(), dirty.stdout)

        self.assertEqual(command(self.repo, "git", "restore", "CHANGELOG.md").returncode, 0)
        stable = self.fast()
        self.assertEqual(stable.returncode, 0, stable.stdout + stable.stderr)
        stable_head, stable_receipt = self.receipt()
        stable_bytes = stable_receipt.read_bytes()
        cases = (
            ("checkout", ["checkout", "--detach", self.base], self.base, self.base),
            ("base ref", ["branch", "-f", "fixture-base", stable_head], None, stable_head),
        )
        for name, mutation, expected_head, expected_base in cases:
            with self.subTest(drift=name):
                restored = command(self.repo, "git", "checkout", "--detach", stable_head)
                self.assertEqual(restored.returncode, 0, restored.stderr)
                self.assertEqual(command(self.repo, "git", "branch", "-f", "fixture-base", self.base).returncode, 0)
                self.write("cas-cli/Makefile", "test-ci-tiers:\n\tcd .. && python3 scripts/test-example.py\n")
                self.write("scripts/example.py", "pass\n")
                self.write("scripts/test-example.py", "import subprocess\n"
                           f"subprocess.run({['git', *mutation]!r}, check=True)\n"
                           # Stands in for a parallel row that caches a helper after the drift.
                           "import ci_download\n")
                self.commit()
                start_head, start_receipt = self.receipt()
                drifted = self.fast_from("fixture-base")
                final_head, final_receipt = self.receipt()
                final_base = command(self.repo, "git", "rev-parse", "fixture-base").stdout.strip()
                self.assertEqual((final_head, final_base), (expected_head or start_head, expected_base),
                                 drifted.stdout + drifted.stderr)
                emitted = {path.name: path.read_text() for path in (start_receipt, final_receipt) if path.exists()}
                self.assertFalse(emitted, f"start={start_head} final={final_head} base={final_base} "
                                 f"exit={drifted.returncode} receipts={emitted!r}\n{drifted.stdout}{drifted.stderr}")
                self.assertNotEqual(drifted.returncode, 0, drifted.stdout + drifted.stderr)
                self.assertEqual(stable_receipt.read_bytes(), stable_bytes)


    def test_fast_test_env_skips_unchanged_crate_paths_and_fixture_suite(self):
        self.write("crates/unrelated/Cargo.toml", '[package]\nname = "unrelated"\nversion = "9.99.7"\n')
        self.write("crates/unrelated/src/lib.rs", '#[test] fn broken() {')
        self.write("scripts/test-check-test-env.py", "raise SystemExit('unchanged fixture suite ran')\n")
        self.commit()
        base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("scripts/example.py", "# scripts-only lane\n")
        self.commit()
        result = self.fast_from(base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS test-env", result.stdout)


    def test_fast_version_literals_ignores_exemplar_prose(self):
        self.write("cas-cli/src/builtins/skills/example/references/exemplars/report.html",
                   "<p>Checkout release 9.99.7.</p>\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS version-literals", result.stdout)


    def test_real_defects_name_the_row(self):
        cases = [
            ("test-env", "cas-cli/tests/sample.rs", '#[test] fn sample() { std::env::set_var("HOME", "other"); }\n'),
            ("test-env", "crates/cas-core/src/lib.rs", '#[test] fn sample() { std::env::set_current_dir("."); }\n'),
            ("test-env", "cas-cli/tests/sample.rs", '#[test] fn sample() { let _a = TestEnvGuard::new(); let _b = TestEnvGuard::new(); }\n'),
            ("release-notes-shell-injection", ".github/workflows/fixture.yml", "jobs:\n  fixture:\n    steps:\n      - run: echo '${{ github.event.head_commit.message }}'\n"),
            ("test-targets", "cas-cli/tests/unwired/main.rs", "#[test]\nfn unwired() {}\n"),
            ("version-literals", "cas-cli/tests/sample.rs", '// current version 9.99.7\n'),
            ("failure-log", "cas-cli/src/builtins/skills/cas-cut-release/references/failure-log.md", "- **imaginary-row**\n"),
            ("changelog-and-versions", "crates/cas-core/Cargo.toml", '[package]\nversion = "9.99.8"\n'),
            ("builtin-doc-hygiene", "cas-cli/src/builtins/skills/example/SKILL.md", "Repository Richards-LLC/private-project\n"),
            # cas-462b: rows that failed only at the October 2026 release cut.
            ("doc-identifiers", "AGENTS.md", "Run `scripts/no-such-script.py` first.\n"),
            ("journey-catalog", "docs/qa/journeys.md",
             JOURNEY_CATALOG.replace("Tap the row —", "Tap the renamed row —")),
            # cas-4b33: registry upkeep moved from park to this lane lint.
            ("journey-catalog", "docs/qa/bug-families/ghost.yaml", "title: Ghost case\njourneys: [MISSING]\n"),
            ("builtin-skill-limits", "cas-cli/src/builtins/skills/violet/SKILL.md",
             VIOLET_SKILL + "x" * 80 + "\n" + "Padding line.\n" * 1200),
            ("builtin-skill-limits", "cas-cli/src/builtins/skills/example/SKILL.md",
             "---\nname: example\ndescription: " + "y" * 251 + "\n---\nfixture contract\n"),
            ("migration-registry", "cas-cli/src/migration/migrations/m002_second.rs",
             "pub const MIGRATION: Migration = Migration {\n    id: 2,\n};\n"),
            ("fixture-paths-src", "cas-cli/src/example_tests.rs",
             '#[test] fn reads() { let _ = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("x"); }\n'),
            # cas-ae01, the merge-queue failure: a crate src guard walking its own
            # src at runtime (absent on archive shards).
            ("fixture-paths-src", "crates/cas-store/src/guard.rs",
             '#[test] fn guard() { for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() { let _ = entry; } }\n'),
            ("fixture-paths-src", "crates/cas-core/tests/reads.rs",
             '#[test] fn reads() { let dir = env!("CARGO_MANIFEST_DIR"); let _ = std::fs::read_to_string(format!("{dir}/x")); }\n'),
            # cas-e8d7: a concat!ed script path from a hosted archive, run on a shard.
            ("fixture-paths-src", "crates/cas-core/src/script_tests.rs",
             '#[test] fn runs() { let ci = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/x.sh"); let _ = ci; }\n'),
        ]
        for row, path, body in cases:
            with self.subTest(row=row):
                command(self.repo, "git", "reset", "--hard", self.base)
                command(self.repo, "git", "clean", "-fd")
                self.write(path, body)
                self.commit()
                result = self.fast()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("FAIL " + row, result.stdout)
                if row == "version-literals":
                    self.assertIn(f"{path}:1:", result.stdout)


    def test_registry_upkeep_fails_closed_without_a_validator_cas_4b33(self):
        self.write("hub-web/src/email.ts", "new entry\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL journey-catalog", result.stdout)

    def test_selector_failure_invokes_registry_validator_cas_4b33(self):
        tools = self.repo / ".git" / "tools"
        tools.mkdir()
        selector = tools / "python3"
        selector.write_text(f'''#!/bin/sh
if [ "$1" = scripts/doc-fragments.py ] && [ "$2" = needs-upkeep ]; then
    echo 'ModuleNotFoundError: No module named yaml' >&2
    echo no
    exit 1
fi
exec {shlex.quote(sys.executable)} -S "$@"
''')
        selector.chmod(0o755)
        validator = tools / "cas"
        validator.write_text('''#!/bin/sh
case "$*" in
    'qa journeys --help') [ "${LEGACY_VALIDATOR:-0}" = 1 ] || echo --base ;;
    'qa journeys --check'*) echo "$*" >> .git/validator-calls ;;
    'config get qa.registry.enforce') echo enforce ;;
    'qa impact '*)
        echo "$*" >> .git/validator-calls
        echo '{"upkeep":{"registry":{"required":false,"reasons":[]}}}' ;;
    *) exit 1 ;;
esac
''')
        validator.chmod(0o755)
        self.write("hub-web/src/signup.ts", "updated owned surface\n")
        self.commit()
        result = self.fast_from(self.base, CAS_BIN=str(validator),
                                PATH=str(tools) + os.pathsep + os.environ["PATH"])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        calls = self.repo / ".git" / "validator-calls"
        self.assertTrue(calls.exists(), result.stdout + result.stderr)
        self.assertEqual(calls.read_text().splitlines(),
                         ["qa journeys --check", "qa journeys --check --base " + self.base])
        calls.unlink()
        legacy = self.fast_from(self.base, CAS_BIN=str(validator), LEGACY_VALIDATOR="1",
                                PATH=str(tools) + os.pathsep + os.environ["PATH"])
        self.assertEqual(legacy.returncode, 0, legacy.stdout + legacy.stderr)
        self.assertEqual(calls.read_text().splitlines(),
                         ["qa journeys --check", "qa impact " + self.base + " --json"])

    def test_legacy_registry_uses_explicit_policy_without_a_store(self):
        validator = self.repo / ".git" / "legacy-cas"
        validator.write_text('''#!/bin/sh
printf '%s\\n' "$*" >> .git/validator-calls
case "$*" in
    'qa journeys --help'|'qa journeys --check') exit 0 ;;
    'config get qa.registry.enforce') exit 1 ;;
    'qa impact '*) echo '{"upkeep":{"registry":{"required":false,"reasons":[]}}}' ;;
    *) exit 1 ;;
esac
''')
        validator.chmod(0o755)
        self.write("docs/qa/journeys.yaml", REGISTRY + "enforce: enforce\n")
        self.commit()
        base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("hub-web/src/signup.ts", "modified owned surface\n")
        self.commit()
        calls = self.repo / ".git" / "validator-calls"
        explicit = self.fast_from(base, CAS_BIN=str(validator))
        self.assertEqual(explicit.returncode, 0, explicit.stdout + explicit.stderr)
        argv = [shlex.split(line) for line in calls.read_text().splitlines()]
        self.assertNotIn(["config", "get", "qa.registry.enforce"], argv)
        self.assertIn(["qa", "impact", base, "--json"], argv)

        # A missing header still needs config, and a failed lookup fails closed.
        calls.unlink()
        self.write("docs/qa/journeys.yaml", REGISTRY)
        self.commit()
        fallback = self.fast_from(base, CAS_BIN=str(validator))
        self.assertEqual(fallback.returncode, 1, fallback.stdout + fallback.stderr)
        argv = [shlex.split(line) for line in calls.read_text().splitlines()]
        self.assertIn(["config", "get", "qa.registry.enforce"], argv)
        self.assertNotIn(["qa", "impact", base, "--json"], argv)

    def test_strict_registry_requires_a_validator_with_base_cas_4b33(self):
        validator = self.repo / ".git" / "legacy-cas"
        validator.write_text('''#!/usr/bin/env bash
case "$*" in
    'qa journeys --help'|'qa journeys --check') exit 0 ;;
    'config get qa.registry.enforce') echo enforce ;;
    'qa impact '*) echo '{"upkeep":{"registry":{"required":false,"reasons":[]}}}' ;;
    *) exit 1 ;;
esac
''')
        validator.chmod(0o755)
        self.write("docs/qa/journeys.yaml", REGISTRY + "enforce: strict\n")
        self.write("hub-web/src/email.ts", "pre-existing unowned surface\n")
        self.commit()
        base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("hub-web/src/email.ts", "modified unowned surface\n")
        # The stricter base policy must survive a delivery's downgrade.
        self.write("docs/qa/journeys.yaml", REGISTRY + "enforce: enforce\n")
        self.commit()
        result = self.fast_from(base, CAS_BIN=str(validator))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL journey-catalog", result.stdout)

    @unittest.skipUnless(shutil.which("cas"), "needs a released cas to provision")
    def test_self_provisioned_validator_catches_an_unowned_surface_cas_4b33(self):
        installer = self.repo / ".git" / "fake-install.sh"
        installer.write_text('#!/usr/bin/env bash\ninstall -m 755 "$REAL_CAS" "$CAS_INSTALL_DIR/cas"\n')
        env = {"CAS_VALIDATOR_INSTALLER": str(installer), "REAL_CAS": shutil.which("cas")}
        self.write("hub-web/src/email.ts", "new entry\n")
        self.commit()
        unowned = self.fast_from(self.base, **env)
        self.assertEqual(unowned.returncode, 1, unowned.stdout + unowned.stderr)
        self.assertIn("FAIL journey-catalog", unowned.stdout)
        self.write("docs/qa/journeys.yaml", REGISTRY + "ignore: ['hub-web/src/email.ts']\n")
        self.commit()
        owned = self.fast_from(self.base, **env)
        self.assertIn("PASS journey-catalog", owned.stdout, owned.stdout + owned.stderr)

    def test_bash_3_without_a_bash_4_refuses_clearly_cas_eae6(self):
        # macOS /bin/bash is 3.2. With the re-exec already spent (or no bash 4
        # anywhere), the gate refuses in one line instead of dying on `declare -A`.
        old = command(self.repo, "/bin/bash", "-c", "(( BASH_VERSINFO[0] < 4 ))")
        if old.returncode != 0:
            self.skipTest("/bin/bash is 4+ on this host")
        env = dict(os.environ, CAS_RELEASE_GATE_BASH_REEXEC="1")
        result = command(self.repo, "/bin/bash", "scripts/release-gate.sh", "--fast-rows", "--base", self.base, env=env)
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        # Refused before any gate work: no receipt, and one stderr line rather
        # than the parser error plus its usage text.
        self.assertEqual(result.stdout, "", result.stdout)
        self.assertEqual(len(result.stderr.strip().splitlines()), 1, result.stderr)

    def test_validator_recovery_names_the_installer_failure_and_uses_a_cas_on_path_cas_d4ed(self):
        installer = self.repo / ".git" / "failing-install.sh"
        installer.write_text('#!/usr/bin/env bash\necho "INSTALLER-CAUSE-8c1f http 403" >&2\ntouch "$(dirname "$0")/installer-ran"\nexit 1\n')
        ran = self.repo / ".git" / "installer-ran"
        # A runner with no cas anywhere: the installer's own cause must reach
        # the row's output, not only the generic FIX line.
        self.write("hub-web/src/email.ts", "new entry\n")
        self.commit()
        bare = self.fast_from(self.base, CAS_VALIDATOR_INSTALLER=str(installer), PATH="/usr/bin:/bin")
        self.assertEqual(bare.returncode, 1, bare.stdout + bare.stderr)
        self.assertIn("INSTALLER-CAUSE-8c1f", bare.stdout + bare.stderr, bare.stdout + bare.stderr)
        self.assertTrue(ran.exists())
        ran.unlink()
        # The advice names PATH, so a released cas on PATH is selected and the
        # installer is never run.
        validator = self.repo / ".git" / "bin" / "cas"
        validator.parent.mkdir()
        validator.write_text('''#!/usr/bin/env bash
case "$*" in
    'qa journeys --help') echo '--check --base'; exit 0 ;;
    'qa journeys --check'|'qa journeys --check --base'*) exit 0 ;;
    *) exit 1 ;;
esac
''')
        validator.chmod(0o755)
        on_path = self.fast_from(self.base, CAS_VALIDATOR_INSTALLER=str(installer),
                                 PATH=f"{validator.parent}:/usr/bin:/bin")
        self.assertFalse(ran.exists(), on_path.stdout + on_path.stderr)
        self.assertNotIn("FAIL journey-catalog", on_path.stdout)

    def test_script_test_for_a_changed_script_runs_and_its_failure_is_named(self):
        self.write("cas-cli/Makefile", "test-ci-tiers:\n\tcd .. && python3 scripts/test-example.py\n"
                   "\tcd .. && python3 scripts/test-unrelated.py\n")
        self.write("scripts/test-unrelated.py", "raise SystemExit('unrelated script test ran')\n")
        self.write("scripts/test-example.py", "print('example ok')\n")
        self.commit()
        base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("scripts/example.py", "# changed subject\n")
        self.commit()
        passing = self.fast_from(base)
        self.assertEqual(passing.returncode, 0, passing.stdout + passing.stderr)
        self.assertIn("PASS ci-script-tests-changed", passing.stdout)
        self.write("scripts/test-example.py", "raise SystemExit('example broke')\n")
        self.commit()
        failing = self.fast_from(base)
        self.assertEqual(failing.returncode, 1, failing.stdout + failing.stderr)
        self.assertIn("FAIL ci-script-tests-changed", failing.stdout)
        # cas-5642: a failure the base already has passes the row, by name.
        broken = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("scripts/example.py", "# changed again\n")
        self.commit()
        known = self.fast_from(broken)
        self.assertEqual(known.returncode, 0, known.stdout + known.stderr)
        named = [line.split()[1] for line in known.stdout.splitlines() if line.startswith("NOTICE: ")]
        self.assertEqual(named, ["scripts/test-example.py"])

    def test_ci_policy_fast_row_selects_inputs_and_propagates_failure(self):
        self.write("scripts/ci_tiers/test-policy.py",
                   "from pathlib import Path\nimport os\n"
                   "Path('policy-called').touch()\n"
                   "changed = 'policy-change' in Path('.github/workflows/fixture.yml').read_text()\n"
                   "raise SystemExit(int(os.environ['POLICY_EXIT']) if changed else 0)\n")
        self.write(".gitignore", (self.repo / ".gitignore").read_text() + "/policy-called\n")
        self.commit()
        base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        marker = self.repo / "policy-called"
        self.write("docs/unrelated.txt", "unrelated\n")
        self.commit()
        unrelated = self.fast_from(base, POLICY_EXIT="17")
        self.assertEqual(unrelated.returncode, 0, unrelated.stdout + unrelated.stderr)
        self.assertFalse(marker.exists())
        self.write(".github/workflows/fixture.yml", WORKFLOW_FIXTURE.replace("echo safe", "echo policy-change"))
        self.commit()
        for status in (0, 17):
            with self.subTest(policy_exit=status):
                result = self.fast_from(base, POLICY_EXIT=str(status))
                self.assertTrue(marker.exists(), result.stdout + result.stderr)
                self.assertEqual(result.returncode, 0 if status == 0 else 1,
                                 result.stdout + result.stderr)
                marker.unlink()

    def test_changed_markdown_failure(self):
        if not LINTER:
            self.skipTest("pinned Markdown linter unavailable (npm missing)")
        self.write("docs/bad.md", "# Heading\n###Skipped level\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL markdown-lint", result.stdout)

    def test_markdown_lint_reports_both_checkers_in_one_run(self):
        self.write("scripts/check-design-paths.py", "print('fixture path finding')\nraise SystemExit(1)\n")
        self.write("scripts/check-changed-markdown.py", "print('fixture markdown finding')\nraise SystemExit(1)\n")
        result = self.fast()
        log = (self.repo / ".git/gate-rows/markdown-lint.log").read_text()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture path finding", log)
        self.assertIn("fixture markdown finding", log)


    def fast_from(self, base, **extra_env):
        env = dict(os.environ, CARGO=str(self.repo / "cargo-tripwire"),
                   CAS_RELEASE_GATE_CACHE_DIR=str(self.repo / ".git" / "gate-cache"), **extra_env)
        result = command(self.repo, "bash", "scripts/release-gate.sh", "--fast-rows", "--base", base, env=env)
        self.assertFalse((self.repo / "cargo-called").exists(), result.stdout + result.stderr)
        return result

    def test_force_pushed_vanished_before_sha_falls_back_to_default_branch_merge_base(self):
        # A push event after a force-push names the replaced tip as `before`;
        # rebuild that: the old tip is rewritten away and pruned from the clone.
        command(self.repo, "git", "checkout", "-qb", "factory/lane")
        self.write("scripts/example.py", "# replaced tip\n")
        self.commit()
        vanished = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        command(self.repo, "git", "reset", "-q", "--hard", self.base)
        self.write("scripts/example.py", "# rebased tip\n")
        self.commit()
        for args in (("reflog", "expire", "--expire=now", "--all"), ("gc", "-q", "--prune=now")):
            self.assertEqual(command(self.repo, "git", *args).returncode, 0)
        self.assertNotEqual(command(self.repo, "git", "cat-file", "-e", vanished + "^{commit}").returncode, 0)
        env_lint = "import sys\nassert sys.argv[1:] == ['--changed-since', '" + self.base + "', '--changed-paths'], sys.argv\n"
        self.write("scripts/check-test-env.py", env_lint)
        self.commit()
        result = self.fast_from(vanished, ZERO_BASE_REF="target")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"using merge-base with target ({self.base})", result.stdout)
        for row in ("markdown-lint", "test-env"):
            self.assertIn("PASS " + row, result.stdout)
        self.assertNotIn("FAIL ", result.stdout)

    def test_unavailable_base_and_fallback_compare_against_head_parent_without_failing(self):
        self.write("scripts/example.py", "# lane\n")
        self.commit()
        result = self.fast_from("0" * 39 + "1", ZERO_BASE_REF="origin/no-such-branch")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("FAIL ", result.stdout)

    def test_env_baseline_growth_and_staleness_fail_admission(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location('fast_env_lint', ROOT / 'scripts/check-test-env.py')
        lint = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = lint
        spec.loader.exec_module(lint)
        source = '#[test] fn sample() { std::env::set_var("HOME", "x"); }'
        findings = lint.Analyzer({'cas-cli/tests/sample.rs': source}).run()
        manifest = {'version': 1, 'violations': [{'id': r['id'], 'reason': 'Explicit legacy fixture.'} for r in findings], 'exceptions': []}
        self.write('cas-cli/tests/sample.rs', source)
        self.write('scripts/test-env-baseline.json', json.dumps(manifest))
        self.commit()
        grown = self.fast()
        self.assertEqual(grown.returncode, 1, grown.stdout + grown.stderr)
        self.assertIn('FAIL test-env', grown.stdout)
        self.write('cas-cli/tests/sample.rs', '#[test] fn sample() {}')
        self.commit()
        stale = self.fast()
        self.assertEqual(stale.returncode, 1, stale.stdout + stale.stderr)

    def test_env_checker_is_mandatory_and_receives_base(self):
        self.write('scripts/check-test-env.py', "import sys\nassert sys.argv[1:] == ['--changed-since', '" + self.base + "', '--changed-paths']\nprint('bad process state fixture.rs:1')\nsys.exit(1)\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('FAIL test-env', result.stdout)
        (self.repo / 'scripts/check-test-env.py').unlink()
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('FAIL test-env', result.stdout)

    def test_optional_shape_checker_receives_the_lane_base_and_failure_is_named(self):
        self.write("scripts/check-test-shape.py", "import sys\nassert sys.argv[1:] == ['--changed-since', '" + self.base + "']\nprint('bad shape fixture.rs:1')\nsys.exit(1)\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL test-shape", result.stdout)

    # cas-7bce: the five failures of 2026-10-14 that each cost a 30-90 minute
    # CI or merge-queue cycle. Each is refused by a second-scale fast row at
    # park, with the exact fix named in the output and in the FAIL receipt the
    # park refusal quotes.
    def refused_at_park(self, row, files, fix):
        command(self.repo, "git", "reset", "-q", "--hard", self.base)
        command(self.repo, "git", "clean", "-qfd")
        for path, body in files.items():
            self.write(path, body)
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL " + row, result.stdout)
        self.assertIn(f"FIX {row}: ", result.stdout)
        self.assertIn(fix, result.stdout)
        if row == "test-shape":
            self.assertEqual(result.stdout.count(fix), 1, result.stdout)
        head, path = self.receipt()
        receipt = path.read_text()
        self.assertTrue(receipt.startswith(f"fast-rows: FAIL {head} rows={row} "), receipt)
        self.assertIn(f"FIX {row}: ", receipt)
        self.assertIn(fix, receipt)

    def test_todays_late_failures_are_refused_at_park_with_the_fix_cas_7bce(self):
        shape = {"scripts/check-test-shape.py": (ROOT / "scripts/check-test-shape.py").read_text()}
        linter = bool(LINTER)
        cases = [
            # 1. The merge queue rejected the two_machine tests: a compile-time
            # binary path does not exist on the archive shard runner.
            ("test-shape", {**shape, "cas-cli/tests/distributed_factory_test_cases/two_machine.rs":
                '#[test]\nfn peers_cli() {\n    let output = std::process::Command::new(env!("CARGO_BIN_EXE_cas"));\n}\n'},
             "cas::test_paths::cas_binary()"),
            # 2. The gate rejected the coming version in a comment after the bump.
            ("version-literals", {"crates/cas-core/src/lib.rs": "// Ships in 9.100.0 with the new store.\n"},
             'env!("CARGO_PKG_VERSION")'),
            ("version-literals", {"scripts/example.py": "# patched in 9.99.8\n"}, "9.99.x fixture value"),
            # 5. Process-environment mutation without the guard, and a runtime
            # read of the producer checkout: the environment failures.
            ("test-env", {"cas-cli/tests/sample.rs": '#[test] fn sample() { std::env::set_var("HOME", "other"); }\n'},
             "TestEnvGuard"),
            ("fixture-paths-src", {"crates/cas-core/tests/reads.rs":
                '#[test] fn reads() { let dir = env!("CARGO_MANIFEST_DIR"); let _ = std::fs::read_to_string(format!("{dir}/x")); }\n'},
             "include_str!(concat!"),
        ]
        if linter:
            cases += [
                # 3. docs CI failed markdownlint on a report (MD022/MD032/MD036).
                ("markdown-lint", {"docs/reports/2026-10-14-review/communication-review.md":
                    "# Review\n## Verdict\nText.\n- item\n\n**Sources**\n\nMore.\n"}, "--fix"),
                # 4. The merge-queue lint caught MD034 in a release report.
                ("markdown-lint", {"docs/release-reports/v9.99.7.md":
                    "# Release\n\nSee https://github.com/example/cloud/pull/155 for detail.\n"},
                 "MD034: wrap bare URLs in <>"),
            ]
        for row, files, fix in cases:
            with self.subTest(row=row, files=sorted(files)):
                self.refused_at_park(row, files, fix)

    def test_preexisting_next_version_literals_are_not_refused_cas_c3fa(self):
        self.write("crates/cas-core/src/lib.rs", "// SQLite 9.99.8 fixed it.\n")
        fixture = '#[test]\nfn sample() {\n    let fixture = r#"{"dependencies":{"vite":"^10.0.0"}}"#;\n}\n'
        self.write("cas-cli/tests/sample.rs", fixture)
        self.commit()
        self.base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("cas-cli/tests/sample.rs", "// unrelated lane change\n" + fixture)
        self.write("scripts/example.py", "# unrelated lane\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS version-literals", result.stdout)
        log = (self.repo / ".git/gate-rows/version-literals.log").read_text()
        self.assertIn("crates/cas-core/src/lib.rs:1:", log)
        self.assertIn("cas-cli/tests/sample.rs:4:", log)

    def test_a_call_shape_error_in_a_builtin_skill_is_refused_with_its_line_cas_043b(self):
        # cas-0f05's CI red: a spaced placeholder hid the reminder's message.
        skill = EXAMPLE_SKILL + ("coordination action=remind remind_event=ci_completed \\\n"
                                 "  remind_filter='{\"sha\":\"<full 40-char sha>\"}' \\\n"
                                 '  remind_message="CI finished"\n')
        self.refused_at_park("call-shapes", {"cas-cli/src/builtins/skills/example/SKILL.md": skill},
                             "cas-cli/src/builtins/skills/example/SKILL.md:6: coordination action=remind: missing remind_message")

    def test_a_direct_assignee_comparison_is_refused_with_its_line_cas_7f48(self):
        self.refused_at_park("call-shapes", {"crates/sample/src/lib.rs":
                             "fn held(task: &Task, name: &str) -> bool {\n    task.assignee.as_deref() == Some(name)\n}\n"},
                             "crates/sample/src/lib.rs:2: call cas_types::task_assignee_matches")

    def test_a_raw_agent_role_read_is_refused_with_its_line_cas_c193(self):
        self.refused_at_park("call-shapes", {"crates/sample/src/lib.rs":
                             "fn worker() -> bool {\n    std::env::var(\"CAS_AGENT_ROLE\").as_deref() == Ok(\"worker\")\n}\n"},
                             "crates/sample/src/lib.rs:2: call harness_policy::is_worker_from_env")

    def test_a_retired_term_in_an_agent_facing_doc_is_refused_with_its_line_cas_fd6e(self):
        self.refused_at_park("call-shapes", {"CONTRIBUTING.md": "# Contributing\n\nThe release train cuts it.\n"},
                             "CONTRIBUTING.md:3:")

    def push(self, **env):
        fixture_env = {key: value for key, value in os.environ.items() if key != "ZERO_BASE_REF"}
        return command(self.repo, "git", "push", "origin", "HEAD:refs/heads/factory/lane",
                       env={**fixture_env, "CARGO": str(self.repo / "cargo-tripwire"),
                            "CAS_ROOT": str(self.repo / ".cas"), **env})

    def install_hooks(self, **overrides):
        # The installer is operator-only. Its fixture must not inherit this
        # test runner's factory identity or the hook's Git repository variables.
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(("CAS_", "GIT_"))}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        env.update(overrides)
        return command(self.repo, "bash", "scripts/install-git-hooks.sh", env=env)

    def copy_hook_installer(self):
        self.write("scripts/install-git-hooks.sh", (ROOT / "scripts/install-git-hooks.sh").read_text())
        (self.repo / "scripts/release-gate.sh").chmod((ROOT / "scripts/release-gate.sh").stat().st_mode)
        for source in (ROOT / ".githooks").glob("*"):
            self.write(".githooks/" + source.name, source.read_text())
            (self.repo / ".githooks" / source.name).chmod(source.stat().st_mode)

    def test_first_push_uses_task_epic_when_main_has_moved_cas_0d8d(self):
        remote = Path(self.scratch.name) / "remote.git"
        command(self.repo, "git", "init", "-q", "--bare", str(remote))
        command(self.repo, "git", "remote", "add", "origin", str(remote))
        self.copy_hook_installer()
        self.write("scripts/example.py", "# baseline script\n")
        self.write("scripts/test-example.py", "from pathlib import Path\n"
                   "(Path(__file__).resolve().parents[1] / '.git/script-suite-ran').write_text('ran')\n")
        self.write("cas-cli/Makefile", "test-ci-tiers:\n\tcd .. && python3 scripts/test-example.py\n")
        self.write("cas-cli/tests/sample.rs", '// dependency fixture: vite ^10.0.0\n')
        self.commit()
        common_ancestor = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        # The epic carries its own script change that main never received, so
        # a main comparison would credit that change to the worker's lane.
        self.write("scripts/example.py", "# epic-only script change\n")
        self.commit()
        fork = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/epic/train", "HEAD")
        command(self.repo, "git", "checkout", "-q", "--detach", common_ancestor)
        self.write("cas-cli/tests/sample.rs", '// dependency fixture: vite ^9.99.0\n')
        self.commit()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/main", "HEAD")
        command(self.repo, "git", "checkout", "-qb", "factory/lane", "origin/epic/train")
        self.assertEqual(self.install_hooks().returncode, 0)
        self.write("lane.txt", "branch change without scripts\n")
        self.commit()
        # cas-3b04: the epic moves after the worker fork, touching a script the
        # worker did not change. A two-tree diff would select its script suite.
        command(self.repo, "git", "checkout", "-qb", "epic/train", fork)
        self.write("scripts/example.py", "# later epic-only script change\n")
        self.commit()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/epic/train", "HEAD")
        command(self.repo, "git", "checkout", "-q", "factory/lane")
        root = self.repo / ".cas"
        root.mkdir()
        with sqlite3.connect(root / "cas.db") as db:
            db.execute("CREATE TABLE tasks (status TEXT, deliverables TEXT)")
            db.execute("INSERT INTO tasks VALUES (?, ?)", ("in_progress", json.dumps({
                "work_target": {"target_branch": "epic/train"},
                "factory_branch_start": {"branch": "factory/lane"},
            })))
        shared_scratch = Path(self.scratch.name) / "shared-scratch"
        shared_scratch.mkdir()
        pushed = self.push(CAS_WORKER_SANDBOX="shadow",
                           CAS_RELEASE_SCRATCH_EXTRA_BASES=str(shared_scratch / "base"))
        self.assertEqual(pushed.returncode, 0, pushed.stderr)
        self.assertEqual(list(shared_scratch.iterdir()), [])
        ran = self.repo / ".git/script-suite-ran"
        self.assertFalse(ran.exists(), pushed.stderr)
        _, path = self.receipt()
        # pin: receipts name the actual comparison commit, while the hook log names its target ref.
        self.assertIn(f"base={fork} ", path.read_text())
        # Final-tree assembly still compares with main: this tree reverts the
        # dependency fixture main moved on, which the lane-range base never sees.
        assembled = self.fast_from("origin/main")
        self.assertNotEqual(assembled.returncode, 0, assembled.stdout)
        self.assertIn("FAIL version-literals", assembled.stdout)
        self.write("scripts/example.py", "# this branch now changes the script\n")
        self.commit()
        pushed = self.push()
        self.assertEqual(pushed.returncode, 0, pushed.stderr)
        self.assertTrue(ran.exists(), pushed.stderr)

    def test_checkpoint_scope_repair_preserves_target_tests_cas_3c12(self):
        remote = Path(self.scratch.name) / "remote.git"
        self.assertEqual(command(self.repo, "git", "init", "-q", "--bare", str(remote)).returncode, 0)
        self.assertEqual(command(self.repo, "git", "remote", "add", "origin", str(remote)).returncode, 0)
        self.write("scripts/check-test-shape.py", (ROOT / "scripts/check-test-shape.py").read_text())
        path = "cas-cli/src/scope_tests.rs"
        original = '#[test] fn legacy() { assert!(error.contains("please try again later")); }\n'
        self.write(path, original)
        self.write("assigned.txt", "obsolete assigned content\n")
        self.commit()
        target = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.assertEqual(command(self.repo, "git", "checkout", "-qb", "factory/lane").returncode, 0)
        self.write(path, '#[test] fn legacy() { assert!(result.is_err()); }\n')
        self.commit()
        checkpoint = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        # Seed the returned checkpoint before installing the real push hook.
        self.assertEqual(self.push().returncode, 0)
        hook = self.repo / ".git/hooks/pre-push"
        hook.write_text('#!/bin/sh\nexec bash scripts/fast-rows-pre-push.sh "$@"\n')
        hook.chmod(0o755)
        root = self.repo / ".cas"
        root.mkdir()
        with (self.repo / ".git/info/exclude").open("a") as exclude:
            exclude.write("\n/.cas/\n")
        self.write(path, original)
        (self.repo / "assigned.txt").unlink()
        self.commit()
        repair = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.assertEqual(command(self.repo, "git", "diff", "--name-only", target, repair).stdout.splitlines(),
                         ["assigned.txt"])
        self.assertEqual(command(self.repo, "git", "merge-base", "--is-ancestor", checkpoint, repair).returncode, 0)
        with sqlite3.connect(root / "cas.db") as db:
            db.execute("CREATE TABLE tasks (status TEXT, deliverables TEXT)")
            for branch, start, expected in [("factory/other", target, 1),
                                            ("factory/lane", repair, 1),
                                            ("factory/lane", target, 0)]:
                with self.subTest(branch=branch, start=start):
                    db.execute("DELETE FROM tasks")
                    db.execute("INSERT INTO tasks VALUES (?, ?)", ("in_progress", json.dumps({
                        "work_target": {"target_branch": "target"},
                        "factory_branch_start": {"branch": branch, "base_sha": start},
                    })))
                    db.commit()
                    pushed = self.push(CAS_BIN="/nonexistent/cas")
                    self.assertEqual(pushed.returncode, expected, pushed.stdout + pushed.stderr)
                    if expected:
                        self.assertIn("TEST_ASSERTION_PROSE", pushed.stderr)
                    published = command(self.repo, "git", "ls-remote", "origin", "refs/heads/factory/lane")
                    self.assertEqual(published.stdout.split()[0], checkpoint if expected else repair)
        # Only byte-identical restoration is exempt: newly introduced prose in
        # that very file still refuses, and the accepted remote tip stays put.
        self.write(path, original + '#[test] fn introduced() { assert!(error.contains("please contact support")); }\n')
        self.commit()
        refused = self.push(CAS_BIN="/nonexistent/cas")
        self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
        self.assertIn("TEST_ASSERTION_PROSE", refused.stderr)
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin", "refs/heads/factory/lane").stdout.split()[0], repair)
        self.assertEqual(command(self.repo, "git", "status", "--porcelain").stdout, "")
        self.assertFalse((self.repo / "cargo-called").exists())

    def test_epic_push_refuses_stale_hub_web_dist_cas_1efb(self):
        remote = Path(self.scratch.name) / "remote.git"
        command(self.repo, "git", "init", "-q", "--bare", str(remote))
        command(self.repo, "git", "remote", "add", "origin", str(remote))
        self.copy_hook_installer()
        self.write("hub-web/package.json", '{"name":"fixture","private":true}\n')
        self.write("hub-web/package-lock.json", '{}\n')
        self.write("hub-web/dist/app.js", "signup\n")
        self.write("npm-fixture", f'#!/bin/sh\nprintf "%s\\n" "$*" >> {self.repo}/.git/npm-calls\ncase "$1" in\n'
                   'ci) exit 0;;\nrun) cp src/signup.ts dist/app.js;;\n*) exit 1;;\nesac\n')
        (self.repo / "npm-fixture").chmod(0o755)
        self.commit()
        branch = "refs/heads/epic/release-train-fixture"
        pushed = command(self.repo, "git", "push", "origin", "HEAD:" + branch)
        self.assertEqual(pushed.returncode, 0, pushed.stderr)
        baseline = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.assertEqual(self.install_hooks().returncode, 0)
        # The engine integrates a proven lane; its new merge tip needs no
        # second copy of the lane's fast checks.
        command(self.repo, "git", "checkout", "-qb", "factory/proven")
        self.write("lane.txt", "proven delivery\n")
        self.commit()
        self.base = baseline
        self.assertEqual(self.fast().returncode, 0)
        command(self.repo, "git", "checkout", "-q", "target")
        merged = command(self.repo, "git", "merge", "--no-ff", "factory/proven", "-m", "integration")
        self.assertEqual(merged.returncode, 0, merged.stderr)
        integration = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        env = dict(os.environ, CARGO=str(self.repo / "cargo-tripwire"),
                   NPM=str(self.repo / "npm-fixture"),
                   CAS_PROVEN_MERGE_HEAD=integration, CAS_PROVEN_MERGE_BASE=baseline)
        started = time.monotonic()
        pushed = command(self.repo, "git", "push", "origin", "HEAD:" + branch, env=env)
        elapsed = time.monotonic() - started
        self.assertEqual(pushed.returncode, 0, pushed.stderr)
        self.assertFalse((self.repo / f".git/cas/fast-rows/{integration}.pass").exists())
        self.assertLess(elapsed, 1.0)
        print(f"integration_push_seconds={elapsed:.3f}")

        # Even inherited engine markers cannot authorize new authored content.
        draft = "docs/release-notes/2099-01-01-v9.99.8-slack.md"
        self.write(draft, "# Invalid release draft\n")
        self.commit()
        refused = command(self.repo, "git", "push", "origin", "HEAD:" + branch, env=env)
        self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
        self.assertIn("FAIL release-notes-draft", refused.stderr)  # machine row identifier
        (self.repo / draft).unlink()
        # cas-5a04: an unchanged-version source change commits no generated
        # dist, exactly as the merge queue's dist policy allows, and the
        # push leaves the checkout clean.
        validator = self.repo / ".git/receipt-validator"
        validator.write_text('#!/bin/sh\ncase "$*" in\n'
                             "'qa journeys --help') echo --base;;\n"
                             "'qa journeys --check'*) exit 0;;\n*) exit 1;;\nesac\n")
        validator.chmod(0o755)
        env = dict(env, CAS_BIN=str(validator))
        self.write("hub-web/src/signup.ts", "changed signup\n")
        self.commit()
        source_only = command(self.repo, "git", "push", "origin", "HEAD:" + branch, env=env)
        self.assertEqual(source_only.returncode, 0, source_only.stdout + source_only.stderr)
        self.assertEqual(command(self.repo, "git", "status", "--porcelain").stdout, "")
        published = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        # A dist change still needs committed output to match a fresh build.
        self.write("hub-web/dist/app.js", "hand-edited bundle\n")
        self.commit()
        refused = command(self.repo, "git", "push", "origin", "HEAD:" + branch, env=env)
        self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
        self.assertIn("FAIL hub-web-dist-drift", refused.stderr)  # machine row identifier
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin", branch).stdout.split()[0], published)
        self.assertFalse((self.repo / "cargo-called").exists())
        # The comparison built a disposable checkout of the pushed tip, so
        # this checkout keeps its committed bytes and stays clean.
        committed = command(self.repo, "git", "show", "HEAD:hub-web/dist/app.js").stdout
        self.assertEqual((self.repo / "hub-web/dist/app.js").read_text(), committed)
        self.assertEqual(command(self.repo, "git", "status", "--porcelain").stdout, "")
        # Prepare matching output explicitly, then replay the same pre-push
        # payload twice, as after a transport failure.
        self.write("hub-web/dist/app.js", (self.repo / "hub-web/src/signup.ts").read_text())
        self.commit()
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        update = f"refs/heads/target {head} {branch} {published}\n"
        hook = ("bash", "scripts/fast-rows-pre-push.sh", "origin", str(remote))
        first = command(self.repo, *hook, input=update, env=env)
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        npm_calls = (self.repo / ".git/npm-calls").read_bytes()
        receipts = [self.repo / f".git/cas/fast-rows/{head}{suffix}" for suffix in (".pass", ".web.pass")]
        modified = [path.stat().st_mtime_ns for path in receipts]
        retry = command(self.repo, *hook, input=update, env=env)
        self.assertEqual(retry.returncode, 0, retry.stdout + retry.stderr)
        self.assertEqual((self.repo / ".git/npm-calls").read_bytes(), npm_calls)
        self.assertEqual([path.stat().st_mtime_ns for path in receipts], modified)

    def test_lane_repush_after_a_train_merge_excludes_the_trains_dist_change_cas_10de(self):
        # GH #2285: a lane pushes source-only Commander work, merges a train
        # whose release prep rebuilt hub-web/dist, then pushes again. Only the
        # lane's own range decides whether committed dist must match a build.
        remote = Path(self.scratch.name) / "remote.git"
        command(self.repo, "git", "init", "-q", "--bare", str(remote))
        command(self.repo, "git", "remote", "add", "origin", str(remote))
        hook = self.repo / ".git/hooks/pre-push"
        hook.write_text('#!/bin/sh\nexec bash scripts/fast-rows-pre-push.sh "$@"\n')
        hook.chmod(0o755)
        self.write("hub-web/package.json", '{"name":"fixture","private":true}\n')
        self.write("hub-web/package-lock.json", '{}\n')
        self.write("hub-web/dist/app.js", "signup\n")
        self.commit()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/epic/train", "HEAD")
        command(self.repo, "git", "checkout", "-qb", "factory/lane")
        root = self.repo / ".cas"
        root.mkdir()
        with (self.repo / ".git/info/exclude").open("a") as exclude:
            exclude.write("\n/.cas/\n")
        task = {"work_target": {"target_branch": "epic/train"},
                "factory_branch_start": {"branch": "factory/lane"}}
        with sqlite3.connect(root / "cas.db") as db:
            db.execute("CREATE TABLE tasks (status TEXT, deliverables TEXT)")
            db.execute("INSERT INTO tasks VALUES (?, ?)", ("in_progress", json.dumps(task)))
        validator = self.repo / ".git/receipt-validator"
        validator.write_text('#!/bin/sh\ncase "$*" in\n'
                             "'qa journeys --help') echo --base;;\n"
                             "'qa journeys --check'*) exit 0;;\n*) exit 1;;\nesac\n")
        validator.chmod(0o755)
        # Any build attempt is recorded and fails: none is owed here.
        npm = self.repo / ".git/npm-fixture"
        npm.write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >> {self.repo}/.git/npm-calls\nexit 1\n')
        npm.chmod(0o755)
        env = {"CAS_BIN": str(validator), "NPM": str(npm)}
        self.write("hub-web/src/signup.ts", "lane signup\n")
        self.commit()
        first = self.push(**env)
        self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
        published = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        command(self.repo, "git", "checkout", "-qb", "epic/train", "origin/epic/train")
        for manifest in [self.repo / "cas-cli/Cargo.toml", *self.repo.glob("crates/*/Cargo.toml")]:
            manifest.write_text(manifest.read_text().replace('version = "9.99.7"', 'version = "9.99.8"'))
        changelog = self.repo / "CHANGELOG.md"
        changelog.write_text(changelog.read_text().replace(
            "## [9.99.7]", "## [9.99.8] - 2026-10-01\n\n- Fixture release sync.\n\n## [9.99.7]"))
        self.write("hub-web/dist/app.js", "release prep rebuilt\n")
        self.commit()
        target = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/epic/train", "HEAD")
        command(self.repo, "git", "update-ref", "refs/remotes/origin/main", "HEAD")
        command(self.repo, "git", "checkout", "-q", "factory/lane")
        merged = command(self.repo, "git", "merge", "-q", "--no-ff", "epic/train", "-m", "merge train")
        self.assertEqual(merged.returncode, 0, merged.stderr)
        npm_calls = self.repo / ".git/npm-calls"
        with sqlite3.connect(root / "cas.db") as db:
            db.execute("UPDATE tasks SET status = 'awaiting_merge'")
        again = self.push(**env)
        self.assertEqual(again.returncode, 0, again.stdout + again.stderr)
        self.assertFalse(npm_calls.exists(), "a source-only lane owes no dist build")
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.assertIn(f"base={target}", (self.repo / f".git/cas/fast-rows/{head}.pass").read_text().split())
        branch = "refs/heads/factory/lane"
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin", branch).stdout.split()[0], head)

        competing_task = dict(task, work_target={"target_branch": "main"})
        for case, tasks in (("unowned", [("closed", task)]),
                            ("ambiguous", [("awaiting_merge", task), ("in_progress", competing_task)])):
            with self.subTest(case=case), sqlite3.connect(root / "cas.db") as db:
                db.execute("DELETE FROM tasks")
                db.executemany("INSERT INTO tasks VALUES (?, ?)", [(state, json.dumps(data)) for state, data in tasks])
                db.commit()
                refused = command(self.repo, "bash", "scripts/fast-rows-pre-push.sh", "origin", str(remote),
                                  input=f"{branch} {head} {branch} {published}\n",
                                  env=dict(os.environ, CAS_ROOT=str(root), **env))
                self.assertNotEqual(refused.returncode, 0, refused.stderr)
                self.assertIn("FAIL hub-web-dist-drift", refused.stderr)

        with sqlite3.connect(root / "cas.db") as db:
            db.execute("DELETE FROM tasks WHERE status != 'awaiting_merge'")
        self.write("hub-web/dist/app.js", "lane edited the bundle\n")
        self.commit()
        refused = self.push(**env)
        self.assertNotEqual(refused.returncode, 0, refused.stderr)
        self.assertIn("LANE_COMMANDER_OUTPUT", refused.stderr)
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin", branch).stdout.split()[0], head)

    def test_lane_never_carries_commander_output_and_its_target_merge_stays_clean_cas_e621(self):
        # A lane that built and committed hub-web/dist owes a rebuild after
        # every merge of a target that moved it. A lane that delivers source
        # only does not, and merging a target whose dist moved is not the
        # lane's change.
        remote = Path(self.scratch.name) / "remote.git"
        command(self.repo, "git", "init", "-q", "--bare", str(remote))
        command(self.repo, "git", "remote", "add", "origin", str(remote))
        hook = self.repo / ".git/hooks/pre-push"
        hook.write_text('#!/bin/sh\nexec bash scripts/fast-rows-pre-push.sh "$@"\n')
        hook.chmod(0o755)
        self.write("hub-web/package.json", '{"name":"fixture","private":true}\n')
        self.write("hub-web/package-lock.json", '{}\n')
        self.write("hub-web/dist/app.js", "signup\n")
        self.commit()
        fork = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/main", "HEAD")
        validator = self.repo / ".git/receipt-validator"
        validator.write_text('#!/bin/sh\ncase "$*" in\n'
                             "'qa journeys --help') echo --base;;\n"
                             "'qa journeys --check'*) exit 0;;\n*) exit 1;;\nesac\n")
        validator.chmod(0o755)
        npm = self.repo / ".git/npm-fixture"
        npm.write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >> {self.repo}/.git/npm-calls\nexit 1\n')
        npm.chmod(0o755)
        env = {"CAS_BIN": str(validator), "NPM": str(npm)}
        branch = "refs/heads/factory/lane"
        command(self.repo, "git", "checkout", "-qb", "factory/lane")
        root = self.repo / ".cas"
        root.mkdir()
        with (self.repo / ".git/info/exclude").open("a") as exclude:
            exclude.write("\n/.cas/\n")
        task = {"work_target": {"target_branch": "main"}, "factory_branch_start": {"branch": "factory/lane"}}
        with sqlite3.connect(root / "cas.db") as db:
            db.execute("CREATE TABLE tasks (status TEXT, deliverables TEXT)")
            db.execute("INSERT INTO tasks VALUES (?, ?)", ("in_progress", json.dumps(task)))
        self.write("hub-web/src/signup.ts", "lane signup\n")
        self.write("hub-web/dist/app.js", "lane built bundle\n")
        self.commit()
        refused = self.push(**env)
        self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
        self.assertIn("LANE_COMMANDER_OUTPUT", refused.stderr)
        self.assertIn("hub-web/dist/app.js", refused.stderr)
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin", branch).stdout, "")
        # The printed fix leaves source only, and the push then owes no build.
        restore = command(self.repo, "git", "restore", f"--source={fork}", "--staged", "--worktree", "--", "hub-web/dist")
        self.assertEqual(restore.returncode, 0, restore.stderr)
        command(self.repo, "git", "commit", "-qm", "drop generated hub-web/dist")
        pushed = self.push(**env)
        self.assertEqual(pushed.returncode, 0, pushed.stdout + pushed.stderr)
        self.assertFalse((self.repo / ".git/npm-calls").exists(), "a source-only lane owes no dist build")
        # The target moves its dist and the lane merges it: still the target's change.
        command(self.repo, "git", "checkout", "-qb", "train", fork)
        self.write("hub-web/src/other.ts", "another delivery\n")
        self.write("hub-web/dist/app.js", "target regenerated bundle\n")
        self.commit()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/main", "HEAD")
        command(self.repo, "git", "checkout", "-q", "factory/lane")
        merged = command(self.repo, "git", "merge", "-q", "--no-ff", "train", "-m", "merge target")
        self.assertEqual(merged.returncode, 0, merged.stderr)
        again = self.push(**env)
        self.assertEqual(again.returncode, 0, again.stdout + again.stderr)
        self.assertFalse((self.repo / ".git/npm-calls").exists(), "a target merge owes no rebuild")
        self.assertEqual(command(self.repo, "git", "show", "HEAD:hub-web/dist/app.js").stdout,
                         command(self.repo, "git", "show", "train:hub-web/dist/app.js").stdout)

    def test_only_exact_landing_candidate_skips_lane_checks_cas_c5a4(self):
        source, head, env, receipts = self.non_head_push_fixture(web_change=True)
        command(self.repo, "git", "update-ref", "refs/remotes/origin/main", self.base, check=True)
        npm = self.repo / ".git/npm-fixture"
        npm.write_text('#!/bin/sh\ntouch "$0.called"\nexit 1\n')
        npm.chmod(0o755)
        env["NPM"] = str(npm)
        for branch in ("lane", f"candidate/lane/{head}", "candidate/lane", f"candidate/a/b/{source}"):
            with self.subTest(branch=branch):
                refused = command(self.repo, "git", "push", "origin", f"{source}:refs/heads/factory/{branch}", env=env)
                self.assertNotEqual(refused.returncode, 0, refused.stderr)
                self.assertIn("LANE_COMMANDER_OUTPUT", refused.stderr)

        ref = f"refs/heads/factory/candidate/lane/{source}"
        pushed = command(self.repo, "git", "push", "origin", f"{source}:{ref}", env=env)
        self.assertEqual(pushed.returncode, 0, pushed.stderr)
        self.assertFalse(npm.with_suffix(".called").exists())
        self.assertFalse(list(receipts.iterdir()), "candidate publication must not run local fast rows")

    def non_head_push_fixture(self, web_change=False):
        remote = Path(self.scratch.name) / "remote.git"
        self.assertEqual(command(self.repo, "git", "init", "-q", "--bare", str(remote)).returncode, 0)
        self.assertEqual(command(self.repo, "git", "remote", "add", "origin", str(remote)).returncode, 0)
        hook = self.repo / ".git/hooks/pre-push"
        hook.write_text('#!/bin/sh\nexec bash scripts/fast-rows-pre-push.sh "$@"\n')
        hook.chmod(0o755)
        if web_change:
            self.write("hub-web/dist/app.js", "new committed output\n")
        else:
            self.write("delivery.txt", "previous checked commit\n")
        self.commit()
        source = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("later.txt", "the checkout has moved on\n")
        self.commit()
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        env = {key: value for key, value in os.environ.items() if not key.startswith(("CAS_", "GIT_"))}
        env.update(ZERO_BASE_REF=self.base, CAS_BIN="/nonexistent/fixture-cas",
                   CARGO=str(self.repo / "cargo-tripwire"))
        receipts = self.repo / ".git/cas/fast-rows"
        receipts.mkdir(parents=True)
        return source, head, env, receipts

    def test_non_head_push_requires_matching_pass_receipt_cas_a267(self):
        source, head, env, receipts = self.non_head_push_fixture()
        receipt = receipts / f"{source}.pass"
        ref = "refs/heads/epic/cut-marker"
        cases = (
            ("absent", None, False),
            ("failed", f"fast-rows: FAIL {source} base={self.base} version=9.99.7\n", False),
            ("wrong-sha", f"fast-rows: PASS {head} base={self.base} version=9.99.7\n", False),
            ("wrong-base", f"fast-rows: PASS {source} base={head} version=9.99.7\n", False),
            ("matching", f"fast-rows: PASS {source} base={self.base} version=9.99.7\n", True),
        )
        for name, content, allowed in cases:
            with self.subTest(receipt=name):
                if content is not None:
                    receipt.write_text(content)
                pushed = command(self.repo, "git", "push", "origin", f"{source}:{ref}", env=env)
                self.assertEqual(pushed.returncode == 0, allowed, pushed.stdout + pushed.stderr)
                published = command(self.repo, "git", "ls-remote", "origin", ref).stdout.split()
                self.assertEqual(published, [source, ref] if allowed else [])
                self.assertEqual(command(self.repo, "git", "rev-parse", "HEAD").stdout.strip(), head)
        self.assertFalse((self.repo / "cargo-called").exists())
        self.assertFalse(list(receipts.glob("*.logs.*")), "receipt replay must not run rows on another HEAD")

    def test_non_head_push_preserves_web_receipt_range_cas_a267(self):
        source, head, env, receipts = self.non_head_push_fixture(web_change=True)
        (receipts / f"{source}.pass").write_text(
            f"fast-rows: PASS {source} base={self.base} version=9.99.7\n")
        web = receipts / f"{source}.web.pass"
        ref = "refs/heads/epic/cut-marker"
        for name, base, allowed in (("absent", None, False), ("wrong-base", head, False),
                                    ("matching", self.base, True)):
            with self.subTest(web_receipt=name):
                if base is not None:
                    web.write_text(f"hub-web-dist-drift: PASS {source} base={base}\n")
                pushed = command(self.repo, "git", "push", "origin", f"{source}:{ref}", env=env)
                self.assertEqual(pushed.returncode == 0, allowed, pushed.stdout + pushed.stderr)
                published = command(self.repo, "git", "ls-remote", "origin", ref).stdout.split()
                self.assertEqual(published, [source, ref] if allowed else [])
        self.assertEqual(command(self.repo, "git", "rev-parse", "HEAD").stdout.strip(), head)
        self.assertFalse(list(receipts.glob("*.logs.*")), "missing proof must not build a different checkout")

    def test_new_epic_at_verified_origin_main_publishes_dirty_and_refuses_unproven_cas_0d51(self):
        source, head, env, receipts = self.non_head_push_fixture()
        command(self.repo, "git", "update-ref", "refs/remotes/origin/main", self.base, check=True)
        # Leave tracked and untracked edits in the unrelated HEAD checkout.
        tracked = self.repo / "later.txt"
        untracked = self.repo / "dirty-notes.txt"
        tracked.write_text("dirty tracked edit\n")
        untracked.write_text("untracked wip\n")
        tracked_before = tracked.read_bytes()
        untracked_before = untracked.read_bytes()

        # Positive case: brand-new epic ref exactly at verified origin/main succeeds.
        ref = "refs/heads/epic/fresh-origin-main"
        pushed = command(self.repo, "git", "push", "origin", f"{self.base}:{ref}", env=env)
        self.assertEqual(pushed.returncode, 0, pushed.stdout + pushed.stderr)
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin", ref).stdout.split(), [self.base, ref])
        self.assertEqual(tracked.read_bytes(), tracked_before)
        self.assertEqual(untracked.read_bytes(), untracked_before)
        self.assertFalse((self.repo / "cargo-called").exists())

        # Negative controls: unproven content, unpushed local main, existing epic update,
        # and factory/* refs all stay gated [H-38].
        command(self.repo, "git", "branch", "-f", "main", source, check=True)
        local_main_env = dict(env, ZERO_BASE_REF="main")
        for name, push_spec, target_ref, push_env in (
            ("unproven-commit", f"{source}:refs/heads/epic/unproven", "refs/heads/epic/unproven", env),
            ("unpushed-local-main", f"{source}:refs/heads/epic/local-main", "refs/heads/epic/local-main", local_main_env),
            ("factory-at-origin-main", f"{self.base}:refs/heads/factory/lane-at-main", "refs/heads/factory/lane-at-main", env),
        ):
            with self.subTest(case=name):
                refused = command(self.repo, "git", "push", "origin", push_spec, env=push_env)
                self.assertNotEqual(refused.returncode, 0, refused.stdout + refused.stderr)
                self.assertIn("[H-38]", refused.stderr)
                self.assertEqual(command(self.repo, "git", "ls-remote", "origin", target_ref).stdout, "")

        # Updating an existing remote epic ref (remote_sha != zero) to origin/main is not exempted.
        existing_ref = "refs/heads/epic/existing"
        command(self.repo, "git", "push", "--no-verify", "origin", f"{source}:{existing_ref}", check=True)
        refused_update = command(self.repo, "git", "push", "--force", "origin", f"{self.base}:{existing_ref}", env=env)
        self.assertNotEqual(refused_update.returncode, 0, refused_update.stdout + refused_update.stderr)
        self.assertIn("[H-38]", refused_update.stderr)
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin", existing_ref).stdout.split(), [source, existing_ref])
        self.assertEqual(tracked.read_bytes(), tracked_before)
        self.assertEqual(untracked.read_bytes(), untracked_before)
        self.assertFalse((self.repo / "cargo-called").exists())

    def test_pre_push_refuses_a_failing_factory_tip_and_logs_an_override_cas_043b(self):
        remote = Path(self.scratch.name) / "remote.git"
        command(self.repo, "git", "init", "-q", "--bare", str(remote))
        command(self.repo, "git", "remote", "add", "origin", str(remote))
        self.copy_hook_installer()
        self.commit()
        # A renamed checkout may still point at a deleted hooks directory.
        command(self.repo, "git", "config", "core.hooksPath", str(self.repo / "deleted/hooks"))
        command(self.repo, "git", "config", "extensions.worktreeConfig", "true")
        worker = Path(self.scratch.name) / "worker"
        self.assertEqual(command(self.repo, "git", "worktree", "add", "-q", "-b", "factory/w", str(worker)).returncode, 0)
        command(worker, "git", "config", "--worktree", "core.hooksPath", "private-worker-hooks")
        private_config = self.repo / ".git/worktrees/worker/config.worktree"
        private_before = private_config.read_bytes()
        shared_before = (self.repo / ".git/config").read_bytes()
        installed = self.install_hooks()
        self.assertEqual(installed.returncode, 0, installed.stderr)
        self.assertEqual(private_config.read_bytes(), private_before)
        # cas-31d0: the main checkout's .githooks is scoped by an include in the
        # shared config, which wins over the stale shared value; the worker
        # keeps its own override.
        self.assertNotEqual((self.repo / ".git/config").read_bytes(), shared_before)
        self.assertEqual(command(self.repo, "git", "config", "core.hooksPath").stdout.strip(), ".githooks")
        self.assertEqual(command(worker, "git", "config", "core.hooksPath").stdout.strip(), "private-worker-hooks")
        config = (self.repo / ".git/config").read_bytes()
        self.assertEqual(self.install_hooks().returncode, 0)
        self.assertEqual((self.repo / ".git/config").read_bytes(), config)
        self.write("cas-cli/tests/sample.rs", "// fixed in 9.99.8\n" * 40)
        self.write("cas-cli/Makefile", "test-ci-tiers:\n\tcd .. && python3 scripts/test-example.py\n")
        self.write("scripts/test-example.py", "raise SystemExit('fixture diagnostic: prebuild poll expired')\n")
        self.commit()
        base = "origin/epic/release-train-with-a-long-name"
        command(self.repo, "git", "update-ref", "refs/remotes/" + base, self.base)
        refused = self.push(ZERO_BASE_REF=base)
        self.assertNotEqual(refused.returncode, 0, refused.stderr)
        # The comparison base may resolve to a SHA; refusal must preserve
        # the offending source location and the detailed row evidence.
        self.assertIn("cas-cli/tests/sample.rs:40:", refused.stderr)
        self.assertLessEqual(len(re.findall(r"^  \| cas-cli/tests/sample.rs:\d+:", refused.stderr, re.M)), 20)
        # The real hook must keep the detailed child output after the gate's
        # scratch guardian has exited, and tell the worker where it is.
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        [logs] = (self.repo / ".git/cas/fast-rows").glob(f"{head}.logs.*")
        self.assertIn(str(logs), refused.stderr)
        # cas-3833: the refusal line itself, which is all a worker sees when
        # the push output is tailed, names the failing row and the log path.
        self.assertTrue(
            any("ci-script-tests-changed" in line and str(logs) in line for line in refused.stderr.splitlines()),
            refused.stderr,
        )
        row_log = logs / "ci-script-tests-changed.log"
        original_log = row_log.read_text()
        self.assertIn("fixture diagnostic: prebuild poll expired", original_log)
        # pin: FAIL plus the row id is the gate's public diagnostic protocol.
        self.assertIn("FAIL ci-script-tests-changed", (logs / "gate.log").read_text())
        self.assertIn("ci-script-tests-changed", (logs / "timing.tsv").read_text())
        self.assertEqual(command(self.repo, "git", "ls-remote", "origin").stdout, "")

        self.write("fixture-cas", '#!/bin/sh\nprintf "%s\\n" "$@" > "' + str(self.repo / "gate-argv") + '"\n')
        (self.repo / "fixture-cas").chmod(0o755)
        override_reason = "hotfix for the queue"
        skipped = self.push(CAS_SKIP_FAST_ROWS=override_reason, CAS_BIN=str(self.repo / "fixture-cas"))
        self.assertEqual(skipped.returncode, 0, skipped.stderr)
        recorded = (self.repo / "gate-argv").read_text().splitlines()
        self.assertEqual(recorded[:3], ["gates", "record-override", "H-38"])
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        log = (self.repo / ".git/cas/fast-rows/overrides.log").read_text()
        [entry] = log.splitlines()
        _, logged_tip, logged_ref, detail = entry.split(maxsplit=3)
        self.assertEqual((logged_tip, logged_ref), (head, "factory/lane"))
        self.assertIn(override_reason, detail)
        remote_tip, remote_ref = command(self.repo, "git", "ls-remote", "origin", "refs/heads/factory/lane").stdout.split()
        self.assertEqual((remote_tip, remote_ref), (head, "refs/heads/" + logged_ref))

        # A same-tip PASS receipt makes the next push free: no rows run.
        self.write("scripts/test-example.py", "print('example ok')\n")
        self.write("cas-cli/tests/sample.rs", "#[test]\nfn sample() {}\n")
        self.commit()
        self.assertEqual(self.fast().returncode, 0)
        repeat = self.push()
        self.assertEqual(repeat.returncode, 0, repeat.stderr)

        # cas-eac2: lane CI no longer repeats these rows, so a missing tool
        # fails the push loudly instead of passing it.
        self.write("docs/note.md", "# Note\n")
        self.commit()
        missing = self.push(MARKDOWNLINT_CLI2=str(self.repo / "missing-markdownlint"))
        self.assertNotEqual(missing.returncode, 0, missing.stderr)
        head = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        [later] = (self.repo / ".git/cas/fast-rows").glob(f"{head}.logs.*")
        self.assertIn(str(later), missing.stderr)
        self.assertNotEqual(later, logs)
        # pin: retaining evidence means its bytes survive later attempts unchanged.
        self.assertEqual(row_log.read_text(), original_log, "later pushes retain the original failure")

    def test_hook_installer_scopes_main_without_worktree_config_cas_31d0(self):
        # Cassy never enables extensions.worktreeConfig (go-git rejects it). The
        # installer scopes .githooks to the main checkout with an include whose
        # gitdir condition escapes glob characters in the path.
        self.copy_hook_installer()
        self.commit()
        odd = Path(self.scratch.name) / "a[b]*?" / "repo"
        cloned = command(self.repo, "git", "clone", "-q", str(self.repo), str(odd))
        self.assertEqual(cloned.returncode, 0, cloned.stderr)
        worker = Path(self.scratch.name) / "worker"
        self.assertEqual(command(odd, "git", "worktree", "add", "-q", "-b", "factory/w", str(worker)).returncode, 0)
        env = {key: value for key, value in os.environ.items() if not key.startswith(("CAS_", "GIT_"))}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        for _ in range(2):
            installed = command(odd, "bash", "scripts/install-git-hooks.sh", env=env)
            self.assertEqual(installed.returncode, 0, installed.stderr)
        self.assertEqual(command(odd, "git", "config", "core.hooksPath").stdout.strip(), ".githooks")
        self.assertEqual(command(worker, "git", "config", "core.hooksPath").stdout.strip(), "")
        config = (odd / ".git/config").read_text()
        self.assertNotIn("worktreeconfig", config.lower())
        self.assertEqual(config.count("main-hooks.config"), 1, config)
        # An owner's main-hooks.config is never written over.
        owner = odd / ".git/main-hooks.config"
        owner.write_text("[core]\n\thooksPath = /owner/hooks\n")
        before = owner.read_bytes()
        refused = command(odd, "bash", "scripts/install-git-hooks.sh", env=env)
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.assertEqual(owner.read_bytes(), before)

    def test_hook_installer_preserves_existing_authority_and_refuses_workers_cas_edb0(self):
        self.copy_hook_installer()
        self.commit()
        self.write("custom/pre-push", "#!/bin/sh\nexit 42\n")
        (self.repo / "custom/pre-push").chmod(0o755)
        hook_before = (self.repo / "custom/pre-push").read_bytes()
        command(self.repo, "git", "config", "core.hooksPath", "custom")
        config = (self.repo / ".git/config").read_bytes()
        for identity, cause in (({}, "existing hook authority"), ({"CAS_AGENT_NAME": "worker"}, "factory invocation")):
            refused = self.install_hooks(**identity)
            self.assertNotEqual(refused.returncode, 0, refused.stdout)
            self.assertIn(cause, refused.stderr)
            self.assertEqual((self.repo / ".git/config").read_bytes(), config)
        self.assertEqual((self.repo / "custom/pre-push").read_bytes(), hook_before)
        # A linked worktree is refused even without factory environment markers.
        worker = Path(self.scratch.name) / "worker"
        added = command(self.repo, "git", "worktree", "add", "-q", "-b", "factory/w", str(worker))
        self.assertEqual(added.returncode, 0, added.stderr)
        for source in ("scripts", ".githooks"):
            shutil.copytree(self.repo / source, worker / source, dirs_exist_ok=True)
        refused = command(worker, "bash", "scripts/install-git-hooks.sh",
                          env={key: value for key, value in os.environ.items()
                               if not key.startswith(("CAS_", "GIT_"))})
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.assertEqual((self.repo / ".git/config").read_bytes(), config)

    def test_builtin_agent_projection_drift_is_refused_cas_7bce(self):
        body = "Verify the task.\n"
        frontmatter = "---\nname: task-verifier\ndescription: Internal.\n---\n"
        self.write("cas-cli/src/builtins/agents/task-verifier.body.md", body)
        self.write(".claude/agents/task-verifier.md", frontmatter + body)
        self.commit()
        self.base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.refused_at_park("builtin-projections-src",
                             {"cas-cli/src/builtins/agents/task-verifier.body.md": "Verify the task twice.\n"},
                             "builtin-projections-src")
        command(self.repo, "git", "reset", "-q", "--hard", self.base)
        self.write("cas-cli/src/builtins/agents/task-verifier.body.md", "Verify the task twice.\n")
        self.write(".claude/agents/task-verifier.md", frontmatter + "Verify the task twice.\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS builtin-projections-src", result.stdout)

        # Pure projections are deliberately absent from a fresh clone after
        # untracking. Their ignored runtime copies are not release authority.
        command(self.repo, "git", "rm", "-q", ".claude/agents/task-verifier.md")
        self.write(".gitignore", "/.claude/agents/task-verifier.md\n")
        self.commit()
        untracked = self.fast()
        self.assertEqual(untracked.returncode, 0, untracked.stdout + untracked.stderr)

    def test_posted_release_drafts_skip_lint_but_unposted_drafts_do_not(self):
        path = "docs/release-notes/2026-10-14-v9.99.8-slack.md"
        # A real draft receives invalid Slack markup; only its posting status
        # should change admission, independent of its vocabulary.
        draft = (ROOT / "docs/release-notes/2026-10-13-v3.50.1-slack.md").read_text().partition(
            "\n## POSTED\n")[0]
        draft = re.sub(r"(```(?:text)?\n[^\n]*\n)([^\n]*)", r"\1**\2**", draft, count=1)
        receipt = "message_id=1790000000.000001"
        permalink = "<https://example.slack.com/archives/C0123456789/p1790000000000001>"
        timestamp_receipt = "- User thread: #cas-internal root 1793326626.677139, reply 1793326628.503689"
        cases = (
            ("unposted", draft, False),
            ("posted permalink", draft + f"\n## POSTED\n\n{permalink}\n", True),
            ("posted message id", draft + f"\n## POSTED\n\n{receipt}\n", True),
            ("posted root/reply timestamps", draft + f"\n## POSTED\n\n{timestamp_receipt}\n", True),
            ("fenced heading", draft.replace("\nInstall:", f"\n## POSTED\n{receipt}\n\nInstall:", 1), False),
            ("empty heading", draft + "\n## POSTED\n", False),
            ("placeholder receipt", draft + "\n## POSTED\n\nmessage_id={{MESSAGE_ID}}\n", False),
            ("receipt in next section", draft + f"\n## POSTED\n\n## Other links\n\n{permalink}\n", False),
        )
        for name, body, posted in cases:
            with self.subTest(case=name):
                self.write(path, body)
                self.commit()
                result = self.fast()
                self.assertEqual(result.returncode, 0 if posted else 1, result.stdout + result.stderr)
                row_log = (self.repo / ".git/gate-rows/release-notes-draft.log").read_text()
                if posted:
                    self.assertIn(path, row_log)
                    self.assertNotIn("[rule: slack_bold]", row_log)
                else:
                    self.assertIn("FAIL release-notes-draft", result.stdout)
                    self.assertIn("[rule: slack_bold]", row_log)

    def test_overlong_release_draft_is_refused_at_park_cas_e7d4(self):
        """A cut once stopped at preflight on a draft committed hours earlier."""
        path = "docs/release-notes/2026-10-14-v9.99.8-slack.md"
        # The historical draft predates the User-reply wording check (cas-c5af);
        # drop its one config-key mention and posting receipt so this remains
        # an unposted draft with only the punch length under test. It also
        # predates the hub's unattached-file check (cas-a72d), so each file name
        # the hub refuses is replaced by the lint's own pattern.
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "announce", ROOT / "scripts/release-train-announce.py")
        announce = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(announce)
        draft = announce.HUB_FILE_REFERENCE.sub("the file", (
            ROOT / "docs/release-notes/2026-10-13-v3.50.1-slack.md").read_text().replace(
            "factory.write_roots", "write_roots").partition("\n## POSTED\n")[0])
        # The Dev top-level punch: the second line of the third fenced body.
        punch = draft.split("```")[5].strip("\n").splitlines()[2]
        self.write(path, draft)
        self.commit()
        self.base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.write("scripts/example.py", "# unrelated lane\n")
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.refused_at_park("release-notes-draft",
                             {path: draft.replace(punch, punch + " Every operator shell launches again today.")},
                             "[rule: punch_length]")

    def test_harness_diary_draft_uses_the_thread_rubric_at_park(self):
        path = "docs/release-notes/2026-10-14-harness-diary-sweep-slack.md"
        draft = """# 2026-10-14 — Harness diary sweep — #cas-internal thread

## Parent post

```text
*Dev — Harness diary sweep — 2026-10-14*
Was: the harness notes stopped at older pins → Now: current installed versions and validated pins are distinguished; no Cassy runtime behavior is announced. The task-verifier reviewed this diary.
```

## Grok reply

```text
• *Range reviewed* — Was: the diary stopped at 1.0.0 → Now: 1.0.1–1.0.2 reviewed, with 1.0.2 installed.

• *Verdict* — Was: compatibility unknown → Now: no Cassy change is needed for the reviewed updates.

Source gaps: none.
```

## Claude reply

```text
• *Range reviewed* — Was: the diary stopped at 2.1.0 → Now: 2.1.1–2.1.2 reviewed, with 2.1.2 installed.

• *Verdict* — Was: compatibility unknown → Now: no Cassy change is needed for the reviewed updates.

Source gaps: none.
```

## Codex reply

```text
• *Range reviewed* — Was: the diary stopped at 0.1.0 → Now: 0.1.1–0.1.2 reviewed, with 0.1.2 installed.

• *Verdict* — Was: compatibility unknown → Now: no Cassy change is needed for the reviewed updates.

Source gaps: none.
```
"""
        self.write(path, draft)
        self.commit()
        result = self.fast()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS release-notes-draft", result.stdout)

        self.base = command(self.repo, "git", "rev-parse", "HEAD").stdout.strip()
        self.refused_at_park("release-notes-draft",
                             {path: draft.replace("no Cassy change is needed", "cas-6718 needs review")},
                             "harness-diary drafts need one parent and exactly three replies ordered Grok, "
                             "Claude, Codex, with no ticket IDs")


if __name__ == "__main__":
    unittest.main()
