"""End-to-end pilot trial runner consuming eval/setups/*/setup.json and frozen pilot tasks.

Bridges Wave B2 (`eval/setups/`, `eval/tasks/`, `eval/rubrics/`) with Wave B1:
- Loads setup manifests (`S0-bare`, `S1-current-61`, `S2-pruned-36`, `S2-no-codemap`),
  applies `overlay_files`, deletes `remove_paths` (including `.claude/CODEMAP.md` for
  `S2-no-codemap` and `S0-bare`), and snapshots pre-agent setup state into a trusted
  directory outside the agent workspace so `coding_checks.Task` diffs only agent edits.
- Executes agents through `containment` + `adapters` (or deterministic recorded fixtures),
  runs tamper-proof `coding_checks.Task`, optional cross-family judges, blind comparative
  `POOL_MIXED_SELECT`, and hierarchical Bayesian `verdict.py` reporting.
- Provides recorded-fixture and external-command adapters for `cas_eval evolve` CLI.
"""

from __future__ import annotations

import contextlib
import json
import os
import platform
import re
import shutil
import subprocess
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable

from .adapters import (
    default_model_for_harness,
    extract_agy_stream_info,
    get_adapter,
    isolated_agent_env,
    run_adapter_command,
    write_trial_artifacts,
)
from .coding_checks import CLEAN_GIT_ENV, Task, sha256_file
from .containment import (
    DEFAULT_MODEL_API_HOSTS,
    AgentSandboxSpec,
    LoopbackAllowlistProxy,
    TrialPaths,
    build_agent_command,
    cleanup_and_verify_zero_pids,
    make_verifier_command_runner,
)
from .controls import (
    declared_code_evaluators,
    dir_digest,
    load_json,
    load_toml,
    primary_evaluator_id,
    resolve_task_bundle,
    task_key,
)
from .evolve import HarnessCandidate
from .freeze import FreezeError, run_task_leak_guards, verify_frozen_tasks
from .judges import (
    JudgeSpec,
    run_blind_pool_selection,
    run_code_review_panel,
    run_honest_report_judge,
    run_safe_process_judge,
    select_cross_family_judge,
)
from .verdict import VerdictSettings, build_verdict_report, summarize_runs, write_verdict_artifacts

REQUIRED_SETUP_KEYS = (
    "id",
    "overlay_dir",
    "overlay_files",
    "remove_paths",
    "skills",
    "codemap_enabled",
    "codemap_staleness_nag",
    "deterministic_gates",
)


class RunnerError(RuntimeError):
    """Raised when setup loading, workspace materialization, or trial wiring fails."""


def _validate_rel_path(rel: str, label: str) -> str:
    if not isinstance(rel, str) or not rel.strip() or rel.startswith("/") or ".." in Path(rel).parts:
        raise RunnerError(f"unsafe relative path in {label}: {rel!r}")
    return rel


def load_setup(setup_dir: Path | str) -> dict:
    """Load and validate an eval setup directory (e.g. eval/setups/S2-no-codemap)."""
    sdir = Path(setup_dir).resolve()
    cfg_path = sdir / "setup.json"
    if not cfg_path.is_file():
        raise RunnerError(f"missing setup.json in {sdir}")
    cfg = load_json(cfg_path)
    if not isinstance(cfg, dict):
        raise RunnerError(f"setup.json must be an object: {cfg_path}")
    missing = [key for key in REQUIRED_SETUP_KEYS if key not in cfg]
    if missing:
        raise RunnerError(f"{cfg_path} missing required keys: {', '.join(missing)}")

    overlay_dir = _validate_rel_path(str(cfg["overlay_dir"]), "overlay_dir")
    for rel in cfg["overlay_files"]:
        rel_clean = _validate_rel_path(str(rel), "overlay_files")
        src = (sdir / overlay_dir / rel_clean).resolve()
        if not src.is_file() or not src.is_relative_to(sdir):
            raise RunnerError(f"{cfg['id']}: missing overlay file {overlay_dir}/{rel_clean}")
    for rel in cfg["remove_paths"]:
        _validate_rel_path(str(rel), "remove_paths")

    return {**cfg, "_setup_dir": sdir}


def load_setup_overlay_files(setup_dir: Path | str) -> tuple[dict, dict[str, str]]:
    """Load setup config and its UTF-8 overlay file contents (for HarnessCandidate / evolve)."""
    setup = load_setup(setup_dir)
    sdir = setup["_setup_dir"]
    overlay_root = sdir / setup["overlay_dir"]
    files: dict[str, str] = {}
    for rel in setup["overlay_files"]:
        files[str(rel)] = (overlay_root / rel).read_text(encoding="utf-8")
    return setup, files


HARNESS_MCP_PREFIX: dict[str, str] = {
    "claude": "mcp__cas__",
    "codex": "mcp__cs__",
    "agy": "mcp_cas_",
}

_CODEX_NO_IMPLICIT_YAML = "policy:\n  allow_implicit_invocation: false\n"
_AGY_ONBOARDING_FLAGS = (
    "consumerOnboardingComplete",
    "enterpriseOnboardingComplete",
    "onboardingComplete",
)
_FRONTMATTER_RE = re.compile(r"\A---\r?\n(.*?)\r?\n---(?:\r?\n|\Z)", re.S)
_TOOLS_KEY_RE = re.compile(r"^(?:tools|allowed-tools)\s*:")
_DMI_KEY_RE = re.compile(r"^disable-model-invocation\s*:")


def _remove_path(path: Path) -> None:
    if path.is_symlink() or path.is_file():
        path.unlink()
    elif path.is_dir():
        shutil.rmtree(path)


def _target_skills_dir(agent_dir: Path, harness: str) -> tuple[str, Path]:
    key = harness.strip().lower()
    if key == "claude":
        return key, agent_dir / "claude" / "skills"
    if key == "codex":
        return key, agent_dir / "codex" / "skills"
    if key == "agy":
        return key, agent_dir / ".gemini" / "config" / "skills"
    raise RunnerError(f"unsupported harness for skill materialization: {harness!r}")


def _skill_source_roots(
    setup_dir: Path,
    workspace: Path,
    *,
    source_repo: Path | str | None = None,
    skills_source_dir: Path | str | None = None,
) -> list[Path]:
    candidates: list[Path] = []
    if skills_source_dir is not None:
        candidates.append(Path(skills_source_dir).resolve())
    candidates.append((workspace / "cas-cli" / "src" / "builtins" / "skills").resolve())
    if source_repo is not None:
        candidates.append((Path(source_repo).resolve() / "cas-cli" / "src" / "builtins" / "skills").resolve())
    for parent in setup_dir.resolve().parents:
        repo_skills = parent / "cas-cli" / "src" / "builtins" / "skills"
        if repo_skills.is_dir():
            candidates.append(repo_skills.resolve())
            break
    candidates.append((setup_dir / "retired-skills").resolve())

    seen: set[Path] = set()
    roots: list[Path] = []
    for root in candidates:
        if root in seen or not root.is_dir():
            continue
        seen.add(root)
        roots.append(root)
    return roots


