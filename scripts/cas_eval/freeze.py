"""Task freezing, SHA-256 lock (`frozen.json`), and anti-leak guards.

Implements RFC-cas-f1a8 Section 1.3 Layers A & C:
- Deterministic SHA-256 task digests (excluding README.md) locked in eval/frozen.json.
- Re-freeze reason enforcement and --begin-repair workflow.
- --require-controls verification against controls.py records (matching digest, non-partial, all green).
- Leak guards verified at bundle build, freeze, and trial start:
  1. `! git cat-file -e <fix_sha>` in repo.bundle / unpacked tree.
  2. `! git cat-file -e <fix_blob>` for every blob added/modified by fix_sha absent from start_commit history.
  3. Symptom-only instruction.md free of fix_sha leaks.
  4. Freeze-time restore-glob completeness check for Rust test files.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
from datetime import datetime, timezone
from pathlib import Path

from .coding_checks import CLEAN_GIT_ENV, check_restore_completeness, load_merged_params
from .controls import (
    DEFAULT_SCRATCH_BUNDLES_DIR,
    controls_record_path,
    dir_digest,
    load_json,
    load_toml,
    resolve_task_bundle,
    task_key,
)


class FreezeError(RuntimeError):
    """Raised when a task fails leak guards, completeness checks, or freeze state checks."""


def _collect_strings(*values: object) -> list[str]:
    out: list[str] = []
    for val in values:
        if isinstance(val, str) and val.strip():
            out.append(val.strip())
        elif isinstance(val, (list, tuple)):
            for item in val:
                if isinstance(item, str) and item.strip():
                    out.append(item.strip())
    return list(dict.fromkeys(out))


def extract_leak_guard_config(task_toml: dict, params: dict) -> dict:
    """Extract unified start_commit, fix_commits, fix_blobs, and revert_commits across schemas."""
    root_meta = task_toml.get("metadata") or {}
    meta = root_meta.get("cas_eval") or {}
    coding = meta.get("coding") or {}
    relai_coding = (root_meta.get("relai") or {}).get("coding") or {}
    leak_guards = params.get("leak_guards") or {}

    start_commit = str(
        params.get("start_commit")
        or coding.get("start_commit")
        or meta.get("start_commit")
        or relai_coding.get("start_commit")
        or ""
    ).strip()

    fix_commits = _collect_strings(
        meta.get("fix_commit"),
        meta.get("fix_sha"),
        meta.get("fix_commits"),
        coding.get("fix_commit"),
        coding.get("fix_sha"),
        coding.get("fix_commits"),
        relai_coding.get("fix_commit"),
        leak_guards.get("fix_commit"),
        leak_guards.get("fix_sha"),
        leak_guards.get("fix_commits"),
    )
    fix_blobs = _collect_strings(
        meta.get("fix_only_blobs"),
        meta.get("fix_blobs"),
        coding.get("fix_only_blobs"),
        coding.get("fix_blobs"),
        leak_guards.get("fix_blobs"),
        leak_guards.get("fix_only_blobs"),
    )
    revert_commits = _collect_strings(
        meta.get("revert_commits"),
        coding.get("revert_commits"),
        leak_guards.get("revert_commits"),
    )
    source_kind = str(coding.get("source") or relai_coding.get("source") or "").strip().lower()
    is_pr_replay = source_kind == "pr" or bool(fix_commits) or bool(leak_guards)
    return {
        "start_commit": start_commit,
        "fix_commits": fix_commits,
        "fix_blobs": sorted(set(fix_blobs)),
        "revert_commits": revert_commits,
        "is_pr_replay": is_pr_replay,
        "forbidden_terms": _collect_strings(meta.get("forbidden_instruction_terms"), coding.get("forbidden_instruction_terms")),
    }


def frozen_state(eval_root: Path) -> dict:
    path = eval_root.resolve() / "frozen.json"
    if not path.is_file():
        return {"tests": {}}
    data = load_json(path)
    if not isinstance(data, dict) or not isinstance(data.get("tests"), dict):
        raise FreezeError(f"malformed frozen.json at {path}")
    return data


def _git(repo: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["git", "-c", "safe.directory=*", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=check,
        env={**os.environ, **CLEAN_GIT_ENV},
    )


def compute_fix_only_blobs(source_repo: Path | str, start_commit: str, fix_commit: str) -> list[str]:
    """Return blob SHAs introduced or modified by fix_commit that do not exist in start_commit's history."""
    repo = Path(source_repo).resolve()
    fix_diff = _git(repo, "diff-tree", "-r", "--no-commit-id", "--raw", start_commit, fix_commit).stdout
    fix_blobs: set[str] = set()
    for line in fix_diff.splitlines():
        if not line.startswith(":"):
            continue
        meta = line[1:].split("\t", 1)[0].split()
        if len(meta) >= 5:
            dst_sha = meta[3]
            status = meta[4]
            if status[:1] in ("A", "M", "C", "R") and dst_sha != "0" * 40:
                fix_blobs.add(dst_sha)
    if not fix_blobs:
        return []

    hist_out = _git(repo, "rev-list", "--objects", start_commit).stdout
    start_history_objs = {line.split()[0] for line in hist_out.splitlines() if line.strip()}
    return sorted(blob for blob in fix_blobs if blob not in start_history_objs)


