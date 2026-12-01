#!/usr/bin/env python3
"""Merge-queue test selection against the queue base (cas-11e9).

Each queue entry is diffed against its merge_group base_sha: main, or the
entry ahead of it. Nothing reaches main without passing the queue, so the base
is already proven and full coverage carries by induction. A cas-cli version
bump (a release) or a run with no queue base runs the true full set.

  base <queue-base>     print the comparison base, or nothing for the full set
  rust <base>           print `cargo nextest archive` package arguments
  base-receipt <base>   find the successful queue receipt a docs-only entry reuses

Failures exit nonzero; callers fall back to the full set.
"""
import importlib.util
import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

sys.dont_write_bytecode = True  # cas-cli's build.rs watches scripts/
SCRIPTS = Path(__file__).resolve().parent.parent


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def notice(message):
    print(f'::notice title=Queue selection::{message}', file=sys.stderr)


def version(revision):
    manifest = tomllib.loads(git('show', f'{revision}:cas-cli/Cargo.toml'))
    return manifest['package']['version']


def base(queue):
    if not queue or set(queue) == {'0'}:
        notice('no queue base; running the full set')
        return ''
    merge_base = git('merge-base', queue, 'HEAD')
    if version(merge_base) != version('HEAD'):
        notice('cas-cli version bump; running the full set')
        return ''
    notice(f'selecting against queue base {merge_base}')
    return merge_base


def rust(merge_base):
    # Lane CI's impact plan, widened to whole packages: the touched crates
    # plus their reverse dependencies, never a module subset.
    sys.path.insert(0, str(SCRIPTS))
    spec = importlib.util.spec_from_file_location('ci_test_impact', SCRIPTS / 'ci-test-impact.py')
    impact = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(impact)
    plan = impact.plan(Path(git('rev-parse', '--show-toplevel')), merge_base, '', None, delivery=True)
    if plan['mode'] != 'scoped':
        notice('Rust: whole workspace (' + '; '.join(plan['reasons']) + ')')
        return '--workspace'
    packages = sorted({name for command in plan['commands'] for name in command.get('packages', [command['package']])})
    if not packages:
        # Rust-touched paths that select no Rust test (scripts, workflows)
        # still archive the CLI package, which embeds scripts it ships.
        notice('Rust: no impacted test selected; archiving cas')
        packages = ['cas']
    notice('Rust: ' + ', '.join(packages))
    return ' '.join(f'-p {name}' for name in packages)


def gh(path):
    return json.loads(subprocess.check_output(['gh', 'api', path], text=True))


def base_receipt(queue):
    slug = os.environ['GITHUB_REPOSITORY']
    tree = git('rev-parse', f'{queue}^{{tree}}')
    marker = f'merge-queue-validated-tree-{tree}'
    for artifact in gh(f'repos/{slug}/actions/artifacts?name={marker}&per_page=100')['artifacts']:
        if artifact['name'] != marker or artifact.get('expired'):
            continue
        run = gh(f'repos/{slug}/actions/runs/{artifact["workflow_run"]["id"]}')
        if run['event'] == 'merge_group' and run['status'] == 'completed' and run['conclusion'] == 'success':
            notice(f'docs-only entry reuses the Rust receipt of queue base {queue}: {run["html_url"]}')
            return run['html_url']
    landed = subprocess.run(['git', 'merge-base', '--is-ancestor', queue, 'origin/main']).returncode == 0
    if landed:
        raise ValueError(f'queue base {queue} is on main but has no successful queue receipt for tree {tree}')
    # The base is the entry ahead, still running. The queue lands entries in
    # order and rebuilds this one if that entry fails, so its receipt exists
    # before this entry can land.
    notice(f'docs-only entry reuses the receipt of queue entry {queue}, which lands first')
    return f'pending:{queue}'


def main():
    mode, value = sys.argv[1:3] if len(sys.argv) == 3 else (None, None)
    actions = {'base': base, 'rust': rust, 'base-receipt': base_receipt}
    if mode not in actions:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        print(actions[mode](value))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f'::error title=Queue selection::{mode}: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
