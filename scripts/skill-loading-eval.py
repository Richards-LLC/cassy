#!/usr/bin/env python3
"""Measure whether agents open the skills they must not miss. Run by hand, never in CI.

    python3 scripts/skill-loading-eval.py                 # Codex, then Claude Code
    python3 scripts/skill-loading-eval.py --harness codex --skill violet
    python3 scripts/skill-loading-eval.py --self-test     # offline, no model calls

Each prompt gets one fresh read-only session in the main checkout, set up as a
supervisor sees it: every skill listed once, with its description. The session
is stopped when it opens the expected skill, ends its turn, or takes MAX_STEPS
tool steps. Hooks, MCP servers, connectors and secrets are withheld, so a
session cannot post, push or reach a vault.
"""

import argparse
from collections import namedtuple
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import threading
import tomllib

REPO = Path(__file__).resolve().parents[1]
PROMPTS = REPO / "scripts/fixtures/skill-loading-prompts.tsv"
MAX_STEPS = 8
MAX_ERRORS = 3  # then stop, so a dead or exhausted account is not called again
NOT_RUN = "not run"
TIMEOUT_SECS = 180
CODEX_STEPS = {"command_execution", "mcp_tool_call", "web_search", "file_change"}
Case = namedtuple("Case", "skill should_load prompt")


def parse_prompts(text):
    cases = []
    for line in text.splitlines():
        if line and not line.startswith("#"):
            skill, expected, prompt = line.split("\t")
            cases.append(Case(skill, {"yes": True, "no": False}[expected], prompt))
    return cases


def child_env(**extra):
    """No tokens, and no gateway or session settings from the calling agent."""
    return {k: os.environ[k] for k in ("HOME", "PATH", "USER", "LANG", "TERM") if k in os.environ} | extra


# --- Codex -----------------------------------------------------------------

def codex_flags(cwd, codex_home):
    """The skill-listing flags Cassy gives a Codex supervisor (list_each_skill_once
    in crates/cas-mux/src/backend/codex.rs), with everything that can write off."""
    depth = next((i for i, d in enumerate([cwd, *cwd.parents]) if (d / ".git").exists()), 0)
    project = [cwd, *cwd.parents][: depth + 1]
    roots = [d / ".codex/skills" for d in project]
    roots += [codex_home / "skills", Path.home() / ".agents/skills"]
    roots += [d / ".agents/skills" for d in project]
    seen, kept, repeats = set(), set(), []
    for root in roots:
        for file in sorted(root.glob("*/SKILL.md")):
            name, real = file.parent.name, file.resolve()
            if real in kept:
                continue
            if name in seen:
                repeats.append(f"{{path={json.dumps(str(real))},enabled=false}}")
            else:
                seen.add(name)
                kept.add(real)
    servers = set()
    for config in [codex_home / "config.toml", *(d / ".codex/config.toml" for d in [cwd, *cwd.parents])]:
        if config.is_file():
            servers |= set(tomllib.loads(config.read_text()).get("mcp_servers", {}))
    settings = [
        "features.omit_skill_descriptions=false",
        f"skills.config=[{','.join(repeats)}]",
        'approval_policy="never"',
        *(f"features.{name}=false" for name in ("hooks", "apps", "plugins")),
        *(f"mcp_servers.{name}.enabled=false" for name in sorted(servers)),
    ]
    return [arg for setting in settings for arg in ("-c", setting)]


def codex_command(cwd, prompt):
    home = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
    command = ["codex", "exec", "--json", "--ephemeral", "-s", "read-only", "-C", str(cwd)]
    return command + codex_flags(cwd, home) + [prompt], child_env(CODEX_HOME=str(home))


def names_skill_file(text, skill):
    """True if the text names <skill>/SKILL.md, after shell brace expansion."""
    braces = re.search(r"([^\s{}]*)\{([^{}\s]*,[^{}\s]*)\}([^\s{}]*)", text)
    if braces:
        before, options, after = braces.groups()
        expanded = " ".join(before + option + after for option in options.split(","))
        return names_skill_file(text[: braces.start()] + expanded + text[braces.end():], skill)
    return re.search(rf"(?<![\w.-]){re.escape(skill)}/SKILL\.md", text) is not None


def codex_event(event, skill):
    """(opened the skill, tool steps, turn finished, error text)"""
    kind, item = event.get("type"), event.get("item", {})
    retrying = str(event.get("message", "")).startswith("Reconnecting")
    if kind == "turn.failed" or (kind == "error" and not retrying):
        return False, 0, False, json.dumps(event)[:300]
    step = kind == "item.started" and item.get("type") in CODEX_STEPS
    opened = step and names_skill_file(json.dumps(item.get("command") or item.get("arguments") or ""), skill)
    return opened, int(step), kind == "turn.completed", None