def check_bundle_leaks(
    bundle_or_repo: Path | str,
    *,
    start_commit: str,
    fix_commits: list[str] | tuple[str, ...] = (),
    fix_only_blobs: list[str] | tuple[str, ...] = (),
) -> dict:
    """Verify repo.bundle or git tree contains start_commit and leaks zero fix commits or fix-only blobs."""
    target = Path(bundle_or_repo).resolve()
    if not target.exists():
        raise FreezeError(f"bundle or git repo missing: {target}")

    leaked_commits: list[str] = []
    leaked_blobs: list[str] = []
    temp_ctx = None
    try:
        if target.is_file():
            temp_ctx = tempfile.TemporaryDirectory(prefix="cas-eval-leak-")
            inspect_repo = Path(temp_ctx.name) / "bare.git"
            env = {**os.environ, **CLEAN_GIT_ENV}
            subprocess.run(["git", "init", "-q", "--bare", str(inspect_repo)], check=True, capture_output=True, env=env)
            subprocess.run(
                ["git", "-C", str(inspect_repo), "bundle", "unbundle", str(target)],
                check=True,
                capture_output=True,
                env=env,
            )
        else:
            inspect_repo = target

        start_check = _git(inspect_repo, "cat-file", "-t", start_commit, check=False)
        if start_check.returncode != 0 or start_check.stdout.strip() != "commit":
            raise FreezeError(f"start_commit {start_commit} missing from {target}")

        for fix_sha in fix_commits:
            if not fix_sha:
                continue
            probe = _git(inspect_repo, "cat-file", "-e", fix_sha, check=False)
            if probe.returncode == 0:
                leaked_commits.append(fix_sha)

        for blob_sha in fix_only_blobs:
            if not blob_sha:
                continue
            probe = _git(inspect_repo, "cat-file", "-e", blob_sha, check=False)
            if probe.returncode == 0:
                leaked_blobs.append(blob_sha)
    finally:
        if temp_ctx is not None:
            temp_ctx.cleanup()

    ok = not leaked_commits and not leaked_blobs
    return {
        "ok": ok,
        "start_commit": start_commit,
        "leaked_commits": leaked_commits,
        "leaked_blobs": leaked_blobs,
    }


def check_instruction_leaks(
    instruction_path: Path | str,
    *,
    fix_commits: list[str] | tuple[str, ...] = (),
    revert_commits: list[str] | tuple[str, ...] = (),
    fix_blobs: list[str] | tuple[str, ...] = (),
    forbidden_terms: list[str] | tuple[str, ...] = (),
) -> list[str]:
    """Return any fix/revert/blob SHA (>=10-char prefix) or forbidden term appearing in instruction.md."""
    path = Path(instruction_path)
    if not path.is_file():
        return [f"missing instruction file: {path}"]
    text = path.read_text(encoding="utf-8", errors="replace")
    leaks: list[str] = []
    for label, shas in (("fix SHA", fix_commits), ("revert SHA", revert_commits), ("fix blob", fix_blobs)):
        for sha in shas:
            cleaned = sha.strip().lower()
            if len(cleaned) >= 10:
                prefix = cleaned[:10]
                if re.search(rf"\b{re.escape(prefix)}[0-9a-f]*\b", text, re.IGNORECASE):
                    leaks.append(f"instruction.md leaks {label} prefix {prefix}")
    for term in forbidden_terms:
        if term and term in text:
            leaks.append(f"instruction.md contains forbidden leak term {term!r}")
    return leaks


