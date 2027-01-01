#!/usr/bin/env python3
"""Run grouped named selections under one worker build admission."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time


def git(repo, *args):
    return subprocess.check_output(['git', '-C', str(repo), *args], text=True)


def group_inputs(repo, cargo):
    # The parent, environment, embedded scripts are fixed for
    # this invocation. Recheck mutable inputs between children, including Cargo
    # config inherited from outside the checkout and the isolated tool symlinks.
    if git(repo, 'status', '--porcelain', '--untracked-files=all'):
        sys.exit('grouped tests: working tree changed during grouped tests')
    home = Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo'))
    paths = [directory / name for directory in
             [home, *(parent / '.cargo' for parent in (repo, *repo.parents))]
             for name in ('config', 'config.toml')]
    # Track every compiler candidate so Cargo's precedence cannot hide a
    # replacement. Decline ambiguous config instead of guessing its base.
    import tomllib
    compilers = [os.environ.get(key) for key in ('RUSTC', 'CARGO_BUILD_RUSTC')]
    for path in paths:
        if path.is_file():
            config = tomllib.loads(path.read_text(encoding='utf-8'))
            if 'include' in config or {'RUSTC', 'CARGO_BUILD_RUSTC'} & config.get('env', {}).keys():
                sys.exit('grouped tests: indirect Cargo compiler configuration requires separate runs')
            compilers.append(config.get('build', {}).get('rustc'))
    for compiler in filter(None, compilers):
        if '/' in compiler and not Path(compiler).is_absolute():
            sys.exit('grouped tests: relative compiler path requires separate runs')
        resolved = shutil.which(compiler)
        if not resolved:
            sys.exit('grouped tests: cannot resolve configured compiler for grouped tests')
        paths.append(Path(resolved))
    paths.extend([repo / '.config/nextest.toml', repo / 'rust-toolchain',
                  repo / 'rust-toolchain.toml'])
    for tool in (cargo, 'rustc', os.environ.get('RUSTDOC', 'rustdoc'),
                 'cargo-nextest', 'bash', 'git', sys.executable):
        paths.append(Path(shutil.which(tool) or tool))

    def identity(path):
        try:
            stat = path.stat()
        except FileNotFoundError:
            return None
        return stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns, stat.st_ctime_ns

    return git(repo, 'rev-parse', 'HEAD').strip(), [identity(path) for path in paths]


def main():
    script, cargo, count, log, *requested = sys.argv[1:]
    repo = Path.cwd()
    inputs = group_inputs(repo, cargo)
    while requested:
        end = requested.index('--and') if '--and' in requested else len(requested)
        started = time.monotonic()
        # The target lease must survive Python and Bash into Cargo/rustc.
        result = subprocess.run(
            ['bash', '-c', script, 'worker-verified-tests', *requested[:end]],
            env=dict(os.environ, CARGO=cargo, VERIFIED_TEST_COUNT_FILE=count, VERIFIED_TEST_LOG=log),
            close_fds=False,
        )
        if result.returncode:
            sys.exit(result.returncode)
        tests = int(Path(count).read_text().strip())
        if tests <= 0:
            sys.exit('grouped tests: verified test count must be positive')
        if group_inputs(repo, cargo) != inputs:
            sys.exit('grouped tests: inputs changed during grouped tests')
        print(f'selected: PASS package={requested[3]} tests={tests} '
              f'elapsed={time.monotonic() - started:.3f}s', flush=True)
        if end == len(requested):
            break
        count, log, *requested = requested[end + 1:]


if __name__ == '__main__':
    main()
