#!/usr/bin/env python3
"""Selection of script-tier tests, including real git diffs and selector calls."""
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location(
    "script_tests", Path(__file__).resolve().parent / "ci-script-tests-for-diff.py")
SELECTOR = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SELECTOR)
TIER = ["python3 scripts/test-worker-memory.py", "python3 scripts/test-example.py",
        "python3 scripts/test-release-portable.py"]


class Selection(unittest.TestCase):
    def test_mktemp_lint_is_selected_and_enforces_standalone_templates(self):
        root = Path(__file__).resolve().parents[1]
        lint = "scripts/test-script-mktemp.py"
        commands = SELECTOR.tier_commands(root)
        self.assertIn((lint, f"python3 {lint}"), SELECTOR.select(commands, ["scripts/new-tool.sh"]))
        self.assertNotIn(lint, dict(SELECTOR.select(commands, ["docs/unrelated.md"])))
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            (repo / "scripts").mkdir()
            script = repo / "scripts/new-tool.sh"
            native = "mktemp"
            removed_helper = "cas-mktemp" + ".sh"
            cases = [
                (f'tmp="$({native})"', 1),
                (f'tmp="$(/usr/bin/{native} -d)"', 1),
                (f'if ! command {native} -t cassy; then exit 1; fi', 1),
                (f'tmp="$({native} -d 2>/dev/null)"', 1),
                (f'tmp="$({native} -d "/tmp/cassy.XXXXXX")"', 1),
                (f'tmp="$({native} "${{TMPDIR:-/tmp}}/cassy")"', 1),
                (f'tmp="$({native} -d "${{TMPDIR:-/tmp}}/cassy.XXXXXX")"', 0),
                (f'tmp="$({native} "${{TMPDIR:-/tmp}}/cassy.XXXXXX" 2>/dev/null)"', 0),
                (f'make_tmp() {{ {native} -d; }}', 1),
                (f'{{ {native} -d; }}', 1),
                (f'({native} -d)', 1),
                (f'make_tmp() {{ {native} -d "${{TMPDIR:-/tmp}}/cassy.XXXXXX"; }}', 0),
                (f'({native} -d "${{TMPDIR:-/tmp}}/cassy.XXXXXX")', 0),
                (f"printf '%s\\n' 'scratch; {native} creates siblings'", 0),
                (f'source "$script_dir/{removed_helper}"', 1),
                (f'. "$script_dir/{removed_helper}"', 1),
            ]
            script.touch()
            subprocess.run(["git", "add", "scripts/new-tool.sh"], cwd=repo, check=True)
            for source, status in cases:
                with self.subTest(source=source):
                    script.write_text(f"#!/bin/bash\n{source}\n")
                    result = subprocess.run([sys.executable, str(root / lint)], cwd=repo,
                                            capture_output=True, text=True)
                    self.assertEqual(result.returncode, status, result.stderr)

    def test_shared_skill_scripts_select_their_suite_once(self):
        commands = SELECTOR.tier_commands(Path(__file__).resolve().parents[1])
        for resource, suite, command in [
            ("cas-cli/src/builtins/skills/cas-qa-craft/scripts/walk-kit.mjs", "scripts/test-walk-kit.mjs", "node --test scripts/test-walk-kit.mjs"),
            ("cas-cli/src/builtins/skills/cas-test-audit/scripts/audit.py", "scripts/test-test-audit.py", "python3 scripts/test-test-audit.py"),
            ("cas-cli/src/builtins/skills/cas-test-audit/scripts/history.py", "scripts/test-test-audit.py", "python3 scripts/test-test-audit.py"),
            ("scripts/fixtures/test-audit/serve-teardown.rs.txt", "scripts/test-test-audit.py", "python3 scripts/test-test-audit.py"),
        ]:
            for changed in [[resource], [suite], [resource, suite], ["docs/unrelated.md"]]:
                selected = [(test, cmd) for test, cmd in SELECTOR.select(commands, changed) if test == suite]
                self.assertEqual(selected, [] if changed == ["docs/unrelated.md"] else [(suite, command)])
        # cas-b1f3: helper, model, chart and test-file changes share one suite run.
        accounting = "python3 scripts/test-accounting-journals.py"
        triggers = [path for path, command in SELECTOR.NAMED.items() if command == accounting]
        for changed in [*([path] for path in triggers), [*triggers, "scripts/test-accounting-journals.py"]]:
            commands_run = [cmd for _, cmd in SELECTOR.select(commands, changed)]
            self.assertEqual(commands_run.count(accounting), 1, changed)

    def test_provisioned_suites_follow_real_pr_inputs_and_ignore_unrelated_pr(self):
        # Independent consumer inputs, not a copy of the selector's registry.
        inputs = {
            'test-cas-image-generate.sh': 'cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh',
            'test-check-changelog-lint.sh': '.markdownlint-cli2.jsonc',
            'test-codex-cargo-admission.py': '.codex/hooks.json',
            'test-factory-client-terminal.py': 'crates/cas-factory-runtime/src/factory/client.rs',
            'test-journey-bundles.py': 'scripts/journey-bundles.py',
            'test-opencode-slack-policy.mjs': 'crates/cas-mux/src/opencode_plugin/index.mjs',
            'test-release-budget-breach.py': 'scripts/release-metrics.py',
            'test-release-breakup-contracts.py': 'cas-cli/build.rs',
            'test-release-report-post.py': 'scripts/release-report-post.py',
            'test-release-report.py': 'crates/cas-delivery/src/deliverable/assets/check-pdf.py',
            'test-verified-web-runners.mjs': 'hub-web/scripts/run-verified-tests.mjs',
            'test_factory_model_history.py': 'scripts/factory-model-history.py',
            **{f'visual-qa{suffix}.test.mjs': 'scripts/visual-qa.mjs' for suffix in
               ['', '-enter-transition', '-entrypoint', '-readiness', '-secrets']},
        }
        with tempfile.TemporaryDirectory(prefix='script-pr-selection-') as directory:
            repo = Path(directory)
            (repo / 'cas-cli').mkdir()
            shutil.copyfile(Path(__file__).resolve().parents[1] / 'cas-cli/Makefile', repo / 'cas-cli/Makefile')
            transition = 'scripts/visual-qa-fixtures/enter-transition.html'
            clean = 'scripts/visual-qa-fixtures/clean.html'
            allowlist = 'hub-web/visual-qa-allowlist.json'
            paths = {*inputs.values(), *(f'scripts/{name}' for name in inputs),
                     'docs/unrelated.md', 'scripts/crate-architecture-policy.toml',
                     'crates/cas-factory-ops/build.rs', 'cas-cli/tests/integration/cli.rs',
                     transition, clean, allowlist}
            for path in paths:
                file = repo / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text('baseline\n')
            def git(*args):
                subprocess.run(['git', '-C', str(repo), *args], check=True, capture_output=True)
            git('init', '-q')
            git('add', '.')
            git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                '-c', 'commit.gpgsign=false', 'commit', '-qm', 'PR base')
            def selected(changed, comparison=None):
                for path in changed:
                    (repo / path).write_text('PR head\n')
                git('add', '.')
                git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                    '-c', 'commit.gpgsign=false', 'commit', '-qm', 'PR head')
                result = subprocess.run([sys.executable, SELECTOR.__file__, '--repo', str(repo),
                    *(comparison or ['--base', 'HEAD^', '--provisioned']), '--dry-run'],
                    capture_output=True, text=True)
                git('reset', '--hard', 'HEAD^')
                self.assertEqual(result.returncode, 0, result.stderr)
                return result.stdout
            for name, subject in inputs.items():
                for path in [f'scripts/{name}', subject]:
                    with self.subTest(suite=name, changed=path):
                        output = selected([path])
                        expected = ({f'scripts/{key}' for key, value in inputs.items() if value == subject}
                                    if path == subject else {f'scripts/{name}'})
                        actual = {SELECTOR.test_script(line.split('would run ', 1)[1])
                                  for line in output.splitlines() if 'would run ' in line}
                        self.assertEqual(actual, expected, output)
            self.assertFalse(any(line.startswith('would run ') for line in selected(['docs/unrelated.md']).splitlines()))
            for path, comparison in [
                ('scripts/crate-architecture-policy.toml', ['--base', 'HEAD^']),
                ('cas-cli/tests/integration/cli.rs', ['--base', 'HEAD^']),
                ('docs/unrelated.md', ['--all']),
                ('docs/unrelated.md', ['--all', '--scope-base', 'HEAD^']),
            ]:
                with self.subTest(architecture=path, comparison=comparison):
                    output = selected([path], comparison)
                    self.assertEqual(output.count('would run python3 scripts/check-crate-architecture.py'), 1)
                    if path.endswith('.toml') or '--all' in comparison:
                        self.assertIn('would run python3 scripts/test-check-crate-architecture.py', output)
            release_test = 'scripts/test-release-breakup-contracts.py'
            self.assertIn(f'would run python3 {release_test}', selected(['crates/cas-factory-ops/build.rs']))
            output = selected(['cas-cli/build.rs'], ['--base', 'HEAD^'])
            self.assertIn(f'DEFERRED {release_test}', output)
            self.assertNotIn(f'would run python3 {release_test}', output)
            output = selected([transition])
            actual = {SELECTOR.test_script(line.split('would run ', 1)[1])
                      for line in output.splitlines() if 'would run ' in line}
            self.assertEqual(actual, {'scripts/visual-qa.test.mjs', 'scripts/visual-qa-enter-transition.test.mjs'})
            # The integration tier keeps its other machinery checks, while
            # visual-QA tool fixtures follow their own inputs. An unknown base
            # must retain all fixture coverage, like exhaustive assembly.
            for changed, base, expected in [
                (['docs/unrelated.md'], 'HEAD^', set()),
                (['scripts/visual-qa.mjs'], 'HEAD^',
                 {f'scripts/{name}' for name in inputs if name.startswith('visual-qa')}),
                ([transition], 'HEAD^',
                 {'scripts/visual-qa.test.mjs', 'scripts/visual-qa-enter-transition.test.mjs'}),
                ([clean], 'HEAD^',
                 {'scripts/visual-qa.test.mjs', 'scripts/visual-qa-entrypoint.test.mjs',
                  'scripts/visual-qa-secrets.test.mjs'}),
                ([allowlist], 'HEAD^', {'scripts/visual-qa.test.mjs'}),
                (['docs/unrelated.md'], 'missing-base',
                 {f'scripts/{name}' for name in inputs if name.startswith('visual-qa')}),
            ]:
                with self.subTest(integration_inputs=changed, base=base):
                    output = selected(changed, ['--all', '--scope-base', base])
                    actual = {SELECTOR.test_script(line.split('would run ', 1)[1])
                              for line in output.splitlines() if 'would run ' in line
                              and 'visual-qa' in line}
                    self.assertEqual(actual, expected, output)
                    self.assertIn('would run python3 scripts/test-proof-target.py', output)

    def test_terminal_qa_inputs_select_the_real_tier_command_once(self):
        terminal = "scripts/terminal-qa.test.mjs"
        builtin = "cas-cli/src/builtins/skills/cas-cli-craft/scripts/terminal-qa.mjs"
        runner = "scripts/terminal-qa.mjs"
        unrelated = "scripts/unrelated.txt"
        other_test = "scripts/test-proof-target.py"
        paths = [runner, terminal, builtin, unrelated, other_test]
        with tempfile.TemporaryDirectory(prefix="terminal-qa-selection-") as directory:
            repo = Path(directory)
            (repo / "cas-cli").mkdir()
            shutil.copyfile(Path(__file__).resolve().parents[1] / "cas-cli/Makefile",
                            repo / "cas-cli/Makefile")
            for path in paths:
                file = repo / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text("baseline\n")
            def git(*args):
                subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)
            git("init", "-q")
            git("add", ".")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "-qm", "base")
            for changed, expected in [
                ([runner], True), ([terminal], True), ([builtin], True),
                ([runner, builtin, other_test], True), ([unrelated, other_test], False),
            ]:
                with self.subTest(changed=changed):
                    for path in changed:
                        (repo / path).write_text("changed\n")
                    modes = [[], ["--only", terminal]] if other_test not in changed else [["--only", terminal]]
                    for mode in modes:
                        result = subprocess.run(
                            [sys.executable, SELECTOR.__file__, "--repo", str(repo),
                             "--base", "HEAD", "--dry-run", *mode],
                            capture_output=True, text=True,
                        )
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(sum(line.endswith("node --test " + terminal)
                                             for line in result.stdout.splitlines()), int(expected))
                    git("restore", ".")

    def test_package_scripts_select_the_named_weight_assertion_not_the_suite_cas_eac2(self):
        # cas-2077 changed hub-web/package.json; the lane selected no script test
        # and the merge queue found 4 GiB != 2 GiB.
        selected = SELECTOR.select(TIER, ["hub-web/package.json"])
        self.assertEqual(selected, [("hub-web/package.json", SELECTOR.NAMED["hub-web/package.json"])])
        self.assertIn("AdmissionTests.test_cas_4cb9_weights_follow_shell_and_actual_package_scripts",
                      selected[0][1])
        self.assertEqual(SELECTOR.select(TIER, ["hub-web/src/app.ts"]), [])

    def test_suites_on_a_train_run_once_and_ignore_the_outer_job_cas_f235(self):
        # Train run 42351777395: suites inherited FULL_SET and the train event,
        # so fixture repositories classified as the outer full set or re-wrapped
        # their selector in a queue step that the fixture does not contain.
        with tempfile.TemporaryDirectory(prefix='script-suite-env-') as directory:
            repo = Path(directory)
            (repo / 'cas-cli').mkdir()
            (repo / 'scripts').mkdir()
            (repo / 'cas-cli/Makefile').write_text('test-ci-tiers:\n\tcd .. && python3 scripts/test-probe.py\n')
            (repo / 'scripts/test-probe.py').write_text(
                "import os, pathlib, sys\nassert not {'FULL_SET', 'BASE_SHA'} & set(os.environ), os.environ\n"
                "attempt = pathlib.Path('scripts/probe-ran')\nfailed = not attempt.exists()\n"
                "with attempt.open('a') as out: out.write('attempt\\n')\n"
                "sys.exit(int(failed))\n")
            env = dict(os.environ, GITHUB_EVENT_NAME='workflow_dispatch', GITHUB_REF='refs/heads/epic/release-train-x',
                       FULL_SET='true', BASE_SHA='abc')
            result = subprocess.run([sys.executable, SPEC.origin, '--repo', str(repo), '--all',
                                     '--only', 'scripts/test-probe.py'],
                                    env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertEqual((repo / 'scripts/probe-ran').read_text().splitlines(), ['attempt'])

    def test_a_failing_suite_repeats_its_last_lines_after_later_suites_cas_5365(self):
        # Run 42415112049: test-release-scratch.py failed, a later suite's
        # output followed, and the gate's row tail showed only "failed:".
        with tempfile.TemporaryDirectory(prefix='script-failure-tail-') as directory:
            repo = Path(directory)
            (repo / 'cas-cli').mkdir()
            (repo / 'scripts').mkdir()
            (repo / 'cas-cli/Makefile').write_text(
                'test-ci-tiers:\n\tcd .. && python3 scripts/test-broken.py\n\tcd .. && python3 scripts/test-later.py\n')
            (repo / 'scripts/test-broken.py').write_text(
                "import sys\nfor n in range(80):\n    print(f'broken line {n}')\nsys.exit('FAIL: test_named_failure')\n")
            (repo / 'scripts/test-later.py').write_text("for n in range(40):\n    print('later ok')\n")
            env = {key: value for key, value in os.environ.items()
                   if key not in {'GITHUB_EVENT_NAME', 'GITHUB_REF'}}
            result = subprocess.run([sys.executable, SPEC.origin, '--repo', str(repo), '--all'],
                                    env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            excerpt = result.stdout.split('failed: scripts/test-broken.py\n', 1)[1]
            self.assertIn('FAIL: test_named_failure', excerpt)
            self.assertIn('broken line 79', excerpt)
            self.assertNotIn('broken line 20', excerpt)
            self.assertNotIn('later ok', excerpt)

    def test_only_a_failure_the_base_does_not_have_holds_the_change_cas_5642(self):
        # cas-5f03 broke test-release-breakup-contracts.py and landed: the
        # step was advisory because main was often red for older failures.
        with tempfile.TemporaryDirectory(prefix='script-compare-') as directory:
            repo = Path(directory).resolve() / 'repo'
            (repo / 'cas-cli').mkdir(parents=True)
            (repo / 'scripts').mkdir()

            def git(*args):
                return subprocess.run(
                    ['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                     '-c', 'commit.gpgsign=false', '-C', str(repo), *args],
                    check=True, capture_output=True, text=True).stdout.strip()

            def commit(suite, shell):
                # The suite reads a file of its own checkout, as real ones do.
                (repo / 'scripts/broken.txt').write_text(' '.join(suite['broken']))
                (repo / 'scripts/test-suite.py').write_text(
                    'import pathlib, unittest\n'
                    'broken = pathlib.Path(__file__).with_name("broken.txt").read_text().split()\n'
                    'class Suite(unittest.TestCase):\n' + ''.join(
                        f'    def test_{name}(self): self.assertNotIn("{name}", broken)\n' for name in suite['cases'])
                    + 'if __name__ == "__main__":\n    unittest.main()\n')
                (repo / 'scripts/test-shell.sh').write_text(shell)
                git('add', '-A')
                git('commit', '-qm', 'change')
                return git('rev-parse', 'HEAD')

            def run(base):
                result = subprocess.run(
                    [sys.executable, SPEC.origin, '--repo', str(repo), '--all', '--compare', '--scope-base', base],
                    env={**os.environ, 'GITHUB_ACTIONS': 'true'}, capture_output=True, text=True)
                self.assertEqual(git('worktree', 'list').count('\n'), 0, 'the base checkout is removed')
                return result.returncode, result.stdout

            git('init', '-q')
            (repo / 'cas-cli/Makefile').write_text(
                'test-ci-tiers:\n\tcd .. && python3 scripts/test-suite.py\n\tcd .. && bash scripts/test-shell.sh\n')
            base = commit({'cases': ['old', 'fine'], 'broken': ['old']}, 'exit 1\n')
            label = base[:10]
            old = [f'scripts/test-suite.py Suite.test_old already fails on the base {label}, so it doesn\'t hold this change',
                   f'scripts/test-shell.sh (whole suite) already fails on the base {label}, so it doesn\'t hold this change']

            commit({'cases': ['old', 'fine', 'extra'], 'broken': ['old']}, 'exit 1\n')
            code, output = run(base)
            self.assertEqual(code, 0, output)
            for line in old:
                self.assertIn(f'::warning title=Script test::{line}\n', output)

            commit({'cases': ['old', 'fine', 'added'], 'broken': ['old', 'fine', 'added']}, 'exit 1\n')
            code, output = run(base)
            self.assertEqual(code, 1, output)
            for case in ('fine', 'added'):  # `added` doesn't exist on the base.
                self.assertIn('::error title=Script test::scripts/test-suite.py '
                              f'Suite.test_{case} fails here and not on the base {label}\n', output)
            self.assertIn(old[0], output)

            for missing in ('0' * 40, 'HEAD'):
                code, output = run(missing)
                self.assertEqual(code, 1, output)
                self.assertIn('did not run', output)
                self.assertNotIn('already fails', output)


if __name__ == "__main__":
    unittest.main()
