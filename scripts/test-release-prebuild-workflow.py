#!/usr/bin/env python3
"""Run the release workflows' own step bodies: runner trust, routing and the audited executable."""
import itertools
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]


def load(path):
    workflow = yaml.safe_load((ROOT / path).read_text())
    workflow['on'] = workflow.pop(True)  # YAML 1.1 reads GitHub's `on` key as a boolean.
    return workflow


class ReleasePrebuildWorkflowTests(unittest.TestCase):
    def setUp(self):
        owner = tempfile.TemporaryDirectory(prefix='release-prebuild-')
        self.addCleanup(owner.cleanup)
        self.root = Path(owner.name)
        (self.root / 'scripts').mkdir()

    @staticmethod
    def gh_value(expression, context):
        """Evaluate a GitHub expression over a flat context mapping."""
        if isinstance(expression, (bool, int)):
            return expression
        body = expression.strip()
        if body in ('true', 'false'):
            return body == 'true'
        if body.startswith('${{') and body.endswith('}}'):
            body = body[3:-2]
        elif not any(op in body for op in ('==', '!=', '&&', '||', '(')):
            return body  # a literal such as runs-on: ubuntu-latest
        # `needs.*.result` lists every needs result the context names; a
        # `cancelled()` key marks a run cancelled before the job was evaluated.
        results = [value for key, value in context.items() if re.fullmatch(r'needs\.[\w-]+\.result', key)]
        body = body.replace('needs.*.result', repr(results))
        body = re.sub(r'\b(?:github|needs|steps|vars|inputs|env|runner|matrix)\.[\w.-]+', lambda m: repr(context.get(m.group(0), '')), body)
        body = body.replace('always()', 'True').replace('cancelled()', repr(bool(context.get('cancelled()')))).replace('success()', 'True').replace('&&', ' and ').replace('||', ' or ')
        body = re.sub(r'!(?!=)', ' not ', body)
        return eval(body, {'__builtins__': {}, 'true': True, 'false': False, 'startsWith': lambda a, b: str(a).startswith(b), 'fromJSON': json.loads,
                           'contains': lambda haystack, needle: needle in haystack,
                           'format': lambda template, *args: template.format(*args)})

    @classmethod
    def gh_expr(cls, expression, context):
        """Evaluate a GitHub `if:` expression over a flat context mapping."""
        return bool(cls.gh_value(expression, context))

    def run_body(self, body, values, cwd=None):
        environment = os.environ.copy();environment.update(values)
        environment['HOME'] = str(self.root)
        # Resolve the host-selected Bash before fixture PATH isolation. On
        # Darwin /usr/bin:/bin otherwise replaces Homebrew Bash with Bash 3.2,
        # which cannot execute these Ubuntu workflow bodies (e.g. mapfile).
        bash = shutil.which('bash')
        return subprocess.run([bash, '-euo', 'pipefail', '-c', body], env=environment, cwd=cwd or self.root, capture_output=True, text=True)

    def mac_route(self, values, job='macos-route'):
        # Fake gh: the dispatch prints a run id (or fails), the jobs query
        # prints the probe's post-jq "status:conclusion", and every call is logged.
        commands = self.root / 'bin'; commands.mkdir(exist_ok=True)
        gh = commands / 'gh'
        gh.write_text('#!/bin/bash\necho "$*" >> "$CALLS"\n'
                      'case "$*" in */runs?event=workflow_dispatch*) echo "$RUNS" ;; */runs/7/jobs*) echo "$JOBS" ;; '
                      '*dispatches*) [[ -z "${DISPATCH_FAILS:-}" ]] && echo 42 ;; */jobs*) echo "$PROBE" ;; esac\n')
        gh.chmod(0o755)
        output, calls = self.root / 'route.output', self.root / 'calls'
        output.write_text(''); calls.write_text('')
        job = load('.github/workflows/release-prebuild.yml')['jobs'][job]
        # Bash SECONDS ticks on wall-clock seconds: a 1 s deadline can expire before the first poll.
        environment = dict(PATH=f'{commands}:/usr/bin:/bin', CALLS=str(calls), GITHUB_OUTPUT=str(output), REPO='Richards-LLC/cassy',
                           FORK='false', REF_NAME='main', PLATFORM='', RELEASE_PUSH='', PROBE='queued:null', PROBE_WAIT_SECONDS='2', PROBE_POLL_SECONDS='0.1')
        environment.update(values)
        route = next(step for step in job['steps'] if step.get('id') == 'route')
        result = self.run_body(route['run'], environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = dict(line.split('=', 1) for line in output.read_text().splitlines())
        return lines['mode'], json.loads(lines['runner']), calls.read_text()

    def test_release_ships_only_the_executable_the_prebuild_audited_cas_f0e7(self):
        prebuild = {s.get('name'): s for s in load('.github/workflows/release-prebuild.yml')['jobs']['build']['steps']}
        release = {s.get('name'): s for s in load('.github/workflows/release.yml')['jobs']['audit-linux']['steps']}
        audit = prebuild['Audit build outputs and packaged Linux executable']['run'].splitlines()
        isa = next(i for i, line in enumerate(audit) if 'test-check-portable-x86_64-isa.sh package/cas' in line)
        [digest] = [i for i, line in enumerate(audit) if 'sha256sum' in line]
        # The digest names the bytes the ISA audit just passed, and it ships in the artifact.
        self.assertGreater(digest, isa)
        self.assertIn('cas-x86_64-unknown-linux-gnu.audited.sha256', prebuild['Upload artifact']['with']['path'].split())
        verify = release['Verify the packaged executable is the audited one']['run']
        self.assertNotIn('check-portable-x86_64-isa', verify)
        for case in ('audited', 'tampered', 'missing digest'):
            with self.subTest(case=case):
                for leftover in ('package', 'asset', 'release'):
                    shutil.rmtree(self.root / leftover, ignore_errors=True)
                (self.root / 'package').mkdir(); (self.root / 'release').mkdir()
                (self.root / 'package/cas').write_bytes(b'audited executable'); (self.root / 'package/LICENSE').write_text('x')
                env = dict(GITHUB_STEP_SUMMARY=str(self.root / 'summary'))
                self.assertEqual(self.run_body(audit[digest], env).returncode, 0)
                if case == 'tampered':
                    (self.root / 'package/cas').write_bytes(b'other executable')
                self.assertEqual(self.run_body(prebuild['Package']['run'], env).returncode, 0)
                for name in prebuild['Upload artifact']['with']['path'].split():
                    if case != 'missing digest' or not name.endswith('.sha256'):
                        shutil.copyfile(self.root / name, self.root / 'release' / name)
                self.assertEqual(self.run_body(verify, env).returncode == 0, case == 'audited')

    def test_mac_release_runner_takes_only_trusted_refs_cas_195e(self):
        workflow = load('.github/workflows/release-prebuild.yml')
        guard = next(s for s in workflow['jobs']['build-macos']['steps'] if s.get('id') == 'mac-trust')
        trusted = {
            (event, ref, platform)
            for event, ref in [('push', 'refs/heads/main')]
            for platform in ['', 'macos', 'all']
        } | {('workflow_dispatch', 'refs/heads/main', 'macos'), ('workflow_dispatch', 'refs/heads/main', 'all')}
        refs = ['refs/heads/main', 'refs/heads/gh-readonly-queue/main/pr-1-abc', 'refs/heads/feature', 'refs/pull/1/merge',
                'refs/tags/v1.0.0', 'refs/heads/release/v1.0.0', 'refs/heads/release-merge/v1.0.0']
        for event, ref, platform in itertools.product(['merge_group', 'push', 'pull_request', 'workflow_dispatch'], refs, ['', 'macos', 'all']):
            with self.subTest(event=event, ref=ref, platform=platform):
                values = dict(EVENT_NAME=event, REF=ref, PLATFORM=platform, PROBE='in_progress:null')
                mode, runner, calls = self.mac_route(values)
                expected = (event, ref, platform) in trusted
                self.assertEqual(mode, 'self-hosted' if expected else 'hosted')
                self.assertEqual(runner, ['self-hosted', 'macOS', 'ARM64', 'cas-mac-release'] if expected else ['macos-26'])
                self.assertEqual(bool(calls), expected, 'an untrusted run must not dispatch the probe')
                values.update(GITHUB_REPOSITORY='Richards-LLC/cassy', CARGO_TARGET_DIR='/runner/cargo-target', GITHUB_WORKSPACE='/runner/work/cassy')
                self.assertEqual(self.run_body(guard['run'], values).returncode == 0, expected)

    def test_mac_release_build_falls_back_to_hosted_unless_the_runner_starts_the_probe_cas_195e(self):
        trusted = dict(EVENT_NAME='push', REF='refs/heads/main')
        for probe, dispatch_fails, expected in [('in_progress:null', '', 'self-hosted'), ('completed:success', '', 'self-hosted'),
                                                ('queued:null', '', 'hosted'), ('', '', 'hosted'), ('in_progress:null', '1', 'hosted')]:
            with self.subTest(probe=probe, dispatch_fails=dispatch_fails):
                mode, _, calls = self.mac_route(dict(trusted, PROBE=probe, DISPATCH_FAILS=dispatch_fails))
                self.assertEqual(mode, expected)
                # A probe that never started is cancelled so it cannot hold the runner later.
                self.assertEqual('actions/runs/42/cancel' in calls, expected == 'hosted' and not dispatch_fails)

    def test_linux_release_build_takes_only_trusted_refs(self):
        job = load('.github/workflows/release-prebuild.yml')['jobs']['build']
        guard = next(s for s in job['steps'] if s.get('id') == 'linux-trust')
        script = 'scripts/check-cassy-actions-runner-isolation.sh'
        shutil.copy(ROOT / script, self.root / script)
        commands = self.root / 'bin'; commands.mkdir(exist_ok=True)
        for name, body in (('mkdir', 'exit 0'), ('id', 'echo "${FAKE_UID:-1001}"')):
            (commands / name).write_text(f'#!/bin/bash\n{body}\n'); (commands / name).chmod(0o755)
        slot = '/var/lib/cassy-actions/cache/cargo-target-2'
        github_env = self.root / 'github.env'

        def guarded(**changes):
            github_env.write_text('')
            values = dict(PATH=f'{commands}:/usr/bin:/bin', GITHUB_REPOSITORY='Richards-LLC/cassy', FORK='false', EVENT_NAME='push',
                          REF='refs/heads/main', CARGO_TARGET_DIR=slot, SCCACHE_DIR='/var/lib/cassy-actions/cache/sccache-2',
                          SCCACHE_SERVER_PORT='4228', GITHUB_WORKSPACE='/var/lib/cassy-actions/runner-2/_work/cassy/cassy', GITHUB_ENV=str(github_env))
            return self.run_body(guard['run'], {**values, **changes}).returncode == 0

        dispatched = ('refs/heads/main', 'refs/heads/release/v1.0.0', 'refs/heads/release-merge/v1.0.0')
        refs = [*dispatched, 'refs/heads/feature', 'refs/pull/1/merge', 'refs/tags/v1.0.0', 'refs/heads/gh-readonly-queue/main/pr-1-abc']
        for event, ref, platform in itertools.product(['push', 'pull_request', 'merge_group', 'workflow_dispatch'], refs, ['', 'linux', 'all']):
            with self.subTest(event=event, ref=ref, platform=platform):
                trusted = (event, ref) == ('push', 'refs/heads/main') or event == 'workflow_dispatch' and ref in dispatched
                expected = trusted and (event == 'push' or platform != '')
                mode, runner, calls = self.mac_route(dict(EVENT_NAME=event, REF=ref, PLATFORM=platform, PROBE='in_progress:null'), 'linux-route')
                self.assertEqual(mode, 'self-hosted' if expected else 'hosted')
                self.assertEqual(runner, ['self-hosted', 'Linux', 'X64', 'cas-ci-32core'] if expected else ['ubuntu-latest'])
                self.assertEqual(bool(calls), expected, 'an untrusted run must not dispatch the probe')
                self.assertEqual(guarded(EVENT_NAME=event, REF=ref), trusted)
        for changes in ({'FORK': 'true'}, {'REPO': 'fork/cassy', 'GITHUB_REPOSITORY': 'fork/cassy'}):
            self.assertEqual(self.mac_route(dict(EVENT_NAME='push', REF='refs/heads/main', PROBE='in_progress:null', **changes), 'linux-route')[0], 'hosted')
            self.assertFalse(guarded(**changes))
        self.assertFalse(guarded(FAKE_UID='0'))
        self.assertFalse(guarded(CARGO_TARGET_DIR='/var/lib/cassy-actions/runner-2/_work/cassy/cassy/target'))
        self.assertTrue(guarded())
        self.assertIn(f'CARGO_TARGET_DIR={slot}/release-prebuild', github_env.read_text().splitlines())

    def test_linux_release_build_falls_back_to_hosted_unless_a_slot_starts_the_probe(self):
        for probe, dispatch_fails, expected in [('in_progress:null', '', 'self-hosted'), ('completed:success', '', 'self-hosted'),
                                                ('queued:null', '', 'hosted'), ('in_progress:null', '1', 'hosted')]:
            with self.subTest(probe=probe, dispatch_fails=dispatch_fails):
                mode, runner, calls = self.mac_route(dict(EVENT_NAME='workflow_dispatch', REF='refs/heads/release/v1.0.0', REF_NAME='release/v1.0.0',
                                                          PLATFORM='linux', PROBE=probe, DISPATCH_FAILS=dispatch_fails), 'linux-route')
                self.assertEqual(mode, expected)
                self.assertIn('-f ref=release/v1.0.0 -f inputs[platform]=linux-runner-probe', calls)
                self.assertEqual('actions/runs/42/cancel' in calls, expected == 'hosted' and not dispatch_fails)
                build = load('.github/workflows/release-prebuild.yml')['jobs']['build']
                routed = {'inputs.platform': 'linux', 'needs.linux-route.result': 'success',
                          'needs.linux-route.outputs.mode': mode, 'needs.linux-route.outputs.runner': json.dumps(runner)}
                self.assertTrue(self.gh_expr(build['if'], routed))
                self.assertEqual(self.gh_value(build['runs-on'], routed), runner)

    def test_release_push_skips_only_an_exact_macos_dispatch(self):
        script = 'scripts/find-release-prebuild.sh'
        shutil.copy(ROOT / script, self.root / script)
        git = ['git', '-C', str(self.root)]
        env = os.environ.copy()
        for key in subprocess.check_output(['git', 'rev-parse', '--local-env-vars'], text=True).splitlines():
            env.pop(key, None)
        subprocess.run([*git, 'init', '-q'], env=env, check=True)
        tree = subprocess.check_output([*git, 'write-tree'], env=env, text=True).strip()
        jobs = load('.github/workflows/release-prebuild.yml')['jobs']
        cut = {'inputs.platform': 'all', 'needs.macos-route.result': 'success', 'needs.macos-route.outputs.mode': 'hosted',
               'needs.linux-route.result': 'success'}
        for job in ('linux-route', 'build', 'macos-route', 'build-macos'):
            self.assertTrue(self.gh_expr(jobs[job]['if'], cut))
        self.assertEqual(jobs['build-macos']['needs'], 'macos-route')
        for candidate, conclusion, reuse in [(tree, None, True), ('a' * 40, None, False), (tree, 'failure', False)]:
            with self.subTest(candidate=candidate, conclusion=conclusion):
                mode, _, calls = self.mac_route(dict(
                    EVENT_NAME='push', REF='refs/heads/main', RELEASE_PUSH='true', PROBE='completed:success',
                    GITHUB_SHA=tree, GITHUB_REPOSITORY='Richards-LLC/cassy', GH_BIN='gh', GIT_DIR=str(self.root / '.git'),
                    RUNS=json.dumps({'workflow_runs': [{'id': 7, 'head_commit': {'tree_id': candidate}}]}),
                    JOBS=json.dumps({'jobs': [{'name': 'Prebuild macOS ARM64', 'conclusion': conclusion}]})))
                self.assertEqual('dispatches' in calls, not reuse)
                push = {'needs.macos-route.outputs.mode': mode, 'needs.macos-route.result': 'success'}
                self.assertEqual(self.gh_expr(jobs['build-macos']['if'], push), not reuse)

    def test_a_release_push_compiles_the_macos_archive_release_adopts_cas_aaee(self):
        # Run 48611899978 seeded on a release merge push (Upload artifact skipped), so release.yml's
        # lookup (run 48611899817) waited 11 min, found no macOS archive and rebuilt it.
        workflow = load('.github/workflows/release-prebuild.yml')
        self.assertEqual(set(workflow['on']), {'push', 'workflow_call', 'workflow_dispatch'})
        self.assertEqual(workflow['on']['push'], {'branches': ['main'], 'paths': [
            'Cargo.lock', 'Cargo.toml', '.cargo/config.toml', 'rust-toolchain.toml', 'cas-cli/Cargo.toml', 'scripts/release-cache-key.py',
            'scripts/bootstrap-zig.sh', '.github/workflows/release-prebuild.yml']})
        build = workflow['jobs']['build-macos']
        seed = next(s for s in build['steps'] if s.get('id') == 'compile')['env']['SEED_ONLY']
        for release, seeds in [('true', False), ('', True)]:
            with self.subTest(release=release):
                push = {'github.event_name': 'push', 'inputs.platform': '', 'needs.macos-route.outputs.release': release}
                self.assertIs(bool(self.gh_value(seed, push)), seeds)
                groups = {self.gh_value(build['concurrency']['group'], dict(push, **{'github.run_id': run})) for run in (1, 2)}
                self.assertEqual(len(groups), 1 if seeds else 2, 'a release build must not share the cancelled seed group')

        detect = next(s for s in workflow['jobs']['macos-route']['steps'] if s.get('id') == 'release')
        commands = self.root / 'bin'; commands.mkdir(exist_ok=True)
        gh = commands / 'gh'
        gh.write_text('#!/bin/bash\ncase "$*" in *ref=old*) echo \'version = "0.0.1"\' ;; *ref=new*) echo \'version = "0.0.2"\' ;; *) exit 1 ;; esac\n')
        gh.chmod(0o755)
        output = self.root / 'release.output'
        for before, after, expected in [('old', 'new', 'release=true\n'), ('new', 'new', ''), ('gone', 'new', 'release=true\n'), ('gone', 'gone', '')]:
            with self.subTest(before=before, after=after):
                output.write_text('')
                result = self.run_body(detect['run'], dict(PATH=f'{commands}:/usr/bin:/bin', GITHUB_OUTPUT=str(output), REPO='Richards-LLC/cassy',
                                                           BEFORE=before, GITHUB_SHA=after))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(output.read_text(), expected)


if __name__ == '__main__':
    unittest.main()
