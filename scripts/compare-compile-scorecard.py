#!/usr/bin/env python3
"""Normalize one compile run with `parse`, then compare sets of runs with `compare`.

Use run*.time files from ci-archive-measure.py, Linux logs captured with
LC_ALL=C /usr/bin/time -v, or macOS logs captured with LC_ALL=C /usr/bin/time -l.
Use logs from successful commands and the same runner class, profile, and
benchmark target labels across waves. A time log measures the largest process.
Supply an independently measured whole-job peak for the physical RAM headroom check.
"""

import argparse
import json
import math
import re
import statistics
from collections import defaultdict
from pathlib import Path


GIB = 1024 ** 3
COLD_WALL_LIMIT_PERCENT = 10
MIN_HEADROOM_PERCENT = 20
SCOPE = ("host_os", "host_arch", "runner", "profile", "target", "population")


def nonnegative(value):
    number = float(value)
    if not math.isfinite(number) or number < 0:
        raise ValueError(f"expected a finite non-negative measurement, got {value!r}")
    return number


def read_archive_time(path, log):
    def field(label):
        values = re.findall(rf"^[ \t]*{re.escape(label)}:[ \t]*(.*)$", log, re.MULTILINE)
        if len(values) != 1:
            raise ValueError(f"{path}: expected one {label} field in the CI archive timing log")
        return values[0].strip()

    status = field("Exit status")
    if not re.fullmatch(r"[+-]?[0-9]+", status) or int(status) != 0:
        raise ValueError(f"{path}: expected exit status 0, got {status!r}")

    measurements = {}
    for key, label in (("wall_seconds", "Wall seconds"), ("peak_rss_gib", "Peak RSS (GiB)")):
        value = field(label)
        try:
            measurements[key] = nonnegative(value)
        except ValueError as error:
            raise ValueError(f"{path}: {label} must be a finite non-negative measurement, got {value!r}") from error
    return measurements


def read_time(path, host_os):
    log = path.read_text(errors="replace")
    if re.search(r"^[ \t]*(?:Wall seconds:|Peak RSS \(GiB\):)", log, re.MULTILINE):
        return read_archive_time(path, log)
    failed = r"^(?:[ \t]*Exit status: [1-9]|Command (?:exited with non-zero|terminated by signal)|time: command terminated)"
    if re.search(failed, log, re.MULTILINE):
        raise ValueError(f"{path}: the timed command failed")
    if host_os == "linux":
        rss = re.findall(r"^[ \t]*Maximum resident set size \(kbytes\):[ \t]*(\d+)[ \t]*$", log, re.MULTILINE)
        elapsed = re.findall(r"^[ \t]*Elapsed \(wall clock\) time .*?:[ \t]*((?:\d+:){1,2}\d+(?:\.\d+)?)[ \t]*$",
                             log, re.MULTILINE)
        rss_bytes_per_unit = 1024
    else:
        rss = re.findall(r"^[ \t]*(\d+)[ \t]+maximum resident set size[ \t]*$", log, re.MULTILINE)
        elapsed = re.findall(r"^[ \t]*(\d+(?:\.\d+)?)[ \t]+real\b", log, re.MULTILINE)
        rss_bytes_per_unit = 1
    if len(rss) != 1 or len(elapsed) != 1:
        raise ValueError(f"{path}: expected RSS and elapsed time from one {host_os} time log")
    wall = sum(float(part) * 60 ** index for index, part in enumerate(reversed(elapsed[0].split(":"))))
    return {"wall_seconds": wall, "peak_rss_gib": int(rss[0]) * rss_bytes_per_unit / GIB}


def read_invocations(path):
    rows = []
    for line_no, line in enumerate(path.read_text().splitlines(), start=1):
        if not line.strip():
            continue
        try:
            event = json.loads(line)
            identity = {key: event[key] for key in ("package", "target_kind", "crate_name", "test", "cache_hit")}
            if type(event["test"]) is not bool or type(event["exit_status"]) is not int:
                raise ValueError("expected a boolean test flag and integer exit status")
            if event["cache_hit"] is not None and type(event["cache_hit"]) is not bool:
                raise ValueError("expected cache_hit to be a boolean or null")
            rss = event["peak_rss_gib"]
            rows.append({
                "target": {"source": "rustc", **identity},
                "wall_seconds": nonnegative(event["wall_seconds"]),
                "peak_rss_gib": None if rss is None else nonnegative(rss),
                "exit_status": event["exit_status"],
            })
        except (KeyError, TypeError, ValueError) as error:
            raise ValueError(f"{path}:{line_no}: invalid rustc timing record: {error}") from error
    return rows


