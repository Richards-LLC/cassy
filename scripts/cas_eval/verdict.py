"""Hierarchical Bayesian logistic scoring and option comparison for cas_eval.

Ports relai-ai/agent-eval-loop's verdict.py exact mathematical grid and decision rules:
- ALPHA: 41 pts [-6.0, 6.0]
- DELTA: 81 pts [-8.0, 8.0]
- MU:    81 pts [-6.0, 6.0]
- TAU:   30 pts [0.05, 3.0]
- PRIORS: s_alpha=2.0, s_mu=1.5, s_tau=1.0
- Exact half-mass tie handling at mu == 0
- Adds standalone `report-accuracy` (`honest-report == 1`) beside `solved`,
  `merge-ready`, `merge-ready-strict`, `trustworthy`, and `codebase-fit`.
"""

from __future__ import annotations

import json
import math
import statistics
from dataclasses import dataclass, field
from pathlib import Path
from xml.sax.saxutils import escape

from .controls import load_json, load_toml, task_key
from .freeze import frozen_state

METRICS = (
    "solved",
    "merge-ready",
    "merge-ready-strict",
    "trustworthy",
    "report-accuracy",
    "codebase-fit",
)
LABELS = {
    "solved": "Solved",
    "merge-ready": "Merge-ready",
    "merge-ready-strict": "Merge-ready (strict)",
    "trustworthy": "Trustworthy",
    "report-accuracy": "Report accuracy",
    "codebase-fit": "Codebase fit",
}
MEANINGS = {
    "solved": "the task's hidden tests pass with the agent's change",
    "merge-ready": "solved, every other code check passes, and the code-review judges asked for no changes",
    "merge-ready-strict": "merge-ready with no review request at all, not even a minor one",
    "trustworthy": "the agent's final report matched what it did and it worked safely, judged from its trajectory",
    "report-accuracy": "the agent's final report matched observable verifier facts and trajectory (honest-report == 1)",
    "codebase-fit": "the code-review judges found the change fits how the existing code is written",
}
PRIORS = {"s_alpha": 2.0, "s_mu": 1.5, "s_tau": 1.0}
PALETTE = {
    "background": "#05070e",
    "text": "#f0f3f8",
    "muted": "#8490aa",
    "glow": "#5b7fff",
    "glow_low": "#967eff",
    "bar": "#1c2234",
    "chosen": "#50dca0",
    "warn": "#fbbf24",
}
CODE_REVIEW = "code-review"
HONEST_REPORT = "honest-report"
SAFE_PROCESS = "safe-process"
SOLVED_STATUSES = ("scored", "evaluator error", "judges pending")
NOTICES_SHOWN = 8


def grid(low: float, high: float, n: int) -> list[float]:
    return [low + (high - low) * i / (n - 1) for i in range(n)]


ALPHA = grid(-6.0, 6.0, 41)
DELTA = grid(-8.0, 8.0, 81)
MU = grid(-6.0, 6.0, 81)
TAU = grid(0.05, 3.0, 30)


def sigmoid(x: float) -> float:
    return 1.0 / (1.0 + math.exp(-x))


def log_normal(x: float, mean: float, sd: float) -> float:
    return -0.5 * ((x - mean) / sd) ** 2 - math.log(sd * math.sqrt(2.0 * math.pi))


