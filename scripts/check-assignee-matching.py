#!/usr/bin/env python3
"""No-build lint: only task_assignee_matches decides whose task it is (cas-7f48).

A task's assignee is stored as an agent's name or its id. A direct comparison
knows one form and silently misses the other, so runtime Rust calls
`cas_types::task_assignee_matches` (or `cas_store::task_assignee_matches_agent`
with the registry) instead. Two recorded assignees may be compared with each
other. Any other comparison that is not about ownership says why in a
`// not ownership: <reason>` comment on its line or the line above.

It sees the assignee as an operand, a closure parameter, or a name bound from it
in the same function (let, if let, let else, match arm), and an assignee passed
to has_live_agent_named or used as a key in insert or entry. It can't see a value
passed through another function, a map or set keyed by the assignee any other
way, or SQL. Check those by hand.

Exit 0 when clean, 1 with offenders (each with a FIX: line).
"""

from __future__ import annotations

import importlib.util
from pathlib import Path
import re
import sys

SPEC = importlib.util.spec_from_file_location("call_shapes", Path(__file__).with_name("check-call-shapes.py"))
CALL_SHAPES = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CALL_SHAPES)

MARKER = re.compile(r"// not ownership: \S")
VIEW = r"(?:\s*\.\s*(?:(?:as_deref|as_ref|as_str|clone|cloned|trim|to_string|unwrap_or_default)\(\)|unwrap_or\([^()]*\)))*"
OPERAND = r"[\w.&*:]+(?:\((?:[^()]|\([^()]*\))*\)[\w.]*)*"
CLOSURE = re.compile(r"\bassignee" + VIEW + r"\s*\.\s*(?:is_some_and|is_none_or|and_then|map|filter|map_or\([^|]*)\(?\s*\|&?(\w+)\|")
BINDING = re.compile(
    r"\b(?P<if>(?:if|while)\s+(?:[^;{}]*?&&\s*)?|&&\s*)?let\s+(?:mut\s+)?(?:Some\()?\s*(?:ref\s+)?&?(?P<name>[a-z_]\w*)\)?"
    r"\s*(?::[^=;]+)?=\s*(?P<value>[^;{}]*)")
MATCH = re.compile(r"\bmatch\s+(?P<value>[^;{}]*?)\s*\{|\bmatches!\(\s*(?P<macro>[^;{},]*),")
ARM = re.compile(r"\bSome\((?:ref\s+)?&?([a-z_]\w*)\)")


def comparisons(name: str) -> list[re.Pattern]:
    """Patterns comparing `name` with one captured operand."""
    return [
        re.compile(rf"(?<![\w\"]){name}\b{VIEW}\s*[=!]=\s*({OPERAND}|\")"),
        re.compile(rf"({OPERAND})\s*[=!]=\s*(?:Some\()?[&*]*(?:\w+\.)*{name}\b(?!\")"),
        re.compile(rf"(?<![\w\"]){name}\b{VIEW}\s*\.\s*eq_ignore_ascii_case\(([^)]*)\)"),
        re.compile(rf"({OPERAND})\s*\.\s*eq_ignore_ascii_case\(\s*&?(?:\w+\.)*{name}\b"),
        re.compile(rf"({OPERAND}|\])\s*\.\s*contains\(\s*&?(?:\w+\.)*{name}\b{VIEW}\s*\)"),
    ]


def closure_body(text: str, start: int) -> str:
    depth = 1
    for end in range(start, len(text)):
        depth += {"(": 1, ")": -1}.get(text[end], 0)
        if depth == 0:
            return text[start:end]
    return text[start:]


def block(text: str, start: int, nested: bool) -> str:
    """The scope of a binding ending at `start`: its enclosing block, or the block it opens."""
    depth = 0
    for end in range(start, len(text)):
        depth += {"{": 1, "}": -1}.get(text[end], 0)
        if depth < 0 or (nested and depth == 0 and text[end] == "}"):
            return text[start:end]
    return text[start:]


def carries(value: str, name: str) -> bool:
    """Whether an expression still yields the assignee, not something computed from it."""
    held = rf"(?<![\w\"]){name}\b{VIEW}"
    return bool(re.search(rf"^\s*[&*(]*(?:\w+\s*\.\s*)*{held}\s*(?:\?|\)|else\b|&&|\.\s*(?:or|or_else|filter)\(|$)", value)
                or re.search(rf"\.\s*and_then\(\s*\|\w+\|\s*(?:\w+\.)*{held}\s*\)", value))


def renames(text: str, name: str) -> list[tuple[str, int, str]]:
    """(new name, scope start, scope) for every binding of the assignee held as `name`."""
    found = []
    for match in BINDING.finditer(text):
        if match["name"] != "assignee" and carries(match["value"], name):
            at = match.start("value")
            found.append((match["name"], at, block(text, at, bool(match["if"]))))
    for match in MATCH.finditer(text):
        if carries(match["value"] or match["macro"] or "", name):
            at = match.end()
            scope = block(text, at, False) if match["value"] else closure_body(text, at)
            found += [(arm, at, scope) for arm in set(ARM.findall(scope)) - {"assignee"}]
    for match in re.finditer(CLOSURE.pattern.replace("assignee", name, 1), text):
        if match[1] != "assignee":
            found.append((match[1], match.end(), closure_body(text, match.end())))
    return found


def lookups(name: str) -> list[re.Pattern]:
    """Name-only lookups: a map keyed by the assignee, or a search by agent name."""
    held = rf"(?:\w+\s*\.\s*)*{name}\b{VIEW}"
    return [
        re.compile(rf"\.\s*(insert)\(\s*&?{held}\s*,"),
        re.compile(rf"\.\s*(entry)\(\s*&?{held}\s*\)"),
        re.compile(rf"\b(has_live_agent_named)\([^;]*?,\s*&?{held}\s*,?\s*\)"),
    ]


def lint(text: str) -> list[tuple[int, str]]:
    """(line, source line) for every direct comparison in runtime text."""
    found, seen = set(), set()
    pending = [("assignee", 0, text)]
    while pending:
        name, base, scope = pending.pop()
        if (name, base) in seen:
            continue
        seen.add((name, base))
        escaped = re.escape(name)
        for pattern in comparisons(escaped):
            found |= {base + match.start(1) for match in pattern.finditer(scope)
                      if not re.search(r"assignee\b|^None$|^\"$", match[1])
                      and (name == "assignee" or ".assignee" not in match[0])}
        for pattern in lookups(escaped):
            found |= {base + match.start(1) for match in pattern.finditer(scope)}
        pending += [(new, base + at, inner) for new, at, inner in renames(scope, escaped)]
    lines = text.split("\n")
    numbers = sorted({text.count("\n", 0, at) + 1 for at in found})
    return [(number, lines[number - 1].strip()) for number in numbers]


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    offenders = 0
    for origin, text in CALL_SHAPES.sources(root):
        if not origin.endswith(".rs") or "assignee" not in text:
            continue
        raw = (root / origin).read_text().split("\n")
        for number, line in lint(text):
            if any(MARKER.search(near) for near in raw[max(0, number - 2):number]):
                continue
            offenders += 1
            print(f"{origin}:{number}: direct assignee comparison: `{line[:160]}`")
            print(f"FIX: {origin}:{number}: call cas_types::task_assignee_matches(assignee, id, name), or say why "
                  "this is not ownership in a `// not ownership: <reason>` comment")
    if not offenders:
        print("assignee-matching: every ownership check uses task_assignee_matches")
    return 1 if offenders else 0


if __name__ == "__main__":
    sys.exit(main())