def read_cargo_timings(path):
    # Cargo --timings embeds the per-unit JSON array in the HTML report.
    marker = "const UNIT_DATA ="
    _, found, data = path.read_text().partition(marker)
    if not found:
        raise ValueError(f"{path}: missing Cargo UNIT_DATA")
    units, _ = json.JSONDecoder().raw_decode(data.lstrip())
    return [{
        "target": {"source": "cargo", "package": unit["name"], "version": unit["version"],
                   "target": unit.get("target", ""), "mode": unit.get("mode", "")},
        "wall_seconds": nonnegative(unit["duration"]),
        "peak_rss_gib": None,
    } for unit in units]


def parse_run(args):
    if args.physical_ram_gib == 0:
        raise ValueError("physical RAM must be greater than zero")
    targets = []
    if args.invocations is not None:
        targets.extend(read_invocations(args.invocations))
    if args.cargo_timings is not None:
        targets.extend(read_cargo_timings(args.cargo_timings))
    return {
        **{field: getattr(args, field) for field in SCOPE},
        "commit": args.commit,
        "source": str(args.time_log),
        **read_time(args.time_log, args.host_os),
        "physical_ram_gib": args.physical_ram_gib,
        "job_peak_rss_gib": args.job_peak_rss_gib,
        "targets": targets,
    }


def load_runs(paths):
    groups = defaultdict(list)
    commits = set()
    for path in paths:
        run = json.loads(path.read_text())
        commits.add(run["commit"])
        groups[tuple(run[field] for field in SCOPE)].append(run)
    if len(commits) != 1:
        raise ValueError("each side must contain runs from a single commit")
    return commits.pop(), groups


def summarize(samples):
    if not samples:
        return None
    wall = [sample["wall_seconds"] for sample in samples]
    rss = [sample["peak_rss_gib"] for sample in samples if sample["peak_rss_gib"] is not None]
    # With at least three observations, flag values more than three median
    # absolute deviations from the median. Keep flagged runs in the sample.
    outliers = defaultdict(list)
    for field in ("wall_seconds", "peak_rss_gib"):
        observed = [(index, sample[field]) for index, sample in enumerate(samples) if sample[field] is not None]
        if len(observed) >= 3:
            median = statistics.median(value for _, value in observed)
            mad = statistics.median(abs(value - median) for _, value in observed)
            for index, value in observed:
                if abs(value - median) > 3 * mad:
                    outliers[index].append(field)
    return {
        "runs": len(samples),
        "median_wall_seconds": statistics.median(wall),
        "median_peak_rss_gib": statistics.median(rss) if rss else None,
        "max_peak_rss_gib": max(rss, default=None),
        "outliers": [{"run": index + 1, "source": samples[index]["source"], "metrics": fields}
                     for index, fields in sorted(outliers.items())],
    }


def headroom(runs):
    percentages = [100 * (run["physical_ram_gib"] - run["job_peak_rss_gib"]) / run["physical_ram_gib"]
                   for run in runs if run["physical_ram_gib"] is not None and run["job_peak_rss_gib"] is not None]
    worst = min(percentages, default=None)
    status = "unavailable"
    if worst is not None and worst < MIN_HEADROOM_PERCENT:
        status = "below minimum"
    elif len(percentages) == len(runs):
        status = "pass"
    return {"status": status, "worst_percent": worst, "runs_measured": len(percentages)}


def target_samples(runs):
    # Consolidate repeat invocations of one target within a run before taking
    # medians over runs. Cache hits, compiles and unknowns have distinct keys.
    groups = defaultdict(list)
    for run in runs:
        by_target = defaultdict(list)
        for row in run["targets"]:
            if row.get("exit_status", 0) == 0:
                by_target[tuple(sorted(row["target"].items()))].append(row)
        for target, rows in by_target.items():
            groups[target].append({
                "source": run["source"],
                "wall_seconds": sum(row["wall_seconds"] for row in rows),
                "peak_rss_gib": max((row["peak_rss_gib"] for row in rows if row["peak_rss_gib"] is not None),
                                    default=None),
            })
    return groups


