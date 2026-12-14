#!/usr/bin/env python3
"""Record compile time and peak memory of the CI suite archive build (cas-da88).

Observability only. `install` puts this file first on PATH as `cargo`. The shim
runs `cargo nextest archive` with Cargo's `--timings`, measures the child,
then writes wall seconds, peak RSS, the five slowest crates and individual
Cargo compilation units to the job summary. Other cargo calls pass through.

Set CAS_ARCHIVE_RUSTC_JSONL to record compiler invocations. The archive shim
keeps the configured directory and prefixes the filename with the run number.
With local sccache, compiler RSS is measured behind the cache daemon. A hit has
no compiler RSS. Wall seconds cover the whole invocation, including any cache
lookup.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from itertools import count
from pathlib import Path

SELF = Path(__file__).resolve()
RUSTC_JSONL = "CAS_ARCHIVE_RUSTC_JSONL"
PREVIOUS_WRAPPER = "CAS_ARCHIVE_PREVIOUS_WRAPPER"
REAL_RUSTC = "CAS_ARCHIVE_REAL_RUSTC"
RUSTC_TIME_LOG = "CAS_ARCHIVE_RUSTC_TIME_LOG"
NOT_COMPILED = "not compiled\n"


def work_dir():
    return Path(os.environ.get("RUNNER_TEMP") or "/tmp") / "archive-measure"


def install():
    try:
        shim = work_dir() / "bin"
        shim.mkdir(parents=True, exist_ok=True)
        (shim / "cargo").unlink(missing_ok=True)
        (shim / "cargo").symlink_to(SELF)
        with open(os.environ["GITHUB_PATH"], "a") as handle:
            handle.write(f"{shim}\n")
    except (OSError, KeyError) as error:
        print(f"::notice title=archive measurement::not installed: {error}")


def timing_units(html):
    text = html.read_text(errors="replace")
    mark = "const UNIT_DATA ="
    units, _ = json.JSONDecoder().raw_decode(text[text.index(mark) + len(mark):].lstrip())
    # Cargo omits the target description for a normal library build, and
    # currently uses "todo" for every mode except run-custom-build.
    return sorted([
        (f"{unit['name']} {unit.get('version', '')}".strip(),
         unit.get("target", "").strip() or "lib", unit.get("mode", ""),
         float(unit["duration"]))
        for unit in units
    ], key=lambda row: -row[-1])


def peak_rss_gib(max_rss, platform):
    if platform == "linux":  # KiB
        return max_rss / 2**20
    if platform == "darwin":  # bytes
        return max_rss / 2**30
    return None


def shell_status(returncode):
    return returncode if returncode >= 0 else 128 - returncode


def run(command, env):
    # Keep Cargo's inherited jobserver descriptors available to rustc.
    return shell_status(subprocess.run(command, env=env, close_fds=False).returncode)


def timed_run(command, env):
    if not hasattr(os, "wait4"):
        return run(command, env), None

    with subprocess.Popen(command, env=env, close_fds=False) as child:
        try:
            _, wait_status, usage = os.wait4(child.pid, 0)
        except OSError:
            return shell_status(child.wait()), None
        # wait4 already reaped the child. Let Popen reuse its exit status.
        child.returncode = os.waitstatus_to_exitcode(wait_status)
        return shell_status(child.returncode), peak_rss_gib(usage.ru_maxrss, sys.platform)


def report(number, status, wall, rss, timings):
    out = work_dir()
    memory = f"{rss:.2f} GiB" if rss is not None else "unavailable"
    lines = [f"\n### Suite archive build measurement #{number}\n",
             f"- Wall: **{wall:.0f} s**; peak RSS of the largest process: **{memory}**; exit {status}"]
    html = timings / "cargo-timing.html"
    try:
        (out / f"run{number}.time").write_text(
            f"Wall seconds: {wall:.6f}\nPeak RSS (GiB): {rss if rss is not None else 'unavailable'}\n"
            f"Exit status: {status}\n"
        )
    except OSError:
        pass
    try:
        units = timing_units(html)
        totals = {}
        for crate, _, _, seconds in units:
            totals[crate] = totals.get(crate, 0.0) + seconds
        rows = sorted(totals.items(), key=lambda item: -item[1])[:5]
        lines += ["- Top 5 crates by compile time:\n", "| Crate | Seconds |", "| --- | ---: |"]
        lines += [f"| {crate} | {seconds:.1f} |" for crate, seconds in rows]
        lines += ["\n#### Compilation units\n", "| Crate | Target | Mode | Seconds |",
                  "| --- | --- | --- | ---: |"]
        lines += [f"| {crate} | {target} | {mode if mode != 'todo' else ''} | {seconds:.2f} |"
                  for crate, target, mode, seconds in units]
    except (OSError, ValueError, KeyError, TypeError) as error:
        lines.append(f"- No readable cargo timings report: {error!r}")
    try:
        shutil.copy(html, out / f"run{number}-cargo-timing.html")
    except OSError:
        pass
    text = "\n".join(lines) + "\n"
    print(text)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as handle:
            handle.write(text)


def enable_rustc_measurement(env, out):
    if not env.get(RUSTC_JSONL):
        return None
    directory = None
    try:
        destination = Path(env[RUSTC_JSONL]).absolute()
        with destination.open("ab"):
            pass
        directory = Path(tempfile.mkdtemp(dir=out.absolute()))
        wrapper = directory / "measure-rustc"
        wrapper.symlink_to(SELF)
        # sccache identifies the compiler by its basename. Keep this proxy
        # outside PATH so it cannot shadow the real compiler.
        (directory / "rustc").symlink_to(SELF)
    except (OSError, ValueError):
        if directory is not None:
            shutil.rmtree(directory, ignore_errors=True)
        return None
    if "RUSTC_WRAPPER" in env:
        env[PREVIOUS_WRAPPER] = env["RUSTC_WRAPPER"]
    env.update({RUSTC_JSONL: str(destination), "RUSTC_WRAPPER": str(wrapper)})
    return directory


def rustc_flags(args):
    for arg in args:
        if arg.startswith("@"):
            try:
                yield from Path(arg[1:]).read_text().splitlines()
            except (OSError, UnicodeError):
                yield arg
        else:
            yield arg


def option(args, name):
    for arg, following in zip(args, [*args[1:], None]):
        if arg == name:
            return following
        if arg.startswith(name + "="):
            return arg.split("=", 1)[1]
    return None


def compilation(args):
    return (option(args, "--crate-name")
            and option(args, "--print") is None
            and option(args, "--emit") != "dep-info")


def target_kind(flags, crate):
    if os.environ.get("CARGO_TARGET_TMPDIR"):
        return "test"
    if crate == "build_script_build":
        return "custom-build"
    crate_type = option(flags, "--crate-type")
    if crate_type:
        return crate_type
    if os.environ.get("CARGO_BIN_NAME"):
        return "bin"
    return "lib" if "--test" in flags else "bin"


def cached_rustc(command, env):
    proxy = Path(sys.argv[0]).with_name("rustc")
    try:
        log = tempfile.NamedTemporaryFile(dir=proxy.parent, buffering=0)
    except OSError:
        return run(command, env), None, None
    with log:
        try:
            log.write(NOT_COMPILED.encode())
        except OSError:
            return run(command, env), None, None
        env = {**env, REAL_RUSTC: command[1], RUSTC_TIME_LOG: log.name}
        status = run([command[0], str(proxy), *command[2:]], env)
        try:
            log.seek(0)
            stats = log.read().decode(errors="replace")
            if stats == NOT_COMPILED:
                return status, None, True if status == 0 else None
            return status, float(stats) if stats else None, False
        except (OSError, ValueError):
            return status, None, None


def sccache_compiler(args):
    env = os.environ.copy()
    command = [env.pop(REAL_RUSTC), *args]
    log = Path(env.pop(RUSTC_TIME_LOG))
    # sccache runs rustc for dep-info and output names even on a cache hit.
    if not compilation(list(rustc_flags(args))):
        os.execvpe(command[0], command, env)
    try:
        log.write_text("")
    except OSError:
        pass
    status, rss = timed_run(command, env)
    if rss is not None:
        try:
            log.write_text(str(rss))
        except OSError:
            pass
    return status


def measure_rustc(args):
    env = os.environ.copy()
    wrapper = env.pop(PREVIOUS_WRAPPER, None)
    if wrapper is None:
        env.pop("RUSTC_WRAPPER", None)
    else:
        env["RUSTC_WRAPPER"] = wrapper
    command = [wrapper, *args] if wrapper else args
    flags = list(rustc_flags(args[1:]))
    if not compilation(flags):
        os.execvpe(command[0], command, env)

    started = time.monotonic()
    rss, cache_hit = None, None
    if not wrapper:
        status, rss = timed_run(command, env)
        cache_hit = False
    elif Path(wrapper).name == "sccache" and not env.get("RUSTC_WORKSPACE_WRAPPER"):
        status, rss, cache_hit = cached_rustc(command, env)
    else:
        status = run(command, env)

    crate = option(flags, "--crate-name")
    record = {
        "package": env.get("CARGO_PKG_NAME", crate),
        "target_kind": target_kind(flags, crate),
        "crate_name": crate,
        "test": "--test" in flags,
        "wall_seconds": time.monotonic() - started,
        "peak_rss_gib": rss,
        "cache_hit": cache_hit,
        "exit_status": status,
    }
    try:
        # One append write per record, including when Cargo runs jobs in parallel.
        with open(env[RUSTC_JSONL], "ab", buffering=0) as handle:
            handle.write((json.dumps(record) + "\n").encode())
    except OSError:
        pass
    return status


def next_run(out, rustc_log):
    destination = Path(rustc_log) if rustc_log else None
    for number in count(1):
        prefix = f"run{number}"
        jsonl = None
        if destination and destination.name:
            jsonl = destination.with_name(f"{prefix}-{destination.name}")
        if ((out / f"{prefix}.time").exists()
                or (out / f"{prefix}-cargo-timing.html").exists()
                or (jsonl is not None and jsonl.exists())):
            continue
        return number, jsonl


def shim(args):
    here = [d for d in os.environ.get("PATH", "").split(os.pathsep) if (Path(d) / "cargo").resolve() != SELF]
    env = {**os.environ, "PATH": os.pathsep.join(here)}
    if args[:2] != ["nextest", "archive"]:
        os.execvpe("cargo", ["cargo", *args], env)
    out = work_dir()
    number = 1
    rustc_log = env.pop(RUSTC_JSONL, None)
    try:
        out.mkdir(parents=True, exist_ok=True)
        number, destination = next_run(out, rustc_log)
        if destination is not None:
            env[RUSTC_JSONL] = str(destination)
    except (OSError, ValueError):
        pass
    rustc_directory = enable_rustc_measurement(env, out)
    timings = Path(env.get("CARGO_TARGET_DIR") or "target") / "cargo-timings"
    command = ["cargo", "nextest", "archive", "--timings", *args[2:]]
    started = time.monotonic()
    try:
        status, rss = timed_run(command, env)
    finally:
        wall = time.monotonic() - started
        if rustc_directory is not None:
            shutil.rmtree(rustc_directory, ignore_errors=True)
    try:
        report(number, status, wall, rss, timings)
    except Exception as error:  # observability must never change the build's result
        try:
            print(f"::notice title=archive measurement::report failed: {error!r}", file=sys.stderr)
        except OSError:
            pass
    # target/ is cached on main; reports must not pile up in it run after run.
    shutil.rmtree(timings, ignore_errors=True)
    sys.exit(status)


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "cargo":
        shim(sys.argv[1:])
    elif Path(sys.argv[0]).name == "measure-rustc":
        sys.exit(measure_rustc(sys.argv[1:]))
    elif Path(sys.argv[0]).name == "rustc" and REAL_RUSTC in os.environ:
        sys.exit(sccache_compiler(sys.argv[1:]))
    elif sys.argv[1:] == ["install"]:
        install()
    else:
        sys.exit("usage: ci-archive-measure.py install")
