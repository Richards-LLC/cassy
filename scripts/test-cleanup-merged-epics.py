#!/usr/bin/env python3
"""Run the release publish step that deletes shipped epic branches, against a temporary remote."""
import os
from pathlib import Path
import shutil
import shlex
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[1]


class CleanupMergedEpicsTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.repo = Path(self.tmp.name)
        self.git('init', '-q', '-b', 'main')
        self.git('config', 'user.email', 'fixture@example.test')
        self.git('config', 'user.name', 'Fixture')
        # No detached background git (auto maintenance, fsmonitor) may write
        # into .git while TemporaryDirectory cleanup removes it.
        self.git('config', 'maintenance.auto', 'false')
        self.git('config', 'core.fsmonitor', 'false')
        (self.repo / 'scripts').mkdir()
        self.write('Cargo.lock', 'base\n')
        self.write('cas-cli/Cargo.toml', '[package]\nversion = "9.99.7"\n')
        self.commit('main')
        self.main = self.git('rev-parse', 'HEAD')
        self.git('update-ref', 'refs/remotes/origin/main', self.main)
        self.write('Cargo.lock', 'epic dependency\n')
        self.write('cas-cli/src/lib.rs', '// epic Rust change\n')
        self.commit('unreleased epic Rust')
        self.epic = self.git('rev-parse', 'HEAD')
        self.git('update-ref', 'refs/remotes/origin/epic/approved', self.epic)
        self.write('hub-web/src/conversation-view.ts', 'export const fixed = true;\n')
        self.commit('web-only task')

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.repo, text=True).strip()

    def write(self, path, text):
        file = self.repo / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def commit(self, message):
        self.git('add', '.')
        self.git('commit', '-qm', message)

    def test_published_release_deletes_only_merged_remote_epics_idempotently(self):
        shipped = 'epic/release-train-shipped'
        opened = 'epic/release-train-open'
        self.git('checkout', '-q', '--detach', self.main)
        self.git('commit', '--allow-empty', '-qm', 'release: v9.99.7',
                 '-m', 'Release-Version: 9.99.7',
                 '-m', f'Prepared by scripts/release.sh on {shipped} from main 9.99.6.')
        cut = self.git('rev-parse', 'HEAD')
        self.git('checkout', '-q', '-B', 'main', self.main)
        self.git('merge', '--no-ff', '-qm', 'land the prepared release', cut)
        released = self.git('rev-parse', 'HEAD')
        remote = self.repo / '.git' / 'origin.git'
        self.git('init', '--bare', '-q', str(remote))
        self.git('remote', 'add', 'origin', str(remote))
        self.git('push', '-q', 'origin', f'{released}:refs/heads/main',
                 f'{cut}:refs/heads/{shipped}', f'{released}:refs/heads/{opened}',
                 f'{self.epic}:refs/heads/epic/live')
        workflow = yaml.safe_load((ROOT / '.github/workflows/release.yml').read_text())
        step = next(s for s in workflow['jobs']['release']['steps'] if s.get('id') == 'cleanup-epics')
        # Execute the actual publish step; all pushes go to this temporary bare repo.
        shutil.copy2(ROOT / 'scripts/cleanup-merged-epics.sh', self.repo / 'scripts')
        shutil.copy2(ROOT / 'scripts/ci-retry.sh', self.repo / 'scripts')
        for _ in range(2):
            result = subprocess.run(['bash', '-e', '-c', step['run']], cwd=self.repo,
                                    env=dict(os.environ, GITHUB_SHA=released, DEFAULT_BRANCH='main',
                                             GITHUB_STEP_SUMMARY=str(self.repo / '.git' / 'summary')),
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            refs = self.git('ls-remote', '--heads', 'origin')
            self.assertNotIn(f'refs/heads/{shipped}', refs)
            self.assertIn(f'{released}\trefs/heads/{opened}', refs)
            self.assertIn(f'{self.epic}\trefs/heads/epic/live', refs)

        script = str(ROOT / 'scripts/cleanup-merged-epics.sh')
        # An unpublished SHA cannot authorize deletion, even with a live default.
        result = subprocess.run(['bash', script, self.epic, 'origin/main'], cwd=self.repo,
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        # A published SHA without the release preparation record deletes nothing.
        self.git('push', '-q', 'origin', f'{self.main}:refs/heads/{shipped}')
        result = subprocess.run(['bash', script, self.main, 'origin/main'], cwd=self.repo,
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f'{self.main}\trefs/heads/{shipped}', self.git('ls-remote', '--heads', 'origin'))

        # Race only the recorded shipped branch after fetch, before push. A
        # later default tip cannot authorize deleting newer work on that branch.
        self.git('push', '-q', 'origin', f'{cut}:refs/heads/{shipped}')
        self.git('commit', '--allow-empty', '-qm', 'later default progress')
        advanced = self.git('rev-parse', 'HEAD')
        self.git('push', '-q', 'origin', f'{advanced}:refs/heads/main')
        race_bin = self.repo / '.git' / 'race-bin'
        race_bin.mkdir()
        real_git = shlex.quote(shutil.which('git'))
        wrapper = race_bin / 'git'
        wrapper.write_text(f'#!/bin/sh\nif [ "$1" = push ]; then\n'
                           f'  {real_git} --git-dir={shlex.quote(str(remote))} update-ref '
                           f'refs/heads/{shipped} {advanced} {cut} || exit 1\n'
                           f'fi\nexec {real_git} "$@"\n')
        wrapper.chmod(0o755)
        result = subprocess.run(['bash', script, released, 'origin/main'], cwd=self.repo,
                                env=dict(os.environ, PATH=f'{race_bin}{os.pathsep}{os.environ["PATH"]}'),
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        refs = self.git('ls-remote', '--heads', 'origin')
        self.assertIn(f'{advanced}\trefs/heads/{shipped}', refs)
        self.assertIn(f'{released}\trefs/heads/{opened}', refs)

        # Conflicting cut identities cannot authorize either branch's deletion.
        self.git('commit', '--allow-empty', '-qm', 'release: v9.99.7',
                 '-m', 'Release-Version: 9.99.7',
                 '-m', f'Prepared by scripts/release.sh on {opened} from main 9.99.6.')
        ambiguous = self.git('rev-parse', 'HEAD')
        self.git('push', '-q', 'origin', f'{ambiguous}:refs/heads/main')
        result = subprocess.run(['bash', script, ambiguous, 'origin/main'], cwd=self.repo,
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.git('ls-remote', '--heads', 'origin'),
                         refs.replace(f'{advanced}\trefs/heads/main', f'{ambiguous}\trefs/heads/main'))


if __name__ == '__main__':
    unittest.main()
