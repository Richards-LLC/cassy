#!/usr/bin/env python3
"""Run workspace guards once, then verify each named selection independently.

Grouped selections share one Cargo selection with the guards, so Cargo compiles
once; each still runs alone, scoped to its own test binary, for its own count.
"""
import argparse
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


def in_shared_build(build, selection):
    """One selection's named tests, run from the shared build's own test binary."""
    package = selection[3].split('@')[0]
    binary = f'{package}::{selection[5]}' if selection[4] == '--test' else package
    at = selection.index('-E')
    return ['nextest', 'run', *build, '-E', f'binary_id(={binary}) & ({selection[at + 1]})', *selection[at + 2:]]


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
        build = GUARD_BUILD
        if grouped:
            # Freeze the binaries before any test can invalidate Cargo inputs.
            metadata = Path(temporary) / 'binaries.json'
            cargo_targets = shared_build(requested)
            roots = sorted(value for flag, value in zip(cargo_targets, cargo_targets[1:]) if flag == '-p')
            with metadata.open('wb') as output:
                subprocess.run([args.cargo, 'nextest', 'list', *cargo_targets,
                                '--list-type', 'binaries-only', '--message-format', 'json'],
                               stdout=output, check=True, close_fds=False)
            build = ['--binaries-metadata', str(metadata)]
        guard_count = Path(temporary) / 'count'
        answer = Path(temporary) / 'select'
        log = Path(temporary) / 'fixed.log'
        fixed = ' | '.join(f'(binary_id(={package}) & test(={name}))' for package, name in sorted(FIXED))
        tests = verified(args.verified_script, args.cargo,
                         ['nextest', 'run', *build, '--status-level', 'pass', '-E', fixed],
                         guard_count, extra={'CAS_GATE_AUDIT_SELECT_BASE': base,
                                             'CAS_GATE_AUDIT_SELECT_ROOT': str(repo),
                                             'CAS_GATE_AUDIT_SELECT_OUT': str(answer),
                                             'VERIFIED_TEST_LOG': str(log)})
        passed = pass_rows(log)
        if tests != len(FIXED) or set(passed) != FIXED:
            sys.exit(f'guards: incomplete fixed selection, missing {sorted(FIXED.difference(passed))}')
        # Each binary has at most one named selection. Let a full registry
        # selection own the scan and check its completion just like a guard run.
        completion = Path(temporary) / 'scanned-root'

        def checked_scan(path):
            if EMISSION_AUDIT not in pass_rows(path):
                sys.exit(f'guards: missing registry audit {EMISSION_AUDIT[1]}')
            if not completion.is_file() or completion.read_bytes() != os.fsencode(repo):
                sys.exit('guards: registry scan did not complete on this checkout')
            print(f'guards: registry scan completed on {repo}', flush=True)

        selected_scan = any(requested[i:i+3] == ['-p', 'cas', '--lib'] and
                            any(term.strip() in {'test(gates::)', 'test(gates::registry_tests::)', REGISTRY_FILTER}
                                for term in requested[i+4].split('|'))
                            for i in range(len(requested)-4))
        early_scan = not selected_scan and (not answer.is_file() or answer.read_text().strip() != '0')
        if early_scan:
            print('guards: delivery touches an audited gate site; adding gates::registry_tests', flush=True)
            audit_log = Path(temporary) / 'registry.log'
            tests += verified(args.verified_script, args.cargo,
                              ['nextest', 'run', *(build if grouped else ['-p', 'cas', '--lib']),
                               '--status-level', 'pass', '-E',
                               f'binary_id(=cas) & !test(={PROBE}) & {REGISTRY_FILTER}'],
                              Path(temporary) / 'registry-count',
                              extra={'VERIFIED_TEST_LOG': str(audit_log),
                                     'CAS_GATE_AUDIT_COMPLETE': str(completion)})
            checked_scan(audit_log)
        print(f'guards: PASS tests={tests} '
              f'elapsed={time.monotonic() - started:.3f}s', flush=True)

        # Rust supplies private count and log paths for each subsequent selection.
        count, log_path = args.count_file, os.environ['VERIFIED_TEST_LOG']
        recheck()
        while True:
            end = requested.index('--and') if '--and' in requested else len(requested)
            started = time.monotonic()
            selection = in_shared_build(build, requested[:end]) if grouped else requested[:end]
            extra = {'VERIFIED_TEST_LOG': log_path}
            package = requested[3].split('@')[0]
            library = requested[4] != '--test'
            if library and package in {'cas', 'cas-runtime'}:
                # Broad module and whole-crate filters also contain the fixed guards.
                exclusions = [f'test(={name})' for owner, name in sorted(FIXED) if owner == package]
                if package == 'cas' and early_scan:
                    exclusions.append(REGISTRY_FILTER)
                if '-E' not in selection:
                    selection.extend(['-E', 'all()'])
                index = selection.index('-E') + 1
                selection[index] = f'({selection[index]}) - (binary_id(={package}) & ({" | ".join(exclusions)}))'
                if package == 'cas' and selected_scan:
                    extra['CAS_GATE_AUDIT_COMPLETE'] = str(completion)
                    if '--status-level' not in selection:
                        selection.extend(['--status-level', 'pass'])
            tests = verified(args.verified_script, args.cargo, selection, count,
                             selected=True, extra=extra)
            if 'CAS_GATE_AUDIT_COMPLETE' in extra:
                checked_scan(Path(log_path))
            if grouped:
                # Record the actual build roots alongside the selected nextest output.
                with Path(log_path).open('a') as output:
                    print(f'worker-build {inputs[0]} {",".join(roots)} {requested[requested.index("-E")+1]}', file=output)
            print(f'selected: PASS package={requested[3]} tests={tests} '
                  f'elapsed={time.monotonic() - started:.3f}s', flush=True)
            recheck()
            if end == len(requested):
                break
            count, log_path, *requested = requested[end + 1:]


if __name__ == '__main__':
    main()
