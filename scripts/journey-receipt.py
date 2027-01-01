#!/usr/bin/env python3
"""Plan affected journey runs and fold the native Playwright report into schema v1.

The selector is invoked only through its public CLI. Caller-supplied IDs or
spec filters are never accepted as selection evidence.
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import re
import sqlite3
import subprocess
import sys
import tomllib
from pathlib import Path

from journey_dist import CAPTURE_INSTRUMENTATION, GUARDED_INPUTS, comparison, git, verify_build
from release_env import project_key



def cas_root(repo: Path) -> Path:
    if os.environ.get('CAS_ROOT'):
        return Path(os.environ['CAS_ROOT']).expanduser().resolve()
    return Path(git(repo, 'rev-parse', '--path-format=absolute', '--git-common-dir')).parent / '.cas'


def artifact_task_id(artifacts: Path | None) -> str | None:
    return next((p.name for p in [artifacts, *artifacts.parents]
                 if re.fullmatch(r'cas-[A-Za-z0-9-]+', p.name)), None) if artifacts else None


def task_context(repo: Path, artifacts: Path | None, task_id: str | None) -> tuple[dict, Path]:
    root = cas_root(repo)
    with sqlite3.connect((root / 'cas.db').as_uri() + '?mode=ro', uri=True) as db:
        db.row_factory = sqlite3.Row
        task_id = task_id or artifact_task_id(artifacts)
        if task_id:
            rows = db.execute('SELECT id,deliverables,notes FROM tasks WHERE id=?', (task_id,)).fetchall()
        else:
            name = os.environ.get('CAS_AGENT_NAME', '')
            rows = db.execute("SELECT id,deliverables,notes FROM tasks WHERE assignee=? AND status='in_progress'", (name,)).fetchall()
        if len(rows) != 1:
            raise ValueError('cannot resolve one delivery task; pass its artifact directory or --task <id>, or --affected <base> with an artifact directory')
        return dict(rows[0]), root


def task_base(repo: Path, head: str, task: dict) -> str:
    # A successful close persists the exact attributed base for independent QA,
    # including after the branch has merged (when merge-base would collapse).
    for line in reversed(task['notes'].splitlines()):
        match = re.search(r'JOURNEY_SELECTION: head=([a-f0-9]{40}) base=([a-f0-9]{40})', line)
        if match and match[1] == head:
            return match[2]
    target = (json.loads(task['deliverables']).get('work_target') or {}).get('target_branch')
    if not target:
        raise ValueError('delivery task has no declared target; use --affected <base>')
    refs = [f'origin/{target}', target]
    target_sha = None
    for ref in refs:
        try:
            target_sha = git(repo, 'rev-parse', '--verify', f'{ref}^{{commit}}')
            break
        except subprocess.CalledProcessError:
            pass
    if not target_sha:
        raise ValueError(f'task target {target} is unreadable; fetch it or pass --affected <base>')
    base = git(repo, 'merge-base', target_sha, head)
    # Task-ID subjects separate stacked deliveries on a reused branch. With no
    # attribution hint the wider target diff is conservative, never hand-picked.
    commits = git(repo, 'log', '--reverse', '--format=%H %P%x09%s', f'{base}..{head}')
    for line in commits.splitlines():
        parents, _, subject = line.partition('\t')
        if re.search(rf'(?<![\w-]){re.escape(task["id"])}(?![\w-])', subject):
            return parents.split()[1]
    return base


def default_artifacts(root: Path, task_id: str) -> Path:
    config_path = root / 'config.toml'
    config = tomllib.loads(config_path.read_text()) if config_path.exists() else {}
    base = Path(config.get('factory', {}).get('artifacts_root', '~/.cas/artifacts')).expanduser()
    return base / project_key(root) / task_id


def selection(repo: Path, base: str, head: str, full: bool) -> list[dict]:
    git(repo, 'merge-base', '--is-ancestor', base, head)
    paths = git(repo, 'diff', '--name-only', base, head).splitlines()
    # Match the close gate: the selector executable belongs to the reviewed
    # revision, just like its catalog and source graph. A different checkout's
    # older selector may ignore CAS_JOURNEYS_HEAD entirely.
    source = git(repo, 'show', f'{head}:scripts/journeys-for-diff.py')
    command = ['python3', '-', '--all' if full else '--paths']
    if not full:
        command += paths
    env = dict(os.environ, CAS_JOURNEYS_ROOT=str(repo), CAS_JOURNEYS_BASE=base, CAS_JOURNEYS_HEAD=head)
    out = subprocess.run(command, input=source, cwd=repo, env=env, check=True, capture_output=True, text=True)
    rows = json.loads(out.stdout)['journeys']
    ids = [r['id'] for r in rows]
    if len(ids) != len(set(ids)) or any(not re.fullmatch(r'[A-Z]+-J\d+', i) for i in ids):
        raise ValueError('selector returned duplicate or malformed IDs')
    return sorted(rows, key=lambda r: r['id'])



def plan(args: argparse.Namespace) -> int:
    repo = args.repo.resolve()
    head = git(repo, 'rev-parse', 'HEAD^{commit}')
    artifacts = args.artifacts.expanduser().resolve() if args.artifacts else None
    if args.full and os.environ.get('CAS_AGENT_ROLE', '').lower() not in ('', 'supervisor'):
        raise ValueError('full browser suite is supervisor-only; run scripts/journey-eval.sh <artifact-dir> for affected journeys')
    compared = comparison(repo, args.compare, head) if args.compare else None
    task = root = None
    if artifacts is None or (not args.full and not args.affected and not compared):
        task, root = task_context(repo, artifacts, args.task)
    if artifacts is None:
        artifacts = default_artifacts(root, task['id'])
    base = git(repo, 'rev-parse', '--verify', f'{args.affected}^{{commit}}') if args.affected else (head if args.full or compared else task_base(repo, head, task))
    if compared:
        base = compared['base_sha']
    rows = selection(repo, base, compared['head_sha'] if compared else head, args.full)
    if args.full and not rows:
        raise ValueError('full catalog selection is empty')
    # Only this producer constructs the native filter; matches supplemental
    # specs/parts by actual title ID, not solely the catalog main suite path.
    ids = [r['id'] for r in rows]
    grep = r'\b(?:' + '|'.join(re.escape(i) for i in ids) + r')\b' if ids else None
    # Identity belongs to the delivery, not a nested run directory. Explicit
    # bases bypass the store, but must still preserve --task or the task path.
    task_id = task['id'] if task else args.task or artifact_task_id(artifacts)
    value = {'schema': 1, 'repo': str(repo), 'artifacts': str(artifacts), 'task_id': task_id, 'base_sha': base,
             'head_sha': head, 'scope': 'full' if args.full else 'affected',
             'selection_ids': ids, 'journeys': rows, 'workers': args.workers, 'grep': grep}
    if compared:
        value['comparison'] = compared
    print(json.dumps(value))
    return 0


def native_tests(suites: list[dict]):
    for suite in suites:
        yield from native_tests(suite.get('suites', []))
        for spec in suite.get('specs', []):
            for test in spec.get('tests', []):
                yield spec, test


def fold(plan: dict, report: dict | None, suite_exit: int, version: str) -> tuple[dict, int]:
    ids = plan['selection_ids']
    rows = {i: {'id': i, 'status': 'PASS', 'passed': 0, 'failed': 0, 'skipped': 0} for i in ids}
    errors = []
    if not version.strip():
        errors.append('native tool version absent')
    if ids and report is None:
        errors.append('native Playwright report absent; execution is unproven')
    if report:
        for spec, test in native_tests(report.get('suites', [])):
            title = spec['title']
            named = re.findall(r'\b[A-Z]+-J\d+\b', title)
            attempts = test.get('results', [])
            expected = test.get('expectedStatus', 'passed') == 'passed' and test.get('status') == 'expected'
            # The full journeys project also runs the scene sandbox. It must
            # pass, but cannot supply evidence for any catalog journey.
            if (plan['scope'] == 'full' and spec.get('file') == 'scene-sandbox.spec.ts'
                    and test.get('projectName') == 'journeys'):
                if named:
                    errors.append(f'unexpected journey ID in supplemental scene test: {title}')
                elif not expected or not attempts or any(r.get('status') != 'passed' for r in attempts):
                    errors.append(f'supplemental scene test did not pass: {title}')
                continue
            if len(set(named)) != 1 or named[0] not in rows:
                errors.append(f'unmapped or unselected native test: {title}')
                continue
            row = rows[named[0]]
            # Preserve earlier failures even when retries later pass. A control
            # rerun is separate evidence, never replacement of the failed run.
            row['passed'] += sum(r.get('status') == 'passed' for r in attempts)
            row['failed'] += sum(r.get('status') in ('failed', 'timedOut', 'interrupted') for r in attempts)
            row['skipped'] += sum(r.get('status') == 'skipped' for r in attempts)
            if not attempts or not expected:
                row['status'] = 'FAIL'
        if report.get('errors'):
            errors.append('native runner reported errors')
    for row in rows.values():
        if not row['passed'] or row['failed'] or row['skipped']:
            row['status'] = 'FAIL'
    ci_url = os.environ.get('GITHUB_SERVER_URL', 'https://github.com') + '/' + os.environ.get('GITHUB_REPOSITORY', '') + '/actions/runs/' + os.environ.get('GITHUB_RUN_ID', '')
    ci = bool(os.environ.get('GITHUB_ACTIONS') and os.environ.get('GITHUB_REPOSITORY') and os.environ.get('GITHUB_RUN_ID'))
    receipt = {'schema': 1, 'producer': 'journey-eval', 'kind': 'ci' if ci else 'local',
               'scope': plan['scope'], 'base_sha': plan['base_sha'], 'head_sha': plan['head_sha'],
               'selection_ids': ids, 'results': list(rows.values()), 'tool_version': version,
               'suite_exit': suite_exit, 'created_at': datetime.datetime.now(datetime.timezone.utc).isoformat(),
               'native_report': 'playwright/report.json' if ids else None, 'errors': errors}
    if 'comparison' in plan:
        receipt['comparison'] = plan['comparison']
    if 'build' in plan:
        receipt['build'] = plan['build']
    if ci:
        receipt['ci_run_url'] = ci_url
    okay = suite_exit == 0 and not errors and all(r['status'] == 'PASS' for r in rows.values())
    return receipt, 0 if okay else (suite_exit or 1)


def journey_captures(artifacts: Path, receipt: dict) -> list[dict]:
    """Keep native test verdicts and per-stage browser bindings with each image."""
    captures = []
    for row in receipt['results']:
        root = artifacts / 'journeys' / row['id']
        results = ([root / 'result.json'] if (root / 'result.json').is_file() else [])
        results += sorted(root.glob('parts/*/result.json'))
        for result in results:
            data = json.loads(result.read_text())
            if data.get('id') != row['id']:
                raise ValueError(f'mixed journey id in {result}')
            for stage in data.get('stages', []):
                capture = stage.get('capture')
                if not capture or not stage.get('screenshot'):
                    continue
                path = (result.parent / stage['screenshot']).resolve()
                if not path.is_relative_to(root.resolve()):
                    raise ValueError(f'journey capture escapes its directory: {path}')
                if hashlib.sha256(path.read_bytes()).hexdigest() != capture.get('sha256'):
                    raise ValueError(f'journey capture changed after the browser run: {path}')
                captures.append(dict(capture, journey=row['id'],
                                     status='PASS' if row['status'] == data.get('status') == 'PASS' else 'FAIL',
                                     path=path.relative_to(artifacts.resolve()).as_posix()))
    return captures


def write(args: argparse.Namespace) -> int:
    run = json.loads(args.plan.read_text())
    repo = Path(run['repo'])
    if git(repo, 'rev-parse', 'HEAD^{commit}') != run['head_sha']:
        raise ValueError('checkout advanced during the run; retain execution proof and rebind only unchanged documentation inputs')
    compared = run.get('comparison')
    if compared and comparison(repo, [compared['base_sha'], compared['head_sha']], run['head_sha']) != compared:
        raise ValueError('comparison instrumentation changed during execution')
    actual = [r['id'] for r in selection(repo, run['base_sha'], compared['head_sha'] if compared else run['head_sha'], run['scope'] == 'full')]
    if actual != run['selection_ids']:
        raise ValueError('plan selection differs from journeys-for-diff; caller IDs cannot substitute for affected proof')
    if run['selection_ids']:
        build = json.loads((args.plan.parent / 'journey-build.json').read_text())
        if build.get('comparison') != run.get('comparison'):
            raise ValueError('snapshot comparison does not match journey selection')
        run['build'] = verify_build(repo, build, run['head_sha'])
    report = json.loads(args.report.read_text()) if args.report.is_file() else None
    receipt, status = fold(run, report, args.suite_exit, args.tool_version)
    receipt['captures'] = journey_captures(args.plan.parent, receipt)
    args.output.write_text(json.dumps(receipt, indent=2) + '\n')
    print(f"journey receipt: {args.output} ({run['scope']}; {len(run['selection_ids'])} IDs; native exit {args.suite_exit})")
    return status


def verify_full(args: argparse.Namespace) -> int:
    """cas-9f70: does this receipt prove the full journeys on the tree of --sha?

    The release train posts `cas/full-journeys` only on exit 0, and the merge
    queue then skips its Commander journeys for that tree. Every check fails
    closed: a full-scope PASS of every catalog journey, produced by
    journey-eval, from a commit whose tree is exactly the release tree, with
    the catalog re-derived by the release revision's own selector.
    """
    repo = args.repo.resolve()
    receipt = json.loads(args.receipt.read_text())
    if not isinstance(receipt, dict):
        raise ValueError('receipt is not a JSON object')
    if receipt.get('schema') != 1 or receipt.get('producer') != 'journey-eval':
        raise ValueError('receipt is not a schema-1 journey-eval receipt')
    if receipt.get('scope') != 'full':
        raise ValueError(f"receipt scope is {receipt.get('scope')!r}, not full")
    if receipt.get('suite_exit') != 0 or receipt.get('errors'):
        raise ValueError('receipt records a failed suite or runner errors')
    ids, results = receipt.get('selection_ids'), receipt.get('results')
    if not isinstance(ids, list) or not ids or not isinstance(results, list):
        raise ValueError('receipt selects no journeys')
    if [r.get('id') for r in results] != ids or any(
            r.get('status') != 'PASS' or not r.get('passed') or r.get('failed') or r.get('skipped')
            for r in results):
        raise ValueError('receipt has a journey that did not pass')
    head = receipt.get('head_sha', '')
    if not re.fullmatch(r'[0-9a-f]{40}', head):
        raise ValueError('receipt head is not a full commit id')
    if 'build' in receipt:
        built = receipt['build']
        if (not isinstance(built, dict) or built.get('source_sha') != head
                or not re.fullmatch(r'[0-9a-f]{64}', built.get('dist_sha256', ''))):
            raise ValueError('receipt snapshot source/hash does not match its evaluated head')
    sha = git(repo, 'rev-parse', '--verify', f'{args.sha}^{{commit}}')
    tree = git(repo, 'rev-parse', f'{sha}^{{tree}}')
    try:
        head_tree = git(repo, 'rev-parse', '--verify', f'{head}^{{tree}}')
    except subprocess.CalledProcessError:
        raise ValueError(f'receipt head {head} is not in this repository') from None
    if head_tree != tree:
        raise ValueError(f'receipt head {head} has tree {head_tree}, not the release tree {tree}')
    catalog = [r['id'] for r in selection(repo, sha, sha, True)]
    if not catalog or catalog != ids:
        raise ValueError(f'receipt selection ({len(ids)} IDs) is not the full catalog at {sha} ({len(catalog)} IDs)')
    print(f'journey receipt proves tree={tree} ({len(ids)} journeys, head {head})')
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    p = sub.add_parser('plan')
    p.add_argument('artifacts', nargs='?', type=Path)
    p.add_argument('--repo', type=Path, default=Path(__file__).resolve().parent.parent)
    p.add_argument('--task')
    mode = p.add_mutually_exclusive_group()
    mode.add_argument('--compare', nargs=2, metavar=('BASE', 'HEAD'))
    mode.add_argument('--affected')
    mode.add_argument('--full', action='store_true')
    p.add_argument('--workers', type=int, choices=range(1, 5), default=4)
    p.set_defaults(handler=plan)
    p = sub.add_parser('write')
    p.add_argument('--plan', required=True, type=Path)
    p.add_argument('--report', required=True, type=Path)
    p.add_argument('--suite-exit', required=True, type=int)
    p.add_argument('--tool-version', required=True)
    p.add_argument('--output', required=True, type=Path)
    p.set_defaults(handler=write)
    p = sub.add_parser('verify-full')
    p.add_argument('--repo', required=True, type=Path)
    p.add_argument('--sha', required=True)
    p.add_argument('--receipt', required=True, type=Path)
    p.set_defaults(handler=verify_full)
    args = parser.parse_args()
    try:
        return args.handler(args)
    except (ValueError, KeyError, TypeError, AttributeError, OSError,
            subprocess.CalledProcessError, sqlite3.Error) as e:
        print(f'journey-receipt: {e}', file=sys.stderr)
        return 2


if __name__ == '__main__':
    sys.exit(main())
