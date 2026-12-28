#!/usr/bin/env python3
"""Run workspace guards once, then verify each named selection independently.

Grouped selections share one Cargo selection with the guards, so Cargo compiles
once; each still runs alone, scoped to its own test binary, for its own count.
"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

# cas-19792: the selector uses the scan's own inventory (cas-cli/gate_audit.rs).
# No probe answer means run the registry scan.
PROBE = 'gates::registry_tests::delivery_touches_audited_site'
FIXED = {
    ('cas', 'test_support::lib_test_process_env_mutation_is_isolated'),
    ('cas-runtime', 'config::mod_tests::serialized_factory_fields_have_registry_entries_cas_f7b9'),
    ('cas', PROBE),
}
REGISTRY_FILTER = 'test(gates::registry_tests)'
GUARD_BUILD = ['-p', 'cas', '-p', 'cas-runtime', '--lib']
EMISSION_AUDIT = ('cas', 'gates::registry_tests::every_registered_refusal_site_emits_its_code')
ZERO_SELECTION = 4


def git(repo, *args):
    return subprocess.check_output(['git', '-C', str(repo), *args], text=True)


def guard_inputs(repo, cargo):
    # The parent, environment, resolved base and embedded scripts are fixed for
    # this invocation. Recheck mutable inputs between children, including Cargo
    # config inherited from outside the checkout and the isolated tool symlinks.
    if git(repo, 'status', '--porcelain', '--untracked-files=all'):
        sys.exit('guards: working tree changed during grouped tests')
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
                sys.exit('guards: indirect Cargo compiler configuration requires separate runs')
            compilers.append(config.get('build', {}).get('rustc'))
    for compiler in filter(None, compilers):
        if '/' in compiler and not Path(compiler).is_absolute():
            sys.exit('guards: relative compiler path requires separate runs')
        resolved = shutil.which(compiler)
        if not resolved:
            sys.exit('guards: cannot resolve configured compiler for grouped tests')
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


def verified(script, cargo, args, count, *, selected=False, extra=None):
    env = os.environ.copy()
    if not selected:
        env.pop('VERIFIED_TEST_LOG', None)
    env.update(extra or {}, CARGO=cargo, VERIFIED_TEST_COUNT_FILE=str(count))
    # The build target lease must survive Python and Bash into Cargo/rustc.
    result = subprocess.run(['bash', '-c', script, 'worker-verified-tests', *args],
                            env=env, close_fds=False)
    if result.returncode:
        # Only a standalone selection may fall back to a crate run.
        raise SystemExit(1 if result.returncode == ZERO_SELECTION and not selected else result.returncode)
    tests = int(Path(count).read_text().strip())
    if tests <= 0:
        sys.exit('verified test count must be positive')
    return tests


def shared_build(requested):
    """The guards' Cargo selection widened to every grouped package and harness."""
    build, harnesses = GUARD_BUILD[:-1], []
    for flag, value in zip(requested, requested[1:]):
        if flag == '-p' and value not in build:
            build += ['-p', value]
        elif flag == '--test' and value not in harnesses:
            harnesses.append(value)
    return build + ['--lib'] + [arg for harness in harnesses for arg in ('--test', harness)]


def binary_id(selection):
    package = selection[3].split('@')[0]
    return f'{package}::{selection[5]}' if selection[4] == '--test' else package


def frozen_inventory(args, directory, targets):
    """Compile once, then use the same metadata for bounded discovery and every run."""
    metadata = directory / 'binaries.json'
    with metadata.open('wb') as output:
        subprocess.run([args.cargo, 'nextest', 'list', *targets,
                        '--list-type', 'binaries-only', '--message-format', 'json'],
                       stdout=output, check=True, close_fds=False)
    build = ['--binaries-metadata', str(metadata)]
    env = dict(os.environ, CARGO=args.cargo)
    for key in ('VERIFIED_TEST_LOG', 'VERIFIED_TEST_COUNT_FILE'):
        env.pop(key, None)
    inventory = subprocess.check_output(
        ['bash', '-c', args.verified_script, 'worker-inventory', 'nextest', 'list',
         *build, '--message-format', 'json'], env=env, close_fds=False)
    return build, json.loads(inventory)['rust-suites']


def matches(expression, name):
    # The capped runner admits only unions and intersections of named tests.
    def term(value):
        pattern = value.strip()[5:-1]
        return name == pattern[1:] if pattern.startswith('=') else pattern in name
    return any(all(term(value) for value in branch.split('&')) for branch in expression.split('|'))