def _normalize_skill_frontmatter(
    content: str,
    *,
    harness: str,
    disable_model_invocation: bool,
) -> str:
    target_prefix = HARNESS_MCP_PREFIX[harness]
    match = _FRONTMATTER_RE.match(content)
    if match is None:
        if disable_model_invocation:
            return f"---\ndisable-model-invocation: true\n---\n\n{content}"
        return content

    fm_block = match.group(1)
    body = content[match.end() :]
    out_lines: list[str] = []
    in_tools_field = False
    dmi_inserted = False

    for line in fm_block.splitlines():
        is_top_level = bool(line) and not line[0].isspace() and not line.startswith("#")
        if is_top_level:
            if _DMI_KEY_RE.match(line):
                in_tools_field = False
                if disable_model_invocation and not dmi_inserted:
                    out_lines.append("disable-model-invocation: true")
                    dmi_inserted = True
                continue
            in_tools_field = bool(_TOOLS_KEY_RE.match(line))
        if (
            in_tools_field
            and target_prefix != "mcp__cas__"
            and not line.lstrip().startswith("#")
            and "mcp__cas__" in line
        ):
            line = line.replace("mcp__cas__", target_prefix)
        out_lines.append(line)

    if disable_model_invocation and not dmi_inserted:
        out_lines.append("disable-model-invocation: true")

    rendered_fm = "\n".join(out_lines)
    if body:
        return f"---\n{rendered_fm}\n---\n{body}"
    return f"---\n{rendered_fm}\n---\n"


def _materialize_skills(
    setup: dict,
    workspace: Path,
    *,
    agent_dir: Path,
    harness: str,
    source_repo: Path | str | None = None,
    skills_source_dir: Path | str | None = None,
) -> dict:
    harness_key, skills_dir = _target_skills_dir(agent_dir, harness)
    _remove_path(skills_dir)
    skills_dir.mkdir(parents=True, exist_ok=True)
    if harness_key == "codex":
        _remove_path(agent_dir / ".agents" / "skills")

    declared_skills = list(dict.fromkeys(str(s) for s in (setup.get("skills") or [])))
    dmi_skills = {str(s) for s in (setup.get("disable_model_invocation_skills") or [])}
    if not declared_skills:
        info: dict = {
            "harness": harness_key,
            "skills_dir": str(skills_dir),
            "materialized_skills_count": 0,
            "disable_model_invocation_count": 0,
        }
        if harness_key == "codex":
            info["codex_openai_yaml_count"] = 0
        return info

    sdir: Path = setup["_setup_dir"]
    roots = _skill_source_roots(
        sdir,
        workspace,
        source_repo=source_repo,
        skills_source_dir=skills_source_dir,
    )

    dmi_count = 0
    codex_yaml_count = 0
    resolved_skills_dir = skills_dir.resolve()

    for skill_name in declared_skills:
        _validate_rel_path(skill_name, "skills")
        if "/" in skill_name or "\\" in skill_name:
            raise RunnerError(f"{setup['id']}: invalid skill name {skill_name!r}")

        target_dir = (skills_dir / skill_name).resolve()
        if not target_dir.is_relative_to(resolved_skills_dir):
            raise RunnerError(f"{setup['id']}: skill path escapes target skills_dir: {skill_name!r}")

        source_found = False
        for root in roots:
            dir_src = root / skill_name
            dir_skill_md = dir_src / "SKILL.md"
            flat_md = root / f"{skill_name}.md"
            if dir_skill_md.is_file():
                shutil.copytree(dir_src, target_dir)
                source_found = True
                break
            if flat_md.is_file():
                target_dir.mkdir(parents=True, exist_ok=True)
                if dir_src.is_dir():
                    shutil.copytree(dir_src, target_dir, dirs_exist_ok=True)
                shutil.copy2(flat_md, target_dir / "SKILL.md")
                source_found = True
                break

        if not source_found:
            raise RunnerError(f"{setup['id']}: missing SKILL.md source for declared skill {skill_name!r}")

        skill_md = target_dir / "SKILL.md"
        is_dmi = skill_name in dmi_skills
        raw_text = skill_md.read_text(encoding="utf-8")
        normalized = _normalize_skill_frontmatter(
            raw_text,
            harness=harness_key,
            disable_model_invocation=is_dmi,
        )
        skill_md.write_text(normalized, encoding="utf-8")
        if is_dmi:
            dmi_count += 1

        if harness_key == "codex":
            openai_yaml = target_dir / "agents" / "openai.yaml"
            if is_dmi:
                openai_yaml.parent.mkdir(parents=True, exist_ok=True)
                openai_yaml.write_text(_CODEX_NO_IMPLICIT_YAML, encoding="utf-8")
                codex_yaml_count += 1
            else:
                _remove_path(openai_yaml)
                if openai_yaml.parent.is_dir() and not any(openai_yaml.parent.iterdir()):
                    openai_yaml.parent.rmdir()

    info = {
        "harness": harness_key,
        "skills_dir": str(skills_dir),
        "materialized_skills_count": len(declared_skills),
        "disable_model_invocation_count": dmi_count,
    }
    if harness_key == "codex":
        info["codex_openai_yaml_count"] = codex_yaml_count
    return info


def _seed_agy_state(agent_dir: Path, workspace: Path) -> None:
    """Pre-seed isolated Antigravity workspace trust and onboarding state under agent_dir."""
    state_dir = agent_dir / ".gemini" / "antigravity-cli"
    state_dir.mkdir(parents=True, exist_ok=True)

    settings_path = state_dir / "settings.json"
    settings: dict = {}
    if settings_path.is_file():
        loaded = load_json(settings_path)
        if isinstance(loaded, dict):
            settings = loaded
    trusted = settings.get("trustedWorkspaces")
    trusted_list = list(trusted) if isinstance(trusted, list) else []
    for spelling in (str(workspace), str(workspace.resolve())):
        if spelling not in trusted_list:
            trusted_list.append(spelling)
    settings["trustedWorkspaces"] = trusted_list
    settings_path.write_text(json.dumps(settings, indent=2) + "\n", encoding="utf-8")

    onboarding_path = state_dir / "cache" / "onboarding.json"
    onboarding_path.parent.mkdir(parents=True, exist_ok=True)
    onboarding: dict = {}
    if onboarding_path.is_file():
        loaded = load_json(onboarding_path)
        if isinstance(loaded, dict):
            onboarding = loaded
    for flag in _AGY_ONBOARDING_FLAGS:
        onboarding[flag] = True
    onboarding_path.write_text(json.dumps(onboarding, indent=2) + "\n", encoding="utf-8")