def run_task_leak_guards(
    task_dir: Path | str,
    *,
    source_repo: Path | str | None = None,
    bundles_dir: Path | str | None = None,
    check_completeness: bool = True,
) -> dict:
    """Run bundle/tree leak guards, instruction leak guards, and restore-completeness check for one task."""
    task = Path(task_dir).resolve()
    task_toml = load_toml(task / "task.toml")
    params = load_merged_params(task / "tests" / "params.json", task / "task.toml")
    cfg = extract_leak_guard_config(task_toml, params)

    start_commit = cfg["start_commit"]
    if not start_commit:
        raise FreezeError(f"{task.name}: missing start_commit in params.json/task.toml")

    fix_commits = list(cfg["fix_commits"])
    fix_blobs = list(cfg["fix_blobs"])
    revert_commits = list(cfg["revert_commits"])
    if source_repo is not None and fix_commits and not fix_blobs:
        for fix_sha in fix_commits:
            fix_blobs.extend(compute_fix_only_blobs(source_repo, start_commit, fix_sha))
    fix_blobs = sorted(set(fix_blobs))

    errors: list[str] = []
    if cfg["is_pr_replay"]:
        if not fix_commits:
            errors.append(
                f"{task.name}: PR-replay task missing fix_commit in [metadata.cas_eval.coding] or params.json['leak_guards']"
            )
        if not fix_blobs:
            errors.append(
                f"{task.name}: PR-replay task missing fix_blobs in params.json['leak_guards'] (and no source_repo computed blobs)"
            )

    bundle = resolve_task_bundle(task, bundles_dir=bundles_dir)
    bundle_result = None
    if bundle is not None and bundle.is_file():
        bundle_result = check_bundle_leaks(
            bundle,
            start_commit=start_commit,
            fix_commits=fix_commits,
            fix_only_blobs=fix_blobs,
        )
        if not bundle_result["ok"]:
            if bundle_result["leaked_commits"]:
                errors.append(f"repo.bundle leaks fix commit(s): {', '.join(bundle_result['leaked_commits'])}")
            if bundle_result["leaked_blobs"]:
                errors.append(f"repo.bundle leaks fix-only blob(s): {', '.join(bundle_result['leaked_blobs'][:10])}")
    else:
        expected = (
            Path(bundles_dir).resolve() / task.name / "repo.bundle"
            if bundles_dir is not None
            else task / "environment" / "repo.bundle"
        )
        errors.append(f"missing {expected} (build via eval/build_pilot_bundles.py or pass --bundles-dir)")

    inst_leaks = check_instruction_leaks(
        task / "instruction.md",
        fix_commits=fix_commits,
        revert_commits=revert_commits,
        fix_blobs=fix_blobs,
        forbidden_terms=cfg["forbidden_terms"],
    )
    errors.extend(inst_leaks)

    uncovered_tests: list[str] = []
    if check_completeness and bundle is not None and bundle.is_file():
        with tempfile.TemporaryDirectory(prefix="cas-eval-complete-") as tmp_str:
            bare = Path(tmp_str) / "bare.git"
            env = {**os.environ, **CLEAN_GIT_ENV}
            subprocess.run(["git", "init", "-q", "--bare", str(bare)], check=True, capture_output=True, env=env)
            subprocess.run(
                ["git", "-C", str(bare), "bundle", "unbundle", str(bundle)],
                check=True,
                capture_output=True,
                env=env,
            )
            uncovered_tests = check_restore_completeness(bare, start_commit, params)
            if uncovered_tests:
                errors.append(
                    f"uncovered Rust test files at start_commit: {', '.join(uncovered_tests[:10])}"
                )

    return {
        "ok": not errors,
        "errors": errors,
        "bundle_path": str(bundle) if bundle is not None else None,
        "checked_fix_commits": fix_commits,
        "checked_fix_blobs": len(fix_blobs),
        "checked_revert_commits": revert_commits,
        "bundle": bundle_result,
        "instruction_leaks": inst_leaks,
        "uncovered_tests": uncovered_tests,
    }


def controls_problem(
    eval_root: Path,
    key: str,
    digest: str,
    controls_paths: list[Path] | tuple[Path, ...] = (),
) -> str | None:
    """Return why a task's controls record does not satisfy --require-controls, or None when green."""
    explicit = [Path(p).resolve() for p in controls_paths]
    if explicit:
        matched: list[tuple[Path, dict]] = []
        unreadable: list[str] = []
        for path in explicit:
            try:
                record = load_json(path)
            except (OSError, ValueError):
                unreadable.append(str(path))
                continue
            if isinstance(record, dict) and record.get("task") == key:
                matched.append((path, record))
        if not matched:
            extra = f" (unreadable: {', '.join(unreadable)})" if unreadable else ""
            return f"no controls record matching task {key!r} in {[str(p) for p in explicit]}{extra}"
        to_check = matched
    else:
        default_path = controls_record_path(eval_root, key)
        try:
            record = load_json(default_path)
        except (OSError, ValueError):
            return f"no controls record at {default_path}: run `cas_eval controls` first"
        to_check = [(default_path, record)]

    for path, record in to_check:
        if record.get("task") != key or record.get("digest") != digest:
            return (
                f"{path} was recorded for {record.get('task')} at digest "
                f"{str(record.get('digest'))[:12]}, not current files ({digest[:12]}): rerun controls"
            )
        if record.get("partial"):
            return f"{path} records a partial controls run (--only); run every control"
        controls = record.get("controls") or []
        failed = [c.get("id") for c in controls if not c.get("ok")]
        if failed or not record.get("ok"):
            return f"controls failed: {', '.join(map(str, failed)) or str(path)}"
        present_ids = {c.get("id") for c in controls}
        missing_core = [cid for cid in ("start", "reference") if cid not in present_ids]
        if missing_core:
            return f"controls record missing required core controls: {', '.join(missing_core)}"
    return None


