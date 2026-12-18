"""Offline Harness² Propose-Probe-Compose harness evolution on frozen PR-replay suites.

Implements Harness² (arXiv:2610.14224) item 4 with Cassy's safety rails:
- Strictly OFFLINE on frozen PR-replay tasks verified against `eval/frozen.json`;
  refuses online execution on live tickets or unverified/unfrozen task packs.
- Uses tamper-proof `cas_eval` verification + hierarchical Bayesian `verdict.py`
  as ground truth (plus optional blind `POOL_MIXED_SELECT` tie-breaking).
- Proposes two contrastive candidates per step (`invariant` and `domain_specific`),
  probes both on the matched frozen task slice, and selectively composes a successor
  harness or emits `KEEP_BASE` no-op when evidence does not justify a change.
- Optionally imports Wave A3's `scripts/cas_eval/experience.py` when present, with
  a clean built-in fallback validator for `cue / lesson / evidence` + `KEEP_BASE`.
"""

from __future__ import annotations

import importlib
import json
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable

from .freeze import FreezeError, verify_frozen_tasks
from .judges import EVIDENCE_BOUNDARY, JudgeSpec, new_evidence_nonce, run_blind_pool_selection, wrap_evidence_data
from .verdict import Model, VerdictSettings, build_verdict_report

KEEP_BASE = "KEEP_BASE"
CANDIDATE_KINDS = ("invariant", "domain_specific")
DEFAULT_ALWAYS_ON_MAX_BYTES = 16_384
DEFAULT_MAX_EXPERIENCE_CHARS = 600


class OfflineEvolutionError(RuntimeError):
    """Raised when offline-only, frozen-suite, surface-budget, or schema invariants fail."""


@dataclass
class HarnessCandidate:
    """One proposed harness overlay (invariant, domain_specific, or composed)."""

    name: str
    kind: str
    files: dict[str, str]
    experience_entries: list[dict | str] = field(default_factory=list)
    rationale: str = ""
    always_on_paths: tuple[str, ...] = ("AGENTS.md", "CLAUDE.md")

    def always_on_bytes(self) -> int:
        total = 0
        for path, content in self.files.items():
            if path in self.always_on_paths or Path(path).name in self.always_on_paths:
                total += len(content.encode("utf-8"))
        return total


def _load_external_experience_module():
    try:
        return importlib.import_module("scripts.cas_eval.experience")
    except ImportError:
        try:
            return importlib.import_module(".experience", package=__package__)
        except ImportError:
            return None


def validate_experience_entry(entry: dict | str) -> list[str]:
    """Validate structured `cue / lesson / evidence` experience entry or `KEEP_BASE` no-op."""
    ext = _load_external_experience_module()
    if ext is not None and hasattr(ext, "validate_experience_entry"):
        result = ext.validate_experience_entry(entry)
        if isinstance(result, list):
            return result
        if isinstance(result, tuple) and len(result) == 2:
            ok, errs = result
            return [] if ok else list(errs)

    if isinstance(entry, str):
        if entry.strip() == KEEP_BASE:
            return []
        return [f"string experience entry must be {KEEP_BASE!r}, got unstructured text"]

    if not isinstance(entry, dict):
        return ["experience entry must be a dict or 'KEEP_BASE'"]

    if entry.get("decision") == KEEP_BASE or entry.get("action") == KEEP_BASE:
        return []

    errors: list[str] = []
    for required in ("cue", "lesson", "evidence"):
        val = entry.get(required)
        if not isinstance(val, str) or not val.strip():
            errors.append(f"experience entry missing non-empty {required!r}")
        elif len(val.strip()) > DEFAULT_MAX_EXPERIENCE_CHARS:
            errors.append(f"experience entry {required!r} exceeds {DEFAULT_MAX_EXPERIENCE_CHARS} chars (wall of text)")
    return errors


def assert_offline_frozen_mode(
    task_dirs: list[Path | str],
    eval_root: Path | str,
    out_dir: Path | str,
    *,
    online: bool = False,
    live_ticket_id: str | None = None,
) -> dict[str, str]:
    """Enforce strictly offline execution on frozen PR-replay tasks only."""
    if online or live_ticket_id:
        raise OfflineEvolutionError(
            "Harness² Propose-Probe-Compose is strictly offline on frozen PR-replay tasks; "
            "online execution on live tickets is forbidden."
        )
    out_resolved = Path(out_dir).resolve()
    if ".cas" in out_resolved.parts and "worktrees" not in out_resolved.parts:
        raise OfflineEvolutionError(f"refusing to write evolution state inside live .cas directory: {out_resolved}")
    if not task_dirs:
        raise OfflineEvolutionError("offline evolution requires at least one frozen task directory")
    try:
        return verify_frozen_tasks(task_dirs, eval_root)
    except FreezeError as exc:
        raise OfflineEvolutionError(f"frozen suite verification failed: {exc}") from exc