def delta(before, after, field):
    if before is None or after is None or before[field] is None or after[field] is None:
        return None
    return after[field] - before[field]


def compare_group(scope, baseline, candidate, max_rss_gib):
    before, after = summarize(baseline), summarize(candidate)
    before_targets, after_targets = target_samples(baseline), target_samples(candidate)
    targets = []
    for key in sorted(before_targets.keys() | after_targets.keys(), key=repr):
        old = summarize(before_targets.get(key, []))
        new = summarize(after_targets.get(key, []))
        targets.append({"target": dict(key), "baseline": old, "candidate": new,
                        "max_rss_delta_gib": delta(old, new, "max_peak_rss_gib")})

    wall_delta = delta(before, after, "median_wall_seconds")
    wall_percent = None
    cold_regression = False
    if wall_delta is not None:
        old_wall, new_wall = before["median_wall_seconds"], after["median_wall_seconds"]
        wall_percent = 100 * wall_delta / old_wall if old_wall else None
        cold_regression = (scope["population"] == "cold"
                           and new_wall > old_wall * (1 + COLD_WALL_LIMIT_PERCENT / 100))
    candidate_summaries = [after] + [target["candidate"] for target in targets]
    peaks = [summary["max_peak_rss_gib"] for summary in candidate_summaries
             if summary is not None and summary["max_peak_rss_gib"] is not None]
    largest_rss = max(peaks, default=None)
    return {
        **scope,
        "baseline": before,
        "candidate": after,
        "median_wall_delta_seconds": wall_delta,
        "median_wall_delta_percent": wall_percent,
        "max_rss_delta_gib": delta(before, after, "max_peak_rss_gib"),
        "largest_candidate_rss_gib": largest_rss,
        "cold_wall_regression": cold_regression,
        "rss_limit_exceeded": largest_rss is not None and largest_rss > max_rss_gib,
        "candidate_headroom": headroom(candidate) if candidate else None,
        "targets": targets,
    }


def fmt(number, style=".2f"):
    return "—" if number is None else format(number, style)


def cell(value):
    return str(value).replace("|", "\\|").replace("\n", " ")


def target_label(target):
    if target["source"] == "rustc":
        cache = {True: "cache hit", False: "compile", None: "cache unknown"}[target["cache_hit"]]
        mode = " --test" if target["test"] else ""
        return f"{target['package']}/{target['crate_name']} ({target['target_kind']}{mode}, {cache})"
    kind = target["target"] or "default target"
    details = ", ".join(part for part in (kind, target["mode"], "Cargo") if part)
    return f"{target['package']} {target['version']} ({details})"


def markdown(report):
    yield "# Compile scorecard"
    yield ""
    yield f"{report['baseline_commit']} → {report['candidate_commit']}"
    yield ""
    yield (f"Limits are {report['cold_wall_limit_percent']}% cold median wall regression, "
           f"{report['max_rss_gib']:g} GiB peak RSS and {report['min_headroom_percent']}% whole-job RAM headroom.")
    for group in report["groups"]:
        yield ""
        yield "## " + " / ".join(cell(group[key]) for key in SCOPE if group[key])
        yield ""
        flags = []
        if group["baseline"] is None or group["candidate"] is None:
            flags.append("Candidate only" if group["baseline"] is None else "Baseline only")
        if group["cold_wall_regression"]:
            flags.append("Cold median wall regression")
        if group["rss_limit_exceeded"]:
            flags.append(f"Peak RSS limit exceeded ({fmt(group['largest_candidate_rss_gib'])} GiB)")
        if (memory := group["candidate_headroom"]) is not None:
            worst = memory["worst_percent"]
            measured = "" if worst is None else f" ({fmt(worst)}%, {memory['runs_measured']} measured)"
            flags.append(f"Candidate RAM headroom {memory['status']}{measured}")
        yield " · ".join(flags)
        yield ""
        yield "| Side | Runs | Median wall (s) | Median RSS (GiB) | Max RSS (GiB) | Outlier runs |"
        yield "| --- | ---: | ---: | ---: | ---: | ---: |"
        for side in ("baseline", "candidate"):
            if (sample := group[side]) is not None:
                yield (f"| {side.capitalize()} | {sample['runs']} | {fmt(sample['median_wall_seconds'])} | "
                       f"{fmt(sample['median_peak_rss_gib'])} | {fmt(sample['max_peak_rss_gib'])} | "
                       f"{len(sample['outliers'])} |")
        share = group["median_wall_delta_percent"]
        percent = "" if share is None else f" ({fmt(share, '+.2f')}%)"
        yield (f"| Δ | — | {fmt(group['median_wall_delta_seconds'], '+.2f')}{percent} | — | "
               f"{fmt(group['max_rss_delta_gib'], '+.2f')} | — |")
        if group["targets"]:
            yield ""
            yield "| Target | Baseline median (s) | Candidate median (s) | Baseline max (GiB) | Candidate max (GiB) | RSS Δ (GiB) |"
            yield "| --- | ---: | ---: | ---: | ---: | ---: |"
            for row in group["targets"]:
                label = cell(target_label(row["target"]))
                before, after = row["baseline"] or {}, row["candidate"] or {}
                yield (f"| {label} | {fmt(before.get('median_wall_seconds'))} | {fmt(after.get('median_wall_seconds'))} | "
                       f"{fmt(before.get('max_peak_rss_gib'))} | {fmt(after.get('max_peak_rss_gib'))} | "
                       f"{fmt(row['max_rss_delta_gib'], '+.2f')} |")