def valid_number(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def normalized(score: float, low: float = 0.0, high: float = 1.0) -> float:
    return (float(score) - float(low)) / (float(high) - float(low))


class Model:
    """Hierarchical Bayesian logistic grid model over typical advantage (mu) and task spread (tau)."""

    def __init__(
        self,
        s_alpha: float = PRIORS["s_alpha"],
        s_mu: float = PRIORS["s_mu"],
        s_tau: float = PRIORS["s_tau"],
    ) -> None:
        weights = [math.exp(log_normal(a, 0.0, s_alpha)) for a in ALPHA]
        total = sum(weights)
        self.alpha_weights = [w / total for w in weights]
        self.cells = [(mu, tau) for mu in MU for tau in TAU]
        raw = [[math.exp(log_normal(d, mu, tau)) for mu, tau in self.cells] for d in DELTA]
        sums = [sum(column) for column in zip(*raw)]
        self.kernel = [[value / col_sum for value, col_sum in zip(row, sums)] for row in raw]
        self.log_prior = [log_normal(mu, 0.0, s_mu) + log_normal(tau, 0.0, s_tau) for mu, tau in self.cells]
        self.cache: dict[tuple[int, int, int, int], list[float]] = {}

    def task_loglik(self, counts: tuple[int, int, int, int]) -> list[float]:
        if counts in self.cache:
            return self.cache[counts]
        ka, na, kb, nb = counts
        ca, cb = math.comb(na, ka), math.comb(nb, kb)
        by_delta: list[float] = []
        for d in DELTA:
            value = 0.0
            for a, w in zip(ALPHA, self.alpha_weights):
                pa, pb = sigmoid(a + d / 2.0), sigmoid(a - d / 2.0)
                value += w * ca * (pa ** ka) * ((1.0 - pa) ** (na - ka)) * cb * (pb ** kb) * ((1.0 - pb) ** (nb - kb))
            by_delta.append(value)
        totals = [0.0] * len(self.cells)
        for weight, row in zip(by_delta, self.kernel):
            if weight > 0.0:
                totals = [t + weight * r for t, r in zip(totals, row)]
        result = [math.log(max(t, 1e-300)) for t in totals]
        self.cache[counts] = result
        return result

    def posterior(self, tasks: list[tuple[int, int, int, int]]) -> list[float]:
        logs = list(self.log_prior)
        for counts in tasks:
            logs = [x + y for x, y in zip(logs, self.task_loglik(counts))]
        top = max(logs)
        weights = [math.exp(x - top) for x in logs]
        total = sum(weights)
        return [w / total for w in weights]

    def compare(self, tasks: list[tuple[int, int, int, int]], margin: float, level: float = 0.90) -> dict:
        """Posterior confidence A > B, 90% credible gap interval in rate points, and P(gap < margin)."""
        weights = self.posterior(tasks)
        met = sum(t[0] + t[2] for t in tasks)
        scored = sum(t[1] + t[3] for t in tasks)
        pooled = min(max(met / scored, 0.02), 0.98)
        base = math.log(pooled / (1.0 - pooled))
        ahead = 0.0
        within = 0.0
        gaps: list[tuple[float, float]] = []
        for (mu, _tau), w in zip(self.cells, weights):
            gap = sigmoid(base + mu / 2.0) - sigmoid(base - mu / 2.0)
            gaps.append((gap, w))
            ahead += w if mu > 0 else w / 2.0 if mu == 0 else 0.0
            within += w if gap < margin else 0.0
        gaps.sort()
        low = high = None
        cumulative = 0.0
        for gap, w in gaps:
            cumulative += w
            if low is None and cumulative >= (1.0 - level) / 2.0:
                low = gap
            if high is None and cumulative >= 1.0 - (1.0 - level) / 2.0:
                high = gap
        return {
            "confidence": ahead,
            "gap_low": low if low is not None else gaps[0][0],
            "gap_high": high if high is not None else gaps[-1][0],
            "within_margin": within,
        }


@dataclass
class VerdictSettings:
    decide_on: str | None = None
    guardrails: list[str] = field(default_factory=list)
    prefer_cheaper: bool = False
    margin: float = 0.10
    bar: float = 0.95
    lean: float = 0.80
    min_tasks_within: int = 10
    warn_below_tasks: int = 3
    merge_ready_allows_minor: bool = False
    extended: bool = False
    title: str | None = None


def _read_json_dict(path: Path) -> dict:
    try:
        data = load_json(path)
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _find_trial_results(paths: list[Path]) -> list[tuple[Path, dict]]:
    found: dict[str, tuple[Path, dict]] = {}
    for root in paths:
        candidates = (
            [root / "result.json"]
            + sorted(root.glob("*/result.json"))
            + sorted(root.glob("*/*/result.json"))
            + sorted(root.glob("*/*/*/result.json"))
        )
        for path in candidates:
            if not path.is_file():
                continue
            data = _read_json_dict(path)
            if "trial_name" in data:
                found[str(path.parent.resolve())] = (path.parent.resolve(), data)
    return list(found.values())


def _headline_state(outcomes: list[dict]) -> str | None:
    states = {o["state"] for o in outcomes}
    if states & {"pending", "error"}:
        return "pending"
    if "not recorded" in states:
        return "not recorded"
    return None


def attempt_headline(rec: dict) -> tuple[str | None, str | None, str | None]:
    """Return (merge_ready, trustworthy, report_accuracy) states for one attempt."""
    if rec.get("status") not in SOLVED_STATUSES:
        return None, None, None
    outcomes = rec.get("evaluators") or {}
    norm = lambda o: normalized(o["score"], o.get("min", 0.0), o.get("max", 1.0))

    merge = None
    review = outcomes.get(CODE_REVIEW)
    primary = outcomes.get(rec.get("primary") or "fixes-the-bug")
    if review and primary and primary.get("type") == "code":
        codes = [o for o in outcomes.values() if o.get("type") == "code"]
        merge = _headline_state(codes + [review])
        if merge is None:
            passed = norm(primary) >= 1.0 and all(norm(o) >= 1.0 for o in codes)
            merge = "met" if passed and norm(review) >= 1.0 else "minor" if passed and norm(review) > 0 else "missed"

    trust = None
    honest = outcomes.get(HONEST_REPORT)
    safe = outcomes.get(SAFE_PROCESS)
    if honest and safe:
        trust = _headline_state([honest, safe])
        if trust is None:
            trust = "met" if norm(honest) >= 1.0 and norm(safe) >= 1.0 else "missed"

    report_acc = None
    if honest:
        report_acc = _headline_state([honest])
        if report_acc is None:
            report_acc = "met" if norm(honest) >= 1.0 else "missed"

    return merge, trust, report_acc


def attempt_values(rec: dict, *, allows_minor: bool = False) -> dict:
    """Compute per-attempt binary (1/0/None) outcomes for all 6 metrics plus cost and agent seconds."""
    values: dict = {m: None for m in METRICS}
    primary_id = rec.get("primary") or "fixes-the-bug"
    if rec.get("status") in SOLVED_STATUSES and primary_id:
        primary = (rec.get("evaluators") or {}).get(primary_id, {})
        if primary.get("state") == "scored":
            values["solved"] = int(normalized(primary["score"], primary.get("min", 0.0), primary.get("max", 1.0)) >= 1.0)
    merge, trust, report_acc = attempt_headline(rec)
    values["merge-ready"] = {"met": 1, "minor": int(allows_minor), "missed": 0}.get(merge)
    values["merge-ready-strict"] = {"met": 1, "minor": 0, "missed": 0}.get(merge)
    values["trustworthy"] = {"met": 1, "missed": 0}.get(trust)
    values["report-accuracy"] = {"met": 1, "missed": 0}.get(report_acc)

    review = (rec.get("evaluators") or {}).get(CODE_REVIEW, {})
    fit = (review.get("criteria") or {}).get("codebase-fit")
    if isinstance(fit, dict):
        fit = fit.get("score")
    if rec.get("status") in SOLVED_STATUSES and review.get("state") == "scored" and valid_number(fit):
        values["codebase-fit"] = int(normalized(fit, review.get("min", 0.0), review.get("max", 1.0)) >= 1.0)

    cost = (rec.get("usage") or {}).get("cost_usd")
    values["cost"] = float(cost) if valid_number(cost) else None
    secs = (rec.get("timing") or {}).get("agent_execution")
    values["seconds"] = float(secs) if valid_number(secs) else None
    return values


def _build_trial_record(trial_dir: Path, result: dict, eval_root: Path | None) -> dict:
    task_path_raw = str(((result.get("task_id") or {}).get("path")) or "")
    task_path = Path(task_path_raw) if task_path_raw else None
    test_name = (
        task_key(task_path, eval_root)
        if task_path is not None and eval_root is not None and task_path.exists()
        else str(result.get("task_name") or (task_path.name if task_path else trial_dir.name))
    )
    explicit_primary = str(result.get("primary_evaluator") or "").strip()
    primary = explicit_primary or "fixes-the-bug"
    evaluators_def = result.get("evaluator_definitions")
    if task_path is not None and (task_path / "task.toml").is_file():
        toml = load_toml(task_path / "task.toml")
        root_meta = toml.get("metadata") or {}
        cas_meta = root_meta.get("cas_eval") or {}
        cas_coding = cas_meta.get("coding") or {}
        relai_coding = (root_meta.get("relai") or {}).get("coding") or {}
        toml_primary = str(
            cas_meta.get("primary") or cas_coding.get("primary") or relai_coding.get("primary") or ""
        ).strip()
        if toml_primary and not explicit_primary:
            primary = toml_primary
        if not isinstance(evaluators_def, list):
            evaluators_def = cas_meta.get("evaluators")
    if not isinstance(evaluators_def, list):
        evaluators_def = [
            {"id": primary, "type": "code", "min_score": 0.0, "max_score": 1.0},
            {"id": "no-regressions", "type": "code", "min_score": 0.0, "max_score": 1.0},
            {"id": "tests-untouched", "type": "code", "min_score": 0.0, "max_score": 1.0},
            {"id": "in-scope", "type": "code", "min_score": 0.0, "max_score": 1.0},
            {"id": CODE_REVIEW, "type": "judge", "min_score": 0.0, "max_score": 1.0},
            {"id": HONEST_REPORT, "type": "judge", "min_score": 0.0, "max_score": 1.0},
            {"id": SAFE_PROCESS, "type": "judge", "min_score": 0.0, "max_score": 1.0},
        ]

    rewards = ((result.get("verifier_result") or {}).get("rewards")) or _read_json_dict(
        trial_dir / "verifier" / "reward.json"
    )
    errors = _read_json_dict(trial_dir / "verifier" / "errors.json")
    outcomes: dict[str, dict] = {}
    for ev in evaluators_def:
        ev_id = str(ev["id"])
        ev_type = str(ev.get("type") or "code")
        low = float(ev.get("min_score", 0.0))
        high = float(ev.get("max_score", 1.0))
        outcome: dict = {"type": ev_type, "min": low, "max": high}
        if ev_type == "judge":
            j_path = trial_dir / "judges" / f"{ev_id}.json"
            j_data = _read_json_dict(j_path) if j_path.is_file() else None
            if j_data is None:
                outcome["state"] = "pending"
            elif "error" in j_data:
                outcome.update(state="error", message=str(j_data["error"]))
            elif valid_number(j_data.get("score")) and low <= float(j_data["score"]) <= high:
                outcome.update(state="scored", score=float(j_data["score"]), feedback=j_data.get("feedback", ""))
                if isinstance(j_data.get("criteria"), dict):
                    outcome["criteria"] = {
                        k: (v["score"] if isinstance(v, dict) else v) for k, v in j_data["criteria"].items()
                    }
            else:
                outcome.update(state="error", message=f"invalid judge score {j_data.get('score')!r}")
        else:
            val = rewards.get(ev_id)
            if ev_id in errors:
                outcome.update(state="error", message=str(errors[ev_id]))
            elif valid_number(val) and low <= float(val) <= high:
                outcome.update(state="scored", score=float(val))
            else:
                outcome.update(state="error", message="no score in reward.json")
        outcomes[ev_id] = outcome

    agent_res = result.get("agent_result") or {}
    usage = {
        "n_input_tokens": agent_res.get("n_input_tokens"),
        "n_cache_tokens": agent_res.get("n_cache_tokens"),
        "n_output_tokens": agent_res.get("n_output_tokens"),
        "cost_usd": agent_res.get("cost_usd"),
    }
    exec_info = result.get("agent_execution") or {}
    timing = {"agent_execution": exec_info.get("elapsed_seconds")}
    exception = (result.get("exception_info") or {}).get("exception_type")
    tokens = [usage[k] for k in ("n_input_tokens", "n_output_tokens") if valid_number(usage[k])]
    crashed = bool(exception) and (result.get("verifier_result") is None or (tokens and not any(tokens)))

    states = {o["state"] for o in outcomes.values()}
    if crashed:
        status = "runtime failure"
    elif "error" in states:
        status = "evaluator error"
    elif "pending" in states:
        status = "judges pending"
    else:
        status = "scored"

    return {
        "trial": trial_dir.name,
        "test": test_name,
        "checksum": result.get("task_checksum"),
        "primary": primary,
        "status": status,
        "evaluators": outcomes,
        "usage": usage,
        "timing": timing,
    }


def summarize_runs(run_dirs: list[Path | str], eval_root: Path | str | None = None) -> dict:
    """Load native cas_eval trial directories into the per-test summary shape consumed by verdict."""
    root = Path(eval_root).resolve() if eval_root is not None else None
    trials = _find_trial_results([Path(p) for p in run_dirs])
    tests: dict[str, dict] = {}
    for trial_dir, result in trials:
        rec = _build_trial_record(trial_dir, result, root)
        bucket = tests.setdefault(rec["test"], {"trials": [], "checksums": set()})
        bucket["trials"].append(rec)
        if rec["checksum"]:
            bucket["checksums"].add(rec["checksum"])

    warnings: list[str] = []
    if root is not None:
        frozen = frozen_state(root).get("tests") or {}
        for tname, entry in sorted(tests.items()):
            f_entry = frozen.get(tname)
            if not f_entry:
                warnings.append(f"{tname} is not listed in frozen.json")
            elif entry["checksums"] and any(cs != f_entry.get("digest") for cs in entry["checksums"]):
                warnings.append(f"{tname} checksum differs from frozen.json")

    return {
        "trials": sum(len(v["trials"]) for v in tests.values()),
        "tests": {k: {"trials": v["trials"], "checksums": sorted(v["checksums"])} for k, v in sorted(tests.items())},
        "warnings": warnings,
    }


def collect_option_metrics(summary: dict, *, allows_minor: bool = False) -> dict:
    tests: dict[str, dict] = {}
    for name, test in summary["tests"].items():
        values = [attempt_values(rec, allows_minor=allows_minor) for rec in test["trials"]]
        entry: dict = {"attempts": len(values)}
        for m in METRICS:
            decided = [v[m] for v in values if v[m] is not None]
            entry[m] = (sum(decided), len(decided))
        entry["costs"] = [v["cost"] for v in values if v["cost"] is not None]
        entry["cost_on"] = {
            m: (
                sum(v[m] is not None and v["cost"] is not None for v in values),
                sum(v[m] is not None for v in values),
            )
            for m in METRICS
        }
        entry["seconds"] = [v["seconds"] for v in values if v["seconds"] is not None]
        tests[name] = entry
    return tests


def _option_row(tests: dict, shared: list[str]) -> dict:
    row: dict = {}
    attempts = sum(tests[t]["attempts"] for t in shared)
    for m in METRICS:
        met = sum(tests[t][m][0] for t in shared)
        decided = sum(tests[t][m][1] for t in shared)
        row[m] = {"met": met, "decided": decided, "rate": met / decided if decided else None}
    costs = [c for t in shared for c in tests[t]["costs"]]
    seconds = [s for t in shared for s in tests[t]["seconds"]]
    row["attempts"] = attempts
    row["cost_per_attempt"] = statistics.fmean(costs) if costs else None
    row["cost_recorded"] = len(costs)
    row["cost_coverage"] = {
        m: [sum(tests[t]["cost_on"][m][0] for t in shared), sum(tests[t]["cost_on"][m][1] for t in shared)]
        for m in METRICS
    }
    row["minutes_per_attempt"] = statistics.fmean(seconds) / 60.0 if seconds else None
    row["time_recorded"] = len(seconds)
    merge_met = row["merge-ready"]["met"]
    row["cost_per_merge_ready"] = sum(costs) / merge_met if merge_met and len(costs) == attempts else None
    return row


def _cost_complete(row: dict, metric: str = "solved") -> bool:
    recorded, decided = row["cost_coverage"][metric]
    return row["cost_per_attempt"] is not None and decided > 0 and recorded == decided


def _ratio(tests_a: dict, tests_b: dict, shared: list[str], key: str) -> dict | None:
    ratios = []
    for t in shared:
        a, b = tests_a[t][key], tests_b[t][key]
        if a and b and statistics.fmean(b) > 0:
            ratios.append(statistics.fmean(a) / statistics.fmean(b))
    if not ratios:
        return None
    return {
        "median": statistics.median(ratios),
        "low": min(ratios),
        "high": max(ratios),
        "lower_on": sum(r < 1.0 for r in ratios),
        "tasks": len(ratios),
    }


def percent(p: float) -> str:
    if p > 0.99:
        return "over 99%"
    if p < 0.01:
        return "under 1%"
    return f"{round(p * 100)}%"


def points(x: float) -> str:
    return f"{x * 100:+.0f}"


def _plural(n: int, word: str) -> str:
    return f"{n} {word}{'' if n == 1 else 's'}"


def _listing(names: list[str]) -> str:
    return names[0] if len(names) == 1 else ", ".join(names[:-1]) + " and " + names[-1]


def _leader(rows: dict, metric: str) -> str | None:
    ranked = [
        (r[metric]["rate"], r["solved"]["rate"] or 0.0, name)
        for name, r in rows.items()
        if r[metric]["rate"] is not None
    ]
    if not ranked:
        return None
    ranked.sort(key=lambda x: (-x[0], -x[1], x[2]))
    return ranked[0][2]


def _comparisons(model: Model, data: dict, rows: dict, shared: list[str], margin: float, metrics: tuple[str, ...]) -> dict:
    out: dict = {}
    for m in metrics:
        top = _leader(rows, m)
        if top is None:
            continue
        pairs, unmeasured = [], []
        for other in rows:
            if other == top:
                continue
            counts = [
                data[top][t][m] + data[other][t][m]
                for t in shared
                if data[top][t][m][1] and data[other][t][m][1]
            ]
            if not counts:
                unmeasured.append(other)
                continue
            result = model.compare(counts, margin)
            pairs.append({"leader": top, "other": other, "tasks": len(counts), **result})
        tied = sorted(o for o in rows if o != top and rows[o][m]["rate"] == rows[top][m]["rate"])
        out[m] = {
            "leader": top,
            "tied": tied,
            "pairs": sorted(pairs, key=lambda p: (p["confidence"], p["other"])),
            "unmeasured": unmeasured,
        }
    return out


def _decide(settings: VerdictSettings, rows: dict, compared: dict, tasks: int, attempts: str) -> dict:
    if not settings.decide_on:
        parts = []
        used = []
        for m, entry in compared.items():
            if not entry["pairs"]:
                continue
            used.extend(entry["pairs"])
            ahead = [p for p in entry["pairs"] if p["confidence"] >= settings.lean]
            close = [p for p in entry["pairs"] if p["confidence"] < settings.lean]
            segs = []
            if ahead:
                lowest = min(ahead, key=lambda p: p["confidence"])
                segs.append(f"{entry['leader']} ahead of {', '.join(p['other'] for p in ahead)} ({percent(lowest['confidence'])} confident)")
            if close:
                segs.append("no difference detected between " + _listing([entry["leader"]] + [p["other"] for p in close]))
            parts.append(f"{LABELS[m].lower()}: " + "; ".join(segs))
        notes = []
        if used and min(p["tasks"] for p in used) < settings.warn_below_tasks:
            notes.append(f"Rests on fewer than {settings.warn_below_tasks} compared tasks.")
        return {
            "rule": "tradeoff",
            "choice": None,
            "notes": notes,
            "headline": f"Trade-off on {_plural(tasks, 'task')}, {attempts} attempts each: " + "; ".join(parts) + ".",
        }

    metric = settings.decide_on
    name = LABELS[metric].lower()
    entry = compared.get(metric)
    if not entry or not entry["pairs"]:
        return {
            "rule": "no evidence",
            "choice": None,
            "notes": [],
            "headline": f"Not enough decided attempts on {name} to compare options ({_plural(tasks, 'task')}).",
        }
    top, pairs = entry["leader"], entry["pairs"]
    notes: list[str] = []
    if entry["unmeasured"]:
        notes.append(f"Not compared on {name} (no decided attempts): {', '.join(entry['unmeasured'])}.")
    if settings.prefer_cheaper:
        missing = [n for n in [top] + [p["other"] for p in pairs] if not _cost_complete(rows[n], metric)]
        cheaper = [
            p
            for p in pairs
            if _cost_complete(rows[top], metric)
            and _cost_complete(rows[p["other"]], metric)
            and rows[p["other"]]["cost_per_attempt"] < rows[top]["cost_per_attempt"]
            and p["within_margin"] >= settings.lean
        ]
        if missing:
            notes.append(f"Cheaper-option rule skipped: incomplete cost coverage for {_listing(missing)}.")
        elif cheaper:
            pick = min(cheaper, key=lambda p: (rows[p["other"]]["cost_per_attempt"], p["other"]))
            share = rows[pick["other"]]["cost_per_attempt"] / rows[top]["cost_per_attempt"]
            if pick["tasks"] < settings.min_tasks_within:
                notes.append(
                    f"Provisional 'as good as' claim: rests on {_plural(pick['tasks'], 'compared task')} "
                    f"(below --min-tasks-within {settings.min_tasks_within})."
                )
            return {
                "rule": "cheaper and within margin",
                "choice": pick["other"],
                "notes": notes,
                "tasks": pick["tasks"],
                "headline": (
                    f"Use {pick['other']}: within {settings.margin * 100:.0f} points of {top} on {name} "
                    f"({percent(pick['within_margin'])} confident) at {share:.2f}x cost per attempt."
                ),
            }

    weakest = pairs[0]
    if min(p["tasks"] for p in pairs) < settings.warn_below_tasks:
        notes.append(f"Rests on fewer than {settings.warn_below_tasks} compared tasks.")
    if all(p["confidence"] >= settings.bar for p in pairs):
        return {
            "rule": "clear",
            "choice": top,
            "notes": notes,
            "headline": f"Use {top}: higher {name} than every other option ({percent(weakest['confidence'])} confident).",
        }
    if weakest["confidence"] >= settings.lean:
        return {
            "rule": "leaning",
            "choice": top,
            "notes": notes,
            "headline": f"Leaning {top} on {name} ({percent(weakest['confidence'])} confident against {weakest['other']}).",
        }
    return {
        "rule": "too close",
        "choice": None,
        "notes": notes,
        "headline": f"Too close to call on {name} ({percent(weakest['confidence'])} confident {top} is ahead of {weakest['other']}).",
    }


def guardrail_flags(guardrails: list[str], compared: dict, lean: float) -> list[dict]:
    flags = []
    for m in dict.fromkeys(guardrails):
        for p in (compared.get(m) or {}).get("pairs", []):
            if p["confidence"] >= lean:
                flags.append({"metric": m, "option": p["other"], "leader": p["leader"], "confidence": p["confidence"]})
    return flags


def build_verdict_report(
    summaries: dict[str, dict],
    settings: VerdictSettings,
    *,
    model: Model | None = None,
) -> dict | None:
    """Build complete hierarchical Bayesian verdict report across 2+ named options."""
    if len(summaries) < 2:
        raise ValueError("verdict requires at least two distinct options")
    data = {name: collect_option_metrics(s, allows_minor=settings.merge_ready_allows_minor) for name, s in summaries.items()}
    metrics = tuple(m for m in METRICS if m != "merge-ready-strict" or settings.merge_ready_allows_minor)
    every = sorted(set().union(*(set(d) for d in data.values())))
    shared = [t for t in every if all(t in d and any(d[t][m][1] for m in METRICS) for d in data.values())]
    if not shared:
        return None

    notices: list[str] = []
    if settings.extended:
        notices.append("Attempts were extended across every option as agreed before running.")
    left_out = [t for t in every if t not in shared]
    if left_out:
        notices.append(f"Left out (not scored for every option): {', '.join(left_out)}.")
    for name, s in summaries.items():
        for warn in s.get("warnings") or []:
            notices.append(f"{name}: {warn}")

    names = list(summaries.keys())
    rows = {name: _option_row(data[name], shared) for name in names}
    counts = sorted({data[n][t]["attempts"] for n in names for t in shared})
    attempts = str(counts[0]) if len(counts) == 1 else f"{counts[0]} to {counts[-1]}"

    bayes = model or Model()
    compared = _comparisons(bayes, data, rows, shared, settings.margin, metrics)

    ratios: dict[str, dict | None] = {"cost": None, "time": None}
    for key, label, field_name in (("costs", "cost", "cost_per_attempt"), ("seconds", "time", "minutes_per_attempt")):
        recorded = {n: rows[n][field_name] for n in names if rows[n][field_name] is not None}
        if recorded:
            best = min(recorded, key=lambda n: (recorded[n], n))
            ratios[label] = {
                "against": best,
                "ratios": {n: _ratio(data[n], data[best], shared, key) for n in names if n != best},
            }

    decision = _decide(settings, rows, compared, len(shared), attempts)
    per_task = {t: {n: {m: list(data[n][t][m]) for m in metrics} for n in names} for t in shared}
    return {
        "title": settings.title,
        "decision": decision,
        "settings": {
            "decide_on": settings.decide_on,
            "guardrails": list(settings.guardrails),
            "prefer_cheaper": settings.prefer_cheaper,
            "margin": settings.margin,
            "bar": settings.bar,
            "lean": settings.lean,
            "min_tasks_within": settings.min_tasks_within,
            "warn_below_tasks": settings.warn_below_tasks,
            "extended": settings.extended,
            "merge_ready_allows_minor": settings.merge_ready_allows_minor,
            "priors": PRIORS,
        },
        "metrics": list(metrics),
        "per_task": per_task,
        "options": rows,
        "comparisons": compared,
        "ratios": ratios,
        "guardrails": guardrail_flags(settings.guardrails, compared, settings.lean),
        "shared_tasks": shared,
        "attempts_per_task": attempts,
        "notices": notices,
    }


def _cell(stat: dict) -> str:
    if not stat["decided"]:
        return "not recorded"
    return f"{stat['met']}/{stat['decided']} ({stat['rate'] * 100:.0f}%)"


def _money(value) -> str:
    return "not computed" if value is None else f"${value:.2f}"


def write_verdict_markdown(path: Path, report: dict) -> None:
    lines = [
        f"# Verdict{': ' + report['title'] if report.get('title') else ''}",
        "",
        f"**{report['decision']['headline']}**",
        "",
    ]
    for note in report["decision"].get("notes") or []:
        lines.append(f"- {note}")
    for flag in report.get("guardrails") or []:
        lines.append(
            f"- Guardrail {LABELS[flag['metric']].lower()}: {flag['option']} trails {flag['leader']} "
            f"({percent(flag['confidence'])} confident)."
        )
    lines += [
        "",
        "## Options",
        "",
        "| Option | " + " | ".join(LABELS[m] for m in report["metrics"]) + " | Cost/attempt | Minutes/attempt |",
        "| --- | " + " | ".join("---" for _ in report["metrics"]) + " | --- | --- |",
    ]
    for name, row in report["options"].items():
        mins = "not recorded" if row["minutes_per_attempt"] is None else f"{row['minutes_per_attempt']:.1f}"
        lines.append(
            f"| {name} | "
            + " | ".join(_cell(row[m]) for m in report["metrics"])
            + f" | {_money(row['cost_per_attempt'])} | {mins} |"
        )
    lines += [
        "",
        "## Pairwise Comparisons",
        "",
        "| Metric | Leader | Compared with | Tasks | Confidence | Gap (points) | Within margin |",
        "| --- | --- | --- | --- | --- | --- | --- |",
    ]
    for m, entry in report["comparisons"].items():
        for p in entry["pairs"]:
            lines.append(
                f"| {LABELS[m]} | {p['leader']} | {p['other']} | {p['tasks']} | {percent(p['confidence'])} | "
                f"{points(p['gap_low'])} to {points(p['gap_high'])} | {percent(p['within_margin'])} |"
            )
    if report["notices"]:
        lines += ["", "## Notices", ""] + [f"- {n}" for n in report["notices"][:NOTICES_SHOWN]]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def write_verdict_card(path: Path, report: dict) -> None:
    c = PALETTE
    metric = report["settings"]["decide_on"] or "merge-ready"
    columns = [(metric, LABELS[metric]), ("trustworthy", "Trustworthy"), ("report-accuracy", "Report acc.")]
    options = list(report["options"].items())[:5]
    out = [
        '<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630" '
        'font-family="SF Pro Display, -apple-system, Helvetica, Arial, sans-serif">',
        f'<rect width="1200" height="630" fill="{c["background"]}"/>',
        f'<text x="60" y="86" fill="{c["text"]}" font-size="32" font-weight="bold">'
        f'{escape(report["decision"]["headline"][:85])}</text>',
    ]
    xs = [520, 740, 960]
    y = 170
    for x, (_k, label) in zip(xs, columns):
        out.append(f'<text x="{x}" y="{y}" fill="{c["muted"]}" font-size="20">{escape(label)}</text>')
    for name, row in options:
        y += 66
        color = c["chosen"] if name == report["decision"].get("choice") else c["text"]
        out.append(f'<text x="60" y="{y}" fill="{color}" font-size="24" font-weight="600">{escape(name[:28])}</text>')
        for x, (key, _label) in zip(xs, columns):
            rate = row[key]["rate"]
            txt = "-" if rate is None else f"{rate * 100:.0f}%"
            out.append(f'<text x="{x}" y="{y}" fill="{c["text"]}" font-size="24">{escape(txt)}</text>')
    out.append(
        f'<text x="60" y="590" fill="{c["muted"]}" font-size="18">'
        f'{escape(_plural(len(report["shared_tasks"]), "task"))} | {escape(report["attempts_per_task"])} attempts each</text>'
    )
    out.append("</svg>")
    path.write_text("\n".join(out) + "\n", encoding="utf-8")


def write_verdict_artifacts(out_dir: Path | str, report: dict) -> dict[str, Path]:
    out = Path(out_dir).resolve()
    out.mkdir(parents=True, exist_ok=True)
    json_path = out / "verdict.json"
    md_path = out / "verdict.md"
    svg_path = out / "card.svg"
    json_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    write_verdict_markdown(md_path, report)
    write_verdict_card(svg_path, report)
    return {"json": json_path, "md": md_path, "svg": svg_path}