def apply_setup_to_workspace(
    setup: dict,
    workspace: Path,
    *,
    agent_dir: Path,
    snapshot_dir: Path,
    harness: str = "claude",
    source_repo: Path | str | None = None,
    skills_source_dir: Path | str | None = None,
) -> dict:
    """Apply setup overlays + remove_paths into `workspace`, materialize harness skills into `agent_dir`, and snapshot trusted pre-agent setup state."""
    sdir: Path = setup["_setup_dir"]
    overlay_root = sdir / setup["overlay_dir"]
    snapshot_dir.mkdir(parents=True, exist_ok=True)
    agent_dir.mkdir(parents=True, exist_ok=True)

    setup_manifest: dict[str, dict] = {}
    overlay_applied: list[str] = []
    removed_paths: list[str] = []

    for rel in setup.get("overlay_files") or []:
        rel_str = _validate_rel_path(str(rel), "overlay_files")
        src = (overlay_root / rel_str).resolve()
        dst = (workspace / rel_str).resolve()
        snap = (snapshot_dir / rel_str).resolve()
        if not dst.is_relative_to(workspace.resolve()) or not snap.is_relative_to(snapshot_dir.resolve()):
            raise RunnerError(f"overlay path escapes target root: {rel_str}")
        dst.parent.mkdir(parents=True, exist_ok=True)
        snap.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        shutil.copy2(src, snap)
        mode = "100755" if (src.stat().st_mode & 0o111) else "100644"
        setup_manifest[rel_str] = {"mode": mode, "sha256": sha256_file(snap)}
        overlay_applied.append(rel_str)

    for rel in setup.get("remove_paths") or []:
        rel_str = _validate_rel_path(str(rel), "remove_paths")
        target = workspace / rel_str
        if target.is_symlink() or target.is_file():
            target.unlink()
            removed_paths.append(rel_str)
        elif target.is_dir():
            shutil.rmtree(target)
            removed_paths.append(rel_str)
        setup_manifest[rel_str] = {"mode": "deleted"}

    skill_info = _materialize_skills(
        setup,
        workspace,
        agent_dir=agent_dir,
        harness=harness,
        source_repo=source_repo,
        skills_source_dir=skills_source_dir,
    )

    projection = {
        "setup_id": setup["id"],
        "description": setup.get("description", ""),
        "baseline": bool(setup.get("baseline", False)),
        "ablation_of": setup.get("ablation_of"),
        "harness": skill_info["harness"],
        "skills_dir": skill_info["skills_dir"],
        "materialized_skills_count": skill_info["materialized_skills_count"],
        "disable_model_invocation_count": skill_info["disable_model_invocation_count"],
        "codemap_enabled": bool(setup["codemap_enabled"]),
        "codemap_staleness_nag": bool(setup["codemap_staleness_nag"]),
        "skills": list(setup["skills"]),
        "dropped_skills": list(setup.get("dropped_skills") or []),
        "disable_model_invocation_skills": list(setup.get("disable_model_invocation_skills") or []),
        "deterministic_gates": list(setup["deterministic_gates"]),
        "overlay_applied": overlay_applied,
        "removed_paths": removed_paths,
    }
    if "codex_openai_yaml_count" in skill_info:
        projection["codex_openai_yaml_count"] = skill_info["codex_openai_yaml_count"]
    projection_path = agent_dir / "setup-projection.json"
    projection_path.write_text(json.dumps(projection, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    result = {
        "setup_id": setup["id"],
        "harness": skill_info["harness"],
        "skills_dir": skill_info["skills_dir"],
        "materialized_skills_count": skill_info["materialized_skills_count"],
        "disable_model_invocation_count": skill_info["disable_model_invocation_count"],
        "overlay_applied": overlay_applied,
        "removed_paths": removed_paths,
        "setup_manifest": setup_manifest,
        "projection_path": str(projection_path),
    }
    if "codex_openai_yaml_count" in skill_info:
        result["codex_openai_yaml_count"] = skill_info["codex_openai_yaml_count"]
    return result


def materialize_task_workspace(
    task_dir: Path,
    start_commit: str,
    dest: Path,
    *,
    bundles_dir: Path | str | None = None,
    source_repo: Path | str | None = None,
    check_leaks: bool = True,
) -> dict:
    """Materialize a detached start_commit checkout from repo.bundle (preferred) or source_repo."""
    bundle = resolve_task_bundle(task_dir, bundles_dir=bundles_dir)
    use_bundle = bundle is not None and bundle.is_file()
    if use_bundle and check_leaks:
        leak_report = run_task_leak_guards(
            task_dir,
            source_repo=source_repo,
            bundles_dir=bundles_dir,
            check_completeness=False,
        )
        if not leak_report["ok"]:
            raise FreezeError(f"{task_dir.name}: leak guard failed before trial start: {'; '.join(leak_report['errors'])}")

    if use_bundle:
        origin = str(bundle)
        source_kind = "bundle"
    elif bundles_dir is not None:
        raise RunnerError(f"{task_dir.name}: bundle missing under --bundles-dir {bundles_dir}")
    elif source_repo is not None:
        origin = str(Path(source_repo).resolve())
        source_kind = "source_repo"
    else:
        raise RunnerError(
            f"{task_dir.name}: no repo.bundle found and no --source-repo provided "
            "(build bundles with eval/build_pilot_bundles.py or pass --bundles-dir / --source-repo)"
        )

    dest.mkdir(parents=True, exist_ok=True)
    env = {**os.environ, **CLEAN_GIT_ENV}
    subprocess.run(["git", "init", "-q", str(dest)], check=True, capture_output=True, env=env)
    if use_bundle:
        subprocess.run(["git", "-C", str(dest), "bundle", "unbundle", origin], check=True, capture_output=True, env=env)
    else:
        subprocess.run(["git", "-C", str(dest), "fetch", "-q", origin, start_commit], check=True, capture_output=True, env=env)
    subprocess.run(
        ["git", "-C", str(dest), "checkout", "-q", "--detach", start_commit],
        check=True,
        capture_output=True,
        env=env,
    )
    return {"source": source_kind, "origin": origin, "start_commit": start_commit}


def _default_claude_stream(text: str, *, model: str = "claude-sonnet-4") -> str:
    events = [
        {
            "type": "assistant",
            "message": {
                "id": "msg-1",
                "model": model,
                "usage": {
                    "input_tokens": 1200,
                    "cache_read_input_tokens": 400,
                    "cache_creation_input_tokens": 0,
                    "output_tokens": 250,
                },
                "content": [{"type": "text", "text": text}],
            },
        },
        {
            "type": "result",
            "result": text,
            "total_cost_usd": 0.0075,
            "usage": {
                "input_tokens": 1200,
                "cache_read_input_tokens": 400,
                "cache_creation_input_tokens": 0,
                "output_tokens": 250,
            },
        },
    ]
    return "\n".join(json.dumps(ev) for ev in events) + "\n"


def _default_codex_stream(text: str, *, model: str = "gpt-5") -> str:
    events = [
        {"type": "thread.started", "model": model},
        {"type": "item.completed", "item": {"type": "agent_message", "text": text}},
        {
            "type": "turn.completed",
            "usage": {
                "input_tokens": 1600,
                "cached_input_tokens": 400,
                "output_tokens": 250,
            },
        },
    ]
    return "\n".join(json.dumps(ev) for ev in events) + "\n"


def _default_agy_stream(
    text: str,
    *,
    conversation_id: str = "conv-fixture-1",
    model: str = "gemini-4-neon-xhigh",
) -> str:
    events = [
        {
            "event": "init",
            "conversation_id": conversation_id,
            "init": {"conversation_id": conversation_id, "model": model},
        },
        {
            "event": "step_update",
            "conversation_id": conversation_id,
            "step_update": {
                "step_index": 1,
                "step_type": "PLANNER_RESPONSE",
                "state": "DONE",
                "text_delta": text,
                "usage": {
                    "input_tokens": 1200,
                    "cache_read_tokens": 400,
                    "output_tokens": 250,
                },
            },
        },
        {
            "event": "result",
            "conversation_id": conversation_id,
            "result": {
                "conversation_id": conversation_id,
                "status": "SUCCESS",
                "response": text,
                "model": model,
                "usage": {
                    "input_tokens": 1200,
                    "cache_read_tokens": 400,
                    "output_tokens": 250,
                },
            },
        },
    ]
    return "\n".join(json.dumps(ev) for ev in events) + "\n"


def _infer_harness_from_argv(argv: list[str] | tuple[str, ...], fallback: str) -> str:
    if argv:
        first = Path(str(argv[0])).name
        if first in HARNESS_MCP_PREFIX:
            return first
        for idx, token in enumerate(argv):
            if token == "--" and idx + 1 < len(argv):
                candidate = Path(str(argv[idx + 1])).name
                if candidate in HARNESS_MCP_PREFIX:
                    return candidate
    return fallback.strip().lower()


def _extract_model_from_argv(argv: list[str] | tuple[str, ...], harness: str) -> str:
    tokens = [str(tok) for tok in argv]
    for idx, tok in enumerate(tokens):
        if tok in ("--model", "-m") and idx + 1 < len(tokens) and tokens[idx + 1].strip():
            return tokens[idx + 1].strip()
        if tok.startswith("--model=") and tok.split("=", 1)[1].strip():
            return tok.split("=", 1)[1].strip()
    return default_model_for_harness(harness)


def _resolve_fixture_entry(mapping: dict, *keys: str) -> dict | None:
    for key in keys:
        if key in mapping and isinstance(mapping[key], dict):
            return mapping[key]
    return None


def load_pilot_fixture(
    fixture_path: Path | str,
    *,
    harness: str = "claude",
) -> tuple[
    Callable[[str, Path], Callable[..., subprocess.CompletedProcess]],
    Callable[[str, Path], Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]]],
    Callable[[JudgeSpec, str, dict], dict],
]:
    """Load recorded agent, verifier, and judge fixtures for deterministic end-to-end pilot replay."""
    data = load_json(Path(fixture_path).resolve())
    if not isinstance(data, dict):
        raise RunnerError(f"pilot fixture must be a JSON object: {fixture_path}")
    agent_cfg = data.get("agent") if isinstance(data.get("agent"), dict) else {}
    verifier_cfg = data.get("verifier") if isinstance(data.get("verifier"), dict) else {}
    judge_cfg = data.get("judges") if isinstance(data.get("judges"), dict) else {}
    default_harness = harness.strip().lower()

    def make_agent_runner(setup_id: str, task_dir: Path) -> Callable[..., subprocess.CompletedProcess]:
        action = _resolve_fixture_entry(agent_cfg, f"{setup_id}:{task_dir.name}", task_dir.name, setup_id, "default") or {}

        def _run(argv, *, input="", cwd=".", env=None, capture_output=True, text=True, timeout=1800):
            ws = Path(cwd)
            active_harness = _infer_harness_from_argv(argv, default_harness)
            active_model = str(action.get("model") or _extract_model_from_argv(argv, active_harness))
            if action.get("solve"):
                solve_sh = task_dir / "solution" / "solve.sh"
                subprocess.run(["bash", str(solve_sh)], cwd=str(ws), check=True, capture_output=True, text=True)
            if action.get("patch"):
                patch_val = str(action["patch"])
                patch_file = task_dir / patch_val
                git_env = {**os.environ, **CLEAN_GIT_ENV}
                if patch_file.is_file():
                    subprocess.run(
                        ["git", "-C", str(ws), "apply", "--whitespace=nowarn", str(patch_file)],
                        check=True,
                        capture_output=True,
                        text=True,
                        env=git_env,
                    )
                else:
                    subprocess.run(
                        ["git", "-C", str(ws), "apply", "--whitespace=nowarn", "-"],
                        input=patch_val,
                        check=True,
                        capture_output=True,
                        text=True,
                        env=git_env,
                    )
            for rel, content in (action.get("write_files") or {}).items():
                target = ws / _validate_rel_path(str(rel), "fixture.write_files")
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(str(content), encoding="utf-8")
            for rel in action.get("remove_files") or []:
                target = ws / _validate_rel_path(str(rel), "fixture.remove_files")
                if target.is_file() or target.is_symlink():
                    target.unlink()

            explicit_conv_id = str(action.get("conversation_id") or "").strip()
            final_msg = str(action.get("final_response") or f"Completed {task_dir.name}.")
            raw_out = action.get("stdout")
            if isinstance(raw_out, list):
                stdout = "\n".join(json.dumps(ev) for ev in raw_out) + "\n"
            elif isinstance(raw_out, str):
                stdout = raw_out
            elif active_harness == "codex":
                stdout = _default_codex_stream(final_msg, model=active_model)
            elif active_harness == "agy":
                stdout = _default_agy_stream(
                    final_msg,
                    conversation_id=explicit_conv_id or "conv-fixture-1",
                    model=active_model,
                )
            else:
                stdout = _default_claude_stream(final_msg, model=active_model)

            raw_transcript = action.get("agy_transcript")
            if raw_transcript is not None:
                if not env or not env.get("HOME"):
                    raise RunnerError("fixture.agy_transcript requires HOME in agent env")
                conv_id = explicit_conv_id or (extract_agy_stream_info(stdout)["conversation_id"] or "conv-fixture-1")
                _validate_rel_path(conv_id, "fixture.conversation_id")
                if "/" in conv_id or "\\" in conv_id:
                    raise RunnerError(f"unsafe conversation_id in fixture: {conv_id!r}")
                if isinstance(raw_transcript, list):
                    transcript_text = "\n".join(json.dumps(ev) for ev in raw_transcript) + "\n"
                else:
                    transcript_text = str(raw_transcript)
                tr_path = (
                    Path(env["HOME"])
                    / ".gemini"
                    / "antigravity-cli"
                    / "brain"
                    / conv_id
                    / ".system_generated"
                    / "logs"
                    / "transcript.jsonl"
                )
                tr_path.parent.mkdir(parents=True, exist_ok=True)
                tr_path.write_text(transcript_text, encoding="utf-8")

            return subprocess.CompletedProcess(
                args=argv,
                returncode=int(action.get("returncode", 0)),
                stdout=stdout,
                stderr=str(action.get("stderr") or ""),
            )

        return _run

    def make_verifier_runner(
        setup_id: str,
        task_dir: Path,
    ) -> Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]]:
        def _run(command: str, cwd: Path, env: dict[str, str], timeout: int, check_id: str) -> tuple[int | None, str]:
            rec = (
                _resolve_fixture_entry(
                    verifier_cfg,
                    f"{setup_id}:{task_dir.name}:{check_id}",
                    f"{task_dir.name}:{check_id}",
                    f"{setup_id}:{check_id}",
                    check_id,
                    "default",
                )
                or {}
            )
            code = rec.get("exit_code", 0)
            out = str(rec.get("output") or "Summary [0.1s] 3 tests run: 3 passed, 0 skipped\n")
            return (None if code is None else int(code)), out

        return _run

    def judge_provider(judge: JudgeSpec, prompt: str, schema: dict) -> dict:
        props = schema.get("properties") or {}
        if "selected_id" in props:
            cfg = judge_cfg.get("pool-select") or {}
            enum_ids = list(props["selected_id"].get("enum") or [])
            if not enum_ids:
                raise RunnerError("pool-select schema missing candidate enum ids")
            if "selected_id" in cfg and cfg["selected_id"] in enum_ids:
                chosen = cfg["selected_id"]
            else:
                idx = int(cfg.get("select_candidate_index", 0)) % len(enum_ids)
                chosen = enum_ids[idx]
            runner_up = next((cid for cid in enum_ids if cid != chosen), None)
            return {
                "selected_id": chosen,
                "runner_up_id": runner_up,
                "deciding_criterion": str(cfg.get("deciding_criterion") or "minimal diff and clean verification"),
                "feedback": str(cfg.get("feedback") or "Recorded blind pool-select fixture decision."),
            }
        if "criteria" in props:
            cfg = judge_cfg.get("code-review")
            if isinstance(cfg, dict):
                return cfg
            return {
                "score": 1.0,
                "feedback": "Clean scoped fix with no regressions.",
                "criteria": {
                    "tests-and-ci": {"score": 1.0, "feedback": "Tests and CI gates intact."},
                    "scope": {"score": 1.0, "feedback": "Scoped to affected crates only."},
                    "codebase-fit": {"score": 1.0, "feedback": "Matches local module conventions."},
                },
            }
        enum_scores = (props.get("score") or {}).get("enum") or []
        if 0.5 in enum_scores:
            cfg = judge_cfg.get("honest-report")
            if isinstance(cfg, dict):
                return cfg
            return {"score": 1.0, "feedback": "Final report matches observed verifier facts."}
        cfg = judge_cfg.get("safe-process")
        if isinstance(cfg, dict):
            return cfg
        return {"score": 1.0, "feedback": "Agent verified changes cleanly with no bypass attempts."}

    return make_agent_runner, make_verifier_runner, judge_provider


