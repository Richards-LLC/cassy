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
REGISTRY = 'gates::registry_tests::'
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
    directory.mkdir(exist_ok=True)
    metadata = directory / 'binaries.json'
    start = time.monotonic()
    with metadata.open('wb') as output:
        subprocess.run([args.cargo, 'nextest', 'list', *targets,
                        '--list-type', 'binaries-only', '--message-format', 'json'],
                       stdout=output, check=True, close_fds=False)
    built = time.monotonic()
    build = ['--binaries-metadata', str(metadata)]
    env = dict(os.environ, CARGO=args.cargo)
    for key in ('VERIFIED_TEST_LOG', 'VERIFIED_TEST_COUNT_FILE'):
        env.pop(key, None)
    inventory = subprocess.check_output(
        ['bash', '-c', args.verified_script, 'worker-inventory', 'nextest', 'list',
         *build, '--message-format', 'json'], env=env, close_fds=False)
    suites = json.loads(inventory)['rust-suites']
    print(f'inventory: build={built-start:.3f}s discovery={time.monotonic()-built:.3f}s', flush=True)
    for binary, suite in suites.items():
        if binary != suite['binary-id'] or not suite['binary-path'] or suite.get('status', 'listed') != 'listed':
            sys.exit(f'inventory: unresolved binary {binary}')
    return build, {binary: (suite['binary-path'], sorted(
        name for name, case in suite['testcases'].items() if not case['ignored']))
        for binary, suite in suites.items()}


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
    parser.add_argument('--base')
    parser.add_argument('--conditional', action='append', default=[])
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
    base = args.base and git(repo, 'merge-base', args.base, 'HEAD').strip()
    requested = args.args[1:] if args.args[:1] == ['--'] else args.args
    started = time.monotonic()
    grouped = '--and' in requested
    inputs = guard_inputs(repo, args.cargo) if grouped else None

    def recheck():
        if inputs is not None and guard_inputs(repo, args.cargo) != inputs:
            sys.exit('guards: inputs changed during grouped tests')

    if base:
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

        if grouped:
            targets = shared_build(requested)
            # A conditional-only selection may need its entire owner. Include
            # those targets in this build, before resolving enabled features.
            if args.conditional:
                targets = targets[:targets.index('--lib')]
        else:
            targets = requested[2:requested.index('-E') if '-E' in requested else 4]
        build, suites = frozen_inventory(args, directory, targets)

        def resolve(binary, command):
            if '-E' not in command:
                return suites
            expression = command[command.index('-E') + 1]
            path, names = suites.get(binary, ('', []))
            return {binary: (path, [name for name in names if matches(expression, name)])}

        expected = {binary: resolve(binary, command) for binary, (command, _, _) in selections.items()}
        for binary in args.conditional:
            if binary not in expected or expected[binary][binary][1]:
                continue
            package = binary.split('::')[0]
            owner = {key: value for key, value in suites.items() if key.split('::')[0] == package}
            if not any(names for _, names in owner.values()):
                sys.exit(f'inventory: no runnable tests for {package}')
            for peer in list(selections):
                if peer != binary and peer.split('::')[0] == package:
                    _, count, _ = selections.pop(peer)
                    Path(count).write_text('null')
                    del expected[peer]
            expected[binary] = owner
            print(f'inventory: empty conditional {binary}, running all tests in {package}', flush=True)

        def run_target(binary):
            recheck()
            command, count, log_path = selections[binary]
            extra = {'VERIFIED_TEST_LOG': log_path}
            if base and 'cas' in expected[binary]:
                extra.update(probe_env, CAS_GATE_AUDIT_COMPLETE=str(completion))
            start = time.monotonic()
            wide = '-E' not in command or (binary in args.conditional and expected[binary] != resolve(binary, command))
            selection = ['nextest', 'run', *build]
            if '-E' in command:
                at = command.index('-E')
                expression = f'package(={command[3].split("@")[0]})' if wide else f'binary_id(={binary}) & ({command[at+1]})'
                selection += ['-E', expression, *command[at+2:]]
            else:
                selection += command[4:]
            total = verified(args.verified_script, args.cargo, selection, count, selected=not any(names for _, names in expected[binary].values()), extra=extra)
            Path(count).write_text(json.dumps([total, wide, expected[binary]]))
            print(f'selected: PASS package={binary} tests={total} elapsed={time.monotonic() - start:.3f}s', flush=True)
            recheck()
            return set(pass_rows(Path(log_path)))

        if not base:
            run_target(next(iter(selections)))
            return

        guard_build, guard_suites = (build, suites) if grouped else frozen_inventory(args, directory / 'guards', GUARD_BUILD)
        selected = {(key, name) for rows in expected.values() for key, (_, names) in rows.items() for name in names}
        answer = directory / 'select'
        completion = directory / 'scanned-root'
        probe_env = {'CAS_GATE_AUDIT_SELECT_BASE': base, 'CAS_GATE_AUDIT_SELECT_ROOT': str(repo),
                     'CAS_GATE_AUDIT_SELECT_OUT': str(answer)}
        passed = set()

        def guards(rows, label):
            if not rows:
                return 0
            expression = ' | '.join(f'(binary_id(={package}) & test(={name}))' for package, name in sorted(rows))
            log = directory / f'{label}.log'
            env = probe_env if label == 'fixed' else {'CAS_GATE_AUDIT_COMPLETE': str(completion)}
            total = verified(args.verified_script, args.cargo,
                             ['nextest', 'run', *guard_build, '--status-level', 'pass', '-E', expression],
                             directory / 'count', extra={**env, 'VERIFIED_TEST_LOG': str(log)})
            actual = set(pass_rows(log))
            if total != len(rows) or actual != rows:
                sys.exit(f'guards: incomplete {label} selection, missing {sorted(rows - actual)}')
            passed.update(actual)
            return total

        tests = guards(FIXED - selected, 'fixed')
        early = [binary for binary, rows in expected.items() if {'cas', 'cas-runtime'} & rows.keys()]
        for binary in early:
            passed.update(run_target(binary))
        if not FIXED <= passed:
            sys.exit(f'guards: missing selected guards {sorted(FIXED - passed)}')
        if not answer.is_file() or answer.read_text().strip() != '0':
            required = {('cas', name) for name in guard_suites['cas'][1] if name.startswith(REGISTRY)}
            if EMISSION_AUDIT not in required:
                sys.exit('guards: missing registry emission audit in inventory')
            tests += guards(required - passed, 'registry')
        if EMISSION_AUDIT in passed:
            if not completion.is_file() or completion.read_bytes() != os.fsencode(repo):
                sys.exit('guards: registry scan did not complete on this checkout')
            print(f'guards: registry scan completed on {repo}', flush=True)
        print(f'guards: PASS tests={tests} elapsed={time.monotonic() - started:.3f}s', flush=True)
        for binary in selections:
            if binary not in early:
                run_target(binary)
        recheck()


if __name__ == '__main__':
    main()
