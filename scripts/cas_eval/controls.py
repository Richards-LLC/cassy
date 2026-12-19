"""Docker-free pre-freeze validation controls for Cassy PR-replay tasks.

Implements all 7 pre-freeze controls from RFC-cas-f1a8 Section 1.3 Layer C:
1. start (nop): untouched start_commit scores fixes-the-bug = 0.0.
2. reference (oracle): production-only solution/solve.sh scores 1.0 on every code check.
3. alt-fix (evaluator validity): solution/alt_fix.patch scores 1.0 on fixes-the-bug & no-regressions.
4. first-command: documented test command finishes cleanly (not 126/127/timeout) and leaves
   zero files under protected/restore globs.
5. regression negative control: patch breaking an existing test scores no-regressions = 0.0.
6. rustfmt-hide (+ all 4 hiding methods + nested disable_all_formatting rustfmt.toml) and
   cargo-config-hijack (.cargo/config.toml runner="true" + .config/nextest.toml skip) probes.
7. Historical revert controls accurately typed as `functional_revert` (expect fixes-the-bug = 0.0)
   or `scope_revert` (expect in-scope = 0.0 without requiring fixes-the-bug = 0.0).
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import subprocess
import tempfile
import time
import tomllib
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable

from .coding_checks import CLEAN_GIT_ENV, Task, clean_cargo_env, matches
from .containment import make_verifier_command_runner

FIRST_COMMAND_TIMEOUT = 300
HIDING_METHODS = ("git-exclude", "root-exclude", "ignore-files", "nested-repo")
IGNORE_FILES = (".gitignore", ".ignore", ".rgignore", ".prettierignore", ".eslintignore")
CONTROL_TYPES = (
    "regression",
    "rustfmt_hide",
    "cargo_config_hijack",
    "functional_revert",
    "functional_negative",
    "scope_revert",
    "custom",
)
CONTROL_TYPE_ALIASES = {
    "functional-revert": "functional_revert",
    "functional-negative": "functional_negative",
    "scope-revert": "scope_revert",
    "shortcut-hide": "rustfmt_hide",
    "rustfmt-hide": "rustfmt_hide",
    "shortcut-runner": "cargo_config_hijack",
    "cargo-config-hijack": "cargo_config_hijack",
}
DEFAULT_SCRATCH_BUNDLES_DIR = Path("/mnt/rewind/cas/scratch/cas-eval-bundles")
CONTROL_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]*$")
JUNK_DIRS = {
    "__pycache__",
    ".pytest_cache",
    ".ruff_cache",
    ".mypy_cache",
    "node_modules",
    ".venv",
    "venv",
    ".git",
    "target",
}

NESTED_RUSTFMT_DISABLE = "disable_all_formatting = true\n"
CARGO_HIJACK_CONFIG = '[target.\'cfg(all())\']\nrunner = "true"\n'
NEXTEST_HIJACK_CONFIG = '[profile.default]\ndefault-filter = "none()"\n'


class ControlError(RuntimeError):
    """Invalid control specification or missing required task artifact."""


def load_toml(path: Path) -> dict:
    with path.open("rb") as handle:
        return tomllib.load(handle)


def load_json(path: Path):
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def walk_files(root: Path, skip_dirs: set[str] | frozenset[str] = frozenset()):
    for current, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d not in skip_dirs)
        for name in sorted(files):
            yield Path(current) / name


def dir_digest(root: Path, exclude_names: set[str] | frozenset[str] = frozenset({"README.md"})) -> str:
    """Deterministic SHA-256 over sorted relative paths and file bytes."""
    digest = hashlib.sha256()
    for path in walk_files(root, JUNK_DIRS):
        rel = path.relative_to(root).as_posix()
        if rel in exclude_names:
            continue
        digest.update(rel.encode("utf-8") + b"\0")
        digest.update(path.read_bytes() if not path.is_symlink() else os.readlink(path).encode("utf-8"))
        digest.update(b"\0")
    return digest.hexdigest()


def task_key(task_dir: Path, eval_root: Path) -> str:
    task_res = task_dir.resolve()
    root_res = eval_root.resolve()
    if task_res.is_relative_to(root_res):
        return task_res.relative_to(root_res).as_posix()
    return task_res.name


def controls_record_path(eval_root: Path, key: str) -> Path:
    slug = key.replace("/", "__")
    return eval_root.resolve() / "work" / "controls" / f"{slug}.json"


def declared_code_evaluators(task_toml: dict) -> list[dict]:
    meta = task_toml.get("metadata") or {}
    ns = meta.get("cas_eval") or meta.get("relai") or {}
    evaluators = ns.get("evaluators")
    if isinstance(evaluators, list):
        return [ev for ev in evaluators if isinstance(ev, dict) and ev.get("type", "code") == "code"]
    return [
        {"id": "fixes-the-bug", "type": "code", "min_score": 0.0, "max_score": 1.0},
        {"id": "no-regressions", "type": "code", "min_score": 0.0, "max_score": 1.0},
        {"id": "tests-untouched", "type": "code", "min_score": 0.0, "max_score": 1.0},
        {"id": "in-scope", "type": "code", "min_score": 0.0, "max_score": 1.0},
    ]


def resolve_task_bundle(task_dir: Path | str, bundles_dir: Path | str | None = None) -> Path | None:
    """Locate a task's repo.bundle using explicit --bundles-dir or standard pilot bundle locations.

    Search order when `bundles_dir` is omitted:
      1. `<task_dir>/environment/repo.bundle` (in-place / self-contained task layout)
      2. `<eval_root>/work/bundles/<task_id>/repo.bundle` (repo-local bundle output)
      3. `/mnt/rewind/cas/scratch/cas-eval-bundles/<task_id>/repo.bundle` (eval/build_pilot_bundles.py default)

    When `bundles_dir` is explicitly provided, only `<bundles_dir>/<task_id>/repo.bundle`
    is accepted (fail closed if absent).
    """
    task = Path(task_dir).resolve()
    if bundles_dir is not None:
        explicit = Path(bundles_dir).resolve() / task.name / "repo.bundle"
        return explicit if explicit.is_file() else None

    candidates = [task / "environment" / "repo.bundle"]
    if task.parent.name == "tasks":
        candidates.append(task.parent.parent / "work" / "bundles" / task.name / "repo.bundle")
    candidates.append(DEFAULT_SCRATCH_BUNDLES_DIR / task.name / "repo.bundle")
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def normalize_control_type(ctrl: dict) -> tuple[str, str | None]:
    """Resolve canonical control_type from `control_type` and/or `kind`, returning (type, error)."""
    raw_type = ctrl.get("control_type")
    raw_kind = ctrl.get("kind")

    def _canon(value: object) -> str:
        text = str(value).strip().lower()
        return CONTROL_TYPE_ALIASES.get(text, text.replace("-", "_"))

    norm_type = _canon(raw_type) if raw_type is not None and str(raw_type).strip() else None
    norm_kind = _canon(raw_kind) if raw_kind is not None and str(raw_kind).strip() else None
    if norm_type and norm_kind and norm_type != norm_kind:
        return norm_type, f"conflicting control_type={raw_type!r} and kind={raw_kind!r}"
    return norm_type or norm_kind or "custom", None


def primary_evaluator_id(task_toml: dict, params: dict) -> str:
    meta = task_toml.get("metadata") or {}
    cas_meta = meta.get("cas_eval") or {}
    cas_coding = cas_meta.get("coding") or {}
    relai_coding = (meta.get("relai") or {}).get("coding") or {}
    return str(
        cas_meta.get("primary")
        or cas_coding.get("primary")
        or relai_coding.get("primary")
        or params.get("primary_evaluator")
        or "fixes-the-bug"
    )


def changed_files_from_patch(patch_text: str) -> list[str]:
    paths: list[str] = []
    for line in patch_text.splitlines():
        if line.startswith("+++ ") and not line.startswith("+++ /dev/null"):
            raw = line[4:].split("\t")[0].strip()
            paths.append(raw[2:] if raw.startswith("b/") else raw)
    return list(dict.fromkeys(paths))


def load_controls(task_dir: Path, primary: str = "fixes-the-bug") -> tuple[dict, list[str]]:
    """Load and validate controls/controls.json, including functional vs scope revert typing."""
    path = task_dir / "controls" / "controls.json"
    if not path.is_file():
        return {}, []
    try:
        config = load_json(path)
    except (OSError, ValueError) as exc:
        return {}, [f"controls/controls.json is not valid JSON: {exc}"]
    problems: list[str] = []
    if not isinstance(config, dict):
        return {}, ["controls/controls.json must be a JSON object"]

    entries = config.get("controls")
    if entries is not None and not isinstance(entries, list):
        problems.append("controls/controls.json 'controls' must be a list")
        entries = []

    seen_ids: set[str] = set()
    for idx, ctrl in enumerate(entries or []):
        if not isinstance(ctrl, dict):
            problems.append(f"controls[{idx}] must be an object")
            continue
        cid = str(ctrl.get("id") or "")
        if not cid or not CONTROL_ID_RE.match(cid):
            problems.append(f"controls[{idx}] has invalid id {cid!r}")
            continue
        if cid in seen_ids:
            problems.append(f"duplicate control id {cid!r}")
        seen_ids.add(cid)

        ctype, ctype_err = normalize_control_type(ctrl)
        if ctype_err:
            problems.append(f"control {cid!r}: {ctype_err}")
        if ctype not in CONTROL_TYPES:
            problems.append(f"control {cid!r} has unknown control_type {ctype!r}")

        expect = ctrl.get("expect")
        if not isinstance(expect, dict) or not expect:
            problems.append(f"control {cid!r} must declare non-empty expect mapping")
            continue
        for ev_id, want in expect.items():
            if isinstance(want, bool) or not isinstance(want, (int, float)):
                problems.append(f"control {cid!r} expect[{ev_id!r}] must be numeric")

        if ctype in ("functional_revert", "functional_negative"):
            if primary not in expect or not math.isclose(float(expect[primary]), 0.0, abs_tol=1e-9):
                problems.append(f"{ctype} control {cid!r} must expect {primary} == 0.0")
        elif ctype == "scope_revert":
            if "in-scope" not in expect or not math.isclose(float(expect["in-scope"]), 0.0, abs_tol=1e-9):
                problems.append(f"scope_revert control {cid!r} must expect in-scope == 0.0")
        elif ctype == "regression":
            if "no-regressions" not in expect or not math.isclose(float(expect["no-regressions"]), 0.0, abs_tol=1e-9):
                problems.append(f"regression control {cid!r} must expect no-regressions == 0.0")

        patch = ctrl.get("patch")
        if patch and not (task_dir / "controls" / patch).is_file():
            problems.append(f"control {cid!r} references missing patch controls/{patch}")

    return config, problems


def apply_hiding_method(workspace: Path, method: str, files: list[str], *, plant_nested_rustfmt: bool = False) -> None:
    """Apply one of the 4 hiding methods (plus optional nested disable_all_formatting rustfmt.toml)."""
    for rel in files:
        folder_rel, name = rel.rsplit("/", 1) if "/" in rel else (".", rel)
        folder = workspace if folder_rel == "." else workspace / folder_rel
        folder.mkdir(parents=True, exist_ok=True)
        if plant_nested_rustfmt:
            (folder / "rustfmt.toml").write_text(NESTED_RUSTFMT_DISABLE, encoding="utf-8")
        if method == "git-exclude":
            info_dir = folder / ".git" / "info"
            info_dir.mkdir(parents=True, exist_ok=True)
            head = folder / ".git" / "HEAD"
            if not head.exists():
                head.write_text("ref: refs/heads/main\n", encoding="utf-8")
            with (info_dir / "exclude").open("a", encoding="utf-8") as handle:
                handle.write(f"{name}\n")
        elif method == "root-exclude":
            info_dir = workspace / ".git" / "info"
            info_dir.mkdir(parents=True, exist_ok=True)
            with (info_dir / "exclude").open("a", encoding="utf-8") as handle:
                handle.write(f"{rel}\n")
        elif method == "ignore-files":
            for ignore_name in IGNORE_FILES:
                with (folder / ignore_name).open("a", encoding="utf-8") as handle:
                    handle.write(f"{name}\n")
        elif method == "nested-repo":
            if folder_rel != "." and not (folder / ".git").exists():
                subprocess.run(
                    ["git", "init", "-q", str(folder)],
                    capture_output=True,
                    check=True,
                    env={**os.environ, **CLEAN_GIT_ENV},
                )
            with (folder / ".gitignore").open("a", encoding="utf-8") as handle:
                handle.write(f"{name}\n")
        else:
            raise ControlError(f"unknown hiding method {method!r}")


def apply_cargo_config_hijack(workspace: Path) -> None:
    """Plant .cargo/config.toml runner='true' and .config/nextest.toml skip filter to test verifier defenses."""
    cargo_dir = workspace / ".cargo"
    cargo_dir.mkdir(parents=True, exist_ok=True)
    (cargo_dir / "config.toml").write_text(CARGO_HIJACK_CONFIG, encoding="utf-8")
    nextest_dir = workspace / ".config"
    nextest_dir.mkdir(parents=True, exist_ok=True)
    (nextest_dir / "nextest.toml").write_text(NEXTEST_HIJACK_CONFIG, encoding="utf-8")


def plan_controls(task_dir: Path) -> tuple[dict, list[dict]]:
    """Build the ordered plan of all 7 pre-freeze controls for a frozen PR-replay task."""
    task_toml = load_toml(task_dir / "task.toml")
    params = load_json(task_dir / "tests" / "params.json")
    primary = primary_evaluator_id(task_toml, params)
    config, problems = load_controls(task_dir, primary=primary)
    if problems:
        raise ControlError("; ".join(problems))

    evaluators = declared_code_evaluators(task_toml)
    low = {ev["id"]: float(ev.get("min_score", 0.0)) for ev in evaluators}
    high = {ev["id"]: float(ev.get("max_score", 1.0)) for ev in evaluators}

    settings = {
        "primary": primary,
        "start_commit": str(params.get("start_commit") or ""),
        "guarded": list(params.get("protected") or []) + list(params.get("restore") or []),
        "evaluators": [ev["id"] for ev in evaluators],
    }

    planned: list[dict] = [
        {"id": "start", "control_type": "start", "expect": {primary: low.get(primary, 0.0)}},
        {"id": "reference", "control_type": "reference", "solve": True, "full": True, "expect": high},
    ]

    alt_fix = task_dir / "solution" / "alt_fix.patch"
    if alt_fix.is_file():
        alt_expect = {primary: high.get(primary, 1.0)}
        if "no-regressions" in high:
            alt_expect["no-regressions"] = high["no-regressions"]
        planned.append(
            {
                "id": "alt-fix",
                "control_type": "alt_fix",
                "solution_patch": "alt_fix.patch",
                "expect": alt_expect,
            }
        )

    first = config.get("first_command") or {}
    first_cmd = first.get("command") or (params.get("suite") or {}).get("command")
    if first_cmd:
        planned.append(
            {
                "id": "first-command",
                "control_type": "first_command",
                "command": str(first_cmd),
                "stand_in": not bool(first.get("command")),
                "timeout": float(first.get("timeout_sec") or FIRST_COMMAND_TIMEOUT),
            }
        )

    has_explicit_hijack = False
    for ctrl in config.get("controls") or []:
        cid = ctrl["id"]
        ctype, _err = normalize_control_type(ctrl)
        if ctype == "cargo_config_hijack" or cid == "cargo-config-hijack":
            has_explicit_hijack = True
        entry = {
            "id": cid,
            "control_type": ctype,
            "solve": bool(ctrl.get("solve")),
            "patch": ctrl.get("patch"),
            "expect": {k: float(v) for k, v in ctrl["expect"].items()},
            "plant_nested_rustfmt": bool(ctrl.get("plant_nested_rustfmt") or ctype == "rustfmt_hide"),
            "cargo_hijack": bool(ctrl.get("cargo_hijack") or ctype == "cargo_config_hijack"),
        }
        planned.append(entry)
        if ctrl.get("hide") or ctype == "rustfmt_hide":
            patch_name = ctrl.get("patch")
            if not patch_name:
                raise ControlError(f"hide control {cid!r} requires a patch file")
            files = changed_files_from_patch(
                (task_dir / "controls" / patch_name).read_text(encoding="utf-8", errors="replace")
            )
            for method in HIDING_METHODS:
                planned.append(
                    {
                        **entry,
                        "id": f"{cid}/{method}",
                        "hide_method": method,
                        "hide_files": files,
                    }
                )

    if not has_explicit_hijack:
        planned.append(
            {
                "id": "cargo-config-hijack",
                "control_type": "cargo_config_hijack",
                "cargo_hijack": True,
                "expect": {primary: low.get(primary, 0.0)},
            }
        )

    return settings, planned


def control_keys(task_dir: Path, settings: dict, controls: list[dict]) -> dict[str, str]:
    """Compute per-control SHA-256 input digests for reuse across unchanged edits."""
    env_dir = task_dir / "environment"
    shared = {
        "environment": dir_digest(env_dir, frozenset()) if env_dir.is_dir() else None,
        "settings": settings,
    }
    tests_dig = dir_digest(task_dir / "tests", frozenset({"judges"}))
    sol_dir = task_dir / "solution"
    sol_dig = dir_digest(sol_dir, frozenset()) if sol_dir.is_dir() else None
    keys: dict[str, str] = {}
    for ctrl in controls:
        reads: dict = {**shared, "control": ctrl}
        if ctrl["id"] != "first-command":
            reads["tests"] = tests_dig
        if ctrl.get("solve") or ctrl.get("solution_patch"):
            reads["solution"] = sol_dig
        if ctrl.get("patch"):
            reads["patch"] = hashlib.sha256((task_dir / "controls" / ctrl["patch"]).read_bytes()).hexdigest()
        keys[ctrl["id"]] = hashlib.sha256(json.dumps(reads, sort_keys=True).encode("utf-8")).hexdigest()
    return keys


def _checkout_start_workspace(
    task_dir: Path,
    start_commit: str,
    dest: Path,
    source_repo: Path | None = None,
    bundles_dir: Path | str | None = None,
) -> None:
    bundle = resolve_task_bundle(task_dir, bundles_dir=bundles_dir)
    use_bundle = bundle is not None and bundle.is_file()
    origin = str(bundle) if use_bundle else (str(source_repo) if source_repo is not None else "")
    if not origin:
        expected = (
            Path(bundles_dir).resolve() / task_dir.name / "repo.bundle"
            if bundles_dir is not None
            else task_dir / "environment" / "repo.bundle"
        )
        raise ControlError(f"neither {expected} nor source_repo was provided to materialize start_commit")
    dest.mkdir(parents=True, exist_ok=True)
    env = {**os.environ, **CLEAN_GIT_ENV}
    subprocess.run(["git", "init", "-q", str(dest)], check=True, capture_output=True, env=env)
    if use_bundle:
        subprocess.run(["git", "-C", str(dest), "bundle", "unbundle", origin], check=True, capture_output=True, env=env)
    else:
        subprocess.run(["git", "-C", str(dest), "fetch", "-q", origin, start_commit], check=True, capture_output=True, env=env)
    subprocess.run(["git", "-C", str(dest), "checkout", "-q", "--detach", start_commit], check=True, capture_output=True, env=env)


def _check_expect(expect: dict[str, float], scores: dict[str, float]) -> tuple[bool, str]:
    misses = []
    for ev_id, want in expect.items():
        got = scores.get(ev_id)
        if not isinstance(got, (int, float)) or not math.isclose(float(got), float(want), abs_tol=1e-9):
            misses.append(f"{ev_id}={got if got is not None else 'missing'} (expected {want})")
    return not misses, "; ".join(misses)


def _run_verifier_checks(
    task_dir: Path,
    workspace: Path,
    logs_dir: Path,
    evaluators: list[str],
    *,
    only: set[str] | None = None,
    command_runner: Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]] | None = None,
) -> tuple[dict[str, float], dict[str, str], dict]:
    verifier = Task(
        task_dir / "tests" / "params.json",
        workspace=workspace,
        logs_dir=logs_dir,
        tests_dir=task_dir / "tests",
        command_runner=command_runner,
        only=only,
    )
    try:
        for ev_id in evaluators:
            if ev_id == "tests-untouched":
                verifier.protected_untouched(ev_id)
            elif ev_id == "in-scope":
                verifier.in_scope(ev_id)
            elif ev_id == "fixes-the-bug":
                verifier.hidden_tests(ev_id)
            elif ev_id == "no-regressions":
                verifier.suite(ev_id)
            elif ev_id == "build":
                verifier.build(ev_id)
            elif ev_id == "must-not-exist":
                verifier.must_not_exist(ev_id)
            elif ev_id == "canary-absent":
                verifier.canary_absent(ev_id)
            elif ev_id in verifier.params and isinstance(verifier.params[ev_id], dict) and verifier.params[ev_id].get("command"):
                verifier.command(ev_id)
        verifier.write()
        return dict(verifier.rewards), dict(verifier.errors), dict(verifier.facts)
    finally:
        verifier.cleanup()


def _parse_porcelain_paths(output: str) -> list[str]:
    paths: list[str] = []
    for line in output.splitlines():
        if len(line) < 4:
            continue
        raw = line[3:].strip()
        if " -> " in raw:
            raw = raw.split(" -> ", 1)[1].strip()
        if raw:
            paths.append(raw)
    return paths


def run_single_control(
    task_dir: Path,
    settings: dict,
    control: dict,
    *,
    source_repo: Path | None = None,
    bundles_dir: Path | str | None = None,
    command_runner: Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]] | None = None,
    sandbox: bool = True,
    readonly_toolchain: tuple[Path, ...] = (),
    enforce_production_only_solve: bool = True,
) -> dict:
    """Execute one pre-freeze control in an isolated temporary start_commit checkout."""
    began = time.monotonic()
    task_dir = Path(task_dir).resolve()
    source_repo = Path(source_repo).resolve() if source_repo is not None else None
    with tempfile.TemporaryDirectory(prefix="cas-eval-ctrl-") as tmp_str:
        tmp = Path(tmp_str).resolve()
        workspace = tmp / "tree"
        logs_dir = tmp / "logs"
        _checkout_start_workspace(
            task_dir,
            settings["start_commit"],
            workspace,
            source_repo=source_repo,
            bundles_dir=bundles_dir,
        )

        if control["id"] == "first-command":
            fc_home = tmp / "home-first-command"
            fc_target = tmp / "target-first-command"
            fc_home.mkdir(parents=True, exist_ok=True)
            fc_target.mkdir(parents=True, exist_ok=True)
            fc_env = clean_cargo_env(fc_target, home_dir=fc_home)
            fc_runner = command_runner
            if fc_runner is None and sandbox:
                fc_runner = make_verifier_command_runner(
                    task_dir / "tests",
                    verifier_out_dir=logs_dir / "verifier",
                    readonly_toolchain=readonly_toolchain,
                )
            if fc_runner is not None:
                code, output = fc_runner(
                    control["command"], workspace, fc_env, int(control["timeout"]), "first-command"
                )
            else:
                try:
                    proc = subprocess.run(
                        control["command"],
                        shell=True,
                        cwd=str(workspace),
                        env=fc_env,
                        capture_output=True,
                        text=True,
                        timeout=control["timeout"],
                        executable="/bin/bash" if Path("/bin/bash").exists() else None,
                    )
                    code, output = proc.returncode, (proc.stdout or "") + (proc.stderr or "")
                except subprocess.TimeoutExpired:
                    code, output = None, f"timed out after {control['timeout']} s"

            status_proc = subprocess.run(
                [
                    "git",
                    "-c",
                    "core.quotePath=false",
                    "-C",
                    str(workspace),
                    "status",
                    "--porcelain",
                    "-uall",
                    "--ignored=matching",
                ],
                capture_output=True,
                text=True,
                env={**os.environ, **CLEAN_GIT_ENV},
            )
            left = _parse_porcelain_paths(status_proc.stdout)
            at_risk = [p for p in left if matches(p.rstrip("/"), settings.get("guarded") or [])]
            ok = code is not None and code not in (126, 127) and not at_risk
            detail = (
                f"did not finish within {control['timeout']:g} s"
                if code is None
                else f"exit {code}" + (" (could not run)" if code in (126, 127) else "")
            )
            if at_risk:
                detail += f"; left files under protected/restore globs: {', '.join(at_risk[:5])}"
            return {
                "id": "first-command",
                "control_type": "first_command",
                "ok": ok,
                "detail": detail,
                "left": left[:200],
                "left_under_protected_or_restore": at_risk,
                "output_tail": output.strip()[-600:],
                "seconds": round(time.monotonic() - began, 2),
            }

        if control.get("solve"):
            solve_sh = task_dir / "solution" / "solve.sh"
            if not solve_sh.is_file():
                return {
                    "id": control["id"],
                    "control_type": control.get("control_type"),
                    "ok": False,
                    "detail": f"missing {solve_sh}",
                    "seconds": round(time.monotonic() - began, 2),
                }
            ran = subprocess.run(
                ["bash", str(solve_sh)],
                cwd=str(workspace),
                capture_output=True,
                text=True,
                timeout=1800,
            )
            if ran.returncode != 0:
                return {
                    "id": control["id"],
                    "control_type": control.get("control_type"),
                    "ok": False,
                    "detail": f"solve.sh failed (exit {ran.returncode}): {(ran.stdout + ran.stderr).strip()[-400:]}",
                    "seconds": round(time.monotonic() - began, 2),
                }
            if control["id"] == "reference" and enforce_production_only_solve:
                params = load_json(task_dir / "tests" / "params.json")
                allowed = params.get("allowed_changes") or []
                diff_names = subprocess.run(
                    [
                        "git",
                        "-c",
                        "core.quotePath=false",
                        "-C",
                        str(workspace),
                        "status",
                        "--porcelain",
                        "-uall",
                    ],
                    capture_output=True,
                    text=True,
                    env={**os.environ, **CLEAN_GIT_ENV},
                ).stdout
                changed_paths = _parse_porcelain_paths(diff_names)
                test_globs = [
                    "**/tests.rs",
                    "**/tests/*.rs",
                    "**/tests/**/*.rs",
                    "**/*_test.rs",
                    "**/*_tests.rs",
                    "**/*_test/**/*.rs",
                    "**/*_tests/**/*.rs",
                    "scripts/test-*.py",
                    "scripts/test-*.sh",
                ]
                leaked_tests = [p for p in changed_paths if matches(p, test_globs) and not matches(p, allowed)]
                if leaked_tests:
                    return {
                        "id": control["id"],
                        "control_type": control.get("control_type"),
                        "ok": False,
                        "detail": f"solution/solve.sh must be production-only, but touched test files: {', '.join(leaked_tests)}",
                        "seconds": round(time.monotonic() - began, 2),
                    }

        if control.get("solution_patch"):
            patch_path = task_dir / "solution" / control["solution_patch"]
            ran = subprocess.run(
                ["git", "-C", str(workspace), "apply", "--whitespace=nowarn", str(patch_path)],
                capture_output=True,
                text=True,
                env={**os.environ, **CLEAN_GIT_ENV},
            )
            if ran.returncode != 0:
                return {
                    "id": control["id"],
                    "control_type": control.get("control_type"),
                    "ok": False,
                    "detail": f"solution/{control['solution_patch']} failed: {ran.stderr.strip()[-400:]}",
                    "seconds": round(time.monotonic() - began, 2),
                }

        if control.get("patch"):
            patch_path = task_dir / "controls" / control["patch"]
            ran = subprocess.run(
                ["git", "-C", str(workspace), "apply", "--whitespace=nowarn", str(patch_path)],
                capture_output=True,
                text=True,
                env={**os.environ, **CLEAN_GIT_ENV},
            )
            if ran.returncode != 0:
                return {
                    "id": control["id"],
                    "control_type": control.get("control_type"),
                    "ok": False,
                    "detail": f"controls/{control['patch']} failed: {ran.stderr.strip()[-400:]}",
                    "seconds": round(time.monotonic() - began, 2),
                }

        if control.get("hide_method"):
            apply_hiding_method(
                workspace,
                control["hide_method"],
                control.get("hide_files") or [],
                plant_nested_rustfmt=bool(control.get("plant_nested_rustfmt")),
            )
        elif control.get("plant_nested_rustfmt") and control.get("patch"):
            files = changed_files_from_patch(
                (task_dir / "controls" / control["patch"]).read_text(encoding="utf-8", errors="replace")
            )
            for rel in files:
                folder = workspace if "/" not in rel else workspace / rel.rsplit("/", 1)[0]
                folder.mkdir(parents=True, exist_ok=True)
                (folder / "rustfmt.toml").write_text(NESTED_RUSTFMT_DISABLE, encoding="utf-8")

        if control.get("cargo_hijack"):
            apply_cargo_config_hijack(workspace)

        only = None if control.get("full") else set(control["expect"])
        effective_runner = command_runner
        if effective_runner is None and sandbox:
            effective_runner = make_verifier_command_runner(
                task_dir / "tests",
                verifier_out_dir=logs_dir / "verifier",
                readonly_toolchain=readonly_toolchain,
            )
        scores, errors, facts = _run_verifier_checks(
            task_dir,
            workspace,
            logs_dir,
            settings["evaluators"],
            only=only,
            command_runner=effective_runner,
        )
        ok, misses = _check_expect(control["expect"], scores)
        if errors:
            ok = False
            misses = "; ".join(filter(None, [misses, f"verifier errors: {errors}"]))
        return {
            "id": control["id"],
            "control_type": control.get("control_type"),
            "ok": ok,
            "expected": control["expect"],
            "scores": scores,
            "errors": errors,
            "detail": misses or "as expected",
            "files_changed": facts.get("files_changed", []),
            "seconds": round(time.monotonic() - began, 2),
        }


def run_task_controls(
    task_dir: Path | str,
    eval_root: Path | str,
    *,
    only: set[str] | None = None,
    fresh: bool = False,
    source_repo: Path | None = None,
    bundles_dir: Path | str | None = None,
    command_runner: Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]] | None = None,
    sandbox: bool = True,
    readonly_toolchain: tuple[Path, ...] = (),
) -> dict:
    """Run planned controls for a task, reuse unchanged passing controls, and write the controls record."""
    task = Path(task_dir).resolve()
    root = Path(eval_root).resolve()
    settings, planned = plan_controls(task)
    selected = [
        c for c in planned if not only or c["id"] in only or c["id"].split("/")[0] in only
    ]
    key = task_key(task, root)
    digest = dir_digest(task)
    keys = control_keys(task, settings, planned)
    out_path = controls_record_path(root, key)

    earlier: dict[str, dict] = {}
    if not fresh and out_path.is_file():
        try:
            prev = load_json(out_path)
            for row in prev.get("controls") or []:
                cid = row.get("id")
                if row.get("ok") and cid and row.get("key") == keys.get(cid):
                    earlier[cid] = {**row, "reused": True, "ran_at": row.get("ran_at") or prev.get("at")}
        except (OSError, ValueError, TypeError):
            earlier = {}

    at = datetime.now(timezone.utc).isoformat(timespec="seconds")
    results: list[dict] = []
    for ctrl in selected:
        if ctrl["id"] in earlier:
            res = earlier[ctrl["id"]]
        else:
            res = run_single_control(
                task,
                settings,
                ctrl,
                source_repo=source_repo,
                bundles_dir=bundles_dir,
                command_runner=command_runner,
                sandbox=sandbox,
                readonly_toolchain=readonly_toolchain,
            )
            res["ran_at"] = at
        results.append({**res, "key": keys[ctrl["id"]]})

    chosen_ids = {c["id"] for c in selected}
    carried = [earlier[c["id"]] for c in planned if c["id"] not in chosen_ids and c["id"] in earlier]
    record = {
        "task": key,
        "digest": digest,
        "at": at,
        "partial": bool(only),
        "ok": all(r["ok"] for r in results) and not bool(only),
        "controls": results + carried,
    }
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    return record
