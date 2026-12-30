#!/usr/bin/env python3
"""Positive controls, parsed-data mutations and real routing/failure bodies."""
import copy
import hashlib
import itertools
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import policy


class PolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.files = {'.github/workflows/ci.yml', 'docs/branch-protection/main-ruleset.json'}
        # Workflow sources the behavioural cases below read beyond the registry.
        cls.files.update(['.github/actions/setup-rust-linux/action.yml', '.github/workflows/release.yml', '.github/workflows/lane.yml', '.github/workflows/candidate.yml', '.github/workflows/full-validation.yml', '.github/actions/run-script-suite-tests/action.yml'])
        cls.files.update(['.github/actions/setup-linux-linker/action.yml', '.github/workflows/release-prebuild.yml'])
        cls.files.update(['scripts/ci-retry.sh', 'scripts/heavy-suite-archive.sh'])

    def setUp(self):
        self.owner = tempfile.TemporaryDirectory(prefix='ci-policy-')
        self.addCleanup(self.owner.cleanup)
        self.root = Path(self.owner.name)
        for file in self.files:
            destination = self.root / file
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(policy.ROOT / file, destination)

    def write(self, file, data):
        (self.root / file).write_text(policy.yaml.safe_dump(data, sort_keys=False, indent=4, width=1000))
        policy.load.cache_clear()

    def route_env(self, busy=False):
        """A fake gh for ci-diff's route step: no other active run, or one whose
        heavy job holds the slot."""
        bin_dir = self.root / 'route-bin'; bin_dir.mkdir(exist_ok=True)
        gh = bin_dir / 'gh'
        runs = '{"id":5,"name":"CI","event":"push","head_branch":"main"}' if busy else ''
        gh.write_text('#!/usr/bin/env bash\ncase "$*" in\n'
                      '  *"/jobs?"*) echo \'{"jobs":[{"name":"Fast Validation — suite archive build (heavy slot)","status":"in_progress"}]}\' ;;\n'
                      '  *) echo \'{"workflow_runs":[' + runs + ']}\' ;;\n'
                      'esac\n')
        gh.chmod(0o755)
        (self.root / 'scripts/heavy-suite-archive.sh').chmod(0o755)
        return {'PATH': f'{bin_dir}:{os.environ["PATH"]}', 'GITHUB_RUN_ID': '77', 'GITHUB_REPOSITORY': 'Richards-LLC/cassy'}

    def ci(self):
        return copy.deepcopy(policy.load(self.root / '.github/workflows/ci.yml'))

    def test_soak_priority_is_available_to_every_nextest_profile(self):
        config = tomllib.loads((policy.ROOT / '.config/nextest.toml').read_text())
        soak, = [override for override in config['profile']['default']['overrides']
                 if override.get('filter') == 'test(quiet_factory_soak_test::)']
        self.assertGreater(soak['priority'], 0)
        self.assertEqual(soak['success-output'], 'immediate')

    def test_weekly_panic_bounds_compile_for_the_shipped_profile(self):
        jobs = self.ci()['jobs']
        self.assertNotIn('panic-isolation-release', jobs)
        job = jobs['panic-isolation-release-fast']
        self.assertEqual(job['runs-on'], 'ubuntu-latest')
        self.assertEqual(job['env']['CARGO_BUILD_JOBS'], '1')
        self.assertEqual(job['env']['SCCACHE_IDLE_TIMEOUT'], '0')
        self.assertEqual(job['timeout-minutes'], 120)
        steps = job['steps']
        swap, = [i for i, step in enumerate(steps) if step.get('name') == 'Add swap for the cas compile']
        panic, = [i for i, step in enumerate(steps) if step.get('name', '').startswith('Panic-isolation tests')]
        self.assertLess(swap, panic)
        self.assertNotIn('if', steps[swap])
        self.assertEqual([shlex.split(line) for line in steps[swap]['run'].splitlines()], [
            ['sudo', 'fallocate', '-l', '16G', '/swapfile-cas'],
            ['sudo', 'chmod', '600', '/swapfile-cas'],
            ['sudo', 'mkswap', '/swapfile-cas'],
            ['sudo', 'swapon', '--priority', '-2', '/swapfile-cas'],
            ['free', '-m'],
        ])
        make_args = shlex.split(steps[panic]['run'])
        self.assertEqual(make_args, ['make', '-C', 'cas-cli', 'test-release-panic-release-fast'])
        self.assertNotIn('continue-on-error', job)
        for event in ('schedule', 'workflow_dispatch', 'push'):
            self.assertEqual(self.gh_expr(job['if'], {'github.event_name': event,
                                                    'github.ref': 'refs/heads/factory/probe',
                                                    'inputs.full-set': False}), event != 'push')
        for profile_name, profile_args in [('release', ['--release']),
                                           ('release-fast', ['--cargo-profile', 'release-fast'])]:
            with self.subTest(profile=profile_name):
                dry_run = subprocess.run(['make', '-n', '-C', str(policy.ROOT / 'cas-cli'),
                                          f'test-release-panic-{profile_name}'], capture_output=True, text=True)
                self.assertEqual(dry_run.returncode, 0, dry_run.stderr)
                invocations = [shlex.split(line) for line in dry_run.stdout.splitlines() if 'nextest run' in line]
                self.assertEqual([args[args.index('nextest'):] for args in invocations], [
                    ['nextest', 'run', '-p', 'cas', *profile_args, '--lib', 'mcp_app_tests::system_dispatch_panic::'],
                    ['nextest', 'run', '-p', 'cas', *profile_args, '--test',
                     'integration_cloud', 'search_utf8_regression_test::']])
        release_prebuild = policy.load(self.root / '.github/workflows/release-prebuild.yml')
        self.assertEqual(release_prebuild['env']['RELEASE_PROFILE'], 'release-fast')
        profile = (policy.ROOT / 'Cargo.toml').read_text().split('[profile.release-fast]')[1].split('[')[0]
        self.assertRegex(profile, r'(?m)^lto\s*=\s*"thin"$')
        self.assertRegex(profile, r'(?m)^panic\s*=\s*"unwind"$')

    def test_weekly_results_keep_failed_cancelled_and_missing_siblings_visible(self):
        jobs = self.ci()['jobs']
        job = jobs['weekly-lane-results']
        self.assertTrue(job['continue-on-error'])
        self.assertTrue(jobs['fast-validation-preflight']['continue-on-error'])
        self.assertNotIn('weekly-lane-results', jobs['fast-validation']['needs'])
        self.assertEqual(set(job['needs']), {'fast-validation-suite-build', 'fast-validation-suite-shards',
                                           'fast-validation-journeys',
                                           'panic-isolation-release-fast', 'fast-validation-preflight'})
        for event, full_set, cancelled, expected in [('schedule', False, False, True),
                ('workflow_dispatch', False, True, True), ('workflow_dispatch', True, False, False),
                ('push', False, False, False)]:
            self.assertEqual(self.gh_expr(job['if'], {'github.event_name': event, 'inputs.full-set': full_set,
                                                    'github.ref': 'refs/heads/factory/probe',
                                                    'cancelled()': cancelled}), expected)
        names = [('Fast Validation — suite archive build', 'success', 'passed'),
                 ('Fast Validation — suite shard 1/3', 'success', 'passed'),
                 ('Fast Validation — suite shard 2/3', 'failure', 'failed'),
                 ('Fast Validation — suite shard 3/3', 'cancelled', 'cancelled'),
                 ('Fast Validation — Commander journeys 1/2', 'timed_out', 'timed out'),
                 ('Panic Isolation — release-fast profile (named subset, not the suite)', 'skipped', 'incomplete (skipped)'),
                 ('Fast Validation — preflight (no test suite)', 'success', 'failed (advisory step)')]
        rows = [{'name': name, 'status': 'completed', 'conclusion': conclusion,
                 'html_url': f'https://example.test/jobs/{i}',
                 'steps': [{'conclusion': 'failure'}] if 'preflight' in name else []}
                for i, (name, conclusion, _) in enumerate(names)]
        # Real gh --paginate --slurp shape, split across pages; no journey sibling 2.
        payload = self.root / 'jobs.json'
        payload.write_text(json.dumps([{'jobs': rows[:3]}, {'jobs': rows[3:]}]))
        bin_dir = self.root / 'bin'; bin_dir.mkdir()
        gh = bin_dir / 'gh'
        gh.write_text('#!/bin/bash\nprintf "%s" "$*" > "$CALLS"\n'
                      '[[ "${API_FAIL:-}" != true ]] || exit 1\ncat "$PAYLOAD"\n')
        gh.chmod(0o755)
        summary = self.root / 'summary'
        env = {'PATH': f'{bin_dir}:{os.environ["PATH"]}', 'PAYLOAD': str(payload),
               'CALLS': str(self.root / 'calls'), 'GITHUB_STEP_SUMMARY': str(summary),
               'GITHUB_REPOSITORY': 'Richards-LLC/cassy', 'GITHUB_RUN_ID': '77',
               'GITHUB_RUN_ATTEMPT': '2', 'RUST_SHARDS': '[1,2,3]'}
        body = job['steps'][0]['run']
        result = self.run_body(body, env)
        self.assertEqual(result.returncode, 0, result.stderr)
        text = summary.read_text()
        for i, (_, _, expected) in enumerate(names):
            self.assertIn(f'[{expected}](https://example.test/jobs/{i})', text)
        self.assertIn('2 incomplete (missing)', text)
        self.assertIn('Non-gating', text)
        self.assertIn('| Panic isolation (release-fast) | Scheduled or manual, named subset |', text)
        self.assertNotIn('| Panic isolation (release) |', text)
        self.assertIn('--paginate --slurp repos/Richards-LLC/cassy/actions/runs/77/attempts/2/jobs?per_page=100',
                      (self.root / 'calls').read_text())
        # An API outage must produce an explicit incomplete report, never green coverage.
        summary.unlink()
        self.assertEqual(self.run_body(body, {**env, 'API_FAIL': 'true'}).returncode, 0)
        self.assertIn('incomplete', summary.read_text())
        self.assertNotIn('passed', summary.read_text())

    def test_compiler_cache_writes_seed_main_without_branch_quota_churn(self):
        writers = []
        for name in ('ci', 'release-prebuild'):
            workflow = policy.load(self.root / f'.github/workflows/{name}.yml')
            for job_id, job in workflow['jobs'].items():
                for step in job.get('steps', []):
                    if step.get('uses') not in ('mozilla-actions/sccache-action@v0.0.11',
                                                './.github/actions/setup-rust-linux'):
                        continue
                    writers.append((name, job_id))
                    env = {**workflow.get('env', {}), **job.get('env', {}), **step.get('env', {})}
                    for ref in ('refs/heads/main', 'refs/heads/factory/test', 'refs/heads/epic/test',
                                'refs/heads/gh-readonly-queue/main/pr-1', 'refs/pull/1/merge', 'refs/tags/v1.2.3'):
                        with self.subTest(workflow=name, job=job_id, ref=ref):
                            self.assertEqual(self.gh_value(env.get('SCCACHE_GHA_RW_MODE', 'READ_WRITE'),
                                                          {'github.ref': ref}),
                                             'READ_WRITE' if ref == 'refs/heads/main' else 'READ_ONLY')
        self.assertIn(('release-prebuild', 'build-macos'), writers)
        self.assertIn(('release-prebuild', 'build'), writers)

    # cas-rule: rule-176 scope: "(2) Each check runs once per change, at the cheapest point that catches its defect. Running the same check in more places is a defect."
    def test_native_test_deps_install_once_only_in_test_jobs_cas_32b6(self):
        native = './.github/actions/setup-native-test-deps'
        setup = policy.load(self.root / '.github/actions/setup-rust-linux/action.yml')
        self.assertNotIn(native, [step.get('uses') for step in setup['runs']['steps']])
        wired = {}
        for name in ('ci', 'release', 'release-prebuild', 'full-validation'):
            workflow = policy.load(self.root / f'.github/workflows/{name}.yml')
            for job_id, job in workflow['jobs'].items():
                count = sum(step.get('uses') == native for step in job.get('steps', []))
                if count:
                    wired[(name, job_id)] = count
        self.assertEqual(wired, {('ci', 'scoped-validation'): 1, ('ci', 'fast-validation-suite-shards'): 1})

    def test_hosted_precheck_selects_queue_jobs_without_advisory_builds(self):
        jobs = self.ci()['jobs']
        common = {'needs.ci-diff.outputs.class':'rust-touched',
                  'needs.ci-diff.outputs.web-check-needed':'true',
                  'needs.ci-diff.outputs.journeys-check-needed':'true',
                  'needs.ci-diff.outputs.bridge-check-needed':'true',
                  'needs.ci-diff.outputs.script-tests-needed':'true',
                  'needs.ci-diff.result':'success',
                  'needs.ci-diff.outputs.run-fast-validation':'true',
                  'needs.ci-diff.outputs.mode':'hosted',
                  'github.repository':'Richards-LLC/cassy',
                  'github.event.repository.default_branch':'main'}
        def selected(event, ref):
            context = dict(common, **{'github.event_name':event, 'github.ref':ref})
            return {name for name, job in jobs.items() if self.gh_expr(job.get('if','true'),context)}
        queue = selected('merge_group','refs/heads/gh-readonly-queue/main/pr-1')
        precheck = selected('workflow_dispatch','refs/heads/precheck/'+'a'*40)
        # Publication writes queue-only flake evidence; precheck runs every producer.
        # cas-9b47: a queue entry selects its suite tests, so it adds the
        # workspace compile check that precheck's whole archive makes redundant.
        self.assertEqual(precheck,queue-{'test-compile-guard'})
        self.assertIn('fast-validation-suite-shards',precheck)
        self.assertIn('fast-validation-journeys',precheck)
        action = policy.load(policy.ROOT/'.github/actions/classify-required-diff/action.yml')
        body = action['runs']['steps'][0]['run']
        output = self.root/'classification'
        result = self.run_body(body, {'FULL_VALIDATION':'true','BASE_SHA':'HEAD',
                                     'ZERO_BASE_REF':'origin/main','GITHUB_OUTPUT':str(output)})
        self.assertEqual(result.returncode,0,result.stderr)
        values = dict(line.split('=',1) for line in output.read_text().splitlines())
        self.assertEqual(values['rust-unaffected'],'false')
        self.assertEqual(values['web-check-needed'],'true')
        self.assertEqual(values['bridge-check-needed'],'true')

    def test_green_hosted_precheck_hands_its_exact_tree_proof_to_main_cas_073a(self):
        """Replay PR #3008. Precheck 52566944752 proved main's exact tree but
        published no receipt, so main repeated the Rust suite and the Commander
        journeys. Precheck 52560919923 had a red shard under a green rollup.
        The real rollup decides publication; both real main guards decide reuse."""
        fixtures = policy.ROOT / 'scripts/fixtures/ci-precheck-handoff'
        load = lambda name: json.loads((fixtures / name).read_text())
        green, red = ((load(f'run-{run}.json'), load(f'jobs-{run}.json')) for run in (52566944752, 52560919923))
        rollup = self.ci()['jobs']['fast-validation']
        lanes_pass = next(s for s in rollup['steps'] if 'SELECTED_SUITE_EVENT' in s.get('env', {}))
        publish = next(s for s in rollup['steps'] if s.get('name') == 'Publish successful merge-queue tree receipt')
        lanes = {'fast-validation-suite-build': 'Fast Validation — suite archive build',
                 'fast-validation-suite-shards': 'Fast Validation — suite shard ',
                 'fast-validation-light': 'Fast Validation — CI tiers, Commander web and Slack bridge',
                 'fast-validation-journeys': 'Fast Validation — Commander journeys '}

        def published(run, jobs, **facts):
            """Whether the rollup of this recorded run publishes the tree receipt."""
            context = {'github.event_name': run['event'], 'github.ref': 'refs/heads/' + run['head_branch'],
                       'github.sha': run['head_sha'], 'inputs.full-set': False,
                       'needs.ci-diff.outputs.class': 'rust-touched', 'needs.ci-diff.outputs.run-fast-validation': 'true',
                       'needs.ci-diff.outputs.journeys-check-needed': 'true'}
            for lane, label in lanes.items():
                results = {job['conclusion'] for job in jobs['jobs']
                           if job['name'] == label or (label.endswith(' ') and job['name'].startswith(label))}
                context[f'needs.{lane}.result'] = 'success' if results == {'success'} else 'failure'
            context.update(facts)
            env = {key: str(value).lower() if isinstance(value, bool) else str(value)
                   for key, value in ((key, self.gh_value(source, context)) for key, source in lanes_pass['env'].items())}
            if self.gh_expr(lanes_pass['if'], context) and self.run_body(lanes_pass['run'], env).returncode:
                return False
            receipt = self.gh_value(rollup['env']['FACTORY_TREE_RECEIPT'], context)
            return self.gh_expr(publish['if'], {**context, 'env.FACTORY_TREE_RECEIPT': str(bool(receipt)).lower()})

        landing = self.root / 'landing'
        (landing / '.github').mkdir(parents=True)
        shutil.copyfile(policy.ROOT / '.github/landing-receipt.json', landing / '.github/landing-receipt.json')
        git = ['git', '-C', str(landing), '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test']
        for command in (['init', '-q'], ['add', '.'], ['commit', '-q', '-m', 'Landing']):
            subprocess.run(git + command, check=True)
        rev = lambda name: subprocess.run(git + ['rev-parse', name], check=True, capture_output=True, text=True).stdout.strip()
        tree, api = rev('HEAD^{tree}'), self.root / 'api'
        api.mkdir()
        gh = self.root / 'handoff-bin/gh'
        gh.parent.mkdir()
        gh.write_text('#!/usr/bin/env bash\nprintf \'%s\\n\' "$*" >>"$API/calls"\ncase "$*" in\n'
                      '  *actions/artifacts\\?name=*) cat "$API/artifacts.json" ;;\n'
                      '  */jobs\\?*) cat "$API/jobs.json" ;;\n'
                      '  *actions/runs/*) cat "$API/run.json" ;;\n'
                      '  *git/commits/*) cat "$API/commit.json" ;;\n'
                      '  *) exit 2 ;;\nesac\n')
        gh.chmod(0o755)

        def main_push(run, jobs, receipt, commit_tree=tree, expired=False):
            """Outputs of main's Rust guard, and of its Commander guard for the same run."""
            (api / 'artifacts.json').write_text(json.dumps({'artifacts': [
                {'expired': expired, 'workflow_run': {'id': run['id']}}] if receipt else []}))
            for name, body in (('run', run), ('jobs', jobs), ('commit', {'sha': run['head_sha'], 'tree': {'sha': commit_tree}})):
                (api / f'{name}.json').write_text(json.dumps(body))
            outputs = []
            for script, extra in (('check-ci-merge-queue-validation.sh', {}),
                                  ('check-ci-journeys-reuse.sh', {'MAIN_TREE': tree, 'FACTORY_RUN_ID': str(run['id'])})):
                output = self.root / 'guard-output'
                output.write_text('')
                env = {**os.environ, 'PATH': f'{gh.parent}:{os.environ["PATH"]}', 'API': str(api), 'GITHUB_OUTPUT': str(output),
                       'GITHUB_EVENT_NAME': 'push', 'GITHUB_REF': 'refs/heads/main', 'GITHUB_SHA': rev('HEAD'),
                       'GITHUB_REPOSITORY': 'Richards-LLC/cassy', 'GITHUB_SERVER_URL': 'https://github.com', **extra}
                result = subprocess.run(['bash', str(policy.ROOT / 'scripts' / script)], cwd=landing, env=env,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                outputs.append(dict(line.split('=', 1) for line in output.read_text().splitlines()))
            return outputs

        self.assertTrue(published(*green), 'a green precheck of its own SHA publishes the tree receipt')
        rust, commander = main_push(*green, receipt=published(*green))
        self.assertIn(f'merge-queue-validated-tree-{tree}', (api / 'calls').read_text())
        self.assertEqual({key: rust.get(key) for key in ('run-fast-validation', 'reuse-source', 'validating-run-id')},
                         {'run-fast-validation': 'false', 'reuse-source': 'precheck', 'validating-run-id': '52566944752'})
        self.assertEqual(commander, {'journeys-prior-url': 'https://github.com/Richards-LLC/cassy/actions/runs/52566944752'})

        # The rollup of 52560919923 was green: a dispatch files an issue for a red suite.
        self.assertEqual(next(job['conclusion'] for job in red[1]['jobs'] if job['name'] == 'Fast Validation'), 'success')
        self.assertFalse(published(*red), 'a red shard publishes no receipt, whatever the rollup says')
        rust, commander = main_push(*red, receipt=published(*red))
        self.assertEqual((rust['run-fast-validation'], commander), ('true', {}))

        # No other dispatch, and no factory or main push change, earns a receipt.
        for facts, expected in [({'github.ref': 'refs/heads/main'}, False),
                                ({'github.ref': 'refs/heads/precheck/' + 'a' * 40}, False),
                                ({'inputs.full-set': True}, False),
                                ({'needs.fast-validation-suite-build.result': 'skipped'}, False),
                                ({'github.event_name': 'push', 'github.ref': 'refs/heads/main'}, False),
                                ({'github.event_name': 'push', 'github.ref': 'refs/heads/factory/candidate/w/abc'}, True),
                                ({'github.event_name': 'push', 'github.ref': 'refs/heads/factory/w',
                                  'needs.ci-diff.outputs.run-fast-validation': 'false'}, False)]:
            with self.subTest(producer=facts):
                self.assertEqual(published(*green, **facts), expected)

        # Each guard refuses on its own evidence, even when a receipt names the run.
        run, jobs = green
        without = lambda name: {'total_count': 27, 'jobs': [job for job in jobs['jobs'] if job['name'] != name]}
        unproven_browser = json.loads(json.dumps(jobs).replace(
            '{"name": "Run Commander journeys shard 2/2", "status": "completed", "conclusion": "success"}',
            '{"name": "Run Commander journeys shard 2/2", "status": "completed", "conclusion": "skipped"}'))
        self.assertNotEqual(unproven_browser, jobs)
        rebound = lambda names, **fields: {**jobs, 'jobs': [{**job, **fields} if job['name'] in names else job
                                                            for job in jobs['jobs']]}
        shard = ['Fast Validation — suite shard 5/6']
        # Run 51814594424: a rerun of failed jobs relists every carried-over job under the new attempt.
        rerun = dict(run={**run, 'run_attempt': 2}, jobs=rebound([job['name'] for job in jobs['jobs']], run_attempt=2))
        suite_only = [('a red shard under a green run', dict(run={**red[0], 'conclusion': 'success'}, jobs=red[1])),
                      ('a missing shard', dict(jobs=without('Fast Validation — suite shard 6/6'))),
                      ('a shard of another attempt', dict(jobs=rebound(shard, run_attempt=2))),
                      ('a shard of another run', dict(jobs=rebound(shard, run_id=1))),
                      ('a shard of another commit', dict(jobs=rebound(shard, head_sha='b' * 40))),
                      ('a truncated job list', dict(jobs={**jobs, 'total_count': 29})),
                      ('an expired receipt', dict(expired=True))]
        provenance = [('the failed run as recorded', dict(run=red[0], jobs=red[1])),
                      ('a general dispatch', dict(run={**run, 'head_branch': 'main'})),
                      ('a precheck ref naming another commit', dict(run={**run, 'head_branch': 'precheck/' + 'a' * 40})),
                      ('a full-set dispatch', dict(run={**run, 'path': '.github/workflows/full-validation.yml'})),
                      ('a foreign head repository', dict(run={**run, 'head_repository': {'full_name': 'fork/cassy'}})),
                      ('a cancelled run', dict(run={**run, 'conclusion': 'cancelled'})),
                      ('a rerun', rerun),
                      # The recorded commit's own tree is not this fixture's landing tree.
                      ('a changed tree', dict(commit_tree=load(f'commit-{run["head_sha"]}.json')['tree']['sha']))]
        for reason, change in suite_only + provenance:
            with self.subTest(refused=reason):
                rust, commander = main_push(**{'run': run, 'jobs': jobs, 'receipt': True, **change})
                self.assertEqual(rust['run-fast-validation'], 'true')
                if (reason, change) in provenance:
                    self.assertEqual(commander, {})
        # Commander keeps its own proof: Rust reuse never implies browser reuse.
        rust, commander = main_push(run, unproven_browser, receipt=True)
        self.assertEqual((rust['run-fast-validation'], commander), ('false', {}))

    def test_every_ci_secret_reaches_ci_through_both_callers_cas_4939(self):
        """A secret ci.yml reads is empty on a candidate or queue run unless
        workflow_call declares it and both callers pass it."""
        ci = self.ci()
        read = set(re.findall(r'secrets\.(\w+)', (self.root / '.github/workflows/ci.yml').read_text())) - {'GITHUB_TOKEN'}
        self.assertIn('CI_RUNNER_READ_TOKEN', read)
        self.assertEqual(set(ci['on']['workflow_call']['secrets']), read)
        for name in read:
            self.assertIs(ci['on']['workflow_call']['secrets'][name]['required'], False, name)
        for source, job in (('candidate.yml', 'full'), ('full-validation.yml', 'validation')):
            passed = policy.load(self.root / '.github/workflows' / source)['jobs'][job].get('secrets', {})
            forwarded = {name: re.findall(r'secrets\.(\w+)', value) for name, value in passed.items()}
            self.assertEqual(forwarded, {name: [name] for name in read}, source)

    def test_dispatch_and_queue_call_one_full_graph(self):
        caller = policy.load(self.root/'.github/workflows/full-validation.yml')
        self.assertEqual(set(caller['on']), {'workflow_dispatch', 'merge_group'})
        self.assertEqual(caller['jobs']['validation']['uses'], './.github/workflows/ci.yml')
        # cas-9b47: only a manual run forces the full set; a queue entry selects.
        full_set = caller['jobs']['validation']['with']['full-set']
        self.assertIs(self.gh_value(full_set, {'github.event_name': 'workflow_dispatch'}), True)
        self.assertIs(self.gh_value(full_set, {'github.event_name': 'merge_group'}), False)
        # Only a queue entry answers the required check; a red manual full suite never does.
        wrapper = caller['jobs']['fast-validation']['name']
        self.assertEqual(self.gh_value(wrapper, {'github.event_name': 'merge_group'}), 'Fast Validation')
        self.assertNotEqual(self.gh_value(wrapper, {'github.event_name': 'workflow_dispatch'}), 'Fast Validation')
        jobs = self.ci()['jobs']
        common = {'vars.CAS_LANE_SLIM': 'true',
                  'needs.ci-diff.outputs.class': 'rust-touched',
                  'needs.ci-diff.outputs.rust-unaffected': 'false',
                  'needs.ci-diff.outputs.web-check-needed': 'true',
                  'needs.ci-diff.outputs.journeys-check-needed': 'true',
                  'needs.ci-diff.outputs.bridge-check-needed': 'true',
                  'needs.ci-diff.outputs.script-tests-needed': 'true',
                  'needs.ci-diff.outputs.run-fast-validation': 'true',
                  'needs.ci-diff.outputs.mode': 'hosted',
                  'needs.fast-validation-suite-shards.result': 'success'}
        def selected(event, ref):
            context = {**common, 'github.event_name': event, 'github.ref': ref,
                       'inputs.full-set': self.gh_value(full_set, {'github.event_name': event})}
            return {name for name, job in jobs.items() if self.gh_expr(job.get('if', 'true'), context)}
        dispatch = selected('workflow_dispatch', 'refs/heads/main')
        queue = selected('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1')
        # The selecting queue entry adds the workspace compile check; a full set compiles it all.
        self.assertEqual(dispatch, queue - {'test-compile-guard'})
        self.assertTrue({'fast-validation-preflight', 'fast-validation-light',
                         'fast-validation-journeys',
                         'fast-validation-suite-build', 'fast-validation-suite-shards',
                         'fast-validation'}.issubset(dispatch))
        self.assertNotIn('scoped-validation-fast', dispatch)

    def test_queue_runs_selected_tests_while_main_schedule_and_dispatch_run_the_whole_suite_cas_9b47_cas_4d76(self):
        jobs = self.ci()['jobs']
        build, shards = jobs['fast-validation-suite-build'], jobs['fast-validation-suite-shards']
        select = next(s for s in build['steps'] if s.get('id') == 'suite-select')
        archive = next(s for s in build['steps'] if s.get('name') == 'Build full suite archive')
        base = {'steps.job-receipt.outputs.reused': 'false', 'steps.classify-diff.outputs.rust-unaffected': 'false',
                'steps.heavy.outputs.adopted': 'false'}
        queue = 'refs/heads/gh-readonly-queue/main/pr-1'
        for event, ref, full_set, selects in [('push', 'refs/heads/main', False, False), ('merge_group', queue, False, True),
                                              ('merge_group', queue, True, False), ('workflow_dispatch', 'refs/heads/main', True, False),
                                              ('workflow_dispatch', 'refs/heads/main', False, False), ('schedule', 'refs/heads/main', False, False),
                                              ('push', 'refs/tags/v1', False, False), ('push', 'refs/heads/factory/x', False, False)]:
            with self.subTest(event=event, ref=ref, full_set=full_set):
                context = {**base, 'github.event_name': event, 'github.ref': ref, 'inputs.full-set': full_set}
                self.assertEqual(self.gh_expr(select['if'], context), selects)
        # A queue entry selects against its own base.
        self.assertEqual(self.gh_value(select['env']['BASE_SHA'], {'github.event.merge_group.base_sha': 'b' * 40}), 'b' * 40)
        # A selected run archives only its selection; anything else archives the workspace.
        for scope, archives in [('selected', False), ('full', True), ('', True)]:
            self.assertEqual(self.gh_expr(archive['if'], {**base, 'steps.suite-select.outputs.scope': scope}), archives, scope)
        # One workspace compile check, the Test Compile Guard, gates every
        # non-docs queue entry, a version bump included. cas-4d76: a main push
        # archives the whole workspace, so neither runs the guard.
        compiles = [name for name, job in jobs.items() for step in job.get('steps', [])
                    if 'cargo check --workspace --tests' in step.get('run', '')]
        self.assertEqual(compiles, ['test-compile-guard'])
        guard, gate = jobs['test-compile-guard'], jobs['fast-validation']
        self.assertIn('test-compile-guard', gate['needs'])
        required = next(s for s in gate['steps'] if 'SELECTED_SUITE_EVENT' in s.get('env', {}))['env']['SELECTED_SUITE_EVENT']
        for event, ref, full_set, diff_class, runs in [('push', 'refs/heads/main', False, 'version-bump', False),
                                                       ('push', 'refs/heads/main', False, 'rust-touched', False),
                                                       ('merge_group', queue, False, 'version-bump', True),
                                                       ('merge_group', queue, False, 'rust-touched', True),
                                                       ('merge_group', queue, True, 'rust-touched', False),
                                                       ('push', 'refs/tags/v1', False, 'rust-touched', False)]:
            with self.subTest(event=event, ref=ref, full_set=full_set, diff_class=diff_class):
                context = {'github.event_name': event, 'github.ref': ref, 'inputs.full-set': full_set,
                           'needs.ci-diff.outputs.class': diff_class}
                self.assertEqual((self.gh_expr(guard['if'], context), self.gh_value(required, context)), (runs, runs))
        self.assertFalse(self.gh_expr(guard['if'], {'github.event_name': 'merge_group', 'github.ref': queue,
                                                    'needs.ci-diff.outputs.class': 'docs-only'}))
        self.assertEqual((self.gh_value(build['outputs']['suite-scope'], {}), self.gh_value(build['outputs']['shards'], {})),
                         ('full', '[1, 2, 3, 4, 5, 6]'))
        push = {'needs.ci-diff.outputs.class': 'rust-touched', 'needs.ci-diff.outputs.run-fast-validation': 'true',
                'github.event_name': 'push', 'github.ref': 'refs/heads/main'}
        self.assertTrue(self.gh_expr(shards['if'], {**push, 'needs.fast-validation-suite-build.outputs.shards': '[1]'}))
        self.assertFalse(self.gh_expr(shards['if'], {**push, 'needs.fast-validation-suite-build.outputs.shards': '[]'}))
        # Releases gate only on Fast Validation, which a main push proves with the full graph.
        ruleset = json.loads((self.root / 'docs/branch-protection/main-ruleset.json').read_text())
        self.assertEqual([row['context'] for rule in ruleset['rules'] if rule['type'] == 'required_status_checks'
                          for row in rule['parameters']['required_status_checks']], ['Fast Validation'])
        # cas-3169, cas-6187: the doc is live ruleset 20698019: no merge queue, and an `update` rule that
        # only the admin bypass clears (the factory's direct pushes and a release PR's admin merge).
        self.assertEqual(sorted(rule['type'] for rule in ruleset['rules']), ['deletion', 'non_fast_forward', 'required_status_checks', 'update'])
        self.assertEqual(ruleset['bypass_actors'], [{'actor_id': 5, 'actor_type': 'RepositoryRole', 'bypass_mode': 'always'}])

    def test_release_pr_passes_fast_validation_by_its_validated_main_base_never_by_a_rebuild_cas_3169(self):
        """No merge queue vouches for a PR tree, and a release PR changes only release files:
        its check is the cheap main-base admission, read from the base revision, and no
        pipeline lane runs on a release pull request."""
        jobs = self.ci()['jobs']
        fan_in = jobs['fast-validation']
        steps = {step['name']: step for step in fan_in['steps'] if 'name' in step}
        for event, head, head_repo, base, release in [
                ('pull_request', 'release/v9.9.9', 'Richards-LLC/cassy', 'main', True),
                ('pull_request', 'release/v9.9.9', 'someone/fork', 'main', False),
                ('pull_request', 'release/v9.9.9', 'Richards-LLC/cassy', 'staging', False),
                ('pull_request', 'factory/worker', 'Richards-LLC/cassy', 'main', False),
                ('push', 'release/v9.9.9', 'Richards-LLC/cassy', 'main', False)]:
            with self.subTest(event=event, head=head, head_repo=head_repo, base=base):
                context = {'github.event_name': event, 'github.head_ref': head, 'github.base_ref': base,
                           'github.event.pull_request.head.repo.full_name': head_repo, 'github.repository': 'Richards-LLC/cassy',
                           'github.event.repository.default_branch': 'main', 'needs.ci-diff.result': 'success'}
                context['env.RELEASE_PR'] = str(self.gh_expr(fan_in['env']['RELEASE_PR'], context)).lower()
                self.assertEqual(context['env.RELEASE_PR'], str(release).lower())
                # A release PR runs one job, on the heavy slot, and never the classifier or the pipeline behind it.
                self.assertEqual(self.gh_expr(jobs['ci-diff']['if'], context), not release)
                slot = ['self-hosted', 'Linux', 'X64', 'cas-ci-32core']
                self.assertEqual(self.gh_value(fan_in['runs-on'], context), slot if release else 'ubuntu-latest')
                for route, runner in (('local', slot), ('', slot), ('hosted', 'ubuntu-latest')):
                    self.assertEqual(self.gh_value(fan_in['runs-on'], {**context, 'vars.CI_RUNNER_ROUTE': route}),
                                     runner if release else 'ubuntu-latest', route)
                self.assertEqual(self.gh_value(fan_in['runs-on'], {**context, 'github.repository': 'someone/cassy',
                                 'github.event.pull_request.head.repo.full_name': 'someone/cassy'}), 'ubuntu-latest')
                if release:
                    context['needs.ci-diff.result'] = 'skipped'
                admit = steps['Admit a release PR whose main base is validated']
                self.assertEqual(self.gh_expr(admit['if'], context), release)
                guard = steps['Check release PR crate architecture']
                self.assertEqual(self.gh_expr(guard['if'], context), release)
                self.assertFalse(guard.get('continue-on-error'))
                self.assertEqual(self.gh_expr(steps['Check out main for the release PR admission']['if'], context), release)
                if event == 'pull_request':
                    self.assertEqual(self.gh_expr(steps['Admit a pull request that is not a release PR']['if'], context), not release)
                # cas-e63e9: a fork PR that changes code is refused; internal PRs, pushes and docs-only diffs are not.
                fork = event == 'pull_request' and head_repo != 'Richards-LLC/cassy'
                context['env.FORK_PR'] = str(self.gh_expr(fan_in['env']['FORK_PR'], context)).lower()
                self.assertEqual(context['env.FORK_PR'], str(fork).lower())
                refuse = steps['Refuse a fork pull request nothing validated']
                for diff_class in ('rust-touched', 'docs-only'):
                    self.assertEqual(self.gh_expr(refuse['if'], {**context, 'needs.ci-diff.outputs.class': diff_class}),
                                     fork and diff_class != 'docs-only', diff_class)
                # A failed ci-diff fails the check of any PR that is not a release PR.
                self.assertEqual(self.gh_expr(steps['Admit a pull request that is not a release PR']['if'],
                                              {**context, 'needs.ci-diff.result': 'failure'}), not release)
        # The script comes from the base revision with no credentials; it never rebuilds the PR.
        checkout = steps['Check out main for the release PR admission']
        self.assertEqual((checkout['with']['ref'], checkout['with']['persist-credentials']),
                         ('${{ github.event.pull_request.base.sha }}', False))
        self.assertIn('scripts/check-release-pr-admission.sh', steps['Admit a release PR whose main base is validated']['run'])
        pipeline = ('suite-archive-heavy', 'fast-validation-suite-build', 'fast-validation-suite-shards',
                    'fast-validation-light', 'fast-validation-journeys')
        context = {'github.event_name': 'pull_request', 'github.ref': 'refs/pull/1/merge', 'github.repository': 'Richards-LLC/cassy',
                   'github.event.repository.fork': False, 'github.event.repository.default_branch': 'main',
                   'github.base_ref': 'main', 'github.head_ref': 'release/v9.9.9', 'inputs.full-set': False,
                   'needs.ci-diff.result': 'success', 'needs.fast-validation-suite-build.outputs.shards': '[1, 2, 3, 4, 5, 6]',
                   **{f'needs.ci-diff.outputs.{key}': value for key, value in {
                       'class': 'rust-touched', 'rust-unaffected': 'false', 'web-check-needed': 'true',
                       'journeys-check-needed': 'true', 'bridge-check-needed': 'true', 'script-tests-needed': 'true',
                       'run-fast-validation': 'true', 'archive-mode': ''}.items()}}
        self.assertEqual([name for name in pipeline if self.gh_expr(jobs[name].get('if', 'true'), context)], [])
        # cas-e63e9: the refusal fails the job and leaves a reason in the step summary.
        summary = self.root / 'summary.md'
        result = self.run_body(refuse['run'], {'GITHUB_STEP_SUMMARY': str(summary)})
        self.assertEqual((result.returncode, bool(summary.read_text().strip())), (1, True))
        pr = {'github.event_name': 'pull_request', 'github.ref': 'refs/pull/1/merge', 'github.event.repository.default_branch': 'main',
              'steps.classify-diff.outputs.class': 'rust-touched', 'steps.classify-diff.outputs.journeys-check-needed': 'true'}
        for step_id in ('route', 'tree-dedupe'):
            step = next(s for s in jobs['ci-diff']['steps'] if s.get('id') == step_id)
            self.assertFalse(self.gh_expr(step['if'], pr), step_id)

    def test_pull_request_into_main_walks_the_journeys_unless_a_lane_or_release_admission_vouches_cas_614f(self):
        """PR #2860 (an epic into main, 215 web inputs changed) skipped both journeys shards, so main's
        push was the first run to walk them. The job gate admits a same-repository PR into main."""
        jobs = self.ci()['jobs']
        pr = {'github.event_name': 'pull_request', 'github.ref': 'refs/pull/1/merge', 'github.repository': 'Richards-LLC/cassy',
              'github.event.pull_request.head.repo.full_name': 'Richards-LLC/cassy', 'github.event.repository.default_branch': 'main',
              'github.base_ref': 'main', 'github.head_ref': 'epic/themes', 'needs.ci-diff.outputs.class': 'rust-touched',
              'needs.ci-diff.outputs.journeys-check-needed': 'true'}
        for change, expected in [({}, True),
                                 ({'needs.ci-diff.outputs.class': 'hub-web-only'}, True),
                                 ({'needs.ci-diff.outputs.class': 'docs-only', 'needs.ci-diff.outputs.journeys-check-needed': 'false'}, False),
                                 ({'needs.ci-diff.outputs.journeys-check-needed': 'false'}, False),
                                 ({'github.head_ref': 'release/v9.9.9'}, False),
                                 ({'github.head_ref': 'factory/worker'}, False),
                                 ({'github.event.pull_request.head.repo.full_name': 'someone/fork'}, False),
                                 ({'github.base_ref': 'epic/themes'}, False)]:
            with self.subTest(change=change):
                self.assertEqual(self.gh_expr(jobs['fast-validation-journeys']['if'], {**pr, **change}), expected)
        # The rest of the pipeline still never runs on a pull request.
        for name in ('fast-validation-suite-build', 'fast-validation-suite-shards', 'fast-validation-light'):
            self.assertFalse(self.gh_expr(jobs[name].get('if', 'true'), pr), name)
        # A red or cancelled journeys lane fails the required check; a skipped one does not.
        step = next(s for s in jobs['fast-validation']['steps'] if s.get('name') == 'Require the Commander journeys on a pull request')
        self.assertTrue(self.gh_expr(step['if'], pr))
        self.assertFalse(self.gh_expr(step['if'], {**pr, 'github.event_name': 'push'}))
        for result, code in [('success', 0), ('skipped', 0), ('failure', 1), ('cancelled', 1)]:
            with self.subTest(result=result):
                self.assertEqual(self.run_body(step['run'], {'JOURNEYS': result}).returncode, code)

    def test_light_job_keeps_each_folded_lane_gate_and_red_lanes_do_not_hide_later_ones_cas_9037(self):
        """CI tiers, Commander web and Slack bridge share one hosted job; each still
        runs exactly when its own input says so, and after an earlier lane went red."""
        job=self.ci()['jobs']['fast-validation-light']
        lanes={'CI_TIERS_NEEDED':'needs.ci-diff.outputs.rust-unaffected',
               'WEB_NEEDED':'needs.ci-diff.outputs.web-check-needed',
               'BRIDGE_NEEDED':'needs.ci-diff.outputs.bridge-check-needed'}
        gated={lane:[s for s in job['steps'] if f'env.{lane}' in s.get('if','')] for lane in lanes}
        self.assertTrue(all(gated.values()),gated)
        self.assertEqual([s['name'] for steps in gated.values() for s in steps if s.get('continue-on-error')],[],
                         'cas-5642: a red check here stops the landing')
        for rust_unaffected,web,bridge in itertools.product(('true','false'),repeat=3):
            outputs={'needs.ci-diff.outputs.class':'rust-touched','needs.ci-diff.outputs.run-fast-validation':'true',
                     'needs.ci-diff.outputs.rust-unaffected':rust_unaffected,
                     'needs.ci-diff.outputs.web-check-needed':web,'needs.ci-diff.outputs.bridge-check-needed':bridge,
                     'github.event_name':'merge_group','github.ref':'refs/heads/gh-readonly-queue/main/pr-1'}
            env={f'env.{lane}':str(self.gh_value(job['env'][lane],outputs)).lower() for lane in lanes}
            expected={'CI_TIERS_NEEDED':rust_unaffected=='false','WEB_NEEDED':web=='true','BRIDGE_NEEDED':bridge=='true'}
            with self.subTest(rust_unaffected=rust_unaffected,web=web,bridge=bridge):
                self.assertEqual(self.gh_expr(job['if'],outputs),any(expected.values()))
                context={**outputs,**env,'steps.job-receipt.outputs.reused':'false',
                         'steps.ci-tiers-scripts.outcome':'success','steps.web-install.outcome':'success',
                         'steps.build.outcome':'success'}
                for lane,steps in gated.items():
                    self.assertEqual({s['name']:self.gh_expr(s['if'],context) for s in steps},
                                     dict.fromkeys((s['name'] for s in steps),expected[lane]))
        # GitHub implies success() unless an `if` names a status function, so the
        # first step of every later lane must say !cancelled() to run after a red lane.
        for lane in ('WEB_NEEDED','BRIDGE_NEEDED'):
            self.assertIn('!cancelled()',gated[lane][0]['if'])

    def test_six_shards_and_folded_plumbing_preserve_failure_protocol(self):
        jobs=self.ci()['jobs']
        removed={'fast-validation-runner-route','fast-validation-main-push-dedupe',
                 'fast-validation-suite','queue-flake-publication'}
        self.assertTrue(removed.isdisjoint(jobs))
        gate=jobs['fast-validation']
        self.assertEqual(self.gh_value(gate['name'], {'inputs.full-set':True}), 'Full-set gate')
        self.assertTrue({'ci-diff','fast-validation-suite-build',
            'fast-validation-suite-shards'}.issubset(gate['needs']))
        self.assertEqual(self.gh_value(policy.load(self.root/'.github/workflows/full-validation.yml')['jobs']['fast-validation']['name'],
            {'github.event_name':'merge_group'}), 'Fast Validation')
        for name,job in jobs.items():
            dependencies=job.get('needs',[])
            if isinstance(dependencies,str): dependencies=[dependencies]
            self.assertTrue(set(dependencies).issubset(jobs),name)
            self.assertNotIn(name,dependencies)
        self.assertTrue({'archive-mode','run-fast-validation',
            'reuse-source'}.issubset(jobs['ci-diff']['outputs']))
        shards=jobs['fast-validation-suite-shards']
        matrix=shards['strategy']['matrix']['shard']
        # An unselected build (reused, adopted, scheduled, full-set) keeps six shards.
        self.assertEqual(self.gh_value(matrix,{}),list(range(1,7)))
        self.assertEqual(self.gh_value(matrix,{'needs.fast-validation-suite-build.outputs.shards':'[1]'}),[1])
        body=next(s['run'] for s in shards['steps'] if 'SHARD' in s.get('env',{}) and 'INSTA_WORKSPACE_ROOT' in s.get('env',{}))
        bin_dir=self.root/'bin';bin_dir.mkdir()
        python=bin_dir/'python3'
        python.write_text(f'#!{sys.executable}\nimport json,os,sys\n'
            'with open(os.environ["CALLS"],"a") as f: f.write(json.dumps(sys.argv[1:])+"\\n")\n'
            'sys.exit(int(os.environ["NATIVE_STATUS"]) if sys.argv[1].endswith("ci-queue-flakes.py") else 0)\n')
        python.chmod(0o755)
        calls=self.root/'calls'
        for slot,native in itertools.product(range(1,4),(0,1)):
            with self.subTest(slot=slot,native=native):
                calls.write_text('')
                result=self.run_body(body,{'PATH':f'{bin_dir}:{os.environ["PATH"]}', 'CALLS':str(calls),
                    'NATIVE_STATUS':str(native),'SHARD':str(slot),'SHARD_TOTAL':'3','GITHUB_EVENT_NAME':'merge_group',
                    'GITHUB_REF':'refs/heads/gh-readonly-queue/main/pr-1','IMPACT_BASE_SHA':''})
                self.assertEqual(result.returncode,native,result.stderr)
                argv=[json.loads(line) for line in calls.read_text().splitlines()]
                self.assertEqual(len(argv),1)
                self.assertEqual(argv[0][argv[0].index('--shard')+1],f'{slot}/3')
                self.assertNotIn('--filter',argv[0])
        # cas-9b47: a selected suite shard runs the selection's filter and
        # records a selected, not a full-suite, receipt.
        calls.write_text('')
        recorder=self.root/'scripts/ci-test-impact.py';recorder.write_text('');recorder.chmod(0o755)
        result=self.run_body(body,{'PATH':f'{bin_dir}:{os.environ["PATH"]}','CALLS':str(calls),'NATIVE_STATUS':'0',
            'SHARD':'1','SHARD_TOTAL':'1','SUITE_SCOPE':'selected','SUITE_FILTER':'package(cas)',
            'GITHUB_EVENT_NAME':'push','GITHUB_REF':'refs/heads/main','IMPACT_BASE_SHA':''})
        self.assertEqual(result.returncode,0,result.stderr)
        run,record=[json.loads(line) for line in calls.read_text().splitlines()]
        self.assertEqual((run[run.index('--shard')+1],run[run.index('--filter')+1]),('1/1','package(cas)'))
        self.assertEqual(record[record.index('--role')+1],'selected')


    def test_parser_dependency_absence_is_a_hard_failure(self):
        result = subprocess.run([sys.executable, '-S', str(policy.HERE / 'policy.py'), 'job', '.github/workflows/ci.yml', 'fast-validation'], text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)

    def test_real_parser_provisioning_step_reuses_yaml_or_isolates_installation(self):
        step = next(s for s in self.ci()['jobs']['fast-validation-light']['steps']
                    if s.get('name') == 'Test release publication guards')
        # Isolate tool orchestration and the pip boundary. The tier runner
        # fixture runs parsed policy rather than recursively launching itself.
        interpreter = shlex.quote(sys.executable)
        parser = shlex.quote(str(policy.HERE / 'policy.py'))
        for mode in ['present', 'absent', 'venv-failure', 'install-failure']:
            with self.subTest(mode=mode):
                fixture = self.root / mode;fixture.mkdir()
                bin_dir = fixture / 'bin';bin_dir.mkdir()
                runner_temp = fixture / 'runner';runner_temp.mkdir()
                log = fixture / 'calls'
                log.write_text('')
                (bin_dir / 'python3').write_text(f'''#!/usr/bin/env bash
set -euo pipefail
if [[ "$1" == -c ]]; then
  echo import >> "$CALLS"
  [[ "$MODE" == present ]]
elif [[ "$1 $2" == '-m venv' ]]; then
  echo venv >> "$CALLS"
  [[ "$MODE" != venv-failure ]] || exit 1
  mkdir -p "$3/bin"
  cp "$FIXTURE/pip" "$3/bin/pip"
  cp "$FIXTURE/venv-python" "$3/bin/python3"
elif [[ "$1" == scripts/ci-script-tests-for-diff.py ]]; then
  [[ "$*" == 'scripts/ci-script-tests-for-diff.py --all --compare --scope-base verified-base' ]]
  echo tier >> "$CALLS"
  command -v python3 >> "$CALLS"
  {interpreter} {parser} job .github/workflows/ci.yml fast-validation >/dev/null
else
  printf 'unexpected python %s\\n' "$*" >> "$CALLS"
  exit 2
fi
''')
                (fixture / 'pip').write_text('''#!/usr/bin/env bash
set -euo pipefail
printf 'pip %s\\n' "$*" >> "$CALLS"
[[ "$MODE" != install-failure ]]
''')
                (fixture / 'venv-python').write_text('#!/usr/bin/env bash\nexec "$FIXTURE/bin/python3" "$@"\n')
                # cas-a1b0: the pinned linter comes from the root lockfile.
                (bin_dir / 'npm').write_text('#!/usr/bin/env bash\nprintf "npm %s\\n" "$*" >> "$CALLS"\n')
                for child in [*bin_dir.iterdir(), fixture / 'pip', fixture / 'venv-python']:
                    child.chmod(0o755)
                result = self.run_body(step['run'], dict(
                    PATH=f'{bin_dir}:/usr/bin:/bin', RUNNER_TEMP=str(runner_temp),
                    CALLS=str(log), MODE=mode, FIXTURE=str(fixture), BASE_SHA='verified-base'))
                calls = log.read_text().splitlines()
                if mode in ['venv-failure', 'install-failure']:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertNotIn('tier', calls)
                    if mode == 'venv-failure': self.assertEqual(calls, ['import', 'venv'])
                    self.assertNotIn('npm ci --no-audit --no-fund', calls)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    if mode == 'present':
                        self.assertEqual(calls, ['import', 'npm ci --no-audit --no-fund', 'tier', str(bin_dir / 'python3')])
                        self.assertFalse((runner_temp / 'ci-tiers-venv').exists())
                    else:
                        self.assertEqual(calls, ['import', 'venv',
                            'pip install --disable-pip-version-check --quiet -r scripts/ci_tiers/requirements.txt',
                            'npm ci --no-audit --no-fund',
                            'tier', str(runner_temp / 'ci-tiers-venv/bin/python3')])

    def test_parsed_archive_fail_open_contract_and_all_four_mutations(self):
        job = self.ci()['jobs']['suite-archive-heavy']
        source = {'file': '.github/workflows/ci.yml', 'job': 'suite-archive-heavy'}
        probe_i, _ = policy.role(job, 'Verify private self-hosted sccache', source)
        disable_i, _ = policy.role(job, 'Disable sccache for the self-hosted suite archive', source)
        archive_i, _ = policy.role(job, 'Build full suite archive', source)
        def valid(candidate):
            probe, disable = candidate['steps'][probe_i], candidate['steps'][disable_i]
            return probe.get('continue-on-error') is True and disable.get('if') == candidate['steps'][archive_i].get('if') and "echo 'RUSTC_WRAPPER='" in policy.uncomment(disable['run']) and disable_i < archive_i
        self.assertTrue(valid(job), 'positive control for the actual parsed archive contract')
        changed = copy.deepcopy(job);changed['steps'][probe_i].pop('continue-on-error')
        self.assertFalse(valid(changed), 'legacy removed probe fail-open mutation')
        changed = copy.deepcopy(job);changed['steps'][disable_i]['if'] = 'false'
        self.assertFalse(valid(changed), 'wrapper clear skipped while the archive builds')
        changed = copy.deepcopy(job);changed['steps'][disable_i]['run'] = changed['steps'][disable_i]['run'].replace('RUSTC_WRAPPER=', 'RUSTC_WRAPPER=sccache')
        self.assertFalse(valid(changed), 'legacy restored compiler wrapper mutation')
        # Reordering mutates the real steps list, then resolves actual positions.
        changed = copy.deepcopy(job);changed['steps'][disable_i], changed['steps'][archive_i] = changed['steps'][archive_i], changed['steps'][disable_i]
        actual_disable, _ = policy.role(changed, 'Disable sccache for the self-hosted suite archive', source)
        actual_archive, _ = policy.role(changed, 'Build full suite archive', source)
        self.assertGreater(actual_disable, actual_archive)

    def test_preflight_restores_only_receipted_cli(self):
        job = self.ci()['jobs']['fast-validation-preflight']
        restore = next(step for step in job['steps'] if step.get('id') == 'cli-restore')
        publication = next(step for step in job['steps'] if step.get('id') == 'cli-publish')
        receipt = next(step for step in job['steps'] if step.get('id') == 'job-receipt')
        self.assertEqual(receipt['with']['requires-artifact'], publication['with']['name'])
        binary = self.root/'producer-cas'
        bin_dir = self.root/'bin'; bin_dir.mkdir()
        calls = self.root/'downloads'
        gh = bin_dir/'gh'
        gh.write_text('''#!/usr/bin/env python3
import os, pathlib, shutil, sys
args = sys.argv[1:]
if args[args.index('--name')+1] != os.environ['ARTIFACT_NAME']: sys.exit(2)
with open(os.environ['DOWNLOADS'], 'a') as log: log.write(args[2]+'\\n')
if os.environ['AVAILABLE'] != 'true': sys.exit(1)
out = pathlib.Path(args[args.index('--dir')+1]); out.mkdir(parents=True, exist_ok=True)
shutil.copyfile(os.environ['PRODUCER_CLI'], out/'cas')
''')
        gh.chmod(0o755)
        sleep = bin_dir/'sleep'
        sleep.write_text('#!/bin/sh\nexit 0\n')
        sleep.chmod(0o755)
        build = next(s for s in job['steps'] if shlex.split(s.get('run', ''))[-5:] == ['cargo', 'build', '-p', 'cas', '--no-default-features'])
        for cached, available, runnable, expected_run in [
            ('', True, True, ''),
            ('100', True, True, '100'),
            ('invalid', True, True, ''),
            ('100', False, True, ''),
            ('100', True, False, ''),
        ]:
            with self.subTest(cached=cached, available=available, runnable=runnable):
                binary.write_text('#!/bin/sh\nexit '+('0' if runnable else '1')+'\n')
                case = {'steps.job-receipt.outputs.reused': 'true' if cached else 'false',
                        'steps.job-receipt.outputs.producer_run': cached}
                output = self.root/'cli-output'; output.write_text('')
                calls.unlink(missing_ok=True)
                runner_temp = self.root/'runner-temp'; runner_temp.mkdir(exist_ok=True)
                values = {key: str(self.gh_value(value, case)) for key, value in restore['env'].items()}
                result = self.run_body(restore['run'], {**values, 'GITHUB_OUTPUT': str(output),
                    'RUNNER_TEMP': str(runner_temp), 'GITHUB_REPOSITORY': 'fixture/repo', 'PATH': str(bin_dir)+os.pathsep+os.environ['PATH'],
                    'DOWNLOADS': str(calls), 'AVAILABLE': str(available).lower(), 'PRODUCER_CLI': str(binary),
                    'ARTIFACT_NAME': publication['with']['name']})
                self.assertEqual(result.returncode, 0, result.stdout+result.stderr)
                outputs = dict(line.split('=', 1) for line in output.read_text().splitlines())
                restored = bool(expected_run)
                self.assertEqual(outputs.get('restored'), str(restored).lower())
                self.assertEqual((runner_temp/'preflight-cli/cas').exists(), restored)
                if restored:
                    self.assertEqual(calls.read_text().strip(), expected_run)
                    self.assertEqual(subprocess.run([runner_temp/'preflight-cli/cas', '--version']).returncode, 0)
                route = {**case, 'steps.cli-restore.outputs.restored': outputs['restored'],
                         'steps.classify-diff.outputs.rust-unaffected': 'false',
                         'needs.ci-diff.outputs.run-fast-validation': 'false'}
                self.assertEqual(self.gh_expr(build['if'], route), not restored)

    def test_release_ships_only_the_executable_the_prebuild_audited_cas_f0e7(self):
        prebuild = {s.get('name'): s for s in policy.load(self.root / '.github/workflows/release-prebuild.yml')['jobs']['build']['steps']}
        release = {s.get('name'): s for s in policy.load(self.root / '.github/workflows/release.yml')['jobs']['audit-linux']['steps']}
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

    def test_checkpoint_cancels_older_tip_but_never_candidate_or_main(self):
        def group(concurrency, context):
            return re.sub(r'\$\{\{.*?\}\}', lambda m: str(self.gh_value(m.group(), context)),
                          concurrency['group'])

        workflow = self.ci()
        lane = policy.load(self.root / '.github/workflows/lane.yml')
        jobs = workflow['jobs']
        self.assertEqual(lane['concurrency'], {'group': 'lane-${{ github.ref }}', 'cancel-in-progress': True})
        older = {'github.event_name': 'push', 'github.ref': 'refs/heads/factory/fixture',
                 'github.sha': 'a' * 40, 'github.run_id': '1'}
        tip = {**older, 'github.sha': 'b' * 40, 'github.run_id': '2'}
        candidate = {**older, 'github.ref': f"refs/heads/factory/candidate/fixture/{older['github.sha']}",
                     'github.run_id': '3'}
        self.assertEqual(group(lane['concurrency'], older), group(lane['concurrency'], tip))
        candidate_workflow = policy.load(self.root / '.github/workflows/candidate.yml')
        self.assertFalse(self.gh_expr(candidate_workflow['concurrency']['cancel-in-progress'], candidate))
        groups = [candidate_workflow['concurrency'], workflow['concurrency'],
                  jobs['scoped-validation-fast']['concurrency'], jobs['fast-validation']['concurrency']]
        self.assertEqual(len({group(c, candidate) for c in groups}), len(groups))
        self.assertNotIn(group(lane['concurrency'], tip), {group(c, candidate) for c in groups})

        rollup = jobs['fast-validation']['concurrency']
        for event, ref in [('workflow_dispatch', 'refs/heads/main'), ('push', 'refs/heads/epic/ordinary'),
                           ('push', 'refs/heads/main'), ('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1')]:
            with self.subTest(event=event, ref=ref):
                first = {**older, 'github.event_name': event, 'github.ref': ref}
                second = {**first, 'github.run_id': '2'}
                self.assertFalse(self.gh_expr(workflow['concurrency']['cancel-in-progress'], first))
                # cas-e5b2: a later main push never cancels a landed commit's rollup.
                for concurrency in (workflow['concurrency'], rollup):
                    self.assertNotEqual(group(concurrency, first), group(concurrency, second))
                if ref == 'refs/heads/main':
                    scoped = jobs['scoped-validation-fast']['concurrency']
                    self.assertNotEqual(group(scoped, first), group(scoped, second))
                    self.assertFalse(self.gh_expr(scoped['cancel-in-progress'], first))

        pr = {**older, 'github.event_name': 'pull_request', 'github.ref': 'refs/pull/42/merge',
              'github.event.pull_request.number': 42}
        self.assertTrue(self.gh_expr(rollup['cancel-in-progress'], pr))
        self.assertEqual(group(rollup, pr), group(rollup, {**pr, 'github.sha': tip['github.sha']}))
        main = {**older, 'github.ref': 'refs/heads/main', 'github.run_id': '42'}
        self.assertNotEqual(group(rollup, pr), group(rollup, main))

        caller = policy.load(self.root / '.github/workflows/full-validation.yml')
        self.assertNotIn('concurrency', caller)

    @staticmethod
    def gh_value(expression, context):
        """Evaluate a GitHub expression over a flat context mapping."""
        import re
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

    def test_cached_full_jobs_skip_work_but_republish_their_evidence(self):
        jobs=self.ci()['jobs']
        cached=[]
        for name,job in jobs.items():
            restores=[s for s in job.get('steps',[]) if s.get('id')=='job-receipt']
            if not restores: continue
            cached.append(name)
            for shard in job.get('strategy',{}).get('matrix',{}).get('shard',[None]):
                for step in job['steps']:
                    # Cheap classification and trust checks still execute.
                    if (step.get('id') in ('job-receipt','classify-diff','cli-restore') or
                        step.get('uses', '').startswith('actions/checkout@') or
                        'SELF_HOSTED_ENABLED' in step.get('env',{})):
                        continue
                    context={'inputs.full-set':True,'steps.job-receipt.outputs.reused':'true',
                        'steps.cli-restore.outputs.restored':'true',
                        'github.event_name':'merge_group','github.ref':'refs/heads/gh-readonly-queue/main/pr-1'}
                    runs=self.gh_expr(step.get('if','true'),context)
                    evidence=(step.get('id') in ('cli-artifact','cli-publish') or
                        step.get('with',{}).get('phase')=='save')
                    self.assertEqual(runs,evidence,(name,shard,step))
        self.assertEqual(len(cached),5)
        # Cross-run archive reuse must point consumers at its original run.
        build, shards = jobs['fast-validation-suite-build'], jobs['fast-validation-suite-shards']
        download = next(s for s in shards['steps'] if s.get('uses', '').startswith('actions/download-artifact@'))
        self.assertEqual(download['with']['run-id'], '${{ needs.fast-validation-suite-build.outputs.producer-run || github.run_id }}')
        upload = next(s for s in build['steps'] if s.get('uses', '').startswith('actions/upload-artifact@'))
        restore = next(s for s in shards['steps'] if s.get('id') == 'job-receipt')
        full = 'fast-validation-suite-archive'
        self.assertEqual(self.gh_value(download['with']['name'], {}), full)
        for scope, expected in [('selected', full + '-selected'), ('full', full), ('', full)]:
            source = {'steps.suite-select.outputs.scope': scope}
            name = self.gh_value(build['outputs']['archive-name'], source)
            self.assertEqual(name, expected)
            self.assertEqual(self.gh_value(upload['with']['name'], source), expected)
            consumer = {'github.event_name': 'merge_group', 'needs.fast-validation-suite-build.outputs.archive-name': name,
                        'needs.fast-validation-suite-build.outputs.suite-scope': self.gh_value(build['outputs']['suite-scope'], source)}
            self.assertEqual(self.gh_value(download['with']['name'], consumer), expected)
            self.assertEqual(self.gh_expr(restore['if'], consumer), scope != 'selected')

    def test_only_candidates_run_the_full_factory_pipeline(self):
        lane = policy.load(self.root / '.github/workflows/lane.yml')
        ci = self.ci()
        self.assertEqual((lane['name'], ci['name']), ('CI', 'CI'), 'ci_completed and the CI watcher select runs by name')
        for source in ('ci.yml', 'release.yml', 'lane.yml'):
            self.assertNotIn('cas-lane-light', (self.root / '.github/workflows' / source).read_text(), source)
        # cas-46b9: candidate refs never reach lane.yml; candidate.yml calls the
        # same full graph under the same workflow and job names.
        self.assertEqual(lane['on'], {'push': {'branches': ['factory/**', '!factory/candidate/**']}})
        candidate = policy.load(self.root / '.github/workflows/candidate.yml')
        self.assertEqual(candidate['name'], 'CI')
        self.assertEqual(candidate['on'], {'push': {'branches': ['factory/candidate/**']}})
        self.assertEqual(list(candidate['jobs']), ['full'])
        self.assertEqual(list(lane['jobs']), ['light'])
        light = lane['jobs']['light']
        self.assertEqual(light['runs-on'], 'ubuntu-latest')
        self.assertEqual(light['name'], 'Scoped Validation (fast)')
        self.assertNotIn('uses', light)
        self.assertNotIn('secrets', light)
        checkout, classify, checks, docs = light['steps']
        self.assertEqual(checkout['with']['fetch-depth'], 0)
        self.assertEqual(classify['uses'], './.github/actions/classify-required-diff')
        self.assertIn('git diff --check', checks['run'])
        self.assertIn('release-gate.sh --fast-rows', checks['run'])
        self.assertNotRegex(checks['run'], r'cargo |nextest|suite-archive')
        self.assertEqual(docs['run'], ci['jobs']['docs-lint']['steps'][-1]['run'])
        for diff in ('docs-only', 'rust-touched'):
            ctx = {'steps.classify-diff.outputs.class': diff}
            self.assertTrue(self.gh_expr(checks.get('if', 'true'), ctx))
            self.assertEqual(self.gh_expr(docs['if'], ctx), diff == 'docs-only')
        # cas-8ac3: a landing candidate runs the whole Rust tier; a lane tip keeps its diff class.
        classify = policy.load(policy.ROOT / '.github/actions/classify-required-diff/action.yml')['runs']['steps'][0]
        on_ref = lambda ref: self.gh_expr(classify['env']['LANDING_CANDIDATE'], {'github.ref': ref})
        self.assertTrue(on_ref('refs/heads/factory/candidate/fixture/' + 'a' * 40))
        self.assertFalse(on_ref('refs/heads/factory/fixture'))
        self.assertNotIn('factory/**', ci['on']['push']['branches'])
        self.assertIn('workflow_call', ci['on'])
        self.assertNotIn('pull_request_target', ci['on'])
        full = candidate['jobs']['full']
        self.assertEqual(full['name'], 'Full lane')
        self.assertEqual(full['uses'], './.github/workflows/ci.yml')
        for job in (light, full):
            self.assertTrue(self.gh_expr(job['if'], {'github.event.deleted': False}))
            self.assertFalse(self.gh_expr(job['if'], {'github.event.deleted': True}))
        # GitHub validates every callee job, including jobs skipped on a lane.
        authority = {'none':0,'read':1,'write':2}
        for name,job in ci['jobs'].items():
            for permission,value in job.get('permissions',ci['permissions']).items():
                self.assertLessEqual(authority[value],authority[full['permissions'].get(permission,'none')],
                                     f'{name} requests {permission}:{value} above the reusable caller ceiling')
        context = {'github.event_name': 'push', 'github.repository': 'Richards-LLC/cassy', 'github.run_attempt': '1',
                   'github.event.repository.fork': False, 'github.event.repository.default_branch': 'main',
                   'inputs.full-set': False, 'needs.ci-diff.result': 'success',
                   'needs.fast-validation-suite-build.outputs.shards': '[1, 2, 3, 4, 5, 6]',
                   **{f'needs.ci-diff.outputs.{key}': value for key, value in {
                       'class': 'rust-touched', 'rust-unaffected': 'false', 'web-check-needed': 'true',
                       'journeys-check-needed': 'true', 'bridge-check-needed': 'true', 'script-tests-needed': 'true',
                       'run-fast-validation': 'true', 'archive-mode': 'self-hosted'}.items()}}
        def selected(ref):
            ctx = {**context, 'github.ref': ref}
            return {name for name, job in ci['jobs'].items() if self.gh_expr(job.get('if', 'true'), ctx)}
        main, factory = selected('refs/heads/main'), selected('refs/heads/factory/candidate/w/abc')
        self.assertTrue({'suite-archive-heavy', 'fast-validation-suite-build', 'fast-validation-suite-shards',
                         'fast-validation-light', 'fast-validation-journeys', 'fast-validation'}.issubset(main))
        # The candidate adds only its no-build rows and script suites.
        self.assertEqual((factory - main, main - factory), ({'scoped-validation-fast'}, set()))
        reuse = next(step for step in ci['jobs']['ci-diff']['steps'] if step.get('id') == 'journeys-dedupe')
        lookup_context = {**context, 'steps.classify-diff.outputs.class': 'rust-touched',
                          'steps.classify-diff.outputs.journeys-check-needed': 'true'}
        self.assertTrue(self.gh_expr(reuse['if'], {**lookup_context, 'github.ref': 'refs/heads/main'}))
        self.assertFalse(self.gh_expr(reuse['if'], {**lookup_context, 'github.ref': 'refs/tags/v9.99.7'}))
        with_pr_proof = {**context, 'github.ref': 'refs/heads/main',
                         'needs.ci-diff.outputs.journeys-prior-url': 'https://github.com/Richards-LLC/cassy/actions/runs/52360511933'}
        self.assertEqual({name for name in main if not self.gh_expr(ci['jobs'][name].get('if', 'true'), with_pr_proof)},
                         {'fast-validation-journeys'})
        factory_proof = {**context, 'github.ref': 'refs/heads/main',
                         'needs.ci-diff.outputs.run-fast-validation': 'false'}
        self.assertTrue(self.gh_expr(ci['jobs']['fast-validation-journeys']['if'], factory_proof))
        self.assertFalse(self.gh_expr(ci['jobs']['fast-validation-suite-build']['if'], factory_proof))
        self.assertFalse(self.gh_expr(ci['jobs']['fast-validation-journeys']['if'],
                                      {**factory_proof, 'needs.ci-diff.outputs.journeys-prior-url':
                                       'https://github.com/example/repo/actions/runs/792'}))
        for step_id in ('route', 'tree-dedupe'):
            step = next(s for s in ci['jobs']['ci-diff']['steps'] if s.get('id') == step_id)
            self.assertTrue(self.gh_expr(step['if'], {**context, 'github.ref': 'refs/heads/factory/candidate/w/abc',
                                                      'steps.classify-diff.outputs.class': 'rust-touched'}), step_id)
        # cas-4d76, cas-2759: only the suite archive, the suite shards and a release PR's one Fast Validation job use a heavy slot.
        for name, job in ci['jobs'].items():
            if name not in ('suite-archive-heavy', 'fast-validation-suite-shards', 'fast-validation'):
                self.assertNotIn('cas-ci-32core', json.dumps(job.get('runs-on', '')), name)

    def test_main_and_candidate_pushes_compile_cas_once_on_one_warm_incremental_heavy_slot_cas_4d76_cas_ceca(self):
        """cas-4d76: a main push compiled cas about six times in parallel. Now
        the suite archive is its one compile: on one capped, incremental heavy
        slot, or on the hosted takeover when the slot is busy or offline.
        cas-ceca: a candidate compiles the same way."""
        jobs = self.ci()['jobs']
        archive, heavy = jobs['fast-validation-suite-build'], jobs['suite-archive-heavy']
        build = next(step for step in archive['steps'] if step.get('name') == 'Build full suite archive')
        # The heavy slot's archive is adopted in place of the hosted build: same inputs.
        self.assertEqual(next(step for step in heavy['steps'] if step.get('name') == 'Build full suite archive')['env']['BUILD'], build['run'])
        # cas-bc38: the hosted 16 GB runner builds one rustc at a time so the two
        # cas lib compiles stop overlapping; the slot keeps its own, wider cap.
        self.assertEqual(archive['env']['CARGO_BUILD_JOBS'], '1')
        # cas-c27e: the one cas rustc peaks at 13-15 GB, past the VM's 16 GB RAM +
        # 3 GB swap; the VM died as "runner received a shutdown signal". Swap is
        # on before any step that compiles, under the same conditions as them.
        names = [step.get('name') for step in archive['steps']]
        swap = next(step for step in archive['steps'] if step.get('name') == 'Add swap for the cas compile')
        self.assertIn('swapon', swap['run'])
        self.assertLess(names.index(swap['name']), min(names.index('Select affected suite tests'), names.index('Build full suite archive')))
        self.assertEqual(swap['if'], build['if'].replace(" && steps.suite-select.outputs.scope != 'selected'", ''))
        shared ={k: v for k, v in archive['env'].items() if k != 'CARGO_BUILD_JOBS'}
        self.assertEqual({k: heavy['env'][k] for k in shared}, shared)
        self.assertEqual(heavy['env']['CARGO_INCREMENTAL'], '1')
        # The heavy unit sets the slot's share of 32 CPUs; a workflow value would override it.
        self.assertNotIn('CARGO_BUILD_JOBS', heavy['env'])
        self.assertEqual(heavy['runs-on'], ['self-hosted', 'Linux', 'X64', 'cas-ci-32core'])
        # One slot: one slot-wide group per class, never one per run; a factory
        # build waits apart so it never replaces a waiting main build.
        # cas-4939: more slots (route's heavy-slots) give each run its own group.
        for ref, group in (('refs/heads/main', 'soundwave-suite-archive'),
                           ('refs/heads/gh-readonly-queue/main/pr-1', 'soundwave-suite-archive'),
                           ('refs/heads/factory/candidate/w/abc', 'soundwave-suite-archive-branch')):
            self.assertEqual(self.gh_value(heavy['concurrency']['group'], {'github.ref': ref, 'github.run_id': '1'}), group)
            self.assertEqual(self.gh_value(heavy['concurrency']['group'], {'github.ref': ref, 'github.run_id': '1',
                                                                          'needs.ci-diff.outputs.heavy-slots': '2'}), 'soundwave-suite-archive-run-1')
        self.assertEqual(jobs['ci-diff']['outputs']['heavy-slots'], '${{ steps.route.outputs.heavy-slots }}')
        self.assertIs(heavy['concurrency']['cancel-in-progress'], False)
        self.assertNotIn('suite-archive-heavy', jobs['fast-validation']['needs'])
        # Deleted jobs (cas-3222: 0 unique catches) stay deleted.
        self.assertTrue({'fast-validation-docs', 'clippy', 'macos-check', 'fast-validation-suite-cache'}.isdisjoint(jobs))
        route = next(s for s in jobs['ci-diff']['steps'] if s.get('id') == 'route')['run']
        output = self.root / 'route.output'
        compiles = re.compile(r'\bcargo (build|check|clippy|test|doc|nextest archive)\b|run-verified-tests\.sh test|ci-test-impact\.py lane')
        for ref in ('refs/heads/main', 'refs/heads/factory/candidate/w/abc'):
            push = {'EVENT_NAME': 'push', 'REF': ref, 'GITHUB_REF': ref, 'REPOSITORY': 'Richards-LLC/cassy',
                    'SELF_HOSTED_ENABLED': '', 'GITHUB_OUTPUT': str(output)}
            output.write_text('')
            result = self.run_body(route, {**push, **self.route_env()})
            self.assertEqual(result.returncode, 0, result.stderr)
            mode = dict(line.split('=', 1) for line in output.read_text().splitlines())['archive-mode']
            self.assertEqual(mode, 'self-hosted', ref)
            # Operator, 9:30 AM ET Dec 3: no push waits on the slot. While another
            # run holds it, this push builds hosted at once.
            output.write_text('')
            result = self.run_body(route, {**push, **self.route_env(busy=True)})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(dict(line.split('=', 1) for line in output.read_text().splitlines()), {'archive-mode': 'hosted'})
            context = {'github.event_name': 'push', 'github.ref': ref, 'github.repository': 'Richards-LLC/cassy', 'github.run_attempt': '1',
                       'github.event.repository.fork': False, 'github.event.repository.default_branch': 'main',
                       'inputs.full-set': False, 'needs.ci-diff.result': 'success',
                       **{f'needs.ci-diff.outputs.{key}': value for key, value in {
                           'class': 'rust-touched', 'rust-unaffected': 'false', 'web-check-needed': 'true',
                           'journeys-check-needed': 'true', 'bridge-check-needed': 'true', 'script-tests-needed': 'true',
                           'run-fast-validation': 'true', 'archive-mode': mode}.items()},
                       'steps.job-receipt.outputs.reused': 'false', 'steps.classify-diff.outputs.rust-unaffected': 'false',
                       'steps.late.outputs.skip': 'false', 'steps.cli-restore.outputs.restored': 'false'}
            def compilers(adopted):
                ctx = {**context, 'steps.heavy.outputs.adopted': adopted}
                return {name for name, job in jobs.items() if self.gh_expr(job.get('if', 'true'), ctx)
                        for step in job.get('steps', [])
                        if compiles.search(step.get('run', '') + step.get('env', {}).get('BUILD', ''))
                        and self.gh_expr(step.get('if', 'true'), ctx)}
            self.assertEqual(compilers('true'), {'suite-archive-heavy'}, ref)
            self.assertEqual(compilers('false'), {'fast-validation-suite-build', 'suite-archive-heavy'},
                             'the hosted takeover compiles only when the slot produced no archive')

    def test_factory_push_runs_no_build_rows_once_and_no_scoped_rust_cas_ceca(self):
        jobs = self.ci()['jobs']
        def runs(job, name, diff_class, event='push', ref='refs/heads/factory/w'):
            context = {'needs.ci-diff.outputs.class': diff_class, 'github.event_name': event, 'github.ref': ref,
                       'needs.ci-diff.outputs.script-tests-needed': 'false',
                       'needs.ci-diff.outputs.rust-unaffected': 'false', 'inputs.full-set': False,
                       'needs.ci-diff.result': 'success',
                       'github.base_ref': 'epic/x', 'github.event.repository.default_branch': 'main'}
            step = next(s for s in jobs[job]['steps'] if s.get('name') == name)
            return self.gh_expr(jobs[job]['if'], context) and self.gh_expr(step.get('if', 'true'), context)
        rows = 'Run no-build release gate rows'
        for diff_class, owner in (('docs-only', 'docs-lint'), ('rust-touched', 'scoped-validation-fast')):
            self.assertEqual([job for job in ('docs-lint', 'scoped-validation-fast', 'scoped-validation')
                              if runs(job, rows, diff_class)], [owner], diff_class)
        # A factory push's Rust, web and bridge checks are Fast Validation's.
        fast = jobs['scoped-validation-fast']['steps']
        self.assertEqual([s for s in fast if s.get('uses') == './.github/actions/setup-rust-linux'
                          or s.get('working-directory') or 'cargo ' in s.get('run', '')], [])
        self.assertTrue(runs('scoped-validation', rows, 'rust-touched', event='pull_request', ref='refs/pull/1/merge'))
        # Factory fast rows already lint the same Markdown diff. Other events
        # retain the standalone lint instead of losing their only owner.
        self.assertFalse(runs('docs-lint', 'Markdown lint', 'docs-only'))
        for event in ['pull_request', 'merge_group']:
            self.assertTrue(runs('docs-lint', 'Markdown lint', 'docs-only', event=event, ref='refs/pull/1/merge'))
        step = next(s for s in fast if s.get('name') == rows)
        bin_dir = self.root / 'bin';bin_dir.mkdir()
        calls = self.root / 'fast-rows.args'
        npm = bin_dir / 'npm'
        npm.write_text('#!/bin/sh\nexit 0\n')
        npm.chmod(0o755)
        gate = self.root / 'scripts/release-gate.sh'
        gate.parent.mkdir(parents=True, exist_ok=True)
        gate.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$CALLS"\nexit "${GATE_STATUS:-0}"\n')
        gate.chmod(0o755)
        for base, expected in [('comparison-base', 'comparison-base'),
                               ('', 'origin/main'), ('0' * 40, 'origin/main')]:
            with self.subTest(fast_rows_base=base):
                result = self.run_body(step['run'], dict(
                    PATH=f'{bin_dir}:{os.environ["PATH"]}', CALLS=str(calls),
                    BASE_SHA=base, ZERO_BASE_REF='origin/main'))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(calls.read_text().splitlines(), ['--fast-rows', '--base', expected])
        failed = self.run_body(step['run'], dict(
            PATH=f'{bin_dir}:{os.environ["PATH"]}', CALLS=str(calls),
            BASE_SHA='comparison-base', ZERO_BASE_REF='origin/main', GATE_STATUS='1'))
        self.assertNotEqual(failed.returncode, 0, 'failed rows must fail CI admission')

    def test_release_fixtures_run_only_for_scripts_changes(self):
        scripts = ['test-release.sh', 'test-release-publish.sh', 'test-install-on-publish.sh', 'test-hub-pin.sh']
        calls = self.root / 'fixture-calls'
        for name in scripts:
            script = self.root / 'scripts' / name
            script.parent.mkdir(parents=True, exist_ok=True)
            script.write_text('#!/usr/bin/env bash\nprintf "%s\\n" "${0##*/}" >> "$CALLS"\n'
                              '[[ "${FAIL_FIXTURE:-}" != "${0##*/}" ]]\n')
            script.chmod(0o755)
        # Pre-push runs this suite with Git's repository-local variables set.
        # Keep both fixture Git commands and workflow bodies in this repository.
        environment = os.environ.copy()
        for key in subprocess.check_output(['git', 'rev-parse', '--local-env-vars'], text=True).splitlines():
            environment.pop(key, None)
        def git(*args):
            return subprocess.check_output(['git', '-C', str(self.root), *args], env=environment, text=True).strip()
        def run(step, base, failing=''):
            return subprocess.run([shutil.which('bash'), '-euo', 'pipefail', '-c', step['run']],
                                  cwd=self.root, env={**environment, 'HOME': str(self.root),
                                  'BASE_SHA': base, 'CALLS': str(calls), 'FAIL_FIXTURE': failing},
                                  text=True, capture_output=True)
        git('init', '-q')
        git('config', 'user.name', 'CI fixture')
        git('config', 'user.email', 'fixture@example.test')
        git('add', '.')
        git('commit', '-qm', 'base')
        for changed, expected in [('scripts/fixture.sh', scripts), ('docs/fixture.md', []),
                                  ('.github/workflows/fixture.yml', [])]:
            base = git('rev-parse', 'HEAD')
            path = self.root / changed
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('fixture\n')
            git('add', changed)
            git('commit', '-qm', changed)
            with self.subTest(changed=changed):
                job = policy.load(self.root / '.github/workflows/ci.yml')['jobs']['scoped-validation']
                steps = [s for s in job['steps'] if './scripts/test-release.sh' in s.get('run', '')]
                self.assertEqual(len(steps), 1, 'release fixtures must be wired once in the existing scoped job')
                step = steps[0]
                calls.write_text('')
                result = run(step, base)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(calls.read_text().splitlines(), expected)
                if expected:
                    calls.write_text('')
                    result = run(step, base, scripts[1])
                    self.assertNotEqual(result.returncode, 0, 'a red fixture must redden the lane')
                    self.assertEqual(calls.read_text().splitlines(), scripts[:2])

    def test_every_cache_summary_call_has_its_executable_skew_guard(self):
        sources = ['.github/actions/setup-rust-linux/action.yml', '.github/workflows/ci.yml', '.github/workflows/release.yml']
        def counts():
            values = [node for source in sources for node in policy.nodes(policy.resolve(self.root, {'file': source})) if isinstance(node, str)]
            bodies = [policy.uncomment(value) for value in values]
            return sum(body.count('./scripts/ci-sccache-summary.sh "') for body in bodies), sum(body.count('if [[ -x ./scripts/ci-sccache-summary.sh ]]; then') for body in bodies)
        invocations, guards = counts()
        self.assertGreater(invocations, 0);self.assertEqual(invocations, guards)
        data = self.ci()
        step = next(s for s in data['jobs']['fast-validation-preflight']['steps'] if 'if [[ -x ./scripts/ci-sccache-summary.sh' in s.get('run', ''))
        step['run'] = step['run'].replace('if [[ -x ./scripts/ci-sccache-summary.sh ]]; then', 'if true; then')
        self.write('.github/workflows/ci.yml', data)
        self.assertNotEqual(*counts())

    def run_body(self, body, values, cwd=None):
        environment = os.environ.copy();environment.update(values)
        environment['HOME'] = str(self.root)
        # Resolve the host-selected Bash before fixture PATH isolation. On
        # Darwin /usr/bin:/bin otherwise replaces Homebrew Bash with Bash 3.2,
        # which cannot execute these Ubuntu workflow bodies (e.g. mapfile).
        bash = shutil.which('bash')
        return subprocess.run([bash, '-euo', 'pipefail', '-c', body], env=environment, cwd=cwd or self.root, capture_output=True, text=True)

    def dependency_fixture(self):
        commands = self.root / 'bin'; commands.mkdir()
        scripts = {
            'gcc': ':', 'mold': ':', 'npm': ':', 'python3': ':',
            'sudo': '[[ "$*" == "-n true" ]] || exit 100',
            'node': 'echo /fixture/chrome',
            'ldd': 'echo "libfixture.so => ${LIBRARY:-/lib/libfixture.so}"',
            'npx': 'echo "$*" >> "$CALLS"; [[ "$*" != *--with-deps* ]]',
        }
        for name, body in scripts.items():
            command = commands / name
            command.write_text('#!/bin/bash\n' + body + '\n'); command.chmod(0o755)
        calls = self.root / 'calls'; calls.touch()
        return {'PATH': f'{commands}:/usr/bin:/bin', 'CALLS': str(calls),
                'SHARD': '1', 'GITHUB_WORKSPACE': str(self.root)}

    def test_installed_linkers_skip_unavailable_ubuntu_mirrors(self):
        values = self.dependency_fixture()
        setup = policy.load(self.root / '.github/actions/setup-rust-linux/action.yml')
        prebuild = policy.load(self.root / '.github/workflows/release-prebuild.yml')
        linker = next(s for s in setup['runs']['steps']
                      if s.get('uses') == './.github/actions/setup-linux-linker')
        release_linker = next(s for s in prebuild['jobs']['build']['steps']
                              if s.get('uses') == linker.get('uses'))
        self.assertEqual(release_linker['uses'], linker['uses'])
        action = policy.load(self.root / linker['uses'] / 'action.yml')
        result = self.run_body(action['runs']['steps'][0]['run'], values)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_browser_setup_installs_system_packages_only_for_missing_libraries(self):
        values = self.dependency_fixture()
        jobs = self.ci()['jobs']
        bodies = [next(s['run'] for s in jobs['fast-validation-light']['steps']
                       if s.get('env', {}).get('VISUAL_QA_ARTIFACT_DIR')),
                  next(s['run'] for s in jobs['fast-validation-journeys']['steps']
                       if s.get('working-directory') == 'hub-web')]
        for body, missing in itertools.product(bodies, (False, True)):
            with self.subTest(missing=missing, body=body[:25]):
                calls = Path(values['CALLS']); calls.write_text('')
                result = self.run_body(body, {**values, 'GREP': 'HUB-J1', 'LIBRARY': 'not found' if missing else '/lib/libfixture.so'})
                self.assertEqual(result.returncode, 0, result.stderr)
                argv = [shlex.split(line) for line in calls.read_text().splitlines()]
                self.assertEqual(['playwright', 'install-deps', 'chromium'] in argv, missing)

    def rustup_fixture(self, state):
        fixture = self.root / state
        fixture.mkdir()
        rustup_home = fixture / 'rustup'; rustup_home.mkdir()
        bin_dir = fixture / 'bin'; bin_dir.mkdir()
        # Exercise the actual shell helper with the host's POSIX file locks,
        # without requiring Linux's flock executable on Darwin.
        flock = bin_dir / 'flock'
        flock.write_text(f'#!{sys.executable}\nimport fcntl, sys\nassert len(sys.argv) == 3\nfcntl.flock(int(sys.argv[2]), fcntl.LOCK_EX if sys.argv[1] == "-x" else fcntl.LOCK_UN)\n')
        fake = fixture / 'rustup-fixture'
        fake.write_text(f'''#!{sys.executable}
import os, sys, time
from pathlib import Path
home = Path(os.environ['RUSTUP_HOME'])
state = os.environ['FIXTURE_STATE']
args = sys.argv[1:]
with (home / 'calls').open('a') as log: log.write(' '.join(args) + '\\n')
if args == ['toolchain', 'list']:
    if state != 'missing' or (home / 'installed').exists(): print('stable-x86_64-unknown-linux-gnu (default)')
elif args == ['toolchain', 'install', 'stable', '--profile', 'minimal']:
    (home / 'mutating').mkdir()
    time.sleep(0.15)
    with (home / 'install-count').open('a') as log: log.write('install\\n')
    (home / 'installed').touch()
    (home / 'mutating').rmdir()
elif args == ['run', 'stable', 'rustc', '-vV']:
    print('rustc 1.88.0 (fixture)\\nhost: x86_64-unknown-linux-gnu')
elif args == ['run', 'stable', 'rustc', '--version']:
    print('rustc 1.88.0 (fixture)')
elif args == ['run', 'stable', 'cargo', '--version']:
    sys.exit(1 if state == 'broken-cargo' else 0)
elif args == ['target', 'list', '--toolchain', 'stable', '--installed']:
    if state != 'missing-registry': print('x86_64-unknown-linux-gnu')
elif args == ['run', 'stable', 'rustc', '--print', 'target-libdir']:
    lib = home / 'lib'; lib.mkdir(exist_ok=True)
    if state != 'missing-files': (lib / 'libstd-fixture.rlib').touch()
    print(lib)
else:
    sys.exit('unexpected rustup fixture call: ' + ' '.join(args))
''')
        for path in [flock, fake]: path.chmod(0o755)
        environment = os.environ.copy()
        environment.update(PATH=f'{bin_dir}:{environment["PATH"]}', RUSTUP=str(fake),
                           RUSTUP_HOME=str(rustup_home), FIXTURE_STATE=state,
                           GITHUB_ENV=str(fixture / 'github-env'))
        environment.pop('CASSY_RUSTUP_LOCK_FILE', None)
        return fixture, environment

    def test_shared_rustup_helper_serializes_install_and_exports_toolchain(self):
        fixture, environment = self.rustup_fixture('missing')
        command = [str(policy.ROOT / 'scripts/setup-cassy-actions-rust.sh')]
        processes = [subprocess.Popen(command, env=environment, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, text=True) for _ in range(2)]
        outputs = [p.communicate(timeout=10) for p in processes]
        for process, output in zip(processes, outputs):
            self.assertEqual(process.returncode, 0, output)
        self.assertEqual((fixture / 'rustup/install-count').read_text(), 'install\n')
        self.assertEqual((fixture / 'github-env').read_text().splitlines(), ['RUSTUP_TOOLCHAIN=stable'] * 2)

    def test_self_hosted_setup_bootstraps_pinned_rust_once_without_sccache(self):
        action = policy.load(self.root / '.github/actions/setup-rust-linux/action.yml')
        steps = action['runs']['steps']
        setup = next(step for step in steps if step.get('id') == 'self-hosted-rust')
        for environment in ('self-hosted', 'github-hosted'):
            context = {'runner.environment': environment, 'env.RUSTC_WRAPPER': 'sccache',
                       'steps.setup-sccache.outcome': 'success'}
            self.assertEqual(self.gh_expr(setup['if'], context), environment == 'self-hosted')
            for step in steps:
                if step.get('id') == 'setup-sccache' or 'sccache --start-server' in step.get('run', ''):
                    self.assertEqual(self.gh_expr(step['if'], context), environment != 'self-hosted')
        self.root.joinpath('rust-toolchain.toml').write_text('[toolchain]\nchannel="1.88.1-fixture"\n')
        commands = self.root / 'bin'; commands.mkdir()
        commands.joinpath('python3').symlink_to(sys.executable)
        commands.joinpath('flock').write_text(f'#!{sys.executable}\nimport fcntl,sys\nfcntl.flock(int(sys.argv[2]),fcntl.LOCK_EX)\n')
        rustup = self.root / 'rustup-fixture'
        rustup.write_text(f'''#!{sys.executable}
import os,sys
from pathlib import Path
home=Path(os.environ['RUSTUP_HOME']); args=sys.argv[1:]
if args[:1]==['run']:
    sys.exit(0 if (home/'pinned').exists() and (home/'pinned').read_text().strip()==args[1] else 1)
if args[:2]==['toolchain','install']:
    (home/'pinned').write_text(args[2]); sys.exit(0)
sys.exit(1)
''')
        cargo = self.root / 'cargo-fixture'; cargo.write_text('#!/bin/sh\nexit 0\n')
        installer = self.root / 'installer'
        installer.write_text('''#!/bin/sh
printf '%s\n' "$*" >> "$INSTALL_CALLS"
mkdir -p "$CARGO_HOME/bin"
cp "$FIXTURE_RUSTUP" "$CARGO_HOME/bin/rustup"
cp "$FIXTURE_CARGO" "$CARGO_HOME/bin/cargo"
printf '%s\n' "$FIXTURE_PIN" > "$RUSTUP_HOME/pinned"
''')
        commands.joinpath('curl').write_text(f'''#!{sys.executable}
import os,shutil,sys
shutil.copyfile(os.environ['FIXTURE_INSTALLER'],sys.argv[sys.argv.index('-o')+1])
''')
        for executable in [rustup, cargo, *commands.iterdir()]:
            if not executable.is_symlink():
                executable.chmod(0o755)
        temporary = self.root / 'tmp'; temporary.mkdir()
        env = dict(PATH=str(commands) + ':/usr/bin:/bin', RUNNER_TEMP=str(temporary),
            CARGO_HOME=str(self.root / 'cargo'), RUSTUP_HOME=str(self.root / 'rustup'),
            GITHUB_ENV=str(self.root / 'env'), GITHUB_PATH=str(self.root / 'path'),
            INSTALL_CALLS=str(self.root / 'installs'), FIXTURE_RUSTUP=str(rustup),
            FIXTURE_CARGO=str(cargo), FIXTURE_INSTALLER=str(installer), FIXTURE_PIN='1.88.1-fixture')
        for _ in range(2):
            result = self.run_body(setup['run'], env)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        calls = (self.root / 'installs').read_text().splitlines()
        self.assertEqual(len(calls), 1)
        self.assertIn('1.88.1-fixture', shlex.split(calls[0]))
        exported = dict(line.split('=', 1) for line in (self.root / 'env').read_text().splitlines())
        self.assertEqual(exported['RUSTUP_TOOLCHAIN'], '1.88.1-fixture')
        self.assertEqual(exported['RUSTC_WRAPPER'], '')
        self.assertEqual(exported['SCCACHE_GHA_ENABLED'], 'false')
        self.assertTrue((self.root / 'cargo/bin/cargo').is_file())
        self.assertEqual((self.root / 'path').read_text().splitlines(), [str(self.root / 'cargo/bin')] * 2)

    def test_shared_rustup_helper_rejects_corrupt_registry_and_files(self):
        for state in ['missing-registry', 'missing-files', 'broken-cargo']:
            with self.subTest(state=state):
                fixture, environment = self.rustup_fixture(state)
                result = subprocess.run([str(policy.ROOT / 'scripts/setup-cassy-actions-rust.sh')],
                                        env=environment, capture_output=True, text=True, timeout=10)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertNotIn('toolchain install', (fixture / 'rustup/calls').read_text())
                self.assertFalse((fixture / 'github-env').exists())

    def test_factory_docs_fan_in_is_not_code_validation(self):
        jobs = self.ci()['jobs']
        self.assertNotIn('landing-proof', jobs)
        job = jobs['fast-validation']
        for event, ref, classification in itertools.product(
                ['push', 'pull_request', 'merge_group', 'workflow_dispatch', 'schedule'],
                ['refs/heads/factory/probe', 'refs/heads/epic/probe', 'refs/heads/main', 'refs/pull/1/merge'],
                ['docs-only', 'rust-touched']):
            context = {'github.event_name': event, 'github.ref': ref,
                       'needs.ci-diff.outputs.class': classification,
                       'needs.ci-diff.outputs.comparison-base': 'a' * 40}
            docs = event == 'push' and ref == 'refs/heads/factory/probe' and classification == 'docs-only'
            expected = 'Landing proof docs-only ' + 'a' * 40 if docs else 'Fast Validation'
            self.assertEqual(self.gh_value(job['name'], context), expected)

    def test_real_required_rollup_rejects_every_failed_or_cancelled_dependency(self):
        jobs = self.ci()['jobs']
        job = jobs['fast-validation']
        pr = next(s for s in job['steps'] if 'SCOPED' in s.get('env', {}))
        self.assertIn('scoped-validation-fast', job['needs'])
        for state in ['success', 'skipped', 'failure', 'cancelled', '']:
            self.assertEqual(self.run_body(pr['run'], {'CI_DIFF': 'success', 'SCOPED': state}).returncode == 0,
                             state in ['success', 'skipped'])
        classifier = next(s for s in job['steps'] if 'CI_DIFF' in s.get('env', {}))
        for state in ['success', 'skipped', 'failure', 'cancelled', '']:
            self.assertEqual(self.run_body(classifier['run'], {'CI_DIFF': state}).returncode == 0,
                             state == 'success')
        step = next(s for s in job['steps'] if 'SELECTED_SUITE_EVENT' in s.get('env', {}))
        results = {key: match[1] for key, value in step['env'].items()
                   if (match := re.fullmatch(r'\$\{\{ needs\.([\w-]+)\.result \}\}', value))}
        self.assertEqual(set(results.values()) | {'ci-diff', 'docs-lint', 'scoped-validation-fast'}, set(job['needs']))
        # Docs Lint has its own check because the native lanes only gate non-docs changes.
        reject = next(s for s in job['steps'] if s.get('name') == 'Reject failed docs-only dependencies')
        for event, ref, classification, lint_runs, gate_runs in [
                ('pull_request', 'refs/pull/1/merge', 'docs-only', True, True),
                ('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1', 'docs-only', True, True),
                ('push', 'refs/heads/factory/w', 'docs-only', True, True),
                ('workflow_dispatch', 'refs/heads/main', 'docs-only', False, False),
                ('pull_request', 'refs/pull/1/merge', 'rust-touched', False, True),
                ('pull_request', 'refs/pull/2/merge', '', False, True)]:  # Release PR with classifier skipped.
            context = {'github.event_name': event, 'github.ref': ref, 'github.base_ref': 'main',
                       'github.event.repository.default_branch': 'main',
                       'needs.ci-diff.outputs.class': classification,
                       'needs.ci-diff.result': 'success' if classification else 'skipped'}
            with self.subTest(event=event, classification=classification):
                self.assertEqual(self.gh_expr(jobs['docs-lint']['if'], context), lint_runs)
                self.assertEqual(self.gh_expr(job['if'], context), gate_runs)
                for result in ('success', 'failure', 'cancelled', 'skipped') if lint_runs else ('skipped',):
                    with self.subTest(lint_result=result):
                        rejects = self.gh_expr(reject['if'], {**context, 'needs.docs-lint.result': result})
                        exit_code = self.run_body(reject['run'], {}).returncode if rejects else 0
                        self.assertEqual(exit_code, int(lint_runs and result != 'success'))
        healthy = {**dict.fromkeys(results, 'success'), 'SUITE_SHARDS': '[1, 2, 3]', 'FULL_SUITE_EVENT': 'false',
                   'RUN_FAST_VALIDATION': 'true',
                   'SELECTED_SUITE_EVENT': 'true'}
        self.assertEqual(self.run_body(step['run'], healthy).returncode, 0)
        for key, value in itertools.product(results, ['failure', 'cancelled']):
            with self.subTest(dependency=key, verdict=value):
                self.assertNotEqual(self.run_body(step['run'], {**healthy, key:value}).returncode, 0)
        # Selected browser shards may be skipped only with the merged PR proof.
        self.assertEqual(self.run_body(step['run'], {**healthy, 'LIGHT': 'skipped'}).returncode, 0)
        for needed, url in [('false', ''), ('true', ''), ('true', 'https://github.com/example/repo/actions/runs/52360511933')]:
            with self.subTest(journeys_needed=needed, prior=url):
                env = {**healthy, 'JOURNEYS': 'skipped', 'JOURNEYS_NEEDED': needed, 'JOURNEYS_PRIOR_URL': url,
                       'GITHUB_STEP_SUMMARY': str(self.root / 'summary')}
                self.assertEqual(self.run_body(step['run'], env).returncode == 0, needed == 'false' or bool(url))
        factory_reused = {**healthy, 'RUN_FAST_VALIDATION': 'false', 'SUITE_BUILD': 'skipped', 'SHARDS': 'skipped',
                          'LIGHT': 'skipped', 'JOURNEYS_NEEDED': 'true'}
        self.assertTrue(self.gh_expr(step['if'], {'github.event_name': 'push', 'github.ref': 'refs/heads/main',
                                                'needs.ci-diff.outputs.run-fast-validation': 'false'}))
        for result in ('success', 'failure', 'skipped'):
            env = {**factory_reused, 'JOURNEYS': result}
            self.assertEqual(self.run_body(step['run'], env).returncode == 0, result == 'success')
        for key in ['SUITE_BUILD', 'SHARDS', 'TEST_COMPILE']:
            with self.subTest(skipped=key):
                self.assertNotEqual(self.run_body(step['run'], {**healthy, key: 'skipped'}).returncode, 0)
        # cas-9b47: a selection with no affected test skips its shards; the
        # weekly or dispatched full suite gates nothing, but other lanes still do.
        for values, passes in [({'SHARDS': 'skipped', 'SUITE_SHARDS': '[]'}, True),
                               ({'SHARDS': 'skipped', 'SUITE_SHARDS': '[1]'}, False),
                               ({'FULL_SUITE_EVENT': 'true', 'SHARDS': 'failure', 'SUITE_BUILD': 'cancelled'}, True),
                               ({'FULL_SUITE_EVENT': 'true', 'LIGHT': 'failure'}, False),
                               # A main or tag push or full-set run archives the whole workspace instead.
                               ({'SELECTED_SUITE_EVENT': 'false', 'TEST_COMPILE': 'skipped'}, True)]:
            with self.subTest(**values):
                self.assertEqual(self.run_body(step['run'], {**healthy, **values}).returncode == 0, passes)
        # A release precheck is a dispatch whose suite gates its verdict (run
        # 52560919923 was green with shard 5/6 red); other full suites only file an issue.
        issue = next(s for s in job['steps'] if s.get('name') == 'File the failed full suite')
        for event, ref, gates in [('workflow_dispatch', 'refs/heads/precheck/' + 'a' * 40, True),
                                  ('workflow_dispatch', 'refs/heads/main', False),
                                  ('schedule', 'refs/heads/main', False),
                                  ('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1', True)]:
            for build, shards in [('success', 'success'), ('success', 'failure'), ('success', 'cancelled'),
                                  ('failure', 'skipped'), ('cancelled', 'skipped')]:
                with self.subTest(event=event, ref=ref, build=build, shards=shards):
                    context = {**{f'needs.{name}.result': 'success' for name in results.values()},
                               'github.event_name': event, 'github.ref': ref,
                               'needs.ci-diff.outputs.class': 'rust-touched',
                               'needs.ci-diff.outputs.run-fast-validation': 'true',
                               'needs.fast-validation-suite-build.result': build,
                               'needs.fast-validation-suite-shards.result': shards}
                    self.assertTrue(self.gh_expr(step['if'], context))
                    env = {key: str(value).lower() if isinstance(value := self.gh_value(raw, context), bool) else value
                           for key, raw in step['env'].items()}
                    red = shards != 'success'
                    self.assertEqual(self.run_body(step['run'], env).returncode != 0, gates and red)
                    self.assertEqual(self.gh_expr(issue['if'], context), event != 'merge_group' and red)
        # Every red input-gated lane is reported in the same run, not just the first.
        result = self.run_body(step['run'], {**healthy, 'LIGHT': 'failure', 'JOURNEYS': 'failure'})
        self.assertIn('LIGHT', result.stdout)
        self.assertIn('JOURNEYS', result.stdout)
        publication = next(s for s in job['steps'] if 'PUBLICATION' in s.get('env', {}))
        self.assertEqual(publication['env']['PUBLICATION'], '${{ steps.queue-publication.outcome }}')
        for result in ['success','skipped','failure','cancelled','']:
            with self.subTest(publication=result):
                self.assertEqual(self.run_body(publication['run'],{'PUBLICATION':result}).returncode == 0,
                                 result in ['success','skipped'])

    def test_real_script_suite_action_runs_an_input_pr_and_installs_nothing_for_unrelated_pr(self):
        action = '.github/actions/run-script-suite-tests'
        jobs = self.ci()['jobs']
        for job in [jobs['scoped-validation-fast'], jobs['fast-validation-light']]:
            self.assertEqual(sum(step.get('uses') == f'./{action}' for step in job['steps']), 1)
        admission = jobs['scoped-validation-fast']
        self.assertFalse(any(step.get('uses') == f'./{action}' for step in jobs['ci-diff']['steps']))
        # Full Rust lanes run the Makefile tier, so their classifier must not
        # run the provisioned suites a second time. PRs and web-only queues do.
        for event, ref, unaffected, expected in [
            ('pull_request', 'refs/pull/1/merge', 'false', True),
            ('push', 'refs/heads/factory/example', 'false', True),
            ('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1', 'false', False),
            ('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1', 'true', True),
        ]:
            self.assertEqual(self.gh_expr(admission['if'], {'github.event_name': event, 'github.ref': ref,
                'needs.ci-diff.outputs.class': 'docs-only' if unaffected == 'true' else 'rust-touched',
                'needs.ci-diff.outputs.script-tests-needed': 'true',
                'needs.ci-diff.outputs.rust-unaffected': unaffected}), expected)
        steps = policy.load(self.root / action / 'action.yml')['runs']['steps']
        select = next(s for s in jobs['ci-diff']['steps'] if s.get('id') == 'script-tests')
        run = steps[-1]
        for path in ['scripts/ci-script-tests-for-diff.py', 'cas-cli/Makefile',
                     'scripts/check-crate-architecture.py', 'scripts/crate-architecture-policy.toml',
                     'scripts/rust_test_source.py']:
            destination = self.root / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(policy.ROOT / path, destination)
        (self.root / 'Cargo.toml').write_text('[workspace]\n')
        subject = self.root / 'scripts/journey-bundles.py'
        subject.write_text('baseline\n')
        # Fake only the leaf suite, keeping real Git diffs, Makefile parsing,
        # action conditions and its shell bodies on the production path.
        (self.root / 'scripts/test-journey-bundles.py').write_text("print('suite actually ran')\n")
        unrelated = self.root / 'docs/unrelated.md'
        unrelated.write_text('baseline\n')
        def git(*args):
            subprocess.run(['git', '-C', str(self.root), *args], check=True, capture_output=True)
        git('init', '-q')
        git('add', '.')
        git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
            '-c', 'commit.gpgsign=false', 'commit', '-qm', 'PR base')
        for file, expected in [(subject, True), (unrelated, False)]:
            with self.subTest(pr=file.name):
                file.write_text('PR input changed\n')
                git('add', '.')
                git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                    '-c', 'commit.gpgsign=false', 'commit', '-qm', 'PR head')
                output = self.root / 'selection-output'
                output.write_text('')
                env = dict(BASE_SHA='HEAD^', GITHUB_OUTPUT=str(output), FULL_TIER='false')
                result = self.run_body(select['run'], env)
                self.assertEqual(result.returncode, 0, result.stderr)
                signals = dict(line.split('=', 1) for line in output.read_text().splitlines())
                self.assertEqual(signals['needed'], str(expected).lower())
                self.assertEqual({key: val for key, val in signals.items() if key != 'needed'},
                                 dict(web='false', browser='false', pdf='false', yaml='false', lint='false'))
                context = {'inputs.full-tier': 'false', **{
                    f'steps.script-tests.outputs.{key}': val for key, val in signals.items()}}
                routing = {'github.event_name': 'pull_request', 'github.ref': 'refs/pull/1/merge',
                           'needs.ci-diff.outputs.class': 'docs-only',
                           'needs.ci-diff.outputs.script-tests-needed': signals['needed']}
                self.assertEqual(self.gh_expr(admission['if'], routing), expected)
                # Reusing the job for PR suites must not start the factory
                # release rows for events that previously skipped them.
                for step in admission['steps'][1:]:
                    if step.get('uses') != f'./{action}':
                        self.assertFalse(self.gh_expr(step['if'], routing))
                # Unrelated PRs select no setup, install, or suite step.
                for step in steps[1:]:
                    self.assertEqual(self.gh_expr(step['if'], context),
                                     expected and 'uses' not in step)
                if expected:
                    # The full integration tier scopes visual tool fixtures
                    # using this same comparison base, before provisioning.
                    full_output = self.root / 'full-output'
                    result = self.run_body(steps[0]['run'], dict(env,
                        FULL_TIER='true', GITHUB_OUTPUT=str(full_output)))
                    self.assertEqual(result.returncode, 0, result.stderr)
                    full_signals = dict(line.split('=', 1) for line in full_output.read_text().splitlines())
                    self.assertEqual(full_signals['browser'], 'false')
                    full_output.unlink()
                    # This no-dependency suite needs no fake npm/pip/browser.
                    provision = self.run_body(steps[-2]['run'], dict(FULL_TIER='false',
                        NEED_LINT='false', NEED_WEB='false', NEED_BROWSER='false', NEED_PDF='false',
                        NEED_YAML='false'))
                    self.assertEqual(provision.returncode, 0, provision.stderr)
                    result = self.run_body(run['run'], env)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn('suite actually ran', result.stdout)
                    self.assertIn('PASS python3 scripts/test-journey-bundles.py', result.stdout)
                    (self.root / 'scripts/test-journey-bundles.py').write_text('raise SystemExit(17)\n')
                    failed = self.run_body(run['run'], env)
                    self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
                    # cas-5642: a suite the base already fails is named, not held.
                    git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-qam', 'broken on the base')
                    file.write_text('PR input changed again\n')
                    git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-qam', 'later PR')
                    known = self.run_body(run['run'], env)
                    self.assertEqual(known.returncode, 0, known.stdout + known.stderr)
                    named = [line.split()[1] for line in known.stdout.splitlines() if line.startswith('NOTICE: ')]
                    self.assertEqual(named, ['scripts/test-journey-bundles.py'])
                    git('reset', '--hard', 'HEAD~2')
                git('reset', '--hard', 'HEAD^')
                output.unlink()

        # An integration-test-only PR can skip every provisioned suite.
        # The required classifier must still reject an oversized tracked file.
        guard = next(s for s in jobs['ci-diff']['steps'] if s.get('name') == 'Check crate architecture')
        self.assertNotIn('if', guard)
        self.assertFalse(guard.get('continue-on-error'))
        oversized = self.root / 'cas-cli/tests/hub_clean_home_test.rs'
        oversized.parent.mkdir(parents=True)
        oversized.write_text('// line\n' * 3001)
        git('add', str(oversized))
        git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
            '-c', 'commit.gpgsign=false', 'commit', '-qm', 'oversized integration test')
        result = self.run_body(guard['run'], {})
        self.assertEqual(result.returncode, 1)
        self.assertIn('rust-file-size', result.stderr)
        # Release admission uses the checker from the clean base on the PR head.
        release = next(s for s in jobs['fast-validation']['steps']
                       if s.get('name') == 'Check release PR crate architecture')
        git('branch', 'pr-head')
        git('checkout', '--detach', 'HEAD^')
        result = self.run_body(release['run'], dict(PR_HEAD_SHA='pr-head', RUNNER_TEMP=str(self.root)))
        self.assertEqual(result.returncode, 1)
        self.assertIn('rust-file-size', result.stderr)

    def test_script_suite_concurrency_keeps_logs_failures_and_browser_isolation(self):
        from contextlib import closing
        import sqlite3
        import time

        action = policy.load(self.root / '.github/actions/run-script-suite-tests/action.yml')
        run = action['runs']['steps'][-1]['run']
        scripts = self.root / 'scripts'
        scripts.mkdir(exist_ok=True)
        shutil.copyfile(policy.ROOT / 'scripts/ci-script-tests-for-diff.py',
                        scripts / 'ci-script-tests-for-diff.py')
        # Registered provisioned names exercise the action's real selection.
        names = ['test-journey-bundles.py', 'test-release-budget-breach.py',
                 'test-release-report-post.py', 'visual-qa.test.mjs',
                 'visual-qa-secrets.test.mjs', 'test_factory_model_history.py']
        (self.root / 'cas-cli').mkdir()
        (self.root / 'cas-cli/Makefile').write_text('test-ci-tiers:\n' + ''.join(
            f'\tcd .. && {shlex.quote(sys.executable)} scripts/{name}\n' for name in names))
        probe = r'''import os, pathlib, sqlite3, sys, time
from contextlib import closing
name = pathlib.Path(__file__).name
with closing(sqlite3.connect(os.environ['STATE'], timeout=10, isolation_level=None)) as db:
    db.execute('insert into events values (?, ?, ?, ?)', (name, 'start', time.monotonic_ns(), os.environ.get('TMPDIR')))
# A fixed temp filename must be isolated per suite.
marker = pathlib.Path(os.environ.get('TMPDIR', '/tmp')) / 'suite-marker'
marker.write_text(name)
deadline = time.monotonic() + 15
while not pathlib.Path(os.environ['RELEASE']).exists():
    if time.monotonic() > deadline: raise RuntimeError('release barrier timed out')
    time.sleep(.01)
assert marker.read_text() == name
for i in range(80): print(f'{name}:{i}')
with closing(sqlite3.connect(os.environ['STATE'], timeout=10, isolation_level=None)) as db:
    db.execute('insert into events values (?, ?, ?, ?)', (name, 'end', time.monotonic_ns(), os.environ.get('TMPDIR')))
sys.exit(17 if name == 'test-release-report-post.py' else 0)
'''
        for name in names:
            (scripts / name).write_text(probe)
        for mode, body in [('action', run), ('full-tier',
                'python3 scripts/ci-script-tests-for-diff.py --all')]:
            with self.subTest(mode=mode):
                state = self.root / f'{mode}.sqlite'
                release = self.root / f'{mode}.release'
                with closing(sqlite3.connect(state, isolation_level=None)) as db:
                    db.execute('create table events (name, event, stamp, tmp)')
                env = dict(os.environ, STATE=str(state), RELEASE=str(release), FULL_SET='true', BASE_SHA='')
                child = subprocess.Popen(['bash', '-euo', 'pipefail', '-c', body], cwd=self.root,
                    env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
                started = []
                try:
                    deadline = time.monotonic() + 10
                    while child.poll() is None and time.monotonic() < deadline:
                        with closing(sqlite3.connect(state, isolation_level=None)) as db:
                            started = db.execute("select name from events where event='start'").fetchall()
                        if len(started) >= 4: break
                        time.sleep(.01)
                    self.assertEqual(len(started), 4, 'four suites must reach the completion barrier')
                finally:
                    release.touch()
                    output, _ = child.communicate(timeout=20)
                self.assertEqual(child.returncode, 1, output)
                with closing(sqlite3.connect(state, isolation_level=None)) as db:
                    events = db.execute('select name, event, tmp from events order by stamp').fetchall()
                starts = [(name, tmp) for name, event, tmp in events if event == 'start']
                self.assertCountEqual([name for name, _ in starts], names)
                self.assertEqual(len({tmp for _, tmp in starts}), len(names))
                active = browsers = peak = 0
                for name, event, _ in events:
                    delta = 1 if event == 'start' else -1
                    active += delta
                    browsers += delta if name.startswith('visual-qa') else 0
                    peak = max(peak, active)
                    self.assertLessEqual(active, 4)
                    self.assertLessEqual(browsers, 1)
                self.assertEqual((active, peak), (0, 4))
                self.assertFalse((self.root / 'target').exists(), 'suite logs stay outside the checkout')
                for name in names:
                    expected = [f'{name}:{i}' for i in range(80)]
                    self.assertIn('\n'.join(expected), output)
                excerpt = output.split('failed: scripts/test-release-report-post.py\n', 1)[1]
                self.assertIn('test-release-report-post.py:79', excerpt)
                self.assertNotIn('test-release-report-post.py:19\n', excerpt)
                self.assertNotIn('test-journey-bundles.py:79', excerpt)

    def test_real_markdown_step_filters_assets_and_skips_an_asset_only_diff(self):
        source = {'file': '.github/workflows/ci.yml', 'job': 'docs-lint'}
        job = self.ci()['jobs']['docs-lint']
        self.assertEqual(job['needs'], 'ci-diff')
        for event, classification in itertools.product(
                ['pull_request', 'merge_group', 'push', 'workflow_dispatch'],
                ['docs-only', 'rust-touched']):
            with self.subTest(event=event, classification=classification):
                self.assertEqual(self.gh_expr(job['if'], {
                    'github.event_name': event, 'needs.ci-diff.outputs.class': classification}),
                    classification == 'docs-only' and event != 'workflow_dispatch')
        _, step = policy.role(job, 'Markdown lint', source)
        bin_dir = self.root / 'bin'
        bin_dir.mkdir()
        (bin_dir / 'git').write_text('#!/usr/bin/env bash\ncase "$1" in merge-base) echo fixture-base;; diff) cat "$CHANGED_PATHS";; *) exit 2;; esac\n')
        (bin_dir / 'python3').write_text('#!/usr/bin/env bash\nprintf \'%s\\n\' "$@" > "$NPX_LOG"\n')
        for child in bin_dir.iterdir(): child.chmod(0o755)
        changed = self.root / 'changed'
        log = self.root / 'npx.args'
        assets = ['docs/round-3/schemes.css', 'docs/round-3/schemes.mjs', 'docs/round-3/thread-a.html', 'docs/round-3/thread-a.png']
        environment = dict(BASE_SHA='base', ZERO_BASE_REF='HEAD', CHANGED_PATHS=str(changed), NPX_LOG=str(log), PATH=f'{bin_dir}:/usr/bin:/bin')
        changed.write_text('\n'.join(assets + ['docs/round-3/visual-qa.md']) + '\n')
        result = self.run_body(step['run'], environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(log.read_text().splitlines(), ['scripts/markdownlint.py', '--config', '.markdownlint-cli2.jsonc', 'docs/round-3/visual-qa.md'])
        log.unlink()
        changed.write_text('\n'.join(assets) + '\n')
        result = self.run_body(step['run'], environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(log.exists())

    def test_real_runner_route_sends_main_pushes_and_opted_in_queue_entries_to_the_heavy_slot(self):
        jobs = self.ci()['jobs']
        route = next(s for s in jobs['ci-diff']['steps'] if s.get('id') == 'route')['run']
        heavy = jobs['suite-archive-heavy']
        guard = next(s for s in heavy['steps'] if s.get('name') == 'Verify self-hosted archive trust boundary')['run']
        guard_script = self.root / 'scripts/check-cassy-actions-runner-isolation.sh'; guard_script.parent.mkdir(exist_ok=True)
        shutil.copyfile(policy.ROOT / guard_script.relative_to(self.root), guard_script); guard_script.chmod(0o755)
        local = ['self-hosted','Linux','X64','cas-ci-32core']
        self.assertEqual(heavy['runs-on'], local)
        probe = next(s for s in jobs['fast-validation-suite-build']['steps'] if s.get('id') == 'slots')
        fresh = {'steps.job-receipt.outputs.reused': 'false', 'steps.classify-diff.outputs.rust-unaffected': 'false',
                 'steps.suite-select.outputs.shards': ''}
        factory = {'github.event_name': 'push', 'github.ref': 'refs/heads/factory/x', 'github.repository': 'Richards-LLC/cassy', **fresh}
        self.assertTrue(self.gh_expr(probe['if'], factory))
        self.assertFalse(self.gh_expr(probe['if'], {**factory, 'steps.suite-select.outputs.shards': '[]'}))
        shards = jobs['fast-validation-suite-shards']['runs-on']
        self.assertEqual(self.gh_value(shards, {'needs.fast-validation-suite-build.outputs.shard-slots': 'true'}), local)
        self.assertEqual(self.gh_value(shards, {'needs.fast-validation-suite-build.outputs.shard-slots': ''}), 'ubuntu-latest')
        events = [('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1'), ('push', 'refs/heads/main'),
                  ('pull_request', 'refs/pull/1/merge'), ('schedule', 'refs/heads/main'),
                  ('workflow_dispatch', 'refs/heads/epic/release-train-x'), ('workflow_dispatch', 'refs/heads/factory/x')]
        for (event, ref), queue, repository in itertools.product(events, ['local', '', 'enabled', 'hosted'],
                                                                 ['Richards-LLC/cassy', 'someone/fork']):
            with self.subTest(event=event, ref=ref, queue=queue, repository=repository):
                output = self.root / 'route.output';output.write_text('')
                values = dict(EVENT_NAME=event, REF=ref, REPOSITORY=repository, SELF_HOSTED_ENABLED=queue)
                result = self.run_body(route, dict(values, GITHUB_OUTPUT=str(output), **self.route_env()))
                self.assertEqual(result.returncode, 0, result.stderr)
                canonical = repository == 'Richards-LLC/cassy'
                # The heavy job itself refuses every non-canonical repository.
                mode = ((event, ref) == ('push', 'refs/heads/main') and canonical) or (event == 'merge_group' and queue == 'local')
                routed = canonical and mode
                lines = dict(line.split('=', 1) for line in output.read_text().splitlines())
                self.assertEqual(lines, {'archive-mode': 'self-hosted' if mode else 'hosted'})
                context = {'github.event_name': event, 'github.repository': repository, 'github.run_attempt': '1',
                           'github.event.repository.fork': not canonical, 'vars.CI_RUNNER_ROUTE': queue,
                           'needs.ci-diff.outputs.archive-mode': lines['archive-mode'],
                           'needs.ci-diff.outputs.rust-unaffected': 'false',
                           'needs.ci-diff.outputs.run-fast-validation': 'true'}
                self.assertEqual(self.gh_expr(heavy['if'], context), routed)
                self.assertFalse(self.gh_expr(heavy['if'], {**context, 'github.run_attempt': '2'}))
                # cas-2759: only the routed trust boundary probes the slots for the suite shards.
                self.assertEqual(self.gh_expr(probe['if'], {**context, **fresh, 'github.ref': ref}), routed)
                # The archive job re-checks on the machine; it admits exactly the routed runs.
                slot = dict(GITHUB_EVENT_NAME=event, GITHUB_REF=ref, GITHUB_REPOSITORY=repository,
                            SELF_HOSTED_ENABLED=queue,
                            CARGO_TARGET_DIR='/var/lib/cassy-actions/cache/cargo-target',
                            SCCACHE_DIR='/var/lib/cassy-actions/cache/sccache', SCCACHE_SERVER_PORT='4227')
                self.assertEqual(self.run_body(guard, slot).returncode == 0, routed)

    def test_heavy_slot_archive_never_holds_the_required_check_cas_dab7(self):
        jobs = self.ci()['jobs']
        for gate in (jobs['fast-validation'], policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']['fast-validation']):
            needs = gate['needs']
            self.assertNotIn('suite-archive-heavy', [needs] if isinstance(needs, str) else needs)
        self.assertTrue(jobs['suite-archive-heavy']['continue-on-error'])
        heavy_upload, = [s['with'] for s in jobs['suite-archive-heavy']['steps']
                         if s.get('name') == 'Upload full suite archive and CLI runner']
        self.assertEqual(heavy_upload['name'], 'fast-validation-suite-archive')
        self.assertEqual(heavy_upload['if-no-files-found'], 'error')
        self.assertNotIn('overwrite', heavy_upload)
        self.assertEqual([name for name, job in jobs.items() if 'cas-ci-32core' in json.dumps(job.get('runs-on'))],
                         ['suite-archive-heavy', 'fast-validation-suite-shards', 'fast-validation'])
        archive = jobs['fast-validation-suite-build']
        adopt = next(s for s in archive['steps'] if s.get('id') == 'heavy')
        upload = next(s for s in archive['steps'] if s.get('uses', '').startswith('actions/upload-artifact@'))
        self.assertIs(upload['with'].get('overwrite'), True)
        self.assertEqual(adopt['run'], './scripts/heavy-suite-archive.sh adopt')
        self.assertLess(archive['steps'].index(adopt), next(i for i, step in enumerate(archive['steps'])
                        if step.get('uses') == './.github/actions/setup-rust-linux'))
        base = {'steps.job-receipt.outputs.reused': 'false', 'steps.classify-diff.outputs.rust-unaffected': 'false',
                'needs.ci-diff.outputs.archive-mode': 'self-hosted', 'github.event_name': 'merge_group', 'github.run_attempt': '1',
                'github.ref': 'refs/heads/gh-readonly-queue/main/pr-1'}
        self.assertTrue(self.gh_expr(adopt['if'], base))
        retry = {**base, 'github.run_attempt': '2'}
        self.assertFalse(self.gh_expr(adopt['if'], retry))
        self.assertTrue(self.gh_expr(upload['if'], retry))
        self.assertFalse(self.gh_expr(adopt['if'], {**base, 'needs.ci-diff.outputs.archive-mode': 'hosted'}))
        after = archive['steps'][archive['steps'].index(adopt) + 1:]
        work = [s for s in after if s.get('with', {}).get('phase') != 'save' and s.get('id') != 'slots']
        self.assertTrue(work)
        # cas-9b47: each step runs for some suite selection; an adoption runs none.
        selections = [{}, {'steps.suite-select.outputs.scope': 'full', 'steps.suite-select.outputs.shards': '[1, 2, 3]'},
                      {'steps.suite-select.outputs.scope': 'selected', 'steps.suite-select.outputs.shards': '[1]'}]
        for step in work:
            label = step.get('name', step.get('uses'))
            self.assertTrue(any(self.gh_expr(step.get('if', 'true'), {**base, **selection, 'steps.heavy.outputs.adopted': 'false'})
                                for selection in selections), label)
            self.assertFalse(self.gh_expr(step.get('if', 'true'), {**base, 'steps.heavy.outputs.adopted': 'true'}), label)

    def test_heavy_slot_clears_its_incremental_cache_after_a_compiler_panic_cas_7cc4(self):
        steps = self.ci()['jobs']['suite-archive-heavy']['steps']
        names = [step.get('name') for step in steps]
        clear = steps[names.index('Clear the incremental cache after a compiler panic')]
        self.assertGreater(names.index(clear['name']), names.index('Build full suite archive'))
        self.assertTrue(self.gh_expr(clear['if'], {'steps.build.outcome': 'failure'}))
        self.assertFalse(self.gh_expr(clear['if'], {'steps.build.outcome': 'skipped'}))
        for log, cleared in (('error: internal compiler error: encountered incremental compilation error with x', True),
                             ('error[E0382]: borrow of moved value', False)):
            with self.subTest(log=log):
                target = self.root / 'cargo-target'
                (target / 'debug/incremental').mkdir(parents=True, exist_ok=True)
                (self.root / 'target/suite-build').mkdir(parents=True, exist_ok=True)
                (self.root / 'target/suite-build/build.log').write_text(log)
                result = self.run_body(clear['run'], {'CARGO_TARGET_DIR': str(target)})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(not (target / 'debug/incremental').exists(), cleared)
                self.assertEqual('incremental cache cleared after a compiler panic' in result.stdout, cleared)

    @unittest.skipUnless(sys.platform == 'linux', 'installer only runs on Linux')
    def test_self_hosted_nextest_installs_do_not_touch_the_shared_bin(self):
        installer = Path('scripts/install-cassy-actions-nextest.sh')
        (self.root / installer.parent).mkdir(exist_ok=True)
        shutil.copyfile(policy.ROOT / installer, self.root / installer)
        setup = policy.load(self.root / '.github/actions/setup-rust-linux/action.yml')
        cache = next(step for step in setup['runs']['steps'] if step.get('id') == 'cargo-cache')['with']
        self.assertFalse(self.gh_expr(cache['cache-bin'], {'runner.environment': 'self-hosted'}))
        self.assertTrue(self.gh_expr(cache['cache-bin'], {'runner.environment': 'github-hosted'}))
        shared = self.root / 'cargo/bin'
        shared.mkdir(parents=True)
        existing = shared / 'cargo-nextest'
        shutil.copy2(shutil.which('false'), existing)
        fixture = self.root / 'download'
        fixture.mkdir()
        asset = 'cargo-nextest-0.9.152-x86_64-unknown-linux-gnu'
        archive = fixture / f'{asset}.tar.gz'
        with tarfile.open(archive, 'w:gz', dereference=True) as tar:
            tar.add(shutil.which('true'), arcname='cargo-nextest')
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        (fixture / f'{asset}.sha256').write_text(f'{checksum}  {archive.name}\n')
        curl = fixture / 'curl'
        # cas-92991: curl's -f exit 22 on a status such as 618 is retried only under --retry-all-errors.
        curl.write_text('''#!/bin/sh
set -eu
echo >> "$DOWNLOAD/requests"
case " $* " in *" --retry-all-errors "*) ;; *) exit 22 ;; esac
for arg; do
    case "$arg" in https://*) cp "$DOWNLOAD/${arg##*/}" . ;; esac
done
''')
        curl.chmod(0o755)

        def install(workflow_job):
            workflow, job = workflow_job
            steps = policy.load(self.root / f'.github/workflows/{workflow}.yml')['jobs'][job]['steps']
            step = next(step for step in steps if str(installer) in step.get('run', ''))
            temp = Path(tempfile.mkdtemp(prefix=f'{job}-', dir=self.root))
            path = temp / 'path'
            env = dict(CARGO_HOME=str(shared.parent), RUNNER_TEMP=str(temp), GITHUB_PATH=str(path),
                       RUNNER_TOOL_CACHE=str(self.root / 'tool'),
                       DOWNLOAD=str(fixture), PATH=f'{fixture}:{shared}:{os.environ["PATH"]}')
            result = self.run_body(step['run'], env)
            self.assertEqual(result.returncode, 0, result.stderr)
            env['PATH'] = ':'.join([*reversed(path.read_text().splitlines()), env['PATH']])
            installed = Path(shutil.which('cargo-nextest', path=env['PATH']))
            self.assertTrue(installed.is_relative_to(temp))
            self.assertEqual(subprocess.run([installed, '--version'], env=env, capture_output=True, timeout=10).returncode, 0)

        sites = [('ci', 'suite-archive-heavy')] * 3
        with existing.open('r+b'), ThreadPoolExecutor(max_workers=len(sites)) as slots:
            list(slots.map(install, sites))
        self.assertEqual(existing.read_bytes(), Path(shutil.which('false')).read_bytes())

        # cas-92991: the verified download is reused with no request; a damaged copy is not trusted.
        requests = lambda: len((fixture / 'requests').read_text().splitlines())
        first = requests()
        install(sites[0])
        self.assertEqual(requests(), first)
        (self.root / 'tool/cassy-nextest/0.9.152' / archive.name).write_bytes(b'damaged')
        install(sites[0])
        self.assertEqual(requests(), first + 1)

    def test_queue_run_fails_fast_on_its_first_red_lane_cas_e722(self):
        """cas-e722: #2680's first lane failed at 10 min but its run held the
        queue head for 52. A red or timed-out lane fails the required context
        and cancels its run at once; no companion runs tree code."""
        jobs = self.ci()['jobs']
        gate = next(s for s in jobs['fast-validation']['steps'] if 'SELECTED_SUITE_EVENT' in s.get('env', {}))
        lanes = {match[1] for value in gate['env'].values() if (match := re.fullmatch(r'\$\{\{ needs\.([\w-]+)\.result \}\}', value))}
        # cas-4d76: advisory preflight fails nothing, so no companion ejects on it.
        self.assertNotIn('fast-validation-preflight', lanes)
        self.assertFalse([name for name, job in jobs.items() if job.get('needs') in ('fast-validation-preflight', ['fast-validation-preflight'])])
        queue = {'github.event_name': 'merge_group', 'github.ref': 'refs/heads/gh-readonly-queue/main/pr-1'}
        companions = {}
        for lane in sorted(lanes):
            with self.subTest(lane=lane):
                found = [name for name, job in jobs.items() if job.get('needs') in (lane, [lane])]
                self.assertEqual(len(found), 1)
                job = companions[lane] = jobs[found[0]]
                fires = lambda result, **extra: self.gh_expr(job['if'], {**queue, f'needs.{lane}.result': result, **extra})
                self.assertTrue(fires('failure'))
                self.assertTrue(fires('cancelled'), 'GitHub reports a job timeout as cancelled')
                self.assertFalse(fires('success'))
                self.assertFalse(fires('skipped'))
                self.assertFalse(fires('failure', **{'cancelled()': True}), 'a cancelled run starts no companion')
                self.assertFalse(fires('failure', **{'github.event_name': 'push'}))
                self.assertEqual(job['permissions'], {'actions': 'write', 'statuses': 'write'})
                self.assertFalse([step for step in job['steps'] if 'uses' in step], 'no checkout beside the write token')
                strategy = jobs[lane].get('strategy')
                if strategy:  # one red shard must settle the matrix result at once
                    self.assertTrue(self.gh_value(strategy['fail-fast'], queue))
                    self.assertFalse(self.gh_value(strategy['fail-fast'], {**queue, 'github.event_name': 'push'}))
        commands = self.root / 'bin'; commands.mkdir()
        (commands / 'gh').write_text('#!/bin/bash\necho "$*" >> "$CALLS"\n[[ "$*" != *"${REFUSE:-none}"* ]]\n')
        (commands / 'gh').chmod(0o755)
        calls = self.root / 'calls'
        values = {'PATH': f'{commands}:/usr/bin:/bin', 'CALLS': str(calls), 'GITHUB_REPOSITORY': 'o/r',
                  'GITHUB_SHA': 'a' * 40, 'GITHUB_RUN_ID': '7', 'GITHUB_SERVER_URL': 'https://github.test',
                  'NEEDS': json.dumps({'fast-validation-light': {'result': 'failure', 'outputs': {}}})}
        required = policy.load(self.root / 'docs/branch-protection/main-ruleset.json')['rules'][0]['parameters']['required_status_checks'][0]['context']
        body = companions['fast-validation-light']['steps'][0]['run']
        for refuse in ('none', '/statuses/'):
            with self.subTest(refuse=refuse):
                calls.write_text('')
                result = self.run_body(body, {**values, 'REFUSE': refuse})
                self.assertEqual(result.returncode == 0, refuse == 'none', result.stderr)
                status, cancel = calls.read_text().splitlines()
                self.assertIn(f'repos/o/r/statuses/{"a" * 40}', status)
                self.assertIn('state=failure', status)
                self.assertIn(f'context={required}', status)
                self.assertIn('repos/o/r/actions/runs/7/cancel', cancel)

    def test_every_queue_job_has_a_timeout_cas_e722(self):
        jobs = self.ci()['jobs']
        selected = set()
        for diff_class, result in itertools.product(['rust-touched', 'docs-only'], ['success', 'failure']):
            context = {'inputs.full-set': True, 'needs.ci-diff.outputs.class': diff_class,
                       'needs.ci-diff.outputs.rust-unaffected': 'false',
                       'needs.ci-diff.outputs.web-check-needed': 'true',
                       'needs.ci-diff.outputs.journeys-check-needed': 'true',
                       'needs.ci-diff.outputs.bridge-check-needed': 'true',
                       'needs.ci-diff.outputs.run-fast-validation': 'true',
                       'needs.ci-diff.outputs.archive-mode': 'self-hosted', 'github.run_attempt': '1',
                       'github.repository': 'Richards-LLC/cassy', 'github.event.repository.fork': False,
                       'github.event_name': 'merge_group', 'github.ref': 'refs/heads/gh-readonly-queue/main/pr-1',
                       **{f'needs.{name}.result': result for name in jobs}}
            selected |= {name for name, job in jobs.items() if self.gh_expr(job.get('if', 'true'), context)}
        self.assertTrue({'docs-lint', 'fast-validation-suite-shards', 'fail-fast-light', 'suite-archive-heavy'} <= selected)
        caller = policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']
        missing = [name for name in sorted(selected) if 'timeout-minutes' not in jobs[name]]
        missing += [name for name, job in caller.items() if 'uses' not in job and 'timeout-minutes' not in job]
        self.assertEqual(missing, [])
        # The adopt wait covers pickup, a full slot timeout and one poll; a fallback then keeps the direct build's whole budget.
        script = (self.root / 'scripts/heavy-suite-archive.sh').read_text()
        grace, poll = map(int, re.findall(r'^\w+_seconds="\$\{HEAVY_\w+_SECONDS:-(\d+)', script, re.M))
        self.assertTrue(60 <= grace <= 90)
        archive = jobs['fast-validation-suite-build']
        heavy = jobs['suite-archive-heavy']['timeout-minutes']
        build = next(s for s in jobs['suite-archive-heavy']['steps'] if s.get('id') == 'build')['timeout-minutes']
        adopt = next(s for s in archive['steps'] if s.get('id') == 'heavy')['timeout-minutes']
        # The slowest measured build (342s) fits its step limit, and the slowest setup, packaging and upload (95s) fit after it (cas-1159).
        self.assertGreater(build * 60, 342)
        self.assertGreaterEqual((heavy - build) * 60, 95)
        self.assertGreaterEqual(adopt * 60, grace + heavy * 60 + poll)
        for attempt, mode, minutes in [('1', 'self-hosted', 45 + adopt), ('1', 'hosted', 45), ('2', 'self-hosted', 45)]:
            context = {'github.run_attempt': attempt, 'needs.ci-diff.outputs.archive-mode': mode}
            self.assertEqual(self.gh_value(archive['timeout-minutes'], context), minutes)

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
        job = policy.load(self.root / '.github/workflows/release-prebuild.yml')['jobs'][job]
        # Bash SECONDS ticks on wall-clock seconds: a 1 s deadline can expire before the first poll.
        environment = dict(PATH=f'{commands}:/usr/bin:/bin', CALLS=str(calls), GITHUB_OUTPUT=str(output), REPO='Richards-LLC/cassy',
                           FORK='false', REF_NAME='main', PLATFORM='', RELEASE_PUSH='', PROBE='queued:null', PROBE_WAIT_SECONDS='2', PROBE_POLL_SECONDS='0.1')
        environment.update(values)
        route = next(step for step in job['steps'] if step.get('id') == 'route')
        result = self.run_body(route['run'], environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = dict(line.split('=', 1) for line in output.read_text().splitlines())
        return lines['mode'], json.loads(lines['runner']), calls.read_text()

    def test_mac_release_runner_takes_only_trusted_refs_cas_195e(self):
        workflow = policy.load(self.root / '.github/workflows/release-prebuild.yml')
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

    def test_linux_release_build_takes_only_trusted_refs(self):
        job = policy.load(self.root / '.github/workflows/release-prebuild.yml')['jobs']['build']
        guard = next(s for s in job['steps'] if s.get('id') == 'linux-trust')
        script = 'scripts/check-cassy-actions-runner-isolation.sh'
        shutil.copy(policy.ROOT / script, self.root / script)
        # The slot's cache root is absent on a test host: record the directory instead of creating it.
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
                build = policy.load(self.root / '.github/workflows/release-prebuild.yml')['jobs']['build']
                routed = {'inputs.platform': 'linux', 'needs.linux-route.result': 'success',
                          'needs.linux-route.outputs.mode': mode, 'needs.linux-route.outputs.runner': json.dumps(runner)}
                self.assertTrue(self.gh_expr(build['if'], routed))
                self.assertEqual(self.gh_value(build['runs-on'], routed), runner)

    def test_release_push_skips_only_an_exact_macos_dispatch(self):
        script = 'scripts/find-release-prebuild.sh'
        shutil.copy(policy.ROOT / script, self.root / script)
        git = ['git', '-C', str(self.root)]
        env = os.environ.copy()
        for key in subprocess.check_output(['git', 'rev-parse', '--local-env-vars'], text=True).splitlines():
            env.pop(key, None)
        subprocess.run([*git, 'init', '-q'], env=env, check=True)
        tree = subprocess.check_output([*git, 'write-tree'], env=env, text=True).strip()
        jobs = policy.load(self.root / '.github/workflows/release-prebuild.yml')['jobs']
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

    def test_mac_release_build_falls_back_to_hosted_unless_the_runner_starts_the_probe_cas_195e(self):
        trusted = dict(EVENT_NAME='push', REF='refs/heads/main')
        for probe, dispatch_fails, expected in [('in_progress:null', '', 'self-hosted'), ('completed:success', '', 'self-hosted'),
                                                ('queued:null', '', 'hosted'), ('', '', 'hosted'), ('in_progress:null', '1', 'hosted')]:
            with self.subTest(probe=probe, dispatch_fails=dispatch_fails):
                mode, _, calls = self.mac_route(dict(trusted, PROBE=probe, DISPATCH_FAILS=dispatch_fails))
                self.assertEqual(mode, expected)
                # A probe that never started is cancelled so it cannot hold the runner later.
                self.assertEqual('actions/runs/42/cancel' in calls, expected == 'hosted' and not dispatch_fails)

    def test_commander_journeys_run_only_on_hosted_runners_cas_9a68(self):
        """Mac slots failed 57 of 230 journey shard jobs (24.8%); hosted failed 0 of 14."""
        jobs = self.ci()['jobs']
        self.assertEqual(jobs['fast-validation-journeys']['runs-on'], 'ubuntu-latest')
        self.assertNotIn('mac-runner', jobs['ci-diff']['outputs'])

    def test_mac_release_build_never_waits_in_the_journeys_group_cas_3167(self):
        journeys = self.ci()['jobs']['fast-validation-journeys']
        release = policy.load(self.root / '.github/workflows/release-prebuild.yml')['jobs']['build-macos']
        self.assertEqual(journeys['concurrency']['queue'], 'max')

        shards = journeys['strategy']['matrix']['shard']
        journey_groups = {
            self.gh_value(journeys['concurrency']['group'], {'matrix.shard': shard, 'github.run_id': 47511646935})
            for shard in shards}

        def release_group(event, platform, mode, run_id):
            return self.gh_value(release['concurrency']['group'],
                                 {'needs.macos-route.outputs.mode': mode, 'github.event_name': event,
                                  'inputs.platform': platform, 'github.run_id': run_id})

        # v4.85.0: the release build sat 23 minutes behind two journey shards and a stale seed.
        for event, platform in [('push', ''), ('push', 'all'), ('merge_group', ''), ('workflow_dispatch', 'macos')]:
            for mode in ('self-hosted', 'hosted'):
                with self.subTest(event=event, platform=platform, mode=mode):
                    self.assertFalse({release_group(event, platform, mode, 47511646930)} & journey_groups)
        self.assertNotIn('queue', release['concurrency'])
        # Only main seeds share a group, so a newer push cancels the superseded seed; builds are never cancelled.
        self.assertIs(release['concurrency']['cancel-in-progress'], True)
        self.assertEqual(release_group('push', '', 'self-hosted', 1), release_group('push', '', 'self-hosted', 2))
        for event, platform in [('push', 'all'), ('merge_group', ''), ('workflow_dispatch', 'macos')]:
            self.assertNotEqual(release_group(event, platform, 'self-hosted', 1), release_group(event, platform, 'self-hosted', 2))
        self.assertNotEqual(release_group('push', '', 'self-hosted', 1), release_group('push', 'all', 'self-hosted', 1))

    def test_a_release_push_compiles_the_macos_archive_release_adopts_cas_aaee(self):
        # Run 48611899978 seeded on a release merge push (Upload artifact skipped), so release.yml's
        # lookup (run 48611899817) waited 11 min, found no macOS archive and rebuilt it.
        workflow = policy.load(self.root / '.github/workflows/release-prebuild.yml')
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


if __name__ == '__main__': unittest.main(verbosity=2)