def validate_candidate_surface(
    candidate: HarnessCandidate,
    *,
    always_on_max: int = DEFAULT_ALWAYS_ON_MAX_BYTES,
) -> None:
    if candidate.kind not in (*CANDIDATE_KINDS, "composed", "base"):
        raise OfflineEvolutionError(f"invalid candidate kind {candidate.kind!r}")
    byte_count = candidate.always_on_bytes()
    if byte_count > always_on_max:
        raise OfflineEvolutionError(
            f"candidate {candidate.name!r} always-on bytes ({byte_count}) exceed cap ({always_on_max})"
        )
    for entry in candidate.experience_entries:
        errs = validate_experience_entry(entry)
        if errs:
            raise OfflineEvolutionError(f"candidate {candidate.name!r} invalid experience entry: {'; '.join(errs)}")


def build_proposer_prompt(
    *,
    kind: str,
    base_files: dict[str, str],
    reference_summary: dict,
    history: list[dict],
) -> str:
    """Build injection-firewalled Harness² proposer prompt with nonce-wrapped evidence blocks."""
    focus = (
        "Target cross-domain agentic deficiencies (verification discipline, planning, context budget, tool usage)."
        if kind == "invariant"
        else "Target repository-specific procedures, constraints, and deterministic checks for this codebase."
    )
    nonce = new_evidence_nonce()
    return (
        f"You are proposing a single {kind} harness candidate in an OFFLINE Propose-Probe-Compose step.\n"
        f"{focus}\n"
        f"If reference evidence shows no recurring actionable deficiency, emit {KEEP_BASE}.\n"
        f"Every learned experience entry must use structured {{cue, lesson, evidence}} fields.\n\n"
        f"{EVIDENCE_BOUNDARY}\n\n"
        f"# CURRENT HARNESS FILES (DATA)\n"
        f"{wrap_evidence_data('harness_files', json.dumps(base_files, indent=2, sort_keys=True), nonce)}\n\n"
        f"# REFERENCE SUMMARY (DATA)\n"
        f"{wrap_evidence_data('reference_summary', json.dumps(reference_summary, indent=2, sort_keys=True), nonce)}\n\n"
        f"# PRIOR EVOLUTION HISTORY (DATA)\n"
        f"{wrap_evidence_data('evolution_history', json.dumps(history[-5:], indent=2, sort_keys=True), nonce)}\n"
    )


def _metric_rates(summary: dict) -> dict[str, float]:
    totals = {k: [0, 0] for k in ("solved", "merge-ready", "trustworthy", "report-accuracy", "no-regressions")}
    costs: list[float] = []
    for entry in (summary.get("tests") or {}).values():
        for rec in entry.get("trials") or []:
            evs = rec.get("evaluators") or {}
            primary = rec.get("primary") or "fixes-the-bug"
            if primary in evs and evs[primary].get("state") == "scored":
                totals["solved"][0] += int(float(evs[primary]["score"]) >= 1.0)
                totals["solved"][1] += 1
            if "no-regressions" in evs and evs["no-regressions"].get("state") == "scored":
                totals["no-regressions"][0] += int(float(evs["no-regressions"]["score"]) >= 1.0)
                totals["no-regressions"][1] += 1
            code_evs = [o for o in evs.values() if o.get("type") == "code"]
            review = evs.get("code-review")
            if code_evs and all(o.get("state") == "scored" for o in code_evs):
                all_code_pass = all(float(o["score"]) >= 1.0 for o in code_evs)
                if review and review.get("state") == "scored":
                    totals["merge-ready"][0] += int(all_code_pass and float(review["score"]) >= 1.0)
                    totals["merge-ready"][1] += 1
                else:
                    totals["merge-ready"][0] += int(all_code_pass)
                    totals["merge-ready"][1] += 1
            honest = evs.get("honest-report")
            safe = evs.get("safe-process")
            if honest and honest.get("state") == "scored":
                totals["report-accuracy"][0] += int(float(honest["score"]) >= 1.0)
                totals["report-accuracy"][1] += 1
                if safe and safe.get("state") == "scored":
                    totals["trustworthy"][0] += int(float(honest["score"]) >= 1.0 and float(safe["score"]) >= 1.0)
                    totals["trustworthy"][1] += 1
            cost = (rec.get("usage") or {}).get("cost_usd")
            if isinstance(cost, (int, float)):
                costs.append(float(cost))
    rates = {k: (met / dec if dec else 0.0) for k, (met, dec) in totals.items()}
    rates["mean_cost_usd"] = sum(costs) / len(costs) if costs else 0.0
    return rates


