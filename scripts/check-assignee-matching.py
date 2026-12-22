#!/usr/bin/env python3
"""No-build lint: only task_assignee_matches decides whose task it is (cas-7f48).

A task's assignee is stored as an agent's name or its id. A direct comparison
knows one form and silently misses the other, so runtime Rust calls
`cas_types::task_assignee_matches` (or `cas_store::task_assignee_matches_agent`
with the registry) instead. Two recorded assignees may be compared with each
other. Any other comparison that is not about ownership says why in a
`// not ownership: <reason>` comment on its line or the line above.

It sees the assignee as an operand (defaults included), as a closure parameter,
passed to has_live_agent_named, or as the key in insert or entry. It can't see an
assignee renamed by let, if let, let else or a match arm, one passed through
another function, any other map or set keyed by it, or SQL. Check those by hand.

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


def comparisons(name: str) -> list[re.Pattern]:
    """Patterns comparing `name` with one captured operand."""
    return [
        re.compile(rf"(?<![\w\"]){name}\b{VIEW}\s*[=!]=\s*({OPERAND}|\")"),
        re.compile(rf"({OPERAND})\s*[=!]=\s*(?:Some\()?[&*]*(?:\w+\.)*{name}\b(?!\")"),
        re.compile(rf"(?<![\w\"]){name}\b{VIEW}\s*\.\s*eq_ignore_ascii_case\(([^)]*)\)"),
        re.compile(rf"({OPERAND})\s*\.\s*eq_ignore_ascii_case\(\s*&?(?:\w+\.)*{name}\b"),
        re.compile(rf"({OPERAND}|\])\s*\.\s*contains\(\s*&?(?:\w+\.)*{name}\b{VIEW}\s*\)"),
    ]


ASSIGNEE = comparisons("assignee")
HELD = rf"(?:\w+\s*\.\s*)*assignee\b{VIEW}"
LOOKUPS = [
    re.compile(rf"\.\s*(insert)\(\s*&?{HELD}\s*,"),
    re.compile(rf"\.\s*(entry)\(\s*&?{HELD}\s*\)"),
    re.compile(rf"\b(has_live_agent_named)\([^;]*?,\s*&?{HELD}\s*,?\s*\)"),
]


def closure_body(text: str, start: int) -> str:
    depth = 1
    for end in range(start, len(text)):
        depth += {"(": 1, ")": -1}.get(text[end], 0)
        if depth == 0:
            return text[start:end]
    return text[start:]


def lint(text: str) -> list[tuple[int, str]]:
    """(line, source line) for every direct comparison in runtime text."""
    found = {match.start(1) for pattern in LOOKUPS for match in pattern.finditer(text)}
    for pattern in ASSIGNEE:
        found |= {match.start(1) for match in pattern.finditer(text)
                  if not re.search(r"assignee\b|^None$|^\"$", match[1])}
    for closure in CLOSURE.finditer(text):
        body = closure_body(text, closure.end())
        for pattern in comparisons(re.escape(closure[1])):
            found |= {closure.end() + match.start(1) for match in pattern.finditer(body)
                      if ".assignee" not in match[0]}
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