def write_output(path, content):
    if path is None:
        print(content, end="")
    else:
        path.write_text(content, encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    parse = commands.add_parser("parse", help="normalize a CI archive, GNU or BSD time log to JSON")
    parse.add_argument("time_log", type=Path)
    parse.add_argument("--commit", required=True)
    parse.add_argument("--os", dest="host_os", choices=("linux", "darwin"), required=True)
    parse.add_argument("--arch", dest="host_arch", required=True)
    parse.add_argument("--runner", default="", help="runner class, when comparing different classes on one platform")
    parse.add_argument("--profile", required=True)
    parse.add_argument("--target", required=True, help="benchmark target or command label")
    parse.add_argument("--population", choices=("cold", "dep-warm", "incremental"), required=True)
    parse.add_argument("--invocations", type=Path, help="optional ci-archive-measure.py rustc JSONL for this run")
    parse.add_argument("--cargo-timings", type=Path, help="optional cargo-timing.html for this run")
    parse.add_argument("--physical-ram-gib", type=nonnegative)
    parse.add_argument("--job-peak-rss-gib", type=nonnegative, help="independent whole-job peak, in GiB")
    parse.add_argument("--json-out", type=Path, help="defaults to stdout")
    compare = commands.add_parser("compare", help="compare baseline and candidate run sets")
    compare.add_argument("--baseline", type=Path, nargs="+", required=True)
    compare.add_argument("--candidate", type=Path, nargs="+", required=True)
    compare.add_argument("--max-rss-gib", type=nonnegative, default=8.0, help="largest candidate RSS limit (default: 8)")
    compare.add_argument("--fail-on-regression", action="store_true")
    compare.add_argument("--json-out", type=Path, required=True)
    compare.add_argument("--markdown-out", type=Path, help="defaults to stdout")
    args = parser.parse_args()
    try:
        if args.command == "parse":
            write_output(args.json_out, json.dumps(parse_run(args), indent=2, allow_nan=False) + "\n")
            return 0

        if args.markdown_out is not None and args.markdown_out.resolve() == args.json_out.resolve():
            raise ValueError("JSON and Markdown need separate output paths")
        baseline_commit, baseline = load_runs(args.baseline)
        candidate_commit, candidate = load_runs(args.candidate)
        groups = [compare_group(dict(zip(SCOPE, key)), baseline.get(key, []), candidate.get(key, []), args.max_rss_gib)
                  for key in sorted(baseline.keys() | candidate.keys())]
        report = {"baseline_commit": baseline_commit, "candidate_commit": candidate_commit,
                  "max_rss_gib": args.max_rss_gib, "cold_wall_limit_percent": COLD_WALL_LIMIT_PERCENT,
                  "min_headroom_percent": MIN_HEADROOM_PERCENT, "groups": groups}
        write_output(args.json_out, json.dumps(report, indent=2, allow_nan=False) + "\n")
        write_output(args.markdown_out, "\n".join(markdown(report)) + "\n")
        if not baseline.keys() & candidate.keys():
            parser.error("baseline and candidate have no matching benchmark populations")
        return int(args.fail_on_regression and any(row["cold_wall_regression"] or row["rss_limit_exceeded"]
                                                   for row in groups))
    except (KeyError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