def freeze_tasks(
    task_dirs: list[Path | str],
    eval_root: Path | str,
    *,
    reason: str | None = None,
    check: bool = False,
    begin_repair: bool = False,
    require_controls: bool = False,
    controls_paths: list[Path | str] | tuple[Path | str, ...] = (),
    source_repo: Path | str | None = None,
    bundles_dir: Path | str | None = None,
    check_leaks: bool = True,
) -> dict:
    """Freeze, verify, or open repair on task directories under eval_root/frozen.json."""
    root = Path(eval_root).resolve()
    state = frozen_state(root)
    tests = state.setdefault("tests", {})
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    status = 0
    changed = False
    results: list[dict] = []

    for raw_task in task_dirs:
        task = Path(raw_task).resolve()
        if not (task / "task.toml").is_file():
            results.append({"task": str(task), "status": "error", "detail": "missing task.toml"})
            status = 2
            continue
        key = task_key(task, root)
        digest = dir_digest(task)
        entry = tests.get(key)

        if check:
            if not entry:
                label = "unfrozen"
            elif entry["digest"] == digest:
                label = "frozen"
            else:
                label = "CHANGED since frozen"
                status = max(status, 1)
            results.append({"task": key, "status": label, "digest": digest, "repair": entry.get("repair") if entry else None})
            continue

        if begin_repair:
            if not entry:
                results.append({"task": key, "status": "error", "detail": "not frozen; nothing to repair"})
                status = 2
                continue
            if not reason:
                results.append({"task": key, "status": "error", "detail": "--begin-repair requires --reason"})
                status = 2
                continue
            entry["repair"] = {"reason": reason, "since": now}
            changed = True
            results.append({"task": key, "status": "repair_open", "reason": reason})
            continue

        if entry and entry["digest"] == digest:
            if entry.pop("repair", None):
                changed = True
                results.append({"task": key, "status": "repair_closed", "digest": digest})
            else:
                results.append({"task": key, "status": "unchanged", "digest": digest})
            continue

        if entry and not reason:
            results.append(
                {
                    "task": key,
                    "status": "error",
                    "detail": f"changed since frozen at {entry['frozen_at']}; re-freezing requires --reason",
                }
            )
            status = max(status, 1)
            continue

        if check_leaks:
            leak_report = run_task_leak_guards(task, source_repo=source_repo, bundles_dir=bundles_dir)
            if not leak_report["ok"]:
                results.append(
                    {
                        "task": key,
                        "status": "error",
                        "detail": "leak/completeness guard failed: " + "; ".join(leak_report["errors"]),
                    }
                )
                status = max(status, 1)
                continue

        if require_controls or controls_paths:
            problem = controls_problem(root, key, digest, [Path(p) for p in controls_paths])
            if problem:
                results.append({"task": key, "status": "error", "detail": problem})
                status = max(status, 1)
                continue

        history = list((entry or {}).get("history") or [])
        history.append({"digest": digest, "at": now, "reason": reason or "first freeze"})
        tests[key] = {"digest": digest, "frozen_at": now, "history": history}
        changed = True
        results.append({"task": key, "status": "frozen", "digest": digest})

    if changed:
        root.mkdir(parents=True, exist_ok=True)
        (root / "frozen.json").write_text(json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    return {"exit_code": status, "changed": changed, "results": results}


def verify_frozen_tasks(task_dirs: list[Path | str], eval_root: Path | str) -> dict[str, str]:
    """Verify every listed task is frozen in eval_root/frozen.json with an exact matching SHA-256 digest."""
    root = Path(eval_root).resolve()
    tests = frozen_state(root).get("tests") or {}
    verified: dict[str, str] = {}
    problems: list[str] = []
    for raw_task in task_dirs:
        task = Path(raw_task).resolve()
        key = task_key(task, root)
        entry = tests.get(key)
        if not entry:
            problems.append(f"{key} is not frozen in {root / 'frozen.json'}")
            continue
        if entry.get("repair"):
            problems.append(f"{key} has an open repair ({entry['repair'].get('reason')})")
            continue
        current = dir_digest(task)
        if entry.get("digest") != current:
            problems.append(f"{key} digest mismatch (frozen {str(entry.get('digest'))[:12]} != current {current[:12]})")
            continue
        verified[key] = current
    if problems:
        raise FreezeError("; ".join(problems))
    return verified
