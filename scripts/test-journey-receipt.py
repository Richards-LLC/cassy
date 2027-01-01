#!/usr/bin/env python3
"""Receipt/runner fixtures: no browser, server or live task-store writes."""
import importlib.util
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location('receipt', ROOT / 'scripts/journey-receipt.py')
receipt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(receipt)


def native(*tests):
    return {'suites': [{'suites': [{'specs': [
        {'title': title, 'tests': [{'status': 'expected' if statuses == ['passed'] else 'unexpected',
                                  'expectedStatus': 'passed', 'results': [{'status': s} for s in statuses]}]}
        for title, statuses in tests
    ]}]}]}


def run_plan(ids=('HUB-J7',), scope='affected'):
    return {'selection_ids': list(ids), 'scope': scope, 'head_sha': 'a' * 40, 'base_sha': 'b' * 40}


class Folding(unittest.TestCase):
    def test_native_supplemental_parts_fold_by_actual_title(self):
        report = native(('HUB-J7 main', ['passed']), ('HUB-J7 supplemental part', ['passed']))
        out, status = receipt.fold(run_plan(), report, 0, '1.63')
        self.assertEqual(status, 0)
        self.assertEqual(out['results'], [{'id': 'HUB-J7', 'status': 'PASS', 'passed': 2, 'failed': 0, 'skipped': 0}])

        scene = {'file': 'scene-sandbox.spec.ts', 'title': 'the scene policy is the pinned string',
                 'tests': [{'projectName': 'journeys', 'status': 'expected', 'expectedStatus': 'passed',
                            'results': [{'status': 'passed'}]}]}
        report['suites'].append({'specs': [scene]})
        full = run_plan(scope='full')
        mixed, status = receipt.fold(full, report, 0, '1.63')
        self.assertEqual((status, mixed['errors'], mixed['results']), (0, [], out['results']))
        self.assertEqual(receipt.fold(run_plan(), report, 0, '1.63')[1], 1)
        self.assertEqual(receipt.fold(run_plan(('HUB-J7', 'HUB-J8'), 'full'), report, 0, '1.63')[1], 1)

        scene['file'] = 'journeys/main.journey.ts'
        self.assertEqual(receipt.fold(full, report, 0, '1.63')[1], 1)
        scene['file'] = 'scene-sandbox.spec.ts'
        scene['tests'][0]['results'].insert(0, {'status': 'failed'})
        failed, status = receipt.fold(full, report, 0, '1.63')
        self.assertEqual(status, 1)
        self.assertIn(scene['title'], failed['errors'][0])

    def test_failure_skip_and_retry_never_become_green(self):
        for states in [['failed'], ['skipped'], ['timedOut'], ['failed', 'passed']]:
            out, status = receipt.fold(run_plan(), native(('HUB-J7 part', states)), 7, '1.63')
            self.assertEqual(status, 7)
            self.assertEqual(out['suite_exit'], 7)
            self.assertEqual(out['results'][0]['status'], 'FAIL')
            self.assertEqual(out['results'][0]['skipped'], int(states == ['skipped']))
            self.assertEqual(out['results'][0]['failed'], int(states != ['skipped']))

    def test_missing_unmapped_and_runner_error_refuse(self):
        for report in [None, native(('HUB-J1 foreign', ['passed'])), {'suites': [], 'errors': ['startup']}]:
            out, status = receipt.fold(run_plan(), report, 0, '1.63')
            self.assertEqual(status, 1)
            self.assertEqual(out['suite_exit'], 0)
            self.assertEqual(out['results'][0]['passed'], 0)
            self.assertTrue(out['errors'])

    def test_explicit_empty_impact(self):
        out, status = receipt.fold(run_plan(()), None, 0, 'not run: zero impact')
        self.assertEqual((status, out['selection_ids'], out['results'], out['native_report']), (0, [], [], None))

    def test_native_capture_receipt_keeps_parts_verdicts_and_original_image_binding(self):
        with tempfile.TemporaryDirectory() as temporary:
            artifacts = Path(temporary)
            root = artifacts / 'journeys/HUB-J7'
            part = root / 'parts/supplemental'
            part.mkdir(parents=True)
            image = (ROOT / 'scripts/visual-qa-fixtures/batch-park/pass/127-0-0-1-52391-ranking-expanded-light-390x800.png').read_bytes()
            capture = {'sha256': hashlib.sha256(image).hexdigest(), 'generatedAt': '2026-12-07T15:00:00Z',
                       'source_sha': 'a' * 40, 'dist_sha256': 'd' * 64,
                       'observedAssets': {'index': 'b' * 64, 'main': 'c' * 64},
                       'url': 'http://127.0.0.1:52392/commander/', 'state': 'step-1',
                       'scheme': 'light', 'viewport': {'width': 1280, 'height': 800}}
            for directory in (root, part):
                (directory / 'J01.png').write_bytes(image)
                (directory / 'result.json').write_text(json.dumps({'id': 'HUB-J7', 'status': 'PASS',
                    'stages': [{'screenshot': 'J01.png', 'capture': capture}]}))
            for states, expected in [(['passed'], 'PASS'), (['failed', 'passed'], 'FAIL')]:
                folded, _ = receipt.fold(run_plan(), native(('HUB-J7 main', states)), 0, '1.65.1')
                shots = receipt.journey_captures(artifacts, folded)
                self.assertEqual({shot['status'] for shot in shots}, {expected})
                self.assertEqual({shot['path'] for shot in shots},
                                 {'journeys/HUB-J7/J01.png', 'journeys/HUB-J7/parts/supplemental/J01.png'})
                self.assertTrue(all(all(shot[key] == value for key, value in capture.items()) for shot in shots))
            (part / 'J01.png').write_bytes(b'replaced after execution')
            with self.assertRaises(ValueError):
                receipt.journey_captures(artifacts, folded)


