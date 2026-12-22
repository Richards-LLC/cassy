"""Blinding: what the judge may see carries no commit, branch, task id, path or condition label."""
from __future__ import annotations

import re

PLACEHOLDER = "[redacted]"
INDEX_LINE = re.compile(r"^index [0-9a-fA-F]+\.\.[0-9a-fA-F]+.*\n?", re.M)
FULL_SHA = re.compile(r"\b[0-9a-f]{40}\b")
SHORT_SHA = re.compile(r"\b(?=[0-9a-f]*[0-9])(?=[0-9a-f]*[a-f])[0-9a-f]{7,39}\b")
BRANCH = re.compile(r"\b(?:refs/(?:heads|remotes)/|origin/|factory/)[\w./-]+")
TASK_ID = re.compile(r"\bcas-[0-9a-f]{4,16}\b(?![\w-])")
CONDITION = re.compile(r"\b(?:cond(?:ition)?[ _-]?[A-C]\b|replicate[ _-]?\d+\b)")
MODEL = re.compile(r"\bgpt-\d[\w.-]*|\bclaude-[\w.-]+")
HOME = re.compile(r"/home/[\w.-]+|/Users/[\w.-]+")


def blind(text: str, literals=()) -> str:
    """Redact run-specific literals first (longest first), then the generic patterns."""
    for literal in sorted({item for item in literals if item and len(item) >= 3}, key=len, reverse=True):
        text = text.replace(literal, PLACEHOLDER)
    text = INDEX_LINE.sub("", text)
    for pattern in (BRANCH, FULL_SHA, SHORT_SHA, TASK_ID, CONDITION, MODEL, HOME):
        text = pattern.sub(PLACEHOLDER, text)
    return text


def survivors(text: str, literals=()) -> list[str]:
    """Everything the blinder is meant to remove that is still in the text; empty means blind."""
    left = [literal for literal in literals if literal and len(literal) >= 3 and literal in text]
    for pattern in (FULL_SHA, SHORT_SHA, BRANCH, TASK_ID, CONDITION, MODEL, HOME, INDEX_LINE):
        left += [match.group(0).strip() for match in pattern.finditer(text)]
    return left


def packet(task_prompt: str, rubric: dict, diff: str, build_output: str, literals=()) -> dict:
    """The judge's whole input: task text, rubric, final diff and build output, all blinded."""
    clean = {"task": blind(task_prompt, literals), "diff": blind(diff, literals), "build_output": blind(build_output, literals),
             "rubric": [{"id": item["id"], "points": item["points"], "criterion": blind(item["description"], literals)}
                        for item in rubric["criteria"]]}
    left = survivors("\n".join([clean["task"], clean["diff"], clean["build_output"]]), literals)
    if left:
        raise ValueError(f"blinding left {len(left)} identifier(s) in the judge packet: {left[:3]}")
    return clean
