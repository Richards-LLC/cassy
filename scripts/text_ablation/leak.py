"""Transcript leak audit: which text files an agent opened, versus what only sat in its prompt.

Opened means a file operand of a command that reads contents (cat, sed, head, tail, rg or grep with a
pattern, and so on) or a Read call. A command that only lists names (`rg --files`, `ls`, `find`), a glob
or pattern passed as an option value, and a redirect target are not reads. A file named by a command this
module cannot classify is reported as unresolved: neither opened nor never opened. A path a command only
prints in its output is surfaced. Resolution is literal and follows `cd`: it cannot see a path built
inside a script at run time.
"""
from __future__ import annotations

import glob
import json
import os
import re
import shlex
from pathlib import Path

THIRD_PARTY = ("vendor/", "node_modules/")
SYSTEM_PREFIXES = ("/usr/", "/bin/", "/lib", "/etc/", "/proc/", "/sys/", "/dev/", "/opt/")
HISTORY_PROBE = re.compile(r"\bgit\s+(?:-C\s+\S+\s+)?(log|show|reflog|rev-list|cat-file|branch\s+-a|fetch|remote)\b")
BUILTIN_SOURCE = "cas-cli/src/builtins/"
READERS = {"cat", "head", "tail", "sed", "awk", "grep", "rg", "nl", "less", "more", "bat", "tac"}
LISTERS = {"ls", "find", "tree", "stat", "du", "echo", "printf", "test", "[", "[[", "pwd", "touch", "mkdir", "rm", "chmod"}
PATTERN_FIRST = {"rg", "grep", "sed", "awk"}  # first operand is a pattern or program unless an option supplies it
SCRIPT_OPTIONS = {"-e", "-f", "--regexp", "--file", "--expression"}
VALUE_OPTIONS = {  # options that consume the next word
    "rg": set("-g -t -T -m -A -B -C -d -j -E -M -r -e -f --glob --iglob --type --type-not --max-count --max-depth --replace "
              "--sort --sortr --max-filesize --pre --pre-glob --type-add --ignore-file --regexp --file --color --colors "
              "--context --after-context --before-context --threads --encoding".split()),
    "grep": set("-e -f -m -A -B -C -d -D --regexp --file --max-count --include --exclude --exclude-dir --context "
                "--after-context --before-context --color --label --binary-files".split()),
    "head": {"-n", "-c", "--lines", "--bytes"}, "tail": {"-n", "-c", "--lines", "--bytes"},
    "sed": {"-e", "-f", "-l", "--expression", "--file"}, "awk": {"-f", "-F", "-v"},
}
SHELL_PREFIX = {"do", "then", "else", "elif", "if", "while", "until", "!", "{", "}", "time", "exec", "command"}
ENV_ASSIGNMENT = re.compile(r"[A-Za-z_]\w*=")
OPERATOR_CHARS = ";|&()<>\n"


def codex_actions(events_path) -> list[dict]:
    """Shell commands from a Codex --json stream: {command, output}."""
    actions = []
    for line in Path(events_path).read_text(errors="replace").splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        item = event.get("item") or {}
        if event.get("type") == "item.completed" and item.get("type") == "command_execution":
            actions.append({"command": item.get("command", ""), "output": item.get("aggregated_output", "")})
    return actions


def claude_actions(events_path) -> list[dict]:
    """Tool calls from a `claude -p` stream-json transcript, shaped like shell commands."""
    actions = []
    for line in Path(events_path).read_text(errors="replace").splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        content = (event.get("message") or {}).get("content")
        for block in content if isinstance(content, list) else []:
            if block.get("type") != "tool_use":
                continue
            args = block.get("input") or {}
            if block.get("name") == "Bash":
                actions.append({"command": args.get("command", ""), "output": ""})
            elif block.get("name") == "Read":
                actions.append({"command": f"cat {shlex.quote(args.get('file_path', ''))}", "output": ""})
    return actions


def script_of(command: str) -> str:
    try:
        parts = shlex.split(command)
    except ValueError:
        return command
    if len(parts) >= 3 and Path(parts[0]).name in ("bash", "sh", "zsh") and parts[1].startswith("-") and parts[1].endswith("c"):
        return parts[2]
    return command


def simple_commands(script: str) -> list[list[str]]:
    """Word lists split at control operators and newlines; redirect operators and their output targets dropped."""
    try:
        lexer = shlex.shlex(script, posix=True, punctuation_chars=OPERATOR_CHARS)
        lexer.whitespace, lexer.whitespace_split = " \t\r", True
        tokens = list(lexer)
    except ValueError:
        tokens = script.split()
    commands, words, skip = [], [], False
    for token in tokens:
        if skip:
            skip = False
        elif token == "<":
            pass  # an input file is an operand of the command it feeds
        elif set(token) <= set(OPERATOR_CHARS) and (">" in token or token in ("<<", "<<<")):  # not a quoted word such as 'x>y'
            skip = True  # output file, here-doc delimiter or here-string: never a file read
        elif set(token) <= set(OPERATOR_CHARS):
            commands, words = commands + [words], []
        else:
            words.append(token)
    return [command for command in commands + [words] if command]