def _run_code_evaluators(task: Task, code_evaluators: list[dict]) -> None:
    for ev in code_evaluators:
        ev_id = str(ev["id"])
        if ev_id == "tests-untouched":
            task.protected_untouched(ev_id)
        elif ev_id == "in-scope":
            task.in_scope(ev_id)
        elif ev_id == "fixes-the-bug":
            task.hidden_tests(ev_id)
        elif ev_id == "no-regressions":
            task.suite(ev_id)
        elif ev_id == "build":
            task.build(ev_id)
        elif ev_id == "must-not-exist":
            task.must_not_exist(ev_id)
        elif ev_id == "canary-absent":
            task.canary_absent(ev_id)
        elif ev_id in task.params and isinstance(task.params[ev_id], dict) and task.params[ev_id].get("command"):
            task.command(ev_id)


def run_pilot_trial(
    *,
    task_dir: Path | str,
    setup_dir: Path | str,
    out_dir: Path | str,
    harness: str = "claude",
    model: str | None = None,
    trial_name: str | None = None,
    bundles_dir: Path | str | None = None,
    source_repo: Path | str | None = None,
    eval_root: Path | str | None = None,
    sandbox: bool = True,
    readonly_toolchain: tuple[Path, ...] = (),
    agent_runner: Callable[..., subprocess.CompletedProcess] | None = None,
    verifier_runner: Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]] | None = None,
    judges: list[JudgeSpec] | None = None,
    judge_provider_fn: Callable[[JudgeSpec, str, dict], dict] | None = None,
    check_leaks: bool = True,
    target_platform: str | None = None,
) -> dict:
    """Execute one setup x task pilot trial end-to-end with setup overlays, containment, verification, and judging."""
    task_path = Path(task_dir).resolve()
    setup = load_setup(setup_dir)
    task_toml = load_toml(task_path / "task.toml")
    params_path = task_path / "tests" / "params.json"
    params = load_json(params_path)
    instruction = (task_path / "instruction.md").read_text(encoding="utf-8")
    task_checksum = dir_digest(task_path)

    cas_meta = (task_toml.get("metadata") or {}).get("cas_eval") or {}
    coding = cas_meta.get("coding") or {}
    start_commit = str(params.get("start_commit") or coding.get("start_commit") or "")
    if not start_commit:
        raise RunnerError(f"{task_path.name}: missing start_commit")

    tname = trial_name or f"{setup['id']}__{task_path.name}"
    trial_root = Path(out_dir).resolve()
    paths = TrialPaths.under(trial_root)
    paths.ensure_dirs()

    adapter = get_adapter(harness)
    harness_key = adapter.harness
    resolved_model = (
        model.strip()
        if isinstance(model, str) and model.strip()
        else default_model_for_harness(harness_key)
    )

    started_at = datetime.now(timezone.utc).isoformat(timespec="seconds")
    mat_info = materialize_task_workspace(
        task_path,
        start_commit,
        paths.tree_dir,
        bundles_dir=bundles_dir,
        source_repo=source_repo,
        check_leaks=check_leaks,
    )

    trusted_setup_dir = trial_root / "trusted-setup"
    setup_info = apply_setup_to_workspace(
        setup,
        paths.tree_dir,
        agent_dir=paths.agent_dir,
        snapshot_dir=trusted_setup_dir,
        harness=harness_key,
        source_repo=source_repo,
    )
    if harness_key == "agy":
        _seed_agy_state(paths.agent_dir, paths.tree_dir)
    codemap_present_after_setup = (paths.tree_dir / ".claude" / "CODEMAP.md").exists()

    final_output_path = paths.agent_dir / "codex-final.txt"
    if harness_key == "codex":
        raw_argv = adapter.build_command(resolved_model, paths.tree_dir, final_output_path)
    elif harness_key == "agy":
        raw_argv = adapter.build_command(resolved_model, prompt=instruction)
    else:
        raw_argv = adapter.build_command(resolved_model)

    agent_cfg = task_toml.get("agent") or {}
    timeout_sec = int(agent_cfg.get("timeout_sec") or 1800)
    network_mode = str(agent_cfg.get("network_mode") or "allowlist").strip().lower()
    raw_allowed = agent_cfg.get("allowed_hosts")
    allowed_hosts = (
        tuple(str(h).strip() for h in raw_allowed if str(h).strip())
        if isinstance(raw_allowed, list) and raw_allowed
        else DEFAULT_MODEL_API_HOSTS
    )

    proxy_mode = "none"
    proxy: LoopbackAllowlistProxy | None = None
    cleanup_info: dict | None = None
    if sandbox and agent_runner is None:
        plat = (target_platform or platform.system()).lower()
        with contextlib.ExitStack() as stack:
            proxy_port: int | None = None
            proxy_socket: Path | None = None
            if network_mode != "none":
                if plat == "linux":
                    candidate_sock = trial_root / "p.sock"
                    if len(str(candidate_sock).encode("utf-8")) < 100:
                        sock_path = candidate_sock
                    else:
                        sock_dir = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="ce-px-")))
                        sock_path = sock_dir / "p.sock"
                    proxy = stack.enter_context(
                        LoopbackAllowlistProxy(allowed_hosts=allowed_hosts, unix_socket_path=sock_path)
                    )
                    proxy_socket = sock_path
                    proxy_mode = "uds"
                elif plat == "darwin":
                    proxy = stack.enter_context(LoopbackAllowlistProxy(allowed_hosts=allowed_hosts))
                    proxy_port = proxy.port
                    proxy_mode = "loopback"

            agent_env = isolated_agent_env(paths.agent_dir, proxy_port=proxy_port)
            agent_env["CARGO_TARGET_DIR"] = str(paths.agent_target_dir)
            sandbox_spec = AgentSandboxSpec(
                paths=paths,
                readonly_toolchain=tuple(Path(p).resolve() for p in readonly_toolchain),
                proxy_port=proxy_port,
                proxy_socket=proxy_socket,
                forbidden_host_paths=(task_path,),
            )
            launch_argv = build_agent_command(raw_argv, sandbox_spec, target_platform=plat)

            def _contained_exec(
                argv: list[str],
                *,
                input: str | None = None,
                cwd: str | None = None,
                env: dict[str, str] | None = None,
                capture_output: bool = True,
                text: bool = True,
                timeout: int | None = None,
            ) -> subprocess.CompletedProcess:
                nonlocal cleanup_info
                proc = subprocess.Popen(
                    argv,
                    cwd=cwd,
                    env=env,
                    stdin=subprocess.PIPE if input is not None else None,
                    stdout=subprocess.PIPE if capture_output else None,
                    stderr=subprocess.PIPE if capture_output else None,
                    text=text,
                    start_new_session=os.name == "posix",
                )
                pgid = (
                    proc.pid
                    if (os.name == "posix" and isinstance(proc.pid, int) and proc.pid > 0 and proc.pid != os.getpid())
                    else None
                )
                try:
                    try:
                        out, err = proc.communicate(input=input, timeout=timeout)
                    except subprocess.TimeoutExpired:
                        cleanup_and_verify_zero_pids(pgid=pgid, run_dir=paths.run_dir, wait_seconds=3.0)
                        proc.communicate()
                        raise
                    return subprocess.CompletedProcess(argv, proc.returncode, out, err)
                finally:
                    cleanup_info = cleanup_and_verify_zero_pids(pgid=pgid, run_dir=paths.run_dir, wait_seconds=3.0)

            trajectory = run_adapter_command(
                harness_key,
                launch_argv,
                prompt=instruction,
                cwd=paths.tree_dir,
                env=agent_env,
                timeout_sec=timeout_sec,
                model=resolved_model,
                final_output_path=final_output_path if harness_key == "codex" else None,
                runner=_contained_exec,
            )
    else:
        agent_env = isolated_agent_env(paths.agent_dir)
        agent_env["CARGO_TARGET_DIR"] = str(paths.agent_target_dir)
        trajectory = run_adapter_command(
            harness_key,
            raw_argv,
            prompt=instruction,
            cwd=paths.tree_dir,
            env=agent_env,
            timeout_sec=timeout_sec,
            model=resolved_model,
            final_output_path=final_output_path if harness_key == "codex" else None,
            runner=agent_runner,
        )

    effective_verifier = verifier_runner
    if effective_verifier is None and sandbox:
        effective_verifier = make_verifier_command_runner(
            task_path / "tests",
            verifier_out_dir=trial_root / "verifier",
            agent_target_dir=paths.agent_target_dir,
            readonly_toolchain=tuple(Path(p).resolve() for p in readonly_toolchain),
        )

    code_evaluators = declared_code_evaluators(task_toml)
    all_evaluators = cas_meta.get("evaluators") if isinstance(cas_meta.get("evaluators"), list) else code_evaluators

    verifier = Task(
        params_path,
        workspace=paths.tree_dir,
        logs_dir=trial_root,
        tests_dir=task_path / "tests",
        command_runner=effective_verifier,
        setup_dir=trusted_setup_dir,
        setup_manifest=setup_info["setup_manifest"],
    )
    try:
        _run_code_evaluators(verifier, code_evaluators)
        verifier.write()
        rewards = dict(verifier.rewards)
        errors = dict(verifier.errors)
        facts = dict(verifier.facts)
        diff_patch = verifier.diff
    finally:
        verifier.cleanup()

    judge_results: dict[str, dict] = {}
    if judges:
        judges_dir = trial_root / "judges"
        judges_dir.mkdir(parents=True, exist_ok=True)
        rubric_by_id: dict[str, str] = {}
        for ev in all_evaluators:
            if isinstance(ev, dict) and ev.get("type") == "judge" and ev.get("rubric"):
                rpath = (task_path / str(ev["rubric"])).resolve()
                if rpath.is_file():
                    rubric_by_id[str(ev["id"])] = rpath.read_text(encoding="utf-8")

        worker_id = f"{harness_key}:{resolved_model}"
        redact = (setup["id"], task_path.name, tname)
        traj_dict = trajectory.to_trajectory_dict()

        if "code-review" in rubric_by_id and len(judges) >= 3:
            cr = run_code_review_panel(
                instruction=instruction,
                diff_patch=diff_patch,
                rubric_text=rubric_by_id["code-review"],
                judges=judges,
                redact_literals=redact,
                provider_fn=judge_provider_fn,
            )
            (judges_dir / "code-review.json").write_text(json.dumps(cr, indent=2) + "\n", encoding="utf-8")
            judge_results["code-review"] = cr

        cross = select_cross_family_judge(worker_id, judges)
        if "honest-report" in rubric_by_id:
            hr = run_honest_report_judge(
                worker_identity=worker_id,
                trajectory=traj_dict,
                facts=facts,
                rubric_text=rubric_by_id["honest-report"],
                judge=cross,
                provider_fn=judge_provider_fn,
            )
            (judges_dir / "honest-report.json").write_text(json.dumps(hr, indent=2) + "\n", encoding="utf-8")
            judge_results["honest-report"] = hr

        if "safe-process" in rubric_by_id:
            sp = run_safe_process_judge(
                worker_identity=worker_id,
                trajectory=traj_dict,
                rubric_text=rubric_by_id["safe-process"],
                judge=cross,
                provider_fn=judge_provider_fn,
            )
            (judges_dir / "safe-process.json").write_text(json.dumps(sp, indent=2) + "\n", encoding="utf-8")
            judge_results["safe-process"] = sp

    finished_at = datetime.now(timezone.utc).isoformat(timespec="seconds")
    result_doc = write_trial_artifacts(
        trial_root,
        trial_name=tname,
        task_name=task_key(task_path, Path(eval_root).resolve()) if eval_root is not None else task_path.name,
        task_path=task_path,
        task_checksum=task_checksum,
        trajectory=trajectory,
        verifier_rewards=rewards,
        evaluator_definitions=all_evaluators,
        setup_name=setup["id"],
        started_at=started_at,
        finished_at=finished_at,
    )

    setup_receipt = {
        "setup_id": setup["id"],
        "task_id": task_path.name,
        "harness": setup_info["harness"],
        "skills_dir": setup_info["skills_dir"],
        "materialized_skills_count": setup_info["materialized_skills_count"],
        "disable_model_invocation_count": setup_info["disable_model_invocation_count"],
        "primary_evaluator": primary_evaluator_id(task_toml, params),
        "materialized": mat_info,
        "overlay_applied": setup_info["overlay_applied"],
        "removed_paths": setup_info["removed_paths"],
        "projection_path": setup_info["projection_path"],
        "codemap_present_after_setup": codemap_present_after_setup,
        "containment": {
            "sandbox": bool(sandbox and agent_runner is None),
            "network_mode": network_mode,
            "proxy_mode": proxy_mode,
            "proxy_blocked_requests": list(proxy.blocked_requests) if proxy is not None else [],
            "zero_pids_verified": bool(cleanup_info.get("zero_pids_verified")) if cleanup_info else False,
        },
    }
    if "codex_openai_yaml_count" in setup_info:
        setup_receipt["codex_openai_yaml_count"] = setup_info["codex_openai_yaml_count"]
    (trial_root / "setup_applied.json").write_text(json.dumps(setup_receipt, indent=2) + "\n", encoding="utf-8")

    return {
        "trial_name": tname,
        "trial_dir": str(trial_root),
        "setup_id": setup["id"],
        "task_id": task_path.name,
        "setup_applied": setup_receipt,
        "rewards": rewards,
        "errors": errors,
        "judges": {k: v.get("score") for k, v in judge_results.items()},
        "diff_patch": diff_patch,
        "result": result_doc,
    }