def pass_rows(log):
    output = re.sub(r'\x1b\[[0-9;]*[A-Za-z]', '', log.read_text())
    return re.findall(r'^ *PASS +\[[^\]]*\] +(?:\( *\d+/ *\d+\) +)?(\S+) +(\S+)$', output, re.M)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base', required=True)
    parser.add_argument('--verified-script', required=True)
    parser.add_argument('--cargo', required=True)
    parser.add_argument('--count-file', required=True)
    parser.add_argument('args', nargs=argparse.REMAINDER)
    args = parser.parse_args()
    repo = Path.cwd()
    # Archive overrides must not redirect guards or selections to a different tree.
    os.environ.update(CAS_TEST_WORKSPACE_ROOT=str(repo), NEXTEST_WORKSPACE_ROOT=str(repo))
    for key in ('CAS_GATE_AUDIT_COMPLETE', 'CAS_GATE_AUDIT_SELECT_ROOT',
                'CAS_GATE_AUDIT_SELECT_BASE', 'CAS_GATE_AUDIT_SELECT_OUT'):
        os.environ.pop(key, None)
    base = git(repo, 'merge-base', args.base, 'HEAD').strip()
    requested = args.args[1:] if args.args[:1] == ['--'] else args.args
    started = time.monotonic()
    grouped = '--and' in requested
    inputs = guard_inputs(repo, args.cargo) if grouped else None

    def recheck():
        if inputs is not None and guard_inputs(repo, args.cargo) != inputs:
            sys.exit('guards: inputs changed during grouped tests')

    subprocess.run([sys.executable, str(repo / 'scripts/check-test-shape.py'),
                    '--changed-since', base], check=True)
    with tempfile.TemporaryDirectory(prefix='worker-proof-guards-') as temporary:
        directory = Path(temporary)
        selections = {}
        count, log_path = args.count_file, os.environ['VERIFIED_TEST_LOG']
        pending = requested
        while True:
            end = pending.index('--and') if '--and' in pending else len(pending)
            selection = pending[:end]
            selections[binary_id(selection)] = (selection, count, log_path)
            if end == len(pending):
                break
            count, log_path, *pending = pending[end + 1:]

        build, suites = GUARD_BUILD, {}
        if grouped:
            build, suites = frozen_inventory(args, directory, shared_build(requested))
            selected_build = build
        elif '-E' in requested:
            # Keep standalone features independent of the guard packages.
            selected_build, suites = frozen_inventory(args, directory, requested[2:requested.index('-E')])

        def selected(binary, name):
            if binary not in selections:
                return False
            command = selections[binary][0]
            return '-E' not in command or matches(command[command.index('-E') + 1], name)

        # Give each guard exactly one owner. When selected, its real PASS row
        # belongs to that target, even if it is the only test selected.
        fixed = {row for row in FIXED if not selected(*row)}
        answer = directory / 'select'
        completion = directory / 'scanned-root'
        probe_env = {'CAS_GATE_AUDIT_SELECT_BASE': base, 'CAS_GATE_AUDIT_SELECT_ROOT': str(repo),
                     'CAS_GATE_AUDIT_SELECT_OUT': str(answer)}
        tests, passed = 0, set()
        if fixed:
            expression = ' | '.join(f'(binary_id(={package}) & test(={name}))' for package, name in sorted(fixed))
            log = directory / 'fixed.log'
            tests = verified(args.verified_script, args.cargo,
                             ['nextest', 'run', *build, '--status-level', 'pass', '-E', expression],
                             directory / 'count', extra={**probe_env, 'VERIFIED_TEST_LOG': str(log)})
            passed = set(pass_rows(log))
            if tests != len(fixed) or passed != fixed:
                sys.exit(f'guards: incomplete fixed selection, missing {sorted(fixed - passed)}')

        def run_target(binary):
            recheck()
            selection, count, log_path = selections[binary]
            extra = {'VERIFIED_TEST_LOG': log_path}
            if binary == 'cas':
                extra.update(probe_env, CAS_GATE_AUDIT_COMPLETE=str(completion))
            start = time.monotonic()
            if '-E' in selection:
                at = selection.index('-E')
                expression = selection[at + 1]
                suite = suites[binary]
                if suite['binary-id'] != binary or suite.get('status', 'listed') != 'listed':
                    sys.exit(f'guards: missing binary {binary}')
                expected = sorted(name for name, case in suite['testcases'].items()
                                  if not case['ignored'] and matches(expression, name))
                selection = ['nextest', 'run', *selected_build, '-E', f'binary_id(={binary}) & ({expression})',
                             *selection[at + 2:]]
            total = verified(args.verified_script, args.cargo, selection, count, selected=True, extra=extra)
            if '-E' in selection:
                Path(count).write_text(json.dumps([total, suite['binary-path'], expected]))
            print(f'selected: PASS package={binary} tests={total} elapsed={time.monotonic() - start:.3f}s', flush=True)
            recheck()
            if binary in {'cas', 'cas-runtime'}:
                passed.update(pass_rows(Path(log_path)))

        # A selected probe decides whether a separate audit is necessary.
        for binary in ('cas', 'cas-runtime'):
            if binary in selections:
                run_target(binary)
        if not FIXED <= passed:
            sys.exit(f'guards: missing selected guards {sorted(FIXED - passed)}')
        if EMISSION_AUDIT not in passed and (not answer.is_file() or answer.read_text().strip() != '0'):
            print('guards: delivery touches an audited gate site; adding gates::registry_tests', flush=True)
            audit_log = directory / 'registry.log'
            expression = f'binary_id(=cas) & !test(={PROBE}) & {REGISTRY_FILTER}'
            if 'cas' in selections:
                command = selections['cas'][0]
                if '-E' not in command:
                    sys.exit('guards: missing registry audit in whole-crate run')
                expression += f" - ({command[command.index('-E') + 1]})"
            tests += verified(args.verified_script, args.cargo,
                              ['nextest', 'run', *(build if grouped else ['-p', 'cas', '--lib']),
                               '--status-level', 'pass', '-E', expression],
                              directory / 'registry-count', extra={'VERIFIED_TEST_LOG': str(audit_log),
                                                                  'CAS_GATE_AUDIT_COMPLETE': str(completion)})
            passed.update(pass_rows(audit_log))
            if EMISSION_AUDIT not in passed:
                sys.exit(f'guards: missing registry audit {EMISSION_AUDIT[1]}')
        if EMISSION_AUDIT in passed:
            if not completion.is_file() or completion.read_bytes() != os.fsencode(repo):
                sys.exit('guards: registry scan did not complete on this checkout')
            print(f'guards: registry scan completed on {repo}', flush=True)
        print(f'guards: PASS tests={tests} elapsed={time.monotonic() - started:.3f}s', flush=True)
        for binary in selections:
            if binary not in {'cas', 'cas-runtime'}:
                run_target(binary)
        recheck()


if __name__ == '__main__':
    main()