class Tooling(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.repo = Path(self.temp.name) / 'repo'
        self.repo.mkdir()
        self.git('init', '-q', '-b', 'main')
        self.git('config', 'user.email', 'fixture@example.test')
        self.git('config', 'user.name', 'fixture')
        (self.repo / 'scripts').mkdir()
        for name in ['journey-eval.sh', 'worker-run.sh', 'journey-receipt.py', 'journey-bundles.py', 'release_env.py']:
            shutil.copyfile(ROOT / 'scripts' / name, self.repo / 'scripts' / name)
        if (ROOT / 'scripts/journey_dist.py').exists():
            shutil.copyfile(ROOT / 'scripts/journey_dist.py', self.repo / 'scripts/journey_dist.py')
        # Public selector CLI seam. Deliberately fail on positional diff API,
        # arbitrary selection IDs, wrong reviewed-revision env or bad base.
        (self.repo / 'scripts/journeys-for-diff.py').write_text('''import json, os, sys
assert sys.argv[1] in ('--paths', '--all')
assert len(os.environ['CAS_JOURNEYS_HEAD']) == 40
assert len(os.environ['CAS_JOURNEYS_BASE']) == 40
rows = [{'id': 'HUB-J7', 'suite': 'hub-web/e2e/main.journey.ts'}] if '--all' in sys.argv or 'hub-web/src/ask.ts' in sys.argv else []
print(json.dumps({'journeys': rows}))
''')
        (self.repo / 'hub-web/dist').mkdir(parents=True)
        (self.repo / 'hub-web/dist/app.js').write_text('fixture bundle')
        (self.repo / 'hub-web/package.json').write_text(json.dumps({'devDependencies': {'@playwright/test': '1.63.0'}}))
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'fixture base')
        self.base = self.git('rev-parse', 'HEAD')
        self.artifacts = Path(self.temp.name) / 'artifacts' / 'cas-fixture'
        self.env = dict(os.environ, CAS_ROOT=str(self.repo / '.cas'), CAS_AGENT_NAME='fixture', CAS_AGENT_ROLE='worker')
        self.env.pop('GITHUB_ACTIONS', None)
        (self.repo / '.cas').mkdir()
        db = sqlite3.connect(self.repo / '.cas/cas.db')
        db.execute('CREATE TABLE tasks (id,deliverables,notes,assignee,status)')
        db.execute('INSERT INTO tasks VALUES (?,?,?,?,?)', ('cas-fixture', json.dumps({'work_target': {'target_branch': 'main'}}), '', 'fixture', 'in_progress'))
        db.commit()
        db.close()
        (self.repo / '.git/info/exclude').write_text('.cas/\nnode_modules/\n')

    def tearDown(self):
        self.temp.cleanup()

    def git(self, *args):
        return subprocess.run(['git', *args], cwd=self.repo, check=True, capture_output=True, text=True).stdout.strip()

    def plan(self, *args):
        return subprocess.run(['python3', self.repo / 'scripts/journey-receipt.py', 'plan', '--repo', self.repo, self.artifacts, *args], env=self.env, capture_output=True, text=True)

    def test_default_target_and_explicit_base_and_worker_count(self):
        self.git('switch', '-q', '-c', 'factory/fixture')
        (self.repo / 'hub-web/src').mkdir()
        (self.repo / 'hub-web/src/ask.ts').write_text('export const ask = 1')
        helper = self.repo / 'scripts/journey-eval.sh'
        helper.write_text(helper.read_text() + '# reviewed comparison instrumentation\n')
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'fix ask (cas-fixture)')
        out = self.plan()
        self.assertEqual(out.returncode, 0, out.stderr)
        plan = json.loads(out.stdout)
        self.assertEqual((plan['base_sha'], plan['workers'], plan['selection_ids']), (self.base, 4, ['HUB-J7']))
        self.assertEqual(json.loads(self.plan('--affected', self.base).stdout)['base_sha'], self.base)
        self.assertNotEqual(self.plan('--workers=8').returncode, 0)
        self.assertNotEqual(self.plan('--grep=HUB-J1').returncode, 0)
        head = self.git('rev-parse', 'HEAD')
        compared = self.plan('--compare', self.base, head)
        self.assertEqual(compared.returncode, 0, compared.stderr)
        compared = json.loads(compared.stdout)
        self.assertEqual(compared['selection_ids'], ['HUB-J7'])
        self.assertEqual(compared['comparison']['head_sha'], head)
        self.git('checkout', '-q', '--detach', self.base)
        helper.write_text(self.git('show', f'{head}:scripts/journey-eval.sh') + '\n')
        before = self.plan('--compare', self.base, head)
        self.assertEqual(before.returncode, 0, before.stderr)
        before = json.loads(before.stdout)
        self.assertEqual(before['head_sha'], self.base)
        self.assertEqual(before['selection_ids'], compared['selection_ids'])
        normal = json.loads(self.plan('--affected', self.base).stdout)
        self.assertEqual(normal['selection_ids'], [])
        self.assertNotIn('comparison', normal)
        folded, status = receipt.fold(before, native(('HUB-J7 main', ['passed'])), 0, '1.63')
        self.assertEqual(status, 0)
        self.assertEqual(folded['comparison'], before['comparison'])
        self.assertEqual(before['comparison']['instrumentation_sha'], head)
        (self.repo / 'hub-web/dist/app.js').write_text('uncommitted application')

    def test_recorded_base_survives_target_merge(self):
        head = self.git('rev-parse', 'HEAD')
        task = {'id': 'cas-fixture', 'notes': f'JOURNEY_SELECTION: head={head} base={self.base} ids=', 'deliverables': '{}'}
        self.assertEqual(receipt.task_base(self.repo, head, task), self.base)

    def test_full_receipt_preserves_snapshot_source_identity(self):
        run = json.loads(self.plan('--affected', self.base).stdout)
        run.update(scope='full', selection_ids=['HUB-J7'],
                   build={'source_sha': self.base, 'dist_sha256': 'a' * 64})
        value, status = receipt.fold(run, native(('HUB-J7 main', ['passed'])), 0, '1.63')
        self.assertEqual(status, 0)
        self.artifacts.mkdir(parents=True)
        path = self.artifacts / 'full.json'
        command = ['python3', self.repo / 'scripts/journey-receipt.py', 'verify-full',
                   '--repo', self.repo, '--sha', self.base, '--receipt', path]
        path.write_text(json.dumps(value))
        out = subprocess.run(command, env=self.env, capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stderr)
        value['build']['source_sha'] = '0' * 40
        path.write_text(json.dumps(value))
        out = subprocess.run(command, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(out.returncode, 0)

    def test_full_worker_refused_supervisor_allowed(self):
        self.assertIn('supervisor-only', self.plan('--full').stderr)
        self.env['CAS_AGENT_ROLE'] = 'supervisor'
        out = self.plan('--full')
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(json.loads(out.stdout)['scope'], 'full')

    def test_selector_error_and_unreadable_base_fail_closed(self):
        self.assertNotEqual(self.plan('--affected', '0' * 40).returncode, 0)
        (self.repo / 'scripts/journeys-for-diff.py').write_text('raise SystemExit(7)\n')
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'broken committed selector')
        self.assertNotEqual(self.plan('--affected', self.base).returncode, 0)

    def test_selector_is_bound_to_reviewed_head_across_checkout(self):
        selector = self.repo / 'scripts/journeys-for-diff.py'
        selector.write_text(selector.read_text().replace('HUB-J7', 'HUB-J12'))
        (self.repo / 'hub-web/src').mkdir()
        (self.repo / 'hub-web/src/ask.ts').write_text('export const ask = 1')
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'reviewed selector and source')
        head = self.git('rev-parse', 'HEAD')
        expected = receipt.selection(self.repo, self.base, head, False)
        self.assertEqual([row['id'] for row in expected], ['HUB-J12'])
        self.git('checkout', '-q', self.base)
        self.assertEqual(receipt.selection(self.repo, self.base, head, False), expected)
        self.assertEqual(receipt.selection(self.repo, self.base, head, True), expected)
        selector.write_text('raise SystemExit(7)\n')
        self.assertEqual(receipt.selection(self.repo, self.base, head, False), expected)

    def test_missing_reviewed_selector_cannot_use_checkout_copy(self):
        self.git('rm', 'scripts/journeys-for-diff.py')
        self.git('commit', '-q', '-m', 'remove reviewed selector')
        head = self.git('rev-parse', 'HEAD')
        self.git('checkout', '-q', self.base)
        with self.assertRaises(subprocess.CalledProcessError):
            receipt.selection(self.repo, self.base, head, False)

    def test_empty_wrapper_no_browser_and_archives_previous_receipt(self):
        # No node_modules exists. Both default and explicit empty selections
        # must still write receipts; repeat evidence is archived, not erased.
        for args in [[], ['--affected', self.base]]:
            out = subprocess.run(['bash', self.repo / 'scripts/journey-eval.sh', self.artifacts, *args], env=self.env, capture_output=True, text=True)
            self.assertEqual(out.returncode, 0, out.stderr)
            value = json.loads((self.artifacts / 'journey-receipt.json').read_text())
            self.assertEqual((value['selection_ids'], value['results']), ([], []))
        self.assertEqual(len(list((self.artifacts / 'journey-runs').glob('*/journey-receipt.json'))), 1)

    def test_nonempty_wrapper_owns_filter_workers_and_preserves_failure(self):
        self.git('switch', '-q', '-c', 'factory/fixture')
        (self.repo / 'hub-web/src').mkdir()
        (self.repo / 'hub-web/src/ask.ts').write_text('ask')
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'ask (cas-fixture)')
        (self.repo / 'hub-web/node_modules/@playwright/test').mkdir(parents=True)
        tools = Path(self.temp.name) / 'tools'
        tools.mkdir()
        (tools / 'node').write_text('#!/bin/sh\nprintf "1.63.0\\n"\n')
        (tools / 'npm').write_text("#!/usr/bin/env python3\n" + "import json, os, sys\n" +
            "from pathlib import Path\n" +
            "if sys.argv[1:3] == ['run', 'build']:\n" +
            "    dest=Path(sys.argv[sys.argv.index('--outDir')+1]);dest.mkdir(parents=True)\n" +
            "    (dest/'index.html').write_text('scratch source: '+Path('src/ask.ts').read_text())\n" +
            "    sys.exit(0)\n" +
            "Path(os.environ['FIXTURE_ARGS']).write_text(json.dumps(sys.argv[1:]))\n" +
            "code = int(os.environ.get('FIXTURE_NATIVE_EXIT', '0'))\n" +
            "row = {'title':'HUB-J7 main','tests':[{'status':'unexpected' if code else 'expected','expectedStatus':'passed','results':[{'status':'failed' if code else 'passed'}]}]}\n" +
            "Path(os.environ['JOURNEY_OUTPUT'], 'report.json').write_text(json.dumps({'suites':[{'specs':[row]}]}))\n" +
            "part=Path(os.environ['JOURNEY_RECEIPTS'])/'HUB-J7';part.mkdir(parents=True,exist_ok=True)\n" +
            "(part/'result.json').write_text(json.dumps({'id':'HUB-J7','title':'main','status':'FAIL' if code else 'PASS','stages':[]}))\n" +
            "sys.exit(code)\n")
        for tool in tools.iterdir():
            tool.chmod(0o755)
        self.env.update(PATH=str(tools) + os.pathsep + self.env['PATH'], FIXTURE_ARGS=str(Path(self.temp.name) / 'args.json'))
        # Exercise identity through the real planner -> shell -> bundle path.
        # --affected skips task-store resolution; --task must still beat a
        # misleading directory name. The task's original failure stays archived.
        for leaf, options in [
            ('corrective', []),
            ('affected', ['--affected', self.base]),
            ('cas-other', ['--task', 'cas-fixture']),
            ('cas-explicit', ['--affected', self.base, '--task', 'cas-fixture']),
        ]:
            with self.subTest(leaf=leaf):
                artifacts = self.artifacts / leaf
                for code in [7, 0]:
                    self.env['FIXTURE_NATIVE_EXIT'] = str(code)
                    out = subprocess.run(['bash', self.repo / 'scripts/journey-eval.sh', artifacts, *options], env=self.env, capture_output=True, text=True)
                    self.assertEqual(out.returncode, code, out.stderr)
                    args = json.loads(Path(self.env['FIXTURE_ARGS']).read_text())
                    self.assertIn('--workers=4', args)
                    self.assertIn('--grep', args)
                    self.assertRegex('HUB-J7 main', args[-1])
                    value = json.loads((artifacts / 'journey-receipt.json').read_text())
                    built = value['build']
                    self.assertEqual(built['source_sha'], self.git('rev-parse', 'HEAD'))
                    self.assertRegex(built['dist_sha256'], r'^[0-9a-f]{64}$')
                    self.assertNotEqual(Path(built['dist_path']), self.repo / 'hub-web/dist')
                    # pin: Exact fixture bytes distinguish a fresh source build from stale committed dist.
                    self.assertEqual(Path(built['dist_path'], 'index.html').read_text(), 'scratch source: ask')
                    self.assertEqual(self.git('status', '--porcelain', '--', 'hub-web'), '')
                    self.assertEqual(value['suite_exit'], code)
                    self.assertEqual(value['results'][0]['failed'], int(code != 0))
                    bundle = json.loads((artifacts / 'journeys/HUB-J7/bundle.json').read_text())
                    self.assertEqual(bundle['task_id'], 'cas-fixture')
                    self.assertEqual(bundle['head_sha'], self.git('rev-parse', 'HEAD'))
                    self.assertEqual(bundle['verdict'], 'FAIL' if code else 'PASS')
                    self.assertEqual(bundle['build'], built)
                old = next((artifacts / 'journey-runs').glob('*/journey-receipt.json'))
                self.assertEqual(json.loads(old.read_text())['suite_exit'], 7)
        # Receipt writing must refuse mutated bytes and mismatched source tips;
        # neither may turn the already-executed native report into fresh proof.
        command = ['python3', self.repo / 'scripts/journey-receipt.py', 'write',
                   '--plan', artifacts / 'journey-selection.json', '--report', artifacts / 'playwright/report.json',
                   '--suite-exit', '0', '--tool-version', '1.63', '--output', artifacts / 'rejected.json']
        index = Path(built['dist_path'], 'index.html')
        index.write_text('changed after browser execution')
        out = subprocess.run(command, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(out.returncode, 0)
        index.write_text('scratch source: ask')
        built['source_sha'] = self.base
        (artifacts / 'journey-build.json').write_text(json.dumps(built))
        out = subprocess.run(command, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(out.returncode, 0)
        self.assertFalse((artifacts / 'rejected.json').exists())

    def test_writer_recomputes_selection_and_refuses_hand_picked_plan(self):
        (self.repo / 'hub-web/src').mkdir()
        (self.repo / 'hub-web/src/ask.ts').write_text('ask')
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'ask (cas-fixture)')
        run = json.loads(self.plan('--affected', self.base).stdout)
        self.artifacts.mkdir(parents=True)
        plan_file = self.artifacts / 'plan.json'
        run['selection_ids'] = []
        plan_file.write_text(json.dumps(run))
        output = self.artifacts / 'forged.json'
        out = subprocess.run(['python3', self.repo / 'scripts/journey-receipt.py', 'write', '--plan', plan_file,
                              '--report', self.artifacts / 'absent.json', '--suite-exit', '0', '--tool-version', '1.63',
                              '--output', output], env=self.env, capture_output=True, text=True)
        self.assertNotEqual(out.returncode, 0)
        self.assertFalse(output.exists())

    def test_no_arguments_resolve_task_and_configured_artifacts(self):
        base = Path(self.temp.name) / 'configured-artifacts'
        (self.repo / '.cas/config.toml').write_text(f'[factory]\nartifacts_root = "{base}"\n')
        out = subprocess.run(['bash', self.repo / 'scripts/journey-eval.sh'], env=self.env, capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stderr)
        receipts = list(base.glob('*/cas-fixture/journey-receipt.json'))
        self.assertEqual(len(receipts), 1)
        self.assertEqual(json.loads(receipts[0].read_text())['base_sha'], self.base)

    def test_wrapper_rejects_dirty_product(self):
        (self.repo / 'hub-web/dist/app.js').write_text('uncommitted')
        out = subprocess.run(['bash', self.repo / 'scripts/journey-eval.sh', self.artifacts, '--affected', self.base], env=self.env, capture_output=True, text=True)
        self.assertEqual(out.returncode, 2)
        self.assertFalse((self.artifacts / 'journey-receipt.json').exists())


if __name__ == '__main__':
    unittest.main()