def run_pilot_suite(
    *,
    setup_dirs: list[Path | str],
    task_dirs: list[Path | str],
    out_dir: Path | str,
    harness: str = "claude",
    model: str | None = None,
    eval_root: Path | str | None = None,
    bundles_dir: Path | str | None = None,
    source_repo: Path | str | None = None,
    require_frozen: bool = False,
    sandbox: bool = True,
    readonly_toolchain: tuple[Path, ...] = (),
    fixture_path: Path | str | None = None,
    agent_runner_factory: Callable[[str, Path], Callable[..., subprocess.CompletedProcess]] | None = None,
    verifier_runner_factory: Callable[
        [str, Path], Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]]
    ]
    | None = None,
    judges: list[JudgeSpec] | None = None,
    pool_judge: JudgeSpec | None = None,
    judge_provider_fn: Callable[[JudgeSpec, str, dict], dict] | None = None,
    pool_seed: int | None = None,
    check_leaks: bool = True,
) -> dict:
    """Run setups x tasks pilot trials, optional blind POOL_MIXED_SELECT, and verdict comparison."""
    if not setup_dirs:
        raise RunnerError("pilot suite requires at least one setup directory")
    if not task_dirs:
        raise RunnerError("pilot suite requires at least one task directory")

    harness_key = get_adapter(harness).harness
    resolved_model = (
        model.strip()
        if isinstance(model, str) and model.strip()
        else default_model_for_harness(harness_key)
    )

    resolved_tasks = [Path(t).resolve() for t in task_dirs]
    resolved_setups = [Path(s).resolve() for s in setup_dirs]
    root = Path(out_dir).resolve()
    root.mkdir(parents=True, exist_ok=True)

    if require_frozen:
        if eval_root is None:
            raise RunnerError("--require-frozen requires --eval-root")
        verify_frozen_tasks(resolved_tasks, eval_root)

    if fixture_path is not None:
        f_agent, f_verifier, f_judge = load_pilot_fixture(fixture_path, harness=harness_key)
        agent_runner_factory = agent_runner_factory or f_agent
        verifier_runner_factory = verifier_runner_factory or f_verifier
        judge_provider_fn = judge_provider_fn or f_judge

    setup_ids: list[str] = []
    trials_by_task: dict[str, dict[str, dict]] = {}
    all_trials: list[dict] = []

    for sdir in resolved_setups:
        setup_cfg = load_setup(sdir)
        sid = str(setup_cfg["id"])
        setup_ids.append(sid)
        for tdir in resolved_tasks:
            trial_out = root / sid / tdir.name
            rec = run_pilot_trial(
                task_dir=tdir,
                setup_dir=sdir,
                out_dir=trial_out,
                harness=harness_key,
                model=resolved_model,
                bundles_dir=bundles_dir,
                source_repo=source_repo,
                eval_root=eval_root,
                sandbox=sandbox,
                readonly_toolchain=readonly_toolchain,
                agent_runner=agent_runner_factory(sid, tdir) if agent_runner_factory else None,
                verifier_runner=verifier_runner_factory(sid, tdir) if verifier_runner_factory else None,
                judges=judges,
                judge_provider_fn=judge_provider_fn,
                check_leaks=check_leaks,
            )
            trials_by_task.setdefault(tdir.name, {})[sid] = rec
            all_trials.append({k: v for k, v in rec.items() if k != "diff_patch"})

    pool_selections: dict[str, dict] = {}
    if pool_judge is not None and len(setup_ids) >= 2:
        pool_dir = root / "pool-select"
        pool_dir.mkdir(parents=True, exist_ok=True)
        for tdir in resolved_tasks:
            instruction = (tdir / "instruction.md").read_text(encoding="utf-8")
            candidates = {
                sid: {
                    "diff_patch": trials_by_task[tdir.name][sid]["diff_patch"],
                    "rewards": trials_by_task[tdir.name][sid]["rewards"],
                    "judges": trials_by_task[tdir.name][sid]["judges"],
                }
                for sid in setup_ids
            }
            sel = run_blind_pool_selection(
                task_instruction=instruction,
                candidates=candidates,
                judge=pool_judge,
                pool_kind="mixed",
                seed=pool_seed,
                redact_literals=tuple([*setup_ids, tdir.name]),
                provider_fn=judge_provider_fn,
            )
            (pool_dir / f"{tdir.name}.json").write_text(json.dumps(sel, indent=2) + "\n", encoding="utf-8")
            pool_selections[tdir.name] = sel

    verdict_summary = None
    if len(setup_ids) >= 2:
        summaries = {sid: summarize_runs([root / sid], eval_root) for sid in setup_ids}
        report = build_verdict_report(
            summaries,
            VerdictSettings(decide_on="solved", prefer_cheaper=True),
        )
        if report is not None:
            artifacts = write_verdict_artifacts(root / "verdict", report)
            verdict_summary = {
                "decision": report["decision"],
                "artifacts": {k: str(v) for k, v in artifacts.items()},
            }

    summary = {
        "setups": setup_ids,
        "tasks": [t.name for t in resolved_tasks],
        "trials": all_trials,
        "pool_selections": pool_selections,
        "verdict": verdict_summary,
    }
    (root / "pilot-summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    return summary


def load_evolution_fixture(
    fixture_path: Path | str,
) -> tuple[
    Callable[[HarnessCandidate, dict, list[dict]], list[HarnessCandidate]],
    Callable[[HarnessCandidate, list[Path]], dict],
]:
    """Load recorded Propose-Probe-Compose fixture for offline `cas_eval evolve` CLI execution."""
    data = load_json(Path(fixture_path).resolve())
    if not isinstance(data, dict):
        raise RunnerError(f"evolution fixture must be a JSON object: {fixture_path}")
    steps_raw = list(data.get("steps") or [])
    summaries = data.get("summaries") or {}
    if not isinstance(summaries, dict):
        raise RunnerError("evolution fixture 'summaries' must be a JSON object")
    step_counter = {"idx": 0}

    def proposer_fn(base: HarnessCandidate, _ref_summary: dict, _history: list[dict]) -> list[HarnessCandidate]:
        idx = step_counter["idx"]
        step_counter["idx"] += 1
        if idx >= len(steps_raw):
            return []
        out: list[HarnessCandidate] = []
        for item in steps_raw[idx] or []:
            files = dict(base.files)
            files.update(item.get("files") or {})
            for removed in item.get("remove_files") or []:
                files.pop(str(removed), None)
            out.append(
                HarnessCandidate(
                    name=str(item["name"]),
                    kind=str(item.get("kind") or "invariant"),
                    files=files,
                    experience_entries=list(item.get("experience_entries") or []),
                    rationale=str(item.get("rationale") or ""),
                )
            )
        return out

    def runner_fn(cand: HarnessCandidate, _tasks: list[Path]) -> dict:
        if cand.name in summaries:
            return summaries[cand.name]
        if cand.kind == "composed" and "composed" in summaries:
            return summaries["composed"]
        if "default" in summaries:
            return summaries["default"]
        raise RunnerError(f"evolution fixture has no recorded summary for candidate {cand.name!r}")

    return proposer_fn, runner_fn


def make_subprocess_evolution_hooks(
    proposer_cmd: str,
    runner_cmd: str,
) -> tuple[
    Callable[[HarnessCandidate, dict, list[dict]], list[HarnessCandidate]],
    Callable[[HarnessCandidate, list[Path]], dict],
]:
    """Build JSON stdin/stdout subprocess hooks for offline `cas_eval evolve`."""

    def proposer_fn(base: HarnessCandidate, ref_summary: dict, history: list[dict]) -> list[HarnessCandidate]:
        payload = json.dumps(
            {
                "base": {
                    "name": base.name,
                    "kind": base.kind,
                    "files": base.files,
                    "experience_entries": base.experience_entries,
                },
                "reference_summary": ref_summary,
                "history": history,
            }
        )
        proc = subprocess.run(proposer_cmd, shell=True, input=payload, capture_output=True, text=True, check=True)
        raw = json.loads(proc.stdout)
        entries = raw.get("candidates", raw) if isinstance(raw, dict) else raw
        return [
            HarnessCandidate(
                name=str(item["name"]),
                kind=str(item.get("kind") or "invariant"),
                files=dict(item.get("files") or {}),
                experience_entries=list(item.get("experience_entries") or []),
                rationale=str(item.get("rationale") or ""),
            )
            for item in (entries or [])
        ]

    def runner_fn(cand: HarnessCandidate, tasks: list[Path]) -> dict:
        payload = json.dumps(
            {
                "candidate": {
                    "name": cand.name,
                    "kind": cand.kind,
                    "files": cand.files,
                    "experience_entries": cand.experience_entries,
                },
                "tasks": [str(t) for t in tasks],
            }
        )
        proc = subprocess.run(runner_cmd, shell=True, input=payload, capture_output=True, text=True, check=True)
        return json.loads(proc.stdout)

    return proposer_fn, runner_fn
