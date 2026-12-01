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
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import policy


class PolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.files = {'.github/workflows/ci.yml', 'docs/branch-protection/main-ruleset.json'}
        # Workflow sources the behavioural cases below read beyond the registry.
        cls.files.update(['.github/actions/setup-rust-linux/action.yml', '.github/workflows/release.yml', '.github/workflows/lane.yml', '.github/workflows/full-validation.yml', '.github/actions/run-script-suite-tests/action.yml'])
        cls.files.update(['.github/actions/setup-linux-linker/action.yml', '.github/workflows/release-prebuild.yml'])
        cls.files.add('scripts/ci-retry.sh')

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

    def ci(self):
        return copy.deepcopy(policy.load(self.root / '.github/workflows/ci.yml'))

    def test_compiler_cache_writes_seed_main_without_branch_quota_churn(self):
        writers = []
        for name in ('ci', 'lane', 'release-prebuild'):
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
                                             'READ_WRITE' if ref == 'refs/heads/main' and name != 'lane' else 'READ_ONLY')
        self.assertIn(('release-prebuild', 'build-macos'), writers)
        self.assertIn(('release-prebuild', 'build'), writers)
        self.assertIn(('lane', 'lane-impact'), writers)

    # cas-rule: rule-176 scope: "(2) Each check runs once per change, at the cheapest point that catches its defect. Running the same check in more places is a defect."
    def test_native_test_deps_install_once_only_in_test_jobs_cas_32b6(self):
        native = './.github/actions/setup-native-test-deps'
        setup = policy.load(self.root / '.github/actions/setup-rust-linux/action.yml')
        self.assertNotIn(native, [step.get('uses') for step in setup['runs']['steps']])
        wired = {}
        for name in ('ci', 'lane', 'release', 'release-prebuild', 'full-validation'):
            workflow = policy.load(self.root / f'.github/workflows/{name}.yml')
            for job_id, job in workflow['jobs'].items():
                count = sum(step.get('uses') == native for step in job.get('steps', []))
                if count:
                    wired[(name, job_id)] = count
        self.assertEqual(wired, {('ci', 'scoped-validation-fast'): 1, ('ci', 'scoped-validation'): 1,
                                 ('ci', 'fast-validation-suite-shards'): 1,
                                 ('lane', 'lane-impact-tests'): 1})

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
        self.assertEqual(precheck-{'macos-check'},queue)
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

    def test_dispatch_and_queue_call_one_full_graph(self):
        caller = policy.load(self.root/'.github/workflows/full-validation.yml')
        self.assertEqual(set(caller['on']), {'workflow_dispatch', 'merge_group'})
        self.assertEqual(caller['jobs']['validation']['uses'], './.github/workflows/ci.yml')
        self.assertIs(caller['jobs']['validation']['with']['full-set'], True)
        jobs = self.ci()['jobs']
        common = {'inputs.full-set': True, 'vars.CAS_LANE_SLIM': 'true',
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
            context = {**common, 'github.event_name': event, 'github.ref': ref}
            return {name for name, job in jobs.items() if self.gh_expr(job.get('if', 'true'), context)}
        dispatch = selected('workflow_dispatch', 'refs/heads/main')
        queue = selected('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1')
        self.assertEqual(dispatch, queue)
        self.assertTrue({'fast-validation-preflight', 'fast-validation-light',
                         'fast-validation-journeys',
                         'fast-validation-suite-build', 'fast-validation-suite-shards',
                         'fast-validation-docs', 'fast-validation'}.issubset(dispatch))
        self.assertNotIn('scoped-validation-fast', dispatch)

    def test_queue_entry_selects_against_its_queue_base_cas_11e9(self):
        """cas-11e9: #2654, a one-file docs PR, ran all six shards, and web
        inputs changed since the last release ran journeys on every entry.
        Each entry now selects by its diff against the queue base."""
        git = lambda *args: subprocess.run(['git', *args], cwd=self.root, check=True,
                                           capture_output=True, text=True).stdout.strip()
        def put(path, text):
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            (self.root / path).write_text(text)
        for script in ('classify-ci-diff.sh', 'classify-web-inputs.py', 'classify-fast-admission.sh',
                       'ci-test-impact.py', 'rust_test_source.py', 'ci_tiers/queue-selection.py'):
            put(f'scripts/{script}', (policy.ROOT / 'scripts' / script).read_text())
            (self.root / 'scripts' / script).chmod(0o755)
        put('Cargo.toml', '[workspace]\nmembers = [\n    "cas-cli",\n    "crates/leaf",\n    "crates/other",\n]\n')
        manifest = '[package]\nname = "cas"\nversion = "{}"\n\n[dependencies]\nleaf = {{ path = "../crates/leaf" }}\n'
        put('cas-cli/Cargo.toml', manifest.format('0.1.0'))
        put('cas-cli/tests/smoke.rs', '#[test]\nfn smoke() {}\n')
        for name in ('leaf', 'other'):
            put(f'crates/{name}/Cargo.toml', f'[package]\nname = "{name}"\nversion = "0.1.0"\n')
            put(f'crates/{name}/src/lib.rs', '')
        put('hub-web/src/app.ts', 'export {}\n')
        put('docs/guide.md', '# Guide\n')
        git('init', '-q', '-b', 'main'); git('add', '-A')
        git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'release'); git('tag', 'v0.1.0')
        # Web changed after the release; the old release-tag base ran journeys for every later entry.
        put('hub-web/src/app.ts', 'export const landed = 1\n')
        git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qam', 'web lands')
        queue_base = git('rev-parse', 'HEAD')
        body = policy.load(policy.ROOT / '.github/actions/classify-required-diff/action.yml')['runs']['steps'][0]['run']
        jobs = self.ci()['jobs']
        build = next(s for s in jobs['fast-validation-suite-build']['steps'] if s.get('name') == 'Build full suite archive')
        heavy = policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']['suite-archive-heavy']
        self.assertEqual(next(s for s in heavy['steps'] if s.get('name') == 'Build full suite archive')['env'], build['env'])
        bin_dir = self.root / 'fake-bin'; bin_dir.mkdir()
        (bin_dir / 'cargo').write_text('#!/bin/sh\nprintf "%s\\n" "$*" > "$CALLS"\n'); (bin_dir / 'cargo').chmod(0o755)
        cases = {
            'rust': ('crates/leaf/src/lib.rs', 'pub fn f() {}\n',
                {'class': 'rust-touched', 'rust-unaffected': 'false', 'web-check-needed': 'false',
                 'journeys-check-needed': 'false', 'full-set': 'false', 'rust-archive': '-p cas -p leaf'}),
            'web': ('hub-web/src/app.ts', 'export const next = 2\n',
                {'class': 'hub-web-only', 'rust-unaffected': 'true', 'web-check-needed': 'true',
                 'journeys-check-needed': 'true', 'full-set': 'false'}),
            'docs-only': ('docs/guide.md', '# Guide\n\nMore.\n',
                {'class': 'docs-only', 'rust-unaffected': 'true', 'web-check-needed': 'false',
                 'journeys-check-needed': 'false', 'full-set': 'false'}),
            'version-bump': ('cas-cli/Cargo.toml', manifest.format('0.2.0'),
                {'class': 'rust-touched', 'rust-unaffected': 'false', 'web-check-needed': 'true',
                 'journeys-check-needed': 'true', 'full-set': 'true', 'comparison-base': '',
                 'rust-archive': '--workspace'}),
        }
        for case, (path, text, expected) in cases.items():
            with self.subTest(case=case):
                git('checkout', '-q', '-B', case, queue_base)
                put(path, text)
                git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qam', case)
                output = self.root / f'{case}.output'
                result = self.run_body(body, {'FULL_SET': 'true', 'RUST_ARCHIVE_SELECTION': 'true',
                                              'QUEUE_BASE': queue_base, 'FULL_VALIDATION': 'false',
                                              'BASE_SHA': queue_base, 'GITHUB_OUTPUT': str(output)})
                self.assertEqual(result.returncode, 0, result.stderr)
                values = dict(line.split('=', 1) for line in output.read_text().splitlines())
                expected.setdefault('comparison-base', queue_base)
                self.assertEqual({key: values[key] for key in expected}, expected)
                if case == 'rust':
                    calls = self.root / 'cargo.calls'
                    result = self.run_body(build['run'], {'PATH': f'{bin_dir}:{os.environ["PATH"]}', 'CALLS': str(calls),
                                                          'RUST_ARCHIVE': values['rust-archive']})
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(calls.read_text().split(), ['nextest', 'archive', '-p', 'cas', '-p', 'leaf',
                                                                 '--archive-file', 'fast-validation-suite.tar.zst'])
        # A docs-only entry runs no Rust and stands on its base's queue receipt.
        gate = next(s for s in jobs['fast-validation']['steps'] if s.get('name') == "Reuse the queue base's Rust receipt")
        queue = {'github.event_name': 'merge_group', 'needs.ci-diff.outputs.class': 'docs-only'}
        self.assertTrue(self.gh_expr(gate['if'], queue))
        self.assertFalse(self.gh_expr(gate['if'], {**queue, 'needs.ci-diff.outputs.class': 'rust-touched'}))
        (bin_dir / 'gh').write_text('#!/bin/sh\ncase "$2" in */artifacts*) printf "%s" "$ARTIFACTS" ;;\n'
            '*) printf "{\\"event\\":\\"merge_group\\",\\"status\\":\\"completed\\",\\"conclusion\\":\\"%s\\",\\"html_url\\":\\"https://ci/7\\"}" "$CONCLUSION" ;; esac\n')
        (bin_dir / 'gh').chmod(0o755)
        receipt = json.dumps({'artifacts': [{'name': 'merge-queue-validated-tree-' + git('rev-parse', f'{queue_base}^{{tree}}'),
                                             'expired': False, 'workflow_run': {'id': 7}}]})
        empty = json.dumps({'artifacts': []})
        release = git('rev-parse', 'v0.1.0')
        for label, artifacts, conclusion, main, passes in [
                ('base receipt', receipt, 'success', queue_base, True),
                ('base run failed', receipt, 'failure', queue_base, False),
                ('landed base without receipt', empty, 'success', queue_base, False),
                ('entry ahead still running', empty, 'success', release, True)]:
            with self.subTest(label=label):
                git('update-ref', 'refs/remotes/origin/main', main)
                result = self.run_body(gate['run'], {'PATH': f'{bin_dir}:{os.environ["PATH"]}', 'GITHUB_REPOSITORY': 'o/r',
                                                     'ARTIFACTS': artifacts, 'CONCLUSION': conclusion,
                                                     'QUEUE_BASE_SHA': queue_base})
                self.assertEqual(result.returncode == 0, passes, result.stderr)

    def test_light_job_keeps_each_folded_lane_gate_and_red_lanes_do_not_hide_later_ones_cas_9037(self):
        """CI tiers, Commander web and Slack bridge share one hosted job; each still
        runs exactly when its own input says so, and after an earlier lane went red."""
        job=self.ci()['jobs']['fast-validation-light']
        lanes={'CI_TIERS_NEEDED':'needs.ci-diff.outputs.rust-unaffected',
               'WEB_NEEDED':'needs.ci-diff.outputs.web-check-needed',
               'BRIDGE_NEEDED':'needs.ci-diff.outputs.bridge-check-needed'}
        gated={lane:[s for s in job['steps'] if f'env.{lane}' in s.get('if','')] for lane in lanes}
        self.assertTrue(all(gated.values()),gated)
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

    def test_three_shards_and_folded_plumbing_preserve_failure_protocol(self):
        jobs=self.ci()['jobs']
        removed={'fast-validation-runner-route','fast-validation-main-push-dedupe',
                 'fast-validation-suite','queue-flake-publication'}
        self.assertTrue(removed.isdisjoint(jobs))
        gate=jobs['fast-validation']
        self.assertEqual(self.gh_value(gate['name'], {'inputs.full-set':True}), 'Full-set gate')
        self.assertTrue({'ci-diff','fast-validation-suite-build',
            'fast-validation-suite-shards'}.issubset(gate['needs']))
        self.assertEqual(policy.load(self.root/'.github/workflows/full-validation.yml')['jobs']['fast-validation']['name'],
            'Fast Validation')
        for name,job in jobs.items():
            dependencies=job.get('needs',[])
            if isinstance(dependencies,str): dependencies=[dependencies]
            self.assertTrue(set(dependencies).issubset(jobs),name)
            self.assertNotIn(name,dependencies)
        self.assertTrue({'archive-mode','run-fast-validation',
            'reuse-source'}.issubset(jobs['ci-diff']['outputs']))
        shards=jobs['fast-validation-suite-shards']
        self.assertEqual(shards['strategy']['matrix']['shard'],list(range(1,4)))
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
                    'NATIVE_STATUS':str(native),'SHARD':str(slot),'GITHUB_EVENT_NAME':'merge_group',
                    'GITHUB_REF':'refs/heads/gh-readonly-queue/main/pr-1','IMPACT_BASE_SHA':''})
                self.assertEqual(result.returncode,native,result.stderr)
                argv=[json.loads(line) for line in calls.read_text().splitlines()]
                self.assertEqual(len(argv),1)
                self.assertEqual(argv[0][argv[0].index('--shard')+1],f'{slot}/3')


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
  [[ "$*" == 'scripts/ci-script-tests-for-diff.py --all --scope-base verified-base' ]]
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
        job = policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']['suite-archive-heavy']
        source = {'file': '.github/workflows/full-validation.yml', 'job': 'suite-archive-heavy'}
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

    def test_factory_runs_cancel_while_full_runs_stay_independent(self):
        cases = [('push', 'refs/heads/factory/fixture', True, True),
                 ('workflow_dispatch', 'refs/heads/main', False, False),
                 ('push', 'refs/heads/epic/ordinary', False, False),
                 ('push', 'refs/heads/main', False, False),
                 ('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1', False, False)]

        def valid(workflow, routes):
            import re
            concurrency = workflow.get('concurrency', {})
            def group(context):
                return re.sub(r'\$\{\{.*?\}\}', lambda m: str(self.gh_value(m.group(), context)),
                              concurrency.get('group', ''))
            for event, ref, cancels, grouped in routes:
                values = [{'github.event_name': event, 'github.ref': ref, 'github.run_id': str(run)} for run in [1, 2]]
                if any(self.gh_expr(concurrency.get('cancel-in-progress', 'false'), v) != cancels for v in values):
                    return False
                groups = [group(v) for v in values]
                if (bool(groups[0]) and groups[0] == groups[1]) != grouped:
                    return False
            return True
        workflow = self.ci()
        self.assertTrue(valid(workflow, cases))
        for mutate in (
            lambda w: w.pop('concurrency'),
            lambda w: w['concurrency'].__setitem__('cancel-in-progress', True),
            lambda w: w['concurrency'].__setitem__('group', 'ci-${{ github.ref }}'),
            lambda w: w['concurrency'].__setitem__('cancel-in-progress', False),
        ):
            changed = copy.deepcopy(workflow)
            mutate(changed)
            self.assertFalse(valid(changed, cases))

        caller = policy.load(self.root / '.github/workflows/full-validation.yml')
        self.assertNotIn('concurrency', caller)
        self.assertTrue(valid(caller, [cases[1], cases[-1]]))

    @staticmethod
    def gh_value(expression, context):
        """Evaluate a GitHub expression over a flat context mapping."""
        import re
        if isinstance(expression, bool):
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
        body = re.sub(r'\b(?:github|needs|steps|vars|inputs|env|runner)\.[\w.-]+', lambda m: repr(context.get(m.group(0), '')), body)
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
        self.assertEqual(len(cached),6)
        # Cross-run archive reuse must point consumers at its original run.
        download=next(s for s in jobs['fast-validation-suite-shards']['steps']
            if s.get('with',{}).get('name')=='fast-validation-suite-archive')
        self.assertEqual(download['with']['run-id'], '${{ needs.fast-validation-suite-build.outputs.producer-run || github.run_id }}')

    def test_slim_factory_lanes_run_only_in_lane_yml_on_opted_in_runners_cas_32e9_cas_3b5e(self):
        """cas-14e0/cas-32e9: factory pushes start in lane.yml. Slim on: only
        the named lane jobs run, locally when CASSY_LANE_SELF_HOSTED is enabled.
        Slim off: the full ci.yml is called. No fork-capable trigger reaches
        the local runners, and ci.yml routes nothing else there."""
        lane = policy.load(self.root / '.github/workflows/lane.yml')
        ci = self.ci()
        local = ['self-hosted', 'Linux', 'X64', 'cas-lane-light']
        self.assertEqual((lane['name'], ci['name']), ('CI', 'CI'), 'ci_completed and the CI watcher select runs by name')
        # cas-3b5e: the light slots take lanes only; the 12-way Rust jobs of the
        # merge queue and release never select them.
        for source in ('ci.yml', 'release.yml'):
            text = (self.root / '.github/workflows' / source).read_text()
            self.assertNotIn('cas-lane-light', text, source)
        self.assertNotIn('cas-ci-32core', json.dumps(lane['jobs']))
        self.assertEqual(lane['on'], {'push': {'branches': ['factory/**']}})
        self.assertNotIn('factory/**', ci['on']['push']['branches'])
        self.assertIn('workflow_call', ci['on'])
        self.assertNotIn('pull_request_target', ci['on'])
        jobs = lane['jobs']
        self.assertEqual(jobs['full']['uses'], './.github/workflows/ci.yml')
        # GitHub validates every callee job, including jobs skipped on a lane.
        authority = {'none':0,'read':1,'write':2}
        ceiling = jobs['full']['permissions']
        for name,job in ci['jobs'].items():
            for permission,value in job.get('permissions',ci['permissions']).items():
                self.assertLessEqual(authority[value],authority[ceiling.get(permission,'none')],
                                     f'{name} requests {permission}:{value} above the reusable caller ceiling')
        # All slim factory diffs execute the rows once, in classification,
        # before either docs or code admission can pass. No worker receipt is trusted.
        fast_steps = [(name, step) for name, job in jobs.items()
                      for step in job.get('steps', [])
                      if './scripts/release-gate.sh --fast-rows' in step.get('run', '')]
        self.assertEqual(len(fast_steps), 1)
        name, fast = fast_steps[0]
        self.assertEqual(name, 'ci-diff')
        self.assertNotIn('if', fast)
        self.assertNotIn('--only scripts/terminal-qa.test.mjs', json.dumps(jobs),
                         'the changed-script row already runs terminal QA')
        self.assertEqual(fast['env']['BASE_SHA'], '${{ steps.classify-diff.outputs.comparison-base }}')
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
                result = self.run_body(fast['run'], dict(
                    PATH=f'{bin_dir}:{os.environ["PATH"]}', CALLS=str(calls),
                    BASE_SHA=base, ZERO_BASE_REF='origin/main'))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(calls.read_text().splitlines(), ['--fast-rows', '--base', expected])
        failed = self.run_body(fast['run'], dict(
            PATH=f'{bin_dir}:{os.environ["PATH"]}', CALLS=str(calls),
            BASE_SHA='comparison-base', ZERO_BASE_REF='origin/main', GATE_STATUS='1'))
        self.assertNotEqual(failed.returncode, 0, 'failed rows must fail CI admission')
        slim_jobs = {name: job for name, job in jobs.items() if name != 'full'}
        self.assertEqual(
            {job['name'] for job in slim_jobs.values()},
            {'Classify CI diff', 'Docs Lint', 'Scoped Validation (fast)', 'Scoped Validation (factory/PR)',
             'Scoped Validation — impact build', 'Scoped Validation — impact overrun',
             'Scoped Validation — impact tests ${{ matrix.shard }}/${{ needs.lane-impact.outputs.shard-total }}',
             'Scoped Validation — Commander journeys ${{ matrix.shard }}/${{ needs.ci-diff.outputs.journey-shard-total }}'},
            'merge admission and the CI watchers read these exact check names')
        # The impact build and its test shards use the trusted local lane
        # slots (cas-260e); overrun reporting and browser jobs stay hosted.
        impact = {name: slim_jobs.pop(name) for name in ('lane-impact', 'lane-impact-overrun', 'lane-impact-tests', 'lane-journeys')}
        self.assertEqual(impact['lane-impact-tests']['needs'], 'lane-impact')
        local_jobs = ('lane-impact', 'lane-impact-tests')
        self.assertEqual([impact[name]['runs-on'] for name in local_jobs], [local, local])
        self.assertEqual({job['runs-on'] for name, job in impact.items() if name not in local_jobs}, {'ubuntu-latest'})
        for slim, unaffected in itertools.product(('true', ''), ('true', 'false')):
            ctx = {'vars.CAS_LANE_SLIM': slim, 'needs.ci-diff.outputs.rust-unaffected': unaffected}
            self.assertEqual(self.gh_expr(impact['lane-impact']['if'], ctx), slim == 'true' and unaffected == 'false')
        for slim in ('true', '', 'false'):
            ctx = {'vars.CAS_LANE_SLIM': slim, 'needs.ci-diff.outputs.class': 'rust-touched'}
            self.assertEqual(self.gh_expr(jobs['full']['if'], ctx), slim != 'true', slim)
            for name in ('ci-diff', 'scoped-validation-fast', 'scoped-validation'):
                with self.subTest(job=name, slim=slim):
                    self.assertEqual(self.gh_expr(slim_jobs[name]['if'], ctx), slim == 'true')
        for name, job in slim_jobs.items():
            with self.subTest(job=name):
                runner = lambda enabled: self.gh_value(job['runs-on'], {'vars.CASSY_LANE_SELF_HOSTED': enabled})
                self.assertEqual(runner('enabled'), local)
                for off in ('', 'disabled'):
                    self.assertEqual(runner(off), 'ubuntu-latest')
        for name, job in ci['jobs'].items():
            self.assertNotIn('cas-ci-32core', json.dumps(job.get('runs-on', '')), name)

    def test_lane_build_step_retains_both_streams_without_masking_failure(self):
        job = policy.load(self.root / '.github/workflows/lane.yml')['jobs']['lane-impact']
        step = next(step for step in job['steps'] if step.get('id') == 'build')
        self.assertEqual(step.get('shell'), 'bash')
        body = step['run']
        commands = self.root / 'bin'
        commands.mkdir()
        producer = commands / 'python3'
        producer.write_text('#!/bin/sh\necho own >> "$CALLS"\nprintf \'%s\\n\' \'{"phase":"compile","seconds":7}\'\nprintf \'%s\\n\' \'{"phase":"tests","count":3}\' >&2\nexit "$FIXTURE_EXIT"\n')
        producer.chmod(0o755)
        cargo = commands / 'cargo'
        cargo.write_text('#!/bin/sh\n[ "$*" = "tree --workspace --locked --target x86_64-unknown-linux-gnu" ]\n')
        cargo.chmod(0o755)
        calls = self.root / 'calls'
        for status in (0, 17):
            calls.write_text('')
            result = self.run_body(body, dict(PATH=str(commands) + os.pathsep + os.environ['PATH'],
                GITHUB_OUTPUT=str(self.root / 'outputs'), FIXTURE_EXIT=str(status), CALLS=str(calls)))
            self.assertEqual(result.returncode, status, result.stdout + result.stderr)
            self.assertEqual(calls.read_text().splitlines(), ['own'])
            log = self.root / 'target/ci-impact/build.log'
            self.assertEqual(log.read_text().splitlines(),
                ['{"phase":"compile","seconds":7}', '{"phase":"tests","count":3}'])
            uploads = [step['with']['path'] for step in job['steps']
                if step.get('uses', '').startswith('actions/upload-artifact@') and step.get('if') == 'always()']
            self.assertTrue(any(log.is_relative_to(self.root / path) for path in uploads))

    # cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
    def test_lane_runs_only_selected_commander_journeys_and_names_failures_cas_6a42(self):
        """cas-6a42: cas-cab9 broke HUB-J12 yet passed its lane; the frozen
        train's full run found it. A delivery touching hub-web src, e2e or dist
        now runs the journeys journeys-for-diff.py selects, and a red one is named."""
        jobs = policy.load(self.root / '.github/workflows/lane.yml')['jobs']
        plan = next(s for s in jobs['ci-diff']['steps'] if s.get('id') == 'journeys')
        job = jobs['lane-journeys']
        self.assertEqual(job['strategy']['matrix']['include'], '${{ fromJSON(needs.ci-diff.outputs.journey-shards) }}')
        for slim, shards, expected in [('true', '[{"shard": 1}]', True), ('true', '[]', False),
                                       ('true', '', False), ('', '[{"shard": 1}]', False)]:
            self.assertEqual(self.gh_expr(job['if'], {'vars.CAS_LANE_SLIM': slim,
                             'needs.ci-diff.outputs.journey-shards': shards}), expected)
        environment = os.environ.copy()
        for key in subprocess.check_output(['git', 'rev-parse', '--local-env-vars'], text=True).splitlines():
            environment.pop(key, None)
        git = lambda *args: subprocess.check_output(['git', '-C', str(self.root), *args], env=environment, text=True).strip()
        calls, output = self.root / 'selector-calls', self.root / 'github-output'
        files = {'scripts/journeys-for-diff.py': 'import json, os, sys\n'
                 'open(os.environ["CALLS"], "a").write(" ".join(sys.argv[1:]) + "\\n")\n'
                 'print(json.dumps({"journeys": [{"id": i} for i in os.environ["SELECTED"].split()]}))\n',
                 'hub-web/e2e/journeys/network-switch.journey.ts': 'test("HUB-J12 a", f);\ntest("HUB-J12 b", f);\n',
                 'hub-web/e2e/journeys/reply-typed.journey.ts': 'test("HUB-J5 typed", f);\n'}
        for name, text in files.items():
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
            (self.root / name).write_text(text)
        git('init', '-q'); git('config', 'user.name', 'CI fixture'); git('config', 'user.email', 'fixture@example.test')
        git('add', '.'); git('commit', '-qm', 'base')
        def select(changed, base=True):
            start = git('rev-parse', 'HEAD')
            (self.root / changed).parent.mkdir(parents=True, exist_ok=True)
            (self.root / changed).write_text('change\n')
            git('add', '.'); git('commit', '-qm', changed)
            calls.write_text(''); output.write_text('')
            result = subprocess.run([shutil.which('bash'), '-euo', 'pipefail', '-c', plan['run']], cwd=self.root,
                                    env={**environment, 'BASE_SHA': start if base else '', 'CALLS': str(calls),
                                         'SELECTED': 'HUB-J12 HUB-J5', 'GITHUB_OUTPUT': str(output)},
                                    text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            values = dict(line.split('=', 1) for line in output.read_text().splitlines())
            return start, calls.read_text().splitlines(), json.loads(values['shards']), int(values['total'])
        self.assertEqual(select('cas-cli/src/lib.rs')[1:], ([], [], 0), 'a non-web delivery runs no journeys')
        start, argv, shards, total = select('hub-web/src/view.ts')
        self.assertEqual((argv, total, [s['journeys'] for s in shards]), ([f'{start} HEAD'], 1, ['HUB-J12 HUB-J5']))
        self.assertEqual(select('docs/notes.md', base=False)[1], ['--all'], 'an unknown base runs every journey')
        # The run step passes the shard's filter and names each failing journey.
        hub = self.root / 'hub-web'
        bin_dir = self.root / 'bin'; bin_dir.mkdir()
        for name, body in {'npx': ':', 'node': 'echo /fixture/chrome', 'ldd': 'echo libfixture.so',
                           'npm': '[[ "$1" == run ]] || exit 0\nprintf "%s\\n" "$@" > "$CALLS"\nmkdir -p e2e/.results\n'
                                  '[[ -z "$REPORT" ]] || printf %s "$REPORT" > e2e/.results/report.json\nexit "$STATUS"'}.items():
            (bin_dir / name).write_text('#!/bin/bash\n' + body + '\n'); (bin_dir / name).chmod(0o755)
        spec = lambda line, status: {'title': f'HUB-J12 part {line}', 'file': 'network-switch.journey.ts',
                                     'line': line, 'tests': [{'status': status}]}
        # Each failure is a GitHub ::error annotation: journey IDs in its title,
        # spec location first in its message. A run without a report is red too.
        for status, specs, red, named in [
            (1, [spec(19, 'expected'), spec(593, 'unexpected')], True, [(['HUB-J12'], 'network-switch.journey.ts:593')]),
            (0, [spec(19, 'expected')], False, []),
            (1, None, True, [([], None)])]:
            with self.subTest(status=status, specs=specs):
                shutil.rmtree(hub / 'e2e/.results', ignore_errors=True)
                report = json.dumps({'suites': [{'title': 'journeys', 'specs': [], 'suites': [{'specs': specs}]}]}) if specs else ''
                result = subprocess.run([shutil.which('bash'), '-euo', 'pipefail', '-c', job['steps'][1]['run']], cwd=hub,
                                        env={**environment, 'PATH': f'{bin_dir}:{environment["PATH"]}', 'CALLS': str(calls),
                                             'GREP': shards[0]['grep'], 'REPORT': report, 'STATUS': str(status)},
                                        text=True, capture_output=True)
                self.assertEqual(result.returncode != 0, red, result.stdout + result.stderr)
                argv = calls.read_text().splitlines()
                self.assertEqual(argv[argv.index('--grep') + 1], shards[0]['grep'])
                errors = [line[len('::error title='):].split('::', 1) for line in result.stdout.splitlines()
                          if line.startswith('::error ')]
                ids = [re.findall(r'\b[A-Z]+-J\d+\b', title) for title, _ in errors]
                self.assertEqual([(i, message.split()[0] if i else None) for i, (_, message) in zip(ids, errors)], named)

    def test_green_queue_receipt_cannot_skip_clippy(self):
        job = self.ci()['jobs']['clippy']
        context = {'github.event_name': 'push', 'github.ref': 'refs/heads/main',
                   'needs.ci-diff.outputs.class': 'rust-touched',
                   'needs.ci-diff.outputs.reuse-source': 'merge-queue',
                   'steps.tree-dedupe.outputs.run-heavy': 'false'}
        self.assertTrue(self.gh_expr(job['if'], context))
        for step in job['steps']:
            self.assertTrue(self.gh_expr(step.get('if', 'true'), context), step.get('name', step.get('uses')))

    def test_archive_main_cache_priming_preserves_validation_and_trusted_writes(self):
        jobs = self.ci()['jobs']
        archive = jobs['fast-validation-suite-build']
        prime = jobs['fast-validation-suite-cache']
        setup = lambda job: next(step for step in job['steps']
            if step.get('uses') == './.github/actions/setup-rust-linux')
        consumer, producer = setup(archive), setup(prime)
        action = policy.load(self.root / '.github/actions/setup-rust-linux/action.yml')
        cache = next(step for step in action['runs']['steps']
                     if step.get('uses') == 'Swatinem/rust-cache@v2')
        for field in ('cache-key', 'shared-key'):
            self.assertTrue(consumer['with'][field])
            self.assertEqual(consumer['with'][field], producer['with'][field])
        self.assertEqual(producer['with'].get('cache-on-failure'), 'false',
                         'cancelled or timed-out priming must not freeze a partial exact cache')
        self.assertEqual(cache['with']['cache-on-failure'], '${{ inputs.cache-on-failure }}')
        self.assertEqual(action['inputs']['cache-on-failure']['default'], 'true')
        self.assertEqual(archive['env'], prime['env'], 'cache lookup must see the actual archive profile')
        for name in ('CARGO_PROFILE_DEV_DEBUG','CARGO_PROFILE_TEST_DEBUG'):
            self.assertEqual(archive['env'][name],'0')
        self.assertTrue(prime['continue-on-error'], 'cache maintenance cannot fail a required validation')
        build = next(step for step in archive['steps'] if step.get('name') == 'Build full suite archive')
        seed = next(step for step in prime['steps'] if step.get('name') == 'Prime full suite archive dependencies')
        self.assertEqual(build['run'], seed['run'])
        # The heavy slot's archive is adopted in place of this build: same inputs.
        heavy = policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']['suite-archive-heavy']
        self.assertEqual(next(step for step in heavy['steps'] if step.get('name') == 'Build full suite archive')['run'], build['run'])
        self.assertEqual({k: heavy['env'][k] for k in archive['env']}, archive['env'])
        self.assertEqual(heavy['env']['CARGO_INCREMENTAL'], self.ci()['env']['CARGO_INCREMENTAL'])
        (self.root/'scripts').mkdir(exist_ok=True)
        shutil.copyfile(policy.ROOT/'scripts/ci-queue-flakes.py',self.root/'scripts/ci-queue-flakes.py')
        calls = self.root / 'cargo.calls'
        bin_dir = self.root / 'cache-bin';bin_dir.mkdir()
        cargo = bin_dir / 'cargo'
        cargo.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$CALLS"\nexit "${CARGO_STATUS:-0}"\n')
        cargo.chmod(0o755)
        cases = [
            ('push', 'refs/heads/main', 'merge-queue', 'false', True, False, True),
            ('push', 'refs/heads/main', '', 'true', False, True, True),
            ('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1', '', 'true', False, True, False),
            ('workflow_dispatch', 'refs/heads/train', '', 'true', False, True, False),
            ('schedule', 'refs/heads/main', '', 'true', False, True, False),
            ('push', 'refs/tags/v1', '', 'true', False, True, False),
            ('push', 'refs/heads/factory/x', '', 'true', False, False, False),
        ]
        for event, ref, reuse, run, primes, validates, writes in cases:
            for hit in ('true', 'false', '', 'unexpected'):
                with self.subTest(event=event, ref=ref, hit=hit):
                    context = {'github.event_name':event, 'github.ref':ref,
                        'github.repository':'Richards-LLC/cassy',
                        'github.event.repository.fork':False,
                        'needs.ci-diff.outputs.class':'rust-touched',
                        'needs.ci-diff.outputs.rust-unaffected':'false',
                        'steps.classify-diff.outputs.rust-unaffected':'false',
                        'needs.ci-diff.outputs.run-fast-validation':run,
                        'needs.ci-diff.outputs.reuse-source':reuse,
                        'needs.ci-diff.outputs.archive-mode':'hosted',
                        'steps.rust-setup.outputs.cache-hit':hit}
                    self.assertEqual(self.gh_value(action['outputs']['cache-hit']['value'],
                        {f'steps.{cache["id"]}.outputs.cache-hit':hit}),hit)
                    self.assertEqual(self.gh_expr(prime['if'],context),primes)
                    self.assertEqual(self.gh_expr(archive['if'],context),validates)
                    self.assertTrue(self.gh_expr(build['if'],context), 'queue cache hits still compile current source')
                    self.assertEqual(self.gh_expr(seed['if'],context),hit != 'true')
                    for caller in (consumer, producer):
                        save = self.gh_value(caller['with']['cache-save-if'],context)
                        inputs = {f'inputs.{name}':info.get('default','') for name,info in action['inputs'].items()}
                        inputs.update({'inputs.cache-key':caller['with']['cache-key'],
                                       'inputs.shared-key':caller['with']['shared-key'],
                                       'inputs.cache-save-if':str(save).lower()})
                        self.assertEqual(self.gh_expr(cache['with']['save-if'],inputs),writes)
                        for field in ('key','shared-key'):
                            source = 'cache-key' if field == 'key' else field
                            self.assertEqual(self.gh_value(cache['with'][field],inputs),caller['with'][source])
                        self.assertEqual(self.gh_value(cache['with']['cache-targets'],inputs),'true',
                                         'read-only consumers must still restore target dependencies')
                    if primes and self.gh_expr(seed['if'],context):
                        calls.write_text('')
                        result = self.run_body(seed['run'], {'PATH':f'{bin_dir}:{os.environ["PATH"]}',
                                                           'CALLS':str(calls),'GITHUB_EVENT_NAME':event,'GITHUB_REF':ref})
                        self.assertEqual(result.returncode,0,result.stderr)
                        self.assertEqual(calls.read_text().splitlines(),[
                            'nextest archive --workspace --archive-file fast-validation-suite.tar.zst'])
        # Cache maintenance must not sit in the transitive graph of required contexts.
        def dependencies(name):
            needs = jobs[name].get('needs', [])
            if isinstance(needs,str): needs = [needs]
            return set(needs).union(*(dependencies(parent) for parent in needs))
        for name in ('fast-validation','macos-check'):
            self.assertNotIn('fast-validation-suite-cache',dependencies(name))
        docs = {**context,'github.event_name':'push','github.ref':'refs/heads/main',
                'needs.ci-diff.outputs.reuse-source':'merge-queue',
                'needs.ci-diff.outputs.run-fast-validation':'false',
                'needs.ci-diff.outputs.class':'docs-only'}
        self.assertFalse(self.gh_expr(prime['if'],docs))
        # cas-dab7: the hosted takeover stays warm while the queue uses the heavy slots.
        self.assertTrue(self.gh_expr(prime['if'],{**docs,
            'needs.ci-diff.outputs.class':'rust-touched',
            'vars.CASSY_MERGE_QUEUE_SELF_HOSTED':'enabled'}))
        calls.write_text('')
        failed = self.run_body(seed['run'], {'PATH':f'{bin_dir}:{os.environ["PATH"]}',
                                           'CALLS':str(calls),'CARGO_STATUS':'17',
                                           'GITHUB_EVENT_NAME':'push','GITHUB_REF':'refs/heads/main'})
        self.assertEqual(failed.returncode,17, 'a compile failure cannot become a claimed prime')

    def test_macos_check_only_warms_missing_main_cache_after_queue_proof(self):
        job = self.ci()['jobs']['macos-check']
        cache = next(step for step in job['steps'] if step.get('id') == 'cargo-cache')
        decision = next(step for step in job['steps'] if step.get('id') == 'cache-work')
        compile_step = next(step for step in job['steps'] if step.get('name') == 'Check workspace')
        seed = next(step for step in job['steps'] if step.get('id') == 'seed-cache')
        cases = [
            ('push', 'refs/heads/main', 'merge-queue', 'true', False),
            ('push', 'refs/heads/main', 'merge-queue', 'false', True),
            ('push', 'refs/heads/main', 'merge-queue', '', True),
            ('push', 'refs/heads/main', '', 'true', True),
        ]
        for event, ref, reuse, hit, expected in cases:
            with self.subTest(event=event, reuse=reuse, hit=hit):
                context = {'github.event_name': event, 'github.ref': ref,
                           'github.base_ref': 'main', 'github.event.repository.default_branch': 'main',
                           'needs.ci-diff.outputs.class': 'rust-touched',
                           'needs.ci-diff.outputs.run-fast-validation': 'false' if reuse else 'true',
                           'needs.ci-diff.outputs.reuse-source': reuse,
                           'steps.classify-diff.outputs.rust-unaffected': 'false'}
                self.assertTrue(self.gh_expr(job['if'], context))
                self.assertEqual(self.gh_value(cache['with']['lookup-only'], context), reuse == 'merge-queue')
                output = self.root / 'cache-decision.output'
                output.write_text('')
                result = subprocess.run(['bash', '-c', decision['run']], text=True, capture_output=True,
                    env={**os.environ, 'GITHUB_OUTPUT': str(output), 'GITHUB_EVENT_NAME': event,
                         'GITHUB_REF': ref, 'REUSE_SOURCE': reuse, 'CACHE_HIT': hit,
                         'PRIOR_RUN_URL': 'https://example.test/queue/123'})
                self.assertEqual(result.returncode, 0, result.stderr)
                outputs = dict(line.split('=', 1) for line in output.read_text().splitlines())
                self.assertEqual(outputs['run-check'] == 'true', expected)
                if not expected:
                    self.assertIn('https://example.test/queue/123', result.stdout)
                context['steps.cache-work.outputs.run-check'] = str(expected).lower()
                self.assertEqual(self.gh_expr(seed['if'], context), reuse == 'merge-queue' and expected)
                # Both cache actions must address the same job/profile key.
                self.assertEqual(seed['uses'], cache['uses'])
                for key in ('key', 'shared-key', 'prefix-key', 'workspaces'):
                    self.assertEqual(seed.get('with', {}).get(key), cache['with'].get(key))
                self.assertEqual(self.gh_expr(cache['with']['save-if'], context), ref == 'refs/heads/main' and reuse != 'merge-queue')
                self.assertEqual(self.gh_expr(compile_step['if'], context), expected)
                for name in ('Install Zig', 'Setup sccache', 'Probe sccache backend'):
                    step = next(s for s in job['steps'] if s.get('name') == name)
                    self.assertEqual(self.gh_expr(step['if'], context), expected)
        # cas-04c3: neither normal queue validation nor full-gate reuse may
        # acquire a Darwin runner. Release Prebuild owns pre-publish proof.
        for run, reuse in [('true', ''), ('false', 'full-gate')]:
            self.assertFalse(self.gh_expr(job['if'], {**context,
                'github.event_name': 'merge_group',
                'github.ref': 'refs/heads/gh-readonly-queue/main/pr-1-abc',
                'needs.ci-diff.outputs.run-fast-validation': run,
                'needs.ci-diff.outputs.reuse-source': reuse}))
        self.assertFalse(self.gh_expr(job['if'], {**context, 'github.event_name': 'push',
            'github.ref': 'refs/heads/factory/x'}))
        self.assertFalse(self.gh_expr(job['if'], {**context, 'github.event_name': 'push',
            'github.ref': 'refs/heads/main', 'needs.ci-diff.outputs.class': 'docs-only'}))

    def test_lane_slim_is_off_by_default_and_only_slims_factory_pushes_cas_eac2(self):
        jobs = self.ci()['jobs']
        def runs(job, name, slim, fast, event='push', ref='refs/heads/factory/w'):
            step = next(s for s in jobs[job]['steps'] if s.get('name') == name)
            context = {
                'needs.ci-diff.outputs.class': 'rust-touched',
                'github.event_name': event, 'github.ref': ref, 'vars.CAS_LANE_SLIM': slim,
                'needs.ci-diff.outputs.fast-admission': fast,
                'needs.ci-diff.outputs.rust-unaffected': 'false'}
            for key, value in jobs[job].get('env', {}).items():
                context[f'env.{key}'] = str(self.gh_value(value, context)).lower()
            return self.gh_expr(step['if'], context)
        rust = 'Run change-scoped tests with impact evidence'
        for job, name, fast in [
            ('docs-lint', 'Run no-build release gate rows', 'true'),
            ('scoped-validation-fast', 'Run no-build release gate rows', 'true'),
            ('scoped-validation-fast', rust, 'true'),
            ('scoped-validation', rust, 'false'),
        ]:
            with self.subTest(job=job, step=name):
                self.assertTrue(runs(job, name, '', fast), 'unset CAS_LANE_SLIM keeps the lane as it was')
                self.assertFalse(runs(job, name, 'true', fast))
        self.assertTrue(runs('scoped-validation', rust, 'true', 'false', event='pull_request', ref='refs/pull/1/merge'))
        # Factory fast rows already lint the same Markdown diff. Other events
        # retain the standalone lint instead of losing their only owner.
        for slim in ['', 'true']:
            self.assertFalse(runs('docs-lint', 'Markdown lint', slim, 'true'))
            for event in ['pull_request', 'merge_group']:
                self.assertTrue(runs('docs-lint', 'Markdown lint', slim, 'true',
                                     event=event, ref='refs/pull/1/merge'))

    def test_release_fixtures_run_only_for_scripts_changes_in_both_lane_paths(self):
        scripts = ['test-release.sh', 'test-release-publish.sh', 'test-install-on-publish.sh', 'test-hub-pin.sh']
        calls = self.root / 'fixture-calls'
        for name in scripts:
            script = self.root / 'scripts' / name
            script.parent.mkdir(parents=True, exist_ok=True)
            script.write_text('#!/usr/bin/env bash\nprintf "%s\\n" "${0##*/}" >> "$CALLS"\n'
                              '[[ "${FAIL_FIXTURE:-}" != "${0##*/}" ]]\n')
            script.chmod(0o755)
        # Lane CI alone also runs the hosted-Commander deploy fixture (cas-7a33).
        deploy = 'test-deploy-hub-release.py'
        (self.root / 'scripts' / deploy).write_text(
            'import os, sys\nopen(os.environ["CALLS"], "a").write(os.path.basename(__file__) + "\\n")\n'
            'sys.exit(os.environ.get("FAIL_FIXTURE") == os.path.basename(__file__))\n')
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
            for workflow in ['ci.yml', 'lane.yml']:
                with self.subTest(workflow=workflow, changed=changed):
                    job = policy.load(self.root / '.github/workflows' / workflow)['jobs']['scoped-validation']
                    steps = [s for s in job['steps'] if './scripts/test-release.sh' in s.get('run', '')]
                    self.assertEqual(len(steps), 1, 'release fixtures must be wired once in the existing scoped job')
                    step = steps[0]
                    signal = {'steps.pr-dedupe.outputs.covered': 'false'}
                    self.assertTrue(self.gh_expr(step['if'], signal))
                    self.assertFalse(self.gh_expr(step['if'], {**signal, 'steps.pr-dedupe.outputs.covered': 'true'}))
                    calls.write_text('')
                    result = run(step, base)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    lane_only = [deploy] if expected and workflow == 'lane.yml' else []
                    self.assertEqual(calls.read_text().splitlines(), expected + lane_only)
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
                       if s.get('working-directory') == 'hub-web'),
                  policy.load(self.root / '.github/workflows/lane.yml')['jobs']['lane-journeys']['steps'][1]['run']]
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

    def test_real_required_rollup_rejects_every_failed_or_cancelled_dependency(self):
        job = self.ci()['jobs']['fast-validation']
        pr = next(s for s in job['steps'] if 'SCOPED' in s.get('env', {}))
        self.assertIn('scoped-validation-fast', job['needs'])
        for state in ['success', 'skipped', 'failure', 'cancelled', '']:
            self.assertEqual(self.run_body(pr['run'], {'CI_DIFF': 'success', 'SCOPED': state}).returncode == 0,
                             state in ['success', 'skipped'])
        classifier = next(s for s in job['steps'] if 'CI_DIFF' in s.get('env', {}))
        for state in ['success', 'skipped', 'failure', 'cancelled', '']:
            self.assertEqual(self.run_body(classifier['run'], {'CI_DIFF': state}).returncode == 0,
                             state == 'success')
        step = next(s for s in job['steps'] if 'test "$PREFLIGHT" = success' in s.get('run', ''))
        dependencies = {re.fullmatch(r'\$\{\{ needs\.([\w-]+)\.result \}\}', value)[1]
                        for value in step['env'].values()}
        self.assertEqual(dependencies | {'ci-diff', 'scoped-validation-fast'}, set(job['needs']))
        healthy = dict.fromkeys(step['env'], 'success')
        self.assertEqual(self.run_body(step['run'], healthy).returncode, 0)
        for key, value in itertools.product(healthy, ['failure', 'cancelled']):
            with self.subTest(dependency=key, verdict=value):
                self.assertNotEqual(self.run_body(step['run'], {**healthy, key:value}).returncode, 0)
        # Input-gated lanes may be skipped; the always-on lanes may not.
        for key in ['LIGHT', 'JOURNEYS']:
            with self.subTest(skipped=key):
                self.assertEqual(self.run_body(step['run'], {**healthy, key: 'skipped'}).returncode, 0)
        for key in ['PREFLIGHT', 'SUITE_BUILD', 'SHARDS', 'DOCS']:
            with self.subTest(skipped=key):
                self.assertNotEqual(self.run_body(step['run'], {**healthy, key: 'skipped'}).returncode, 0)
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
        lane = policy.load(self.root / '.github/workflows/lane.yml')
        for job in [jobs['scoped-validation-fast'], lane['jobs']['scoped-validation-fast'], jobs['fast-validation-light']]:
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
        for path in ['scripts/ci-script-tests-for-diff.py', 'cas-cli/Makefile']:
            destination = self.root / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(policy.ROOT / path, destination)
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
                                 dict(web='false', browser='false', pdf='false', lint='false'))
                context = {'inputs.full-tier': 'false', **{
                    f'steps.script-tests.outputs.{key}': val for key, val in signals.items()}}
                routing = {'github.event_name': 'pull_request', 'github.ref': 'refs/pull/1/merge',
                           'needs.ci-diff.outputs.class': 'docs-only',
                           'needs.ci-diff.outputs.script-tests-needed': signals['needed']}
                self.assertEqual(self.gh_expr(admission['if'], routing), expected)
                self.assertFalse(self.gh_expr(admission['env']['LEGACY_SCOPED'], routing))
                # Reusing the job for PR suites must not start its legacy Rust
                # or release checks for events that previously skipped them.
                for step in admission['steps'][1:]:
                    if step.get('uses') != f'./{action}':
                        self.assertFalse(self.gh_expr(step['if'], {**routing, 'env.LEGACY_SCOPED': 'false'}))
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
                        NEED_LINT='false', NEED_WEB='false', NEED_BROWSER='false', NEED_PDF='false'))
                    self.assertEqual(provision.returncode, 0, provision.stderr)
                    result = self.run_body(run['run'], env)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn('suite actually ran', result.stdout)
                    self.assertIn('PASS python3 scripts/test-journey-bundles.py', result.stdout)
                    (self.root / 'scripts/test-journey-bundles.py').write_text('raise SystemExit(17)\n')
                    failed = self.run_body(run['run'], env)
                    self.assertEqual(failed.returncode, 1, failed.stdout + failed.stderr)
                git('reset', '--hard', 'HEAD^')
                output.unlink()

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

    def test_real_runner_route_defaults_to_hosted_and_requires_queue_opt_in(self):
        jobs = self.ci()['jobs']
        route = next(s for s in jobs['ci-diff']['steps'] if s.get('id') == 'route')['run']
        heavy = policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']['suite-archive-heavy']
        guard = next(s for s in heavy['steps'] if s.get('name') == 'Verify self-hosted archive trust boundary')['run']
        guard_script = self.root / 'scripts/check-cassy-actions-runner-isolation.sh'; guard_script.parent.mkdir(exist_ok=True)
        shutil.copyfile(policy.ROOT / guard_script.relative_to(self.root), guard_script); guard_script.chmod(0o755)
        local = ['self-hosted','Linux','X64','cas-ci-32core']
        self.assertEqual(heavy['runs-on'], local)
        events = [('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1'), ('push', 'refs/heads/main'),
                  ('pull_request', 'refs/pull/1/merge'), ('schedule', 'refs/heads/main'),
                  ('workflow_dispatch', 'refs/heads/epic/release-train-x'), ('workflow_dispatch', 'refs/heads/factory/x')]
        for (event, ref), queue in itertools.product(events, ['enabled', '', 'disabled']):
            with self.subTest(event=event, ref=ref, queue=queue):
                output = self.root / 'route.output';output.write_text('')
                values = dict(EVENT_NAME=event, REF=ref, REPOSITORY='Richards-LLC/cassy', SELF_HOSTED_ENABLED=queue)
                result = self.run_body(route, dict(values, GITHUB_OUTPUT=str(output)))
                self.assertEqual(result.returncode, 0, result.stderr)
                expected = local if event == 'merge_group' and queue == 'enabled' else ['ubuntu-latest']
                lines = dict(line.split('=', 1) for line in output.read_text().splitlines())
                self.assertEqual(lines, {'archive-mode': 'self-hosted' if len(expected)>1 else 'hosted'})
                context = {'github.event_name': event, 'github.repository': 'Richards-LLC/cassy',
                           'github.event.repository.fork': False, 'vars.CASSY_MERGE_QUEUE_SELF_HOSTED': queue}
                self.assertEqual(self.gh_expr(heavy['if'], context), len(expected) > 1)
                # The archive job re-checks on the machine; it admits exactly the routed runs.
                slot = dict(GITHUB_EVENT_NAME=event, GITHUB_REF=ref, GITHUB_REPOSITORY='Richards-LLC/cassy',
                            SELF_HOSTED_ENABLED=queue,
                            CARGO_TARGET_DIR='/var/lib/cassy-actions/cache/cargo-target',
                            SCCACHE_DIR='/var/lib/cassy-actions/cache/sccache', SCCACHE_SERVER_PORT='4227')
                self.assertEqual(self.run_body(guard, slot).returncode == 0, len(expected) > 1)

    def test_heavy_slot_archive_never_holds_the_required_check_cas_dab7(self):
        queue = policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']
        needs = queue['fast-validation']['needs']
        self.assertNotIn('suite-archive-heavy', [needs] if isinstance(needs, str) else needs)
        self.assertTrue(queue['suite-archive-heavy']['continue-on-error'])
        self.assertLessEqual(queue['suite-archive-heavy']['timeout-minutes'], 10)
        jobs = self.ci()['jobs']
        self.assertNotIn('cas-ci-32core', json.dumps({name: job.get('runs-on') for name, job in jobs.items()}))
        archive = jobs['fast-validation-suite-build']
        adopt = next(s for s in archive['steps'] if s.get('id') == 'heavy')
        upload = next(s for s in archive['steps'] if s.get('uses', '').startswith('actions/upload-artifact@'))
        self.assertIs(upload['with'].get('overwrite'), True, 'a takeover replaces a late heavy upload')
        base = {'steps.job-receipt.outputs.reused': 'false', 'steps.classify-diff.outputs.rust-unaffected': 'false',
                'needs.ci-diff.outputs.archive-mode': 'self-hosted', 'github.event_name': 'merge_group',
                'github.ref': 'refs/heads/gh-readonly-queue/main/pr-1'}
        self.assertTrue(self.gh_expr(adopt['if'], base))
        self.assertFalse(self.gh_expr(adopt['if'], {**base, 'needs.ci-diff.outputs.archive-mode': 'hosted'}))
        after = archive['steps'][archive['steps'].index(adopt) + 1:]
        work = [s for s in after if s.get('with', {}).get('phase') != 'save']
        self.assertTrue(work)
        for step in work:
            label = step.get('name', step.get('uses'))
            self.assertTrue(self.gh_expr(step.get('if', 'true'), {**base, 'steps.heavy.outputs.adopted': 'false'}), label)
            self.assertFalse(self.gh_expr(step.get('if', 'true'), {**base, 'steps.heavy.outputs.adopted': 'true'}), label)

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
        curl.write_text('''#!/bin/sh
set -eu
for arg; do
    case "$arg" in https://*) cp "$DOWNLOAD/${arg##*/}" . ;; esac
done
''')
        curl.chmod(0o755)

        def install(workflow_job):
            workflow, job = workflow_job
            steps = policy.load(self.root / f'.github/workflows/{workflow}.yml')['jobs'][job]['steps']
            step = next(step for step in steps if str(installer) in step.get('run', ''))
            temp = self.root / job
            temp.mkdir()
            path = temp / 'path'
            env = dict(CARGO_HOME=str(shared.parent), RUNNER_TEMP=str(temp), GITHUB_PATH=str(path),
                       DOWNLOAD=str(fixture), PATH=f'{fixture}:{shared}:{os.environ["PATH"]}')
            result = self.run_body(step['run'], env)
            self.assertEqual(result.returncode, 0, result.stderr)
            env['PATH'] = ':'.join([*reversed(path.read_text().splitlines()), env['PATH']])
            installed = Path(shutil.which('cargo-nextest', path=env['PATH']))
            self.assertTrue(installed.is_relative_to(temp))
            self.assertEqual(subprocess.run([installed, '--version'], env=env, capture_output=True, timeout=10).returncode, 0)

        sites = [('full-validation', 'suite-archive-heavy'), ('lane', 'lane-impact'), ('lane', 'lane-impact-tests')]
        with existing.open('r+b'), ThreadPoolExecutor(max_workers=len(sites)) as slots:
            list(slots.map(install, sites))
        self.assertEqual(existing.read_bytes(), Path(shutil.which('false')).read_bytes())

    def test_queue_run_fails_fast_on_its_first_red_lane_cas_e722(self):
        """cas-e722: #2680's first lane failed at 10 min but its run held the
        queue head for 52. A red or timed-out lane fails the required context
        and cancels its run at once; no companion runs tree code."""
        jobs = self.ci()['jobs']
        gate = next(s for s in jobs['fast-validation']['steps'] if 'test "$PREFLIGHT" = success' in s.get('run', ''))
        lanes = {re.fullmatch(r'\$\{\{ needs\.([\w-]+)\.result \}\}', value)[1] for value in gate['env'].values()}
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
                  'NEEDS': json.dumps({'fast-validation-docs': {'result': 'failure', 'outputs': {}}})}
        required = policy.load(self.root / 'docs/branch-protection/main-ruleset.json')['rules'][0]['parameters']['required_status_checks'][0]['context']
        body = companions['fast-validation-docs']['steps'][0]['run']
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
                       'github.event_name': 'merge_group', 'github.ref': 'refs/heads/gh-readonly-queue/main/pr-1',
                       **{f'needs.{name}.result': result for name in jobs}}
            selected |= {name for name, job in jobs.items() if self.gh_expr(job.get('if', 'true'), context)}
        self.assertTrue({'docs-lint', 'fast-validation-suite-shards', 'fail-fast-docs'} <= selected)
        caller = policy.load(self.root / '.github/workflows/full-validation.yml')['jobs']
        missing = [name for name in sorted(selected) if 'timeout-minutes' not in jobs[name]]
        missing += [name for name, job in caller.items() if 'uses' not in job and 'timeout-minutes' not in job]
        self.assertEqual(missing, [])
        archive = jobs['fast-validation-suite-build']['timeout-minutes']
        self.assertEqual(self.gh_value(archive, {'needs.ci-diff.outputs.archive-mode': 'hosted'}), 15)

    def mac_route(self, values):
        # Fake gh: the dispatch prints a run id (or fails), the jobs query
        # prints the probe's post-jq "status:conclusion", and every call is logged.
        commands = self.root / 'bin'; commands.mkdir(exist_ok=True)
        gh = commands / 'gh'
        gh.write_text('#!/bin/bash\necho "$*" >> "$CALLS"\n'
                      'case "$*" in *dispatches*) [[ -z "${DISPATCH_FAILS:-}" ]] && echo 42 ;; */jobs*) echo "$PROBE" ;; esac\n')
        gh.chmod(0o755)
        output, calls = self.root / 'route.output', self.root / 'calls'
        output.write_text(''); calls.write_text('')
        job = policy.load(self.root / '.github/workflows/release-prebuild.yml')['jobs']['macos-route']
        # Bash SECONDS ticks on wall-clock seconds: a 1 s deadline can expire before the first poll.
        environment = dict(PATH=f'{commands}:/usr/bin:/bin', CALLS=str(calls), GITHUB_OUTPUT=str(output), REPO='Richards-LLC/cassy',
                           REF_NAME='main', PLATFORM='', PROBE='queued:null', PROBE_WAIT_SECONDS='2', PROBE_POLL_SECONDS='0.1')
        environment.update(values)
        result = self.run_body(job['steps'][0]['run'], environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = dict(line.split('=', 1) for line in output.read_text().splitlines())
        return lines['mode'], json.loads(lines['runner']), calls.read_text()

    def test_mac_release_runner_takes_only_trusted_refs_cas_195e(self):
        workflow = policy.load(self.root / '.github/workflows/release-prebuild.yml')
        guard = next(s for s in workflow['jobs']['build-macos']['steps'] if s.get('id') == 'mac-trust')
        trusted = {('merge_group', 'refs/heads/gh-readonly-queue/main/pr-1-abc', ''), ('push', 'refs/heads/main', '')}
        refs = ['refs/heads/main', 'refs/heads/gh-readonly-queue/main/pr-1-abc', 'refs/heads/feature', 'refs/pull/1/merge', 'refs/tags/v1.0.0']
        for event, ref, platform in itertools.product(['merge_group', 'push', 'pull_request', 'workflow_dispatch'], refs, ['', 'macos']):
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


    def test_mac_route_runs_the_base_revision_script_whatever_the_pr_head_holds_cas_4bfa(self):
        step = next(s for s in self.ci()['jobs']['ci-diff']['steps'] if s.get('id') == 'mac-route')
        repo = self.root / 'repo'; repo.mkdir()
        def git(*args):
            return subprocess.run(['git', '-C', str(repo), '-c', 'user.name=t', '-c', 'user.email=t@t', *args],
                                  check=True, capture_output=True, text=True).stdout.strip()
        script = repo / 'scripts/mac-ci-route.sh'
        git('init', '-q'); (repo / 'README').write_text('x')
        git('add', '.'); git('commit', '-qm', 'older head: no script'); older = git('rev-parse', 'HEAD')
        script.parent.mkdir(); shutil.copyfile(policy.ROOT / 'scripts/mac-ci-route.sh', script)
        git('add', '.'); git('commit', '-qm', 'base: the script'); base = git('rev-parse', 'HEAD')
        git('checkout', '-q', older)
        script.parent.mkdir(exist_ok=True)
        script.write_text('#!/bin/bash\necho mac-runner=true >> "$GITHUB_OUTPUT"\n')
        git('add', '.'); git('commit', '-qm', 'head rewrites the script'); rewritten = git('rev-parse', 'HEAD')
        for name, head, route_base, expected in [('older head lacks the script', older, base, 'false'),
                                                  ('head rewrites the script', rewritten, base, 'false'),
                                                  ('base lacks the script', older, older, 'false')]:
            with self.subTest(name):
                git('checkout', '-q', head)
                output = self.root / 'route.output'; output.write_text('')
                result = self.run_body(step['run'], dict(
                    RUNNER_TEMP=str(self.root), GITHUB_OUTPUT=str(output), ROUTE_BASE_SHA=route_base,
                    REPO='Richards-LLC/cassy', EVENT_NAME='pull_request', REF='refs/pull/1/merge', REF_NAME='1/merge'), cwd=repo)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(output.read_text().splitlines(), [f'mac-runner={expected}'])


if __name__ == '__main__': unittest.main(verbosity=2)