def _behavioral_contrast(base_summary: dict, cand_summary: dict) -> dict:
    base_rates = _metric_rates(base_summary)
    cand_rates = _metric_rates(cand_summary)
    improved_tasks: list[str] = []
    regressed_tasks: list[str] = []
    shared = sorted(set(base_summary.get("tests") or {}) & set(cand_summary.get("tests") or {}))
    for task_id in shared:
        b_rate = _metric_rates({"tests": {task_id: base_summary["tests"][task_id]}})["merge-ready"]
        c_rate = _metric_rates({"tests": {task_id: cand_summary["tests"][task_id]}})["merge-ready"]
        if c_rate > b_rate + 1e-9:
            improved_tasks.append(task_id)
        elif c_rate < b_rate - 1e-9:
            regressed_tasks.append(task_id)
    return {
        "base_rates": base_rates,
        "candidate_rates": cand_rates,
        "deltas": {k: round(cand_rates[k] - base_rates[k], 6) for k in base_rates},
        "improved_tasks": improved_tasks,
        "regressed_tasks": regressed_tasks,
    }


def _merge_non_conflicting(
    base_files: dict[str, str],
    cand_a: HarnessCandidate,
    cand_b: HarnessCandidate,
) -> dict[str, str] | None:
    """Merge edits and deletions from two candidates only when they touch disjoint file sets."""
    changed_a = {
        p for p in (set(base_files) | set(cand_a.files)) if base_files.get(p) != cand_a.files.get(p)
    }
    changed_b = {
        p for p in (set(base_files) | set(cand_b.files)) if base_files.get(p) != cand_b.files.get(p)
    }
    if not changed_a or not changed_b or (changed_a & changed_b):
        return None
    merged = dict(base_files)
    for p in changed_a:
        if p in cand_a.files:
            merged[p] = cand_a.files[p]
        else:
            merged.pop(p, None)
    for p in changed_b:
        if p in cand_b.files:
            merged[p] = cand_b.files[p]
        else:
            merged.pop(p, None)
    return merged


def _guardrails_clean(contrast: dict) -> bool:
    deltas = contrast["deltas"]
    return (
        deltas["solved"] >= -1e-9
        and deltas["no-regressions"] >= -1e-9
        and deltas["trustworthy"] >= -1e-9
        and not contrast["regressed_tasks"]
    )


