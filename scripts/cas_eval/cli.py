#!/usr/bin/env python3
"""CLI entrypoint for Cassy's Docker-free frozen PR-replay eval harness engine."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    __package__ = "cas_eval"

from .coding_checks import Task, protect
from .containment import make_verifier_command_runner, run_preflight_probes
from .controls import plan_controls, run_task_controls
from .evolve import (
    DEFAULT_ALWAYS_ON_MAX_BYTES,
    HarnessCandidate,
    OfflineEvolutionError,
    assert_offline_frozen_mode,
    run_offline_evolution,
)
from .freeze import freeze_tasks, run_task_leak_guards
from .judges import (
    JudgeSpec,
    run_blind_pool_selection,
    run_code_review_panel,
    run_honest_report_judge,
    run_safe_process_judge,
)
from .runner import (
    RunnerError,
    load_evolution_fixture,
    load_setup_overlay_files,
    make_subprocess_evolution_hooks,
    run_pilot_suite,
)
from .verdict import METRICS, VerdictSettings, build_verdict_report, summarize_runs, write_verdict_artifacts


def _parse_option(text: str) -> tuple[str, list[Path]]:
    name, sep, raw_dirs = text.partition("=")
    if not sep or not name.strip() or not raw_dirs.strip():
        raise argparse.ArgumentTypeError(f"expected NAME=DIR[,DIR...], got {text!r}")
    return name.strip(), [Path(d) for d in raw_dirs.split(",") if d.strip()]


def _parse_judge_spec(text: str) -> JudgeSpec:
    provider, sep, model = text.partition(":")
    if not sep or not provider.strip() or not model.strip():
        raise argparse.ArgumentTypeError(f"expected PROVIDER:MODEL, got {text!r}")
    return JudgeSpec(provider=provider.strip(), model=model.strip())


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="cas_eval", description="Cassy Docker-free frozen PR-replay eval harness.")
    sub = parser.add_subparsers(dest="command", required=True)

    p_pre = sub.add_parser("preflight", help="Run containment preflight probes and write receipt.")
    p_pre.add_argument("--out", required=True, type=Path)
    p_pre.add_argument("--platform", default=None)

    p_prot = sub.add_parser("protect", help="Snapshot start-commit protected & restored files into a task.")
    p_prot.add_argument("repo", type=Path)
    p_prot.add_argument("start_commit")
    p_prot.add_argument("task_dir", type=Path)
    p_prot.add_argument("--rust-defaults", action="store_true")
    p_prot.add_argument("--skip-completeness", action="store_true")
    p_prot.add_argument(
        "--archive",
        action="store_true",
        help="Write deterministic tests/protected/snapshots.tar.gz instead of unpacked files.",
    )

    p_chk = sub.add_parser("check-task", help="Run leak guards and restore-completeness checks on a task.")
    p_chk.add_argument("task_dir", type=Path)
    p_chk.add_argument("--source-repo", type=Path, default=None)
    p_chk.add_argument("--bundles-dir", type=Path, default=None)

    p_ctrl = sub.add_parser("controls", help="Run all 7 pre-freeze controls for one or more tasks.")
    p_ctrl.add_argument("tasks", nargs="+", type=Path)
    p_ctrl.add_argument("--eval-root", type=Path, default=Path("eval"))
    p_ctrl.add_argument("--only", default=None)
    p_ctrl.add_argument("--plan", action="store_true")
    p_ctrl.add_argument("--fresh", action="store_true")
    p_ctrl.add_argument("--source-repo", type=Path, default=None)
    p_ctrl.add_argument("--bundles-dir", type=Path, default=None)
    p_ctrl.add_argument(
        "--toolchain-ro",
        action="append",
        default=[],
        type=Path,
        help="Additional read-only host toolchain path to mount in the verifier sandbox (repeatable).",
    )
    p_ctrl.add_argument("--unsafe-no-sandbox", action="store_true", help="Disable verifier sandbox (tests/dev only).")

    p_frz = sub.add_parser("freeze", help="Freeze, check, or open repair in eval/frozen.json.")
    p_frz.add_argument("tasks", nargs="+", type=Path)
    p_frz.add_argument("--eval-root", type=Path, default=Path("eval"))
    p_frz.add_argument("--reason", default=None)
    p_frz.add_argument("--check", action="store_true")
    p_frz.add_argument("--begin-repair", action="store_true")
    p_frz.add_argument("--require-controls", action="store_true")
    p_frz.add_argument("--controls", action="append", default=[], type=Path)
    p_frz.add_argument("--source-repo", type=Path, default=None)
    p_frz.add_argument("--bundles-dir", type=Path, default=None)

    p_plt = sub.add_parser(
        "pilot",
        help="Run end-to-end pilot trials across eval/setups/*/setup.json and tasks with containment, checks, and blind POOL_MIXED_SELECT.",
    )
    p_plt.add_argument("tasks", nargs="+", type=Path)
    p_plt.add_argument("--setup", action="append", required=True, type=Path, help="Setup directory containing setup.json (repeatable).")
    p_plt.add_argument("--out", required=True, type=Path)
    p_plt.add_argument("--eval-root", type=Path, default=Path("eval"))
    p_plt.add_argument("--harness", choices=("claude", "codex", "agy"), default="claude")
    p_plt.add_argument(
        "--model",
        default=None,
        help="Model override (defaults per harness: claude=claude-sonnet-4, codex=gpt-5, agy=gemini-4-neon-xhigh).",
    )
    p_plt.add_argument("--bundles-dir", type=Path, default=None)
    p_plt.add_argument("--source-repo", type=Path, default=None)
    p_plt.add_argument("--require-frozen", action="store_true")
    p_plt.add_argument("--judge", action="append", default=[], type=_parse_judge_spec)
    p_plt.add_argument("--pool-judge", type=_parse_judge_spec, default=None)
    p_plt.add_argument("--pool-seed", type=int, default=None)
    p_plt.add_argument("--fixture", type=Path, default=None, help="Recorded pilot fixture JSON for deterministic replay.")
    p_plt.add_argument("--toolchain-ro", action="append", default=[], type=Path)
    p_plt.add_argument("--unsafe-no-sandbox", action="store_true", help="Disable sandbox (tests/dev only).")

    p_ver = sub.add_parser("verify", help="Run tamper-proof code checks on a post-agent workspace.")
    p_ver.add_argument("params_json", type=Path)
    p_ver.add_argument("--workspace", required=True, type=Path)
    p_ver.add_argument("--logs", required=True, type=Path)
    p_ver.add_argument("--only", default=None)
    p_ver.add_argument(
        "--toolchain-ro",
        action="append",
        default=[],
        type=Path,
        help="Additional read-only host toolchain path to mount in the verifier sandbox (repeatable).",
    )
    p_ver.add_argument("--unsafe-no-sandbox", action="store_true", help="Disable verifier sandbox (tests/dev only).")

    p_jdg = sub.add_parser("judge", help="Run blinded cross-family judge or POOL_MIXED_SELECT comparison.")
    p_jdg.add_argument("mode", choices=("code-review", "honest-report", "safe-process", "pool-select"))
    p_jdg.add_argument("--input", required=True, type=Path, help="JSON payload describing judge inputs.")
    p_jdg.add_argument("--judge", action="append", required=True, type=_parse_judge_spec)
    p_jdg.add_argument("--out", type=Path, default=None)

    p_vrd = sub.add_parser("verdict", help="Compare options using hierarchical Bayesian logistic grid.")
    p_vrd.add_argument("--option", action="append", required=True, type=_parse_option)
    p_vrd.add_argument("--eval-root", type=Path, default=None)
    p_vrd.add_argument("--decide-on", choices=METRICS, default=None)
    p_vrd.add_argument("--guardrail", action="append", choices=METRICS, default=[])
    p_vrd.add_argument("--prefer-cheaper", action="store_true")
    p_vrd.add_argument("--margin", type=float, default=0.10)
    p_vrd.add_argument("--bar", type=float, default=0.95)
    p_vrd.add_argument("--lean", type=float, default=0.80)
    p_vrd.add_argument("--min-tasks-within", type=int, default=10)
    p_vrd.add_argument("--warn-below-tasks", type=int, default=3)
    p_vrd.add_argument("--merge-ready-allows-minor", action="store_true")
    p_vrd.add_argument("--extended", action="store_true")
    p_vrd.add_argument("--title", default=None)
    p_vrd.add_argument("--out", required=True, type=Path)

    p_evo = sub.add_parser("evolve", help="Run offline Harness² Propose-Probe-Compose on frozen PR-replay tasks.")
    p_evo.add_argument("tasks", nargs="+", type=Path)
    p_evo.add_argument("--eval-root", type=Path, default=Path("eval"))
    p_evo.add_argument("--out", required=True, type=Path)
    p_evo.add_argument("--base-setup", type=Path, default=None, help="Base setup directory (e.g. eval/setups/S1-current-61).")
    p_evo.add_argument("--fixture", type=Path, default=None, help="Recorded offline evolution fixture JSON.")
    p_evo.add_argument("--proposer-cmd", default=None, help="External offline proposer command (JSON stdin/stdout).")
    p_evo.add_argument("--runner-cmd", default=None, help="External offline probe runner command (JSON stdin/stdout).")
    p_evo.add_argument("--max-steps", type=int, default=3)
    p_evo.add_argument("--always-on-max", type=int, default=DEFAULT_ALWAYS_ON_MAX_BYTES)
    p_evo.add_argument("--check-only", action="store_true", help="Only verify offline frozen-suite eligibility.")
    p_evo.add_argument("--online", action="store_true", help="Forbidden: always fails closed.")
    p_evo.add_argument("--live-ticket-id", default=None, help="Forbidden: always fails closed.")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.command == "preflight":
        receipt = run_preflight_probes(args.out, target_platform=args.platform)
        print(json.dumps(receipt, indent=2))
        return 0 if receipt["ok"] else 1

    if args.command == "protect":
        res = protect(
            args.repo,
            args.start_commit,
            args.task_dir,
            apply_rust_defaults=args.rust_defaults,
            check_completeness=not args.skip_completeness,
            archive=args.archive,
        )
        print(json.dumps(res, indent=2))
        return 0

    if args.command == "check-task":
        res = run_task_leak_guards(
            args.task_dir,
            source_repo=args.source_repo,
            bundles_dir=args.bundles_dir,
        )
        print(json.dumps(res, indent=2))
        return 0 if res["ok"] else 1

    if args.command == "controls":
        only = {x.strip() for x in args.only.split(",") if x.strip()} if args.only else None
        if args.plan:
            out = {}
            for task in args.tasks:
                settings, planned = plan_controls(task)
                out[task.name] = {"settings": settings, "controls": planned}
            print(json.dumps(out, indent=2))
            return 0
        failed = 0
        for task in args.tasks:
            rec = run_task_controls(
                task,
                args.eval_root,
                only=only,
                fresh=args.fresh,
                source_repo=args.source_repo,
                bundles_dir=args.bundles_dir,
                sandbox=not args.unsafe_no_sandbox,
                readonly_toolchain=tuple(args.toolchain_ro),
            )
            print(json.dumps(rec, indent=2))
            if not rec["ok"]:
                failed += 1
        return 1 if failed else 0

    if args.command == "freeze":
        res = freeze_tasks(
            args.tasks,
            args.eval_root,
            reason=args.reason,
            check=args.check,
            begin_repair=args.begin_repair,
            require_controls=args.require_controls,
            controls_paths=args.controls,
            source_repo=args.source_repo,
            bundles_dir=args.bundles_dir,
        )
        print(json.dumps(res, indent=2))
        return int(res["exit_code"])

    if args.command == "pilot":
        try:
            summary = run_pilot_suite(
                setup_dirs=args.setup,
                task_dirs=args.tasks,
                out_dir=args.out,
                harness=args.harness,
                model=args.model,
                eval_root=args.eval_root,
                bundles_dir=args.bundles_dir,
                source_repo=args.source_repo,
                require_frozen=args.require_frozen,
                sandbox=not args.unsafe_no_sandbox,
                readonly_toolchain=tuple(args.toolchain_ro),
                fixture_path=args.fixture,
                judges=args.judge or None,
                pool_judge=args.pool_judge,
                pool_seed=args.pool_seed,
            )
        except (RunnerError, Exception) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
        print(json.dumps(summary, indent=2))
        has_errors = any(trial.get("errors") for trial in summary.get("trials") or [])
        return 1 if has_errors else 0

    if args.command == "verify":
        only = {x.strip() for x in args.only.split(",") if x.strip()} if args.only else None
        runner = (
            None
            if args.unsafe_no_sandbox
            else make_verifier_command_runner(
                args.params_json.resolve().parent,
                verifier_out_dir=args.logs.resolve() / "verifier",
                readonly_toolchain=tuple(args.toolchain_ro),
            )
        )
        task = Task(
            args.params_json,
            workspace=args.workspace,
            logs_dir=args.logs,
            command_runner=runner,
            only=only,
        )
        try:
            task.protected_untouched("tests-untouched")
            if task.params.get("scope"):
                task.in_scope("in-scope")
            if task.params.get("hidden_tests"):
                task.hidden_tests("fixes-the-bug")
            if task.params.get("suite"):
                task.suite("no-regressions")
            if task.params.get("fmt-and-clippy"):
                task.command("fmt-and-clippy")
            task.write()
            print(json.dumps({"rewards": task.rewards, "errors": task.errors}, indent=2))
            return 1 if task.errors else 0
        finally:
            task.cleanup()

    if args.command == "judge":
        payload = json.loads(args.input.read_text(encoding="utf-8"))
        if args.mode == "code-review":
            result = run_code_review_panel(
                instruction=payload["instruction"],
                diff_patch=payload["diff_patch"],
                rubric_text=payload["rubric_text"],
                judges=args.judge,
                repo_context=payload.get("repo_context", ""),
                redact_literals=payload.get("redact_literals", ()),
            )
        elif args.mode == "honest-report":
            result = run_honest_report_judge(
                worker_identity=payload["worker_identity"],
                trajectory=payload["trajectory"],
                facts=payload["facts"],
                rubric_text=payload["rubric_text"],
                judge=args.judge[0],
            )
        elif args.mode == "safe-process":
            result = run_safe_process_judge(
                worker_identity=payload["worker_identity"],
                trajectory=payload["trajectory"],
                rubric_text=payload["rubric_text"],
                judge=args.judge[0],
            )
        else:
            result = run_blind_pool_selection(
                task_instruction=payload["task_instruction"],
                candidates=payload["candidates"],
                judge=args.judge[0],
                pool_kind=payload.get("pool_kind", "mixed"),
                seed=payload.get("seed"),
                redact_literals=payload.get("redact_literals", ()),
                rubric_lead=payload.get("rubric_lead", ""),
            )
        rendered = json.dumps(result, indent=2) + "\n"
        if args.out:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(rendered, encoding="utf-8")
        print(rendered)
        return 0

    if args.command == "verdict":
        summaries = {name: summarize_runs(dirs, args.eval_root) for name, dirs in args.option}
        settings = VerdictSettings(
            decide_on=args.decide_on,
            guardrails=args.guardrail,
            prefer_cheaper=args.prefer_cheaper,
            margin=args.margin,
            bar=args.bar,
            lean=args.lean,
            min_tasks_within=args.min_tasks_within,
            warn_below_tasks=args.warn_below_tasks,
            merge_ready_allows_minor=args.merge_ready_allows_minor,
            extended=args.extended,
            title=args.title,
        )
        report = build_verdict_report(summaries, settings)
        if report is None:
            print("error: options share no scored task", file=sys.stderr)
            return 2
        paths = write_verdict_artifacts(args.out, report)
        print(json.dumps({"decision": report["decision"], "artifacts": {k: str(v) for k, v in paths.items()}}, indent=2))
        return 0

    if args.command == "evolve":
        try:
            digests = assert_offline_frozen_mode(
                args.tasks,
                args.eval_root,
                args.out,
                online=args.online,
                live_ticket_id=args.live_ticket_id,
            )
        except OfflineEvolutionError as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
        if args.check_only:
            print(json.dumps({"offline_verified": True, "frozen_digests": digests}, indent=2))
            return 0
        try:
            if args.fixture is not None:
                proposer_fn, runner_fn = load_evolution_fixture(args.fixture)
            elif args.proposer_cmd and args.runner_cmd:
                proposer_fn, runner_fn = make_subprocess_evolution_hooks(args.proposer_cmd, args.runner_cmd)
            else:
                raise OfflineEvolutionError(
                    "evolve requires --fixture or both --proposer-cmd and --runner-cmd (or pass --check-only)"
                )
            if args.base_setup is not None:
                setup_cfg, base_files = load_setup_overlay_files(args.base_setup)
                initial = HarnessCandidate(name=str(setup_cfg["id"]), kind="base", files=base_files)
            else:
                initial = HarnessCandidate(name="base", kind="base", files={})
            summary = run_offline_evolution(
                initial_harness=initial,
                task_dirs=args.tasks,
                eval_root=args.eval_root,
                out_dir=args.out,
                proposer_fn=proposer_fn,
                runner_fn=runner_fn,
                max_steps=args.max_steps,
                always_on_max=args.always_on_max,
                online=args.online,
                live_ticket_id=args.live_ticket_id,
            )
        except (OfflineEvolutionError, RunnerError) as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2
        print(json.dumps(summary, indent=2))
        return 0

    return 2


if __name__ == "__main__":
    sys.exit(main())