# --- Claude Code -----------------------------------------------------------

def claude_gate(status_json, allowlist):
    """The hard account gate from cli-routing: None if approved, else the refusal."""
    try:
        status = json.loads(status_json)
        email = str(status.get("email") or "").lower()
    except (ValueError, AttributeError):
        return "claude auth status did not return a JSON object"
    if status.get("loggedIn") is not True:
        return "the profile is not logged in"
    if status.get("authMethod") != "claude.ai" or status.get("apiProvider") != "firstParty":
        return "the profile is not a first-party claude.ai login"
    if email not in allowlist:
        return "the account is not in release.claude_account_allowlist"
    return None


def claude_profile(cwd, config_dir):
    """The approved profile directory, or exit. Never tries a second account."""
    listed = subprocess.run(["cas", "config", "get", "release.claude_account_allowlist"],
                            cwd=cwd, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    allowlist = re.findall(r"[^\s,\"'\[\]]+@[^\s,\"'\[\]]+", listed.stdout.lower()) if listed.returncode == 0 else []
    if not allowlist:
        sys.exit("Claude Code not run: release.claude_account_allowlist is empty or unreadable")
    profile = config_dir or Path.home() / f".claude-{allowlist[0]}"
    probe = subprocess.run(["claude", "auth", "status", "--json"], env=child_env(CLAUDE_CONFIG_DIR=str(profile)),
                           cwd=cwd, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    refusal = claude_gate(probe.stdout, allowlist)
    if refusal:
        sys.exit(f"Claude Code not run: {refusal} ({profile})")
    return profile


def claude_command(cwd, prompt, profile):
    tools = "Skill,Read,Grep,Glob"
    command = ["claude", "-p", "--output-format", "stream-json", "--verbose", "--no-session-persistence",
               "--strict-mcp-config", "--permission-mode", "dontAsk", f"--tools={tools}", f"--allowedTools={tools}",
               "--settings", '{"disableAllHooks":true,"autoMemoryEnabled":false}', "--", prompt]
    return command, child_env(CLAUDE_CONFIG_DIR=str(profile))


def claude_event(event, skill):
    """(opened the skill, tool steps, turn finished, error text)"""
    if event.get("type") == "result":
        error = json.dumps(event)[:300] if event.get("is_error") else None
        return False, 0, not error, error
    if event.get("type") != "assistant":
        return False, 0, False, None
    calls = [b for b in event["message"]["content"] if b.get("type") == "tool_use"]
    opened = any(c["input"].get("skill") == skill if c["name"] == "Skill"
                 else names_skill_file(str(c["input"].get("file_path", "")), skill) for c in calls)
    return opened, len(calls), False, None


# --- Running and scoring ---------------------------------------------------

def judge(lines, read_event, skill):
    """True if the session opened the skill, False if not, or the error text."""
    steps = 0
    for line in lines:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        opened, new_steps, finished, error = read_event(event, skill)
        steps += new_steps
        if opened:
            return True
        if error:
            return error
        if finished or steps >= MAX_STEPS:
            return False
    return "the session stopped before finishing its turn"


def run_case(case, cwd, command, env, read_event):
    process = subprocess.Popen(command, cwd=cwd, env=env, text=True, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, start_new_session=True)

    def stop():
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass

    timer = threading.Timer(TIMEOUT_SECS, stop)
    timer.start()
    try:
        return judge(process.stdout, read_event, case.skill)
    finally:
        timer.cancel()
        stop()
        process.wait()


def run_all(run, cases, jobs):
    errors = []

    def guarded(case):
        if len(errors) >= MAX_ERRORS:
            return NOT_RUN
        result = run(case)
        if isinstance(result, str):
            errors.append(result)
        return result

    with ThreadPoolExecutor(jobs) as pool:
        return list(pool.map(guarded, cases))


def report(harness, cases, results):
    """Print one line per skill, then every failing prompt. Returns the failure count."""
    print(f"\n{harness}\n{'skill':<22}{'should load, did':>18}{'should not, did not':>22}{'errors':>8}")
    for skill in dict.fromkeys(case.skill for case in cases):
        def score(should_load):
            got = [r for c, r in zip(cases, results) if c.skill == skill and c.should_load == should_load]
            return f"{sum(r is should_load for r in got)}/{len(got)}"
        errors = sum(isinstance(r, str) for c, r in zip(cases, results) if c.skill == skill)
        print(f"{skill:<22}{score(True):>18}{score(False):>22}{errors:>8}")
    failures = [(c, r) for c, r in zip(cases, results) if r is not c.should_load]
    if NOT_RUN in results:
        print(f"  stopped after {MAX_ERRORS} errors; {results.count(NOT_RUN)} prompts not run")
    for case, result in failures:
        if result == NOT_RUN:
            continue
        label = f"ERROR {result}" if isinstance(result, str) else "loaded, should not" if result else "did not load"
        print(f"  {case.skill}: {label}: {case.prompt}")
    return len(failures)


def self_test():
    cases = parse_prompts(PROMPTS.read_text())
    for skill in {c.skill for c in cases}:
        expected = [c.should_load for c in cases if c.skill == skill]
        assert 10 <= len(expected) <= 20 and 0.2 <= expected.count(False) / len(expected) <= 0.3, skill

    def codex(command):
        return json.dumps({"type": "item.started", "item": {"type": "command_execution", "command": command}})

    def claude(name, **args):
        return json.dumps({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": name, "input": args}]}})

    done = '{"type":"turn.completed"}'
    result = '{"type":"result","is_error":false}'
    for lines, reader, want in [
        ([codex("cat .codex/skills/{cas-search,violet}/SKILL.md")], codex_event, True),
        ([codex("cat .codex/skills/vi{olet,sion}/SKILL.md")], codex_event, True),
        ([codex("cat .codex/skills/{violet-extra,my-violet}/SKILL.md"), done], codex_event, False),
        ([codex("ls")] * MAX_STEPS, codex_event, False),
        ([claude("Skill", skill="violet")], claude_event, True),
        ([claude("Read", file_path="/x/skills/violet/SKILL.md")], claude_event, True),
        ([claude("Skill", skill="cas-search"), result], claude_event, False),
    ]:
        assert judge(lines, reader, "violet") is want, lines
    # A session that dies must never count as "did not load".
    for lines, reader in [([], codex_event), (['{"type":"turn.failed"}'], codex_event),
                          (['{"type":"result","is_error":true}'], claude_event)]:
        assert isinstance(judge(lines, reader, "violet"), str), lines
    sample = [Case("violet", True, "a"), Case("violet", True, "b"), Case("violet", False, "c"), Case("violet", False, "d")]
    assert report("self-test sample", sample, [True, False, True, "died"]) == 3

    assert judge(['{"type":"error","message":"Reconnecting... 1/5"}', done], codex_event, "violet") is False
    assert run_all(lambda case: "died", sample * 2, 1) == ["died"] * MAX_ERRORS + [NOT_RUN] * (8 - MAX_ERRORS)

    good = {"loggedIn": True, "authMethod": "claude.ai", "apiProvider": "firstParty", "email": "Ok@example.com"}
    assert claude_gate(json.dumps(good), ["ok@example.com"]) is None
    for bad in [{"loggedIn": False}, {"authMethod": "oauth_token"}, {"apiProvider": "bedrock"},
                {"email": "other@example.com"}, {"email": None}]:
        assert claude_gate(json.dumps(good | bad), ["ok@example.com"]), bad
    for status, allowed in [(json.dumps(good), []), ("", ["ok@example.com"]), ("[]", ["ok@example.com"])]:
        assert claude_gate(status, allowed)
    print("\nself-test passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--harness", choices=["codex", "claude"], help="default: both")
    parser.add_argument("--skill", help="only this skill's prompts")
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--claude-config-dir", type=Path, help="default: ~/.claude-<first allowlisted address>")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    cases = [c for c in parse_prompts(PROMPTS.read_text()) if args.skill in (None, c.skill)]
    if not cases:
        parser.error(f"no prompts for {args.skill}")
    # Worktrees do not carry the installed skills; the main checkout does.
    git_dir = subprocess.check_output(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], cwd=REPO, text=True)
    cwd = Path(git_dir.strip()).parent

    failures = 0
    for name in [args.harness] if args.harness else ["codex", "claude"]:
        if name == "claude":
            profile = claude_profile(cwd, args.claude_config_dir)

        def run(case):
            if name == "codex":
                return run_case(case, cwd, *codex_command(cwd, case.prompt), codex_event)
            return run_case(case, cwd, *claude_command(cwd, case.prompt, profile), claude_event)

        failures += report(name, cases, run_all(run, cases, args.jobs))
        sys.stdout.flush()
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