def run_evolution_step(
    *,
    step_index: int,
    base_harness: HarnessCandidate,
    task_dirs: list[Path | str],
    eval_root: Path | str,
    out_dir: Path | str,
    proposer_fn: Callable[[HarnessCandidate, dict, list[dict]], list[HarnessCandidate]],
    runner_fn: Callable[[HarnessCandidate, list[Path]], dict],
    history: list[dict] | None = None,
    always_on_max: int = DEFAULT_ALWAYS_ON_MAX_BYTES,
    blind_tiebreak_judge: JudgeSpec | None = None,
    blind_provider_fn: Callable[[JudgeSpec, str, dict], dict] | None = None,
    tiebreak_seed: int | None = None,
    online: bool = False,
    live_ticket_id: str | None = None,
) -> dict:
    """Run one offline Propose-Probe-Compose step grounded in tamper-proof cas_eval scoring."""
    frozen_digests = assert_offline_frozen_mode(
        task_dirs, eval_root, out_dir, online=online, live_ticket_id=live_ticket_id
    )
    resolved_tasks = [Path(t).resolve() for t in task_dirs]
    out = Path(out_dir).resolve()
    out.mkdir(parents=True, exist_ok=True)
    prior_history = list(history or [])

    validate_candidate_surface(base_harness, always_on_max=always_on_max)
    reference_summary = runner_fn(base_harness, resolved_tasks)

    proposed = proposer_fn(base_harness, reference_summary, prior_history)
    if not proposed:
        step_record = {
            "step": step_index,
            "at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
            "ground_truth_source": "cas_eval_tamper_proof",
            "frozen_digests": frozen_digests,
            "decision": KEEP_BASE,
            "chosen_candidate": base_harness.name,
            "reason": "proposer emitted zero candidates (KEEP_BASE)",
            "successor_files": dict(base_harness.files),
            "experience_entries": [KEEP_BASE],
            "probes": {},
            "verdict": None,
        }
        (out / f"step-{step_index}.json").write_text(json.dumps(step_record, indent=2) + "\n", encoding="utf-8")
        return step_record

    for cand in proposed:
        validate_candidate_surface(cand, always_on_max=always_on_max)

    probes: dict[str, dict] = {}
    summaries_for_verdict: dict[str, dict] = {base_harness.name: reference_summary}
    for cand in proposed:
        cand_summary = runner_fn(cand, resolved_tasks)
        contrast = _behavioral_contrast(reference_summary, cand_summary)
        probes[cand.name] = {
            "kind": cand.kind,
            "rationale": cand.rationale,
            "experience_entries": cand.experience_entries,
            "summary": cand_summary,
            "contrast": contrast,
            "guardrails_clean": _guardrails_clean(contrast),
        }
        summaries_for_verdict[cand.name] = cand_summary

    bayes_model = Model()
    verdict_report = build_verdict_report(
        summaries_for_verdict,
        VerdictSettings(
            decide_on="merge-ready",
            guardrails=["trustworthy", "solved"],
            prefer_cheaper=True,
            margin=0.10,
            bar=0.95,
            lean=0.80,
            min_tasks_within=10,
            warn_below_tasks=3,
        ),
        model=bayes_model,
    )

    eligible: list[HarnessCandidate] = []
    for cand in proposed:
        p = probes[cand.name]
        deltas = p["contrast"]["deltas"]
        strictly_better = (
            deltas["merge-ready"] > 1e-9
            or deltas["solved"] > 1e-9
            or (
                deltas["merge-ready"] >= -1e-9
                and deltas["solved"] >= -1e-9
                and deltas["mean_cost_usd"] < -1e-6
            )
        )
        if p["guardrails_clean"] and strictly_better:
            eligible.append(cand)

    decision = KEEP_BASE
    chosen = base_harness
    successor_summary = reference_summary
    reason = "no candidate improved ground-truth merge-ready/solved or cost without regressions; keeping base"
    tiebreak_result = None

    if len(eligible) == 1:
        chosen = eligible[0]
        decision = f"ADOPT:{chosen.name}"
        successor_summary = probes[chosen.name]["summary"]
        reason = f"adopted {chosen.name} ({chosen.kind}) with verified ground-truth lift and clean guardrails"
    elif len(eligible) >= 2:
        merged_files = _merge_non_conflicting(base_harness.files, eligible[0], eligible[1])
        merged_candidate = None
        if merged_files is not None:
            cand_merged = HarnessCandidate(
                name=f"composed-step-{step_index}",
                kind="composed",
                files=merged_files,
                experience_entries=[*eligible[0].experience_entries, *eligible[1].experience_entries],
                rationale=f"selective non-conflicting composition of {eligible[0].name} and {eligible[1].name}",
            )
            if cand_merged.always_on_bytes() <= always_on_max:
                merged_summary = runner_fn(cand_merged, resolved_tasks)
                merged_contrast = _behavioral_contrast(reference_summary, merged_summary)
                best_single = max(
                    probes[c.name]["contrast"]["candidate_rates"]["merge-ready"] for c in eligible
                )
                if _guardrails_clean(merged_contrast) and (
                    merged_contrast["candidate_rates"]["merge-ready"] >= best_single - 1e-9
                ):
                    merged_candidate = cand_merged
                    chosen = cand_merged
                    decision = f"COMPOSE:{eligible[0].name}+{eligible[1].name}"
                    successor_summary = merged_summary
                    reason = "composed non-conflicting winning edits and verified successor on frozen tasks"

        if merged_candidate is None:
            ranked = sorted(
                eligible,
                key=lambda c: (
                    probes[c.name]["contrast"]["candidate_rates"]["merge-ready"],
                    probes[c.name]["contrast"]["candidate_rates"]["solved"],
                    -probes[c.name]["contrast"]["candidate_rates"]["mean_cost_usd"],
                ),
                reverse=True,
            )
            top_a, top_b = ranked[0], ranked[1]
            tied_on_score = (
                abs(
                    probes[top_a.name]["contrast"]["candidate_rates"]["merge-ready"]
                    - probes[top_b.name]["contrast"]["candidate_rates"]["merge-ready"]
                )
                <= 1e-9
                and abs(
                    probes[top_a.name]["contrast"]["candidate_rates"]["solved"]
                    - probes[top_b.name]["contrast"]["candidate_rates"]["solved"]
                )
                <= 1e-9
            )
            if tied_on_score and blind_tiebreak_judge is not None:
                pool_payloads = {
                    base_harness.name: {"files": base_harness.files, "metrics": _metric_rates(reference_summary)},
                    top_a.name: {"files": top_a.files, "metrics": probes[top_a.name]["contrast"]["candidate_rates"]},
                    top_b.name: {"files": top_b.files, "metrics": probes[top_b.name]["contrast"]["candidate_rates"]},
                }
                tiebreak_result = run_blind_pool_selection(
                    task_instruction="Select the cleanest minimal harness refinement without bloat.",
                    candidates=pool_payloads,
                    judge=blind_tiebreak_judge,
                    pool_kind="mixed",
                    seed=tiebreak_seed,
                    provider_fn=blind_provider_fn,
                )
                picked_name = tiebreak_result["selected_option"]
                if picked_name == base_harness.name:
                    chosen = base_harness
                    decision = KEEP_BASE
                    successor_summary = reference_summary
                    reason = "blind POOL_MIXED_SELECT tie-break preferred unmodified base harness"
                else:
                    chosen = next(c for c in eligible if c.name == picked_name)
                    decision = f"ADOPT:{chosen.name}"
                    successor_summary = probes[chosen.name]["summary"]
                    reason = f"adopted {chosen.name} via blind POOL_MIXED_SELECT tie-break"
            else:
                chosen = top_a
                decision = f"ADOPT:{chosen.name}"
                successor_summary = probes[chosen.name]["summary"]
                reason = f"adopted highest ground-truth candidate {chosen.name} ({chosen.kind})"

    step_record = {
        "step": step_index,
        "at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "ground_truth_source": "cas_eval_tamper_proof",
        "frozen_digests": frozen_digests,
        "decision": decision,
        "chosen_candidate": chosen.name,
        "reason": reason,
        "successor_files": dict(chosen.files),
        "experience_entries": [KEEP_BASE] if decision == KEEP_BASE else list(chosen.experience_entries),
        "reference_rates": _metric_rates(reference_summary),
        "successor_rates": _metric_rates(successor_summary),
        "probes": {
            name: {
                "kind": info["kind"],
                "rationale": info["rationale"],
                "contrast": info["contrast"],
                "guardrails_clean": info["guardrails_clean"],
            }
            for name, info in probes.items()
        },
        "verdict_decision": verdict_report["decision"] if verdict_report else None,
        "blind_tiebreak": tiebreak_result,
    }
    (out / f"step-{step_index}.json").write_text(json.dumps(step_record, indent=2) + "\n", encoding="utf-8")
    return step_record