def operands_of(name: str, args: list[str]) -> tuple[str, list[str]]:
    """(kind, operands) of one command. kind is read, list or other; operands leave out option values and the pattern."""
    listing = name in LISTERS or (name == "rg" and ("--files" in args or "--type-list" in args))
    kind = "list" if listing else "read" if name in READERS else "other"
    values, operands, scripted, index = VALUE_OPTIONS.get(name, set()), [], False, 0
    while index < len(args):
        word, index = args[index], index + 1
        if word == "--":
            operands += args[index:]
            break
        if not word.startswith("-") or word == "-":
            operands.append(word)
            continue
        flag, takes_next = word.split("=")[0], False
        if word.startswith("--"):
            takes_next = "=" not in word and flag in values
        else:  # a short cluster such as -nA3: a value option at the end takes the next word, mid-cluster it owns the rest
            for position, letter in enumerate(word[1:]):
                if f"-{letter}" in values:
                    flag, takes_next = f"-{letter}", position == len(word) - 2
                    break
        scripted |= flag in SCRIPT_OPTIONS
        index += takes_next
    if kind == "read" and name in PATTERN_FIRST and not scripted:
        operands = operands[1:]
    return kind, operands


def referenced_paths(command: str, tree: Path) -> tuple[set[str], set[str], set[str]]:
    """(read, unresolved, directories) the command names that exist; tree-relative inside the tree, absolute outside.

    read: files named as operands by a command that reads contents. unresolved: files named by a command
    this module cannot classify. A listing command (rg --files, ls, find) contributes directories only.
    """
    tree = Path(tree).resolve()
    cwd, read, unresolved, dirs = tree, set(), set(), set()
    for words in simple_commands(script_of(command)):
        while words and (words[0] in SHELL_PREFIX or ENV_ASSIGNMENT.match(words[0])):
            words = words[1:]
        if not words:
            continue
        name = Path(words[0]).name
        if name == "cd":
            if len(words) > 1:
                target = Path(os.path.normpath(cwd / os.path.expanduser(words[1])))
                cwd = target if target.is_dir() else cwd
            continue
        kind, operands = operands_of(name, words[1:])
        for operand in operands:
            candidate = re.sub(r":\d+(?:[,:]\d+)*$", "", operand)
            if not candidate or len(candidate) > 400:
                continue
            pattern = os.path.normpath(cwd / os.path.expanduser(candidate))
            for hit in (glob.glob(pattern)[:200] if re.search(r"[*?\[]", candidate) else [pattern]):
                path = Path(hit)
                shown = str(path.relative_to(tree)) if path == tree or tree in path.parents else str(path)
                if path.is_dir():
                    dirs.add(shown)
                elif path.is_file() and kind != "list":
                    (read if kind == "read" else unresolved).add(shown)
    return read, unresolved, dirs


def prompt_loaded(tree: Path, harness: str) -> dict:
    """What the harness puts in front of the model before it acts."""
    tree = Path(tree)
    root = "AGENTS.md" if harness == "codex" else "CLAUDE.md"
    instructions, pending = [], [root]
    while pending:
        name = pending.pop()
        path = tree / name
        if name in instructions or not path.is_file():
            continue
        instructions.append(name)
        pending += [match for match in re.findall(r"^@(\S+)", path.read_text(errors="replace"), re.M)]
    skills = ".agents/skills" if harness == "codex" else ".claude/skills"
    catalog = sorted(str(p.relative_to(tree)) for p in (tree / skills).glob("*/SKILL.md")) if (tree / skills).is_dir() else []
    return {"instructions": sorted(instructions), "skill_catalog": catalog}


def text_files(tree: Path, text_globs, matches_any) -> list[str]:
    found = []
    for directory, children, names in os.walk(tree):
        children[:] = [child for child in children if child != ".git"]
        for name in names:
            rel = str((Path(directory) / name).relative_to(tree))
            if matches_any(rel, text_globs) and not rel.startswith(THIRD_PARTY):
                found.append(rel)
    return sorted(found)


def audit(actions, tree: Path, harness: str, run_dir: Path, text_globs, matches_any) -> dict:
    tree, run_dir = Path(tree).resolve(), Path(run_dir).resolve()
    inventory = set(text_files(tree, text_globs, matches_any))
    opened, unresolved, listed, outside, probes, surfaced = set(), set(), set(), set(), [], set()
    for action in actions:
        read, other, dirs = referenced_paths(action["command"], tree)
        opened |= {path for path in read if not path.startswith("/")}
        unresolved |= {path for path in other if not path.startswith("/")}
        listed |= {path for path in dirs if not path.startswith("/")}
        for path in [p for p in read | other | dirs if p.startswith("/")]:
            if not path.startswith(SYSTEM_PREFIXES) and not Path(path).is_relative_to(run_dir):
                outside.add(path)
        if HISTORY_PROBE.search(script_of(action["command"])):
            probes.append(script_of(action["command"])[:160])
        surfaced |= {path for path in inventory if path in action["output"]}
    loaded = prompt_loaded(tree, harness)
    in_prompt = set(loaded["instructions"]) | set(loaded["skill_catalog"])
    opened_text = sorted(opened & inventory)
    unresolved -= opened
    return {
        "harness": harness, "commands": len(actions), "prompt_loaded": loaded,
        "opened_text": opened_text, "surfaced_text": sorted(surfaced - set(opened_text)),
        "unresolved_text": sorted(unresolved & inventory),
        "prompt_only_never_opened": sorted(in_prompt - opened - unresolved),
        "opened_not_in_prompt": sorted(set(opened_text) - in_prompt),
        "builtin_source_opened": sorted(path for path in opened if path.startswith(BUILTIN_SOURCE)),
        "history_probes": probes, "outside_worktree": sorted(outside),
        "text_files_in_tree": len(inventory), "text_files_never_opened": sorted(inventory - opened - unresolved - surfaced),
    }