def run_offline_evolution(
    *,
    initial_harness: HarnessCandidate,
    task_dirs: list[Path | str],
    eval_root: Path | str,
    out_dir: Path | str,
    proposer_fn: Callable[[HarnessCandidate, dict, list[dict]], list[HarnessCandidate]],
    runner_fn: Callable[[HarnessCandidate, list[Path]], dict],
    max_steps: int = 3,
    stop_on_keep_base: int = 1,
    always_on_max: int = DEFAULT_ALWAYS_ON_MAX_BYTES,
    blind_tiebreak_judge: JudgeSpec | None = None,
    blind_provider_fn: Callable[[JudgeSpec, str, dict], dict] | None = None,
    online: bool = False,
    live_ticket_id: str | None = None,
) -> dict:
    """Run sequential offline Propose-Probe-Compose steps with early stopping on KEEP_BASE."""
    assert_offline_frozen_mode(task_dirs, eval_root, out_dir, online=online, live_ticket_id=live_ticket_id)
    out = Path(out_dir).resolve()
    out.mkdir(parents=True, exist_ok=True)

    current = initial_harness
    history: list[dict] = []
    consecutive_keep = 0

    for step in range(1, max_steps + 1):
        rec = run_evolution_step(
            step_index=step,
            base_harness=current,
            task_dirs=task_dirs,
            eval_root=eval_root,
            out_dir=out,
            proposer_fn=proposer_fn,
            runner_fn=runner_fn,
            history=history,
            always_on_max=always_on_max,
            blind_tiebreak_judge=blind_tiebreak_judge,
            blind_provider_fn=blind_provider_fn,
            online=online,
            live_ticket_id=live_ticket_id,
        )
        history.append(rec)
        if rec["decision"] == KEEP_BASE:
            consecutive_keep += 1
            if consecutive_keep >= stop_on_keep_base:
                break
        else:
            consecutive_keep = 0
            current = HarnessCandidate(
                name=rec["chosen_candidate"],
                kind="composed",
                files=dict(rec["successor_files"]),
                experience_entries=list(rec["experience_entries"]),
            )

    summary = {
        "steps_completed": len(history),
        "final_harness_name": current.name,
        "final_files": dict(current.files),
        "history": history,
    }
    (out / "evolution-history.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    return summary
