#!/usr/bin/env python3
"""Harness² structured experience-entry and KEEP_BASE validator (arXiv:2610.14224).

Enforces structured `cue / lesson / evidence` experience payloads and accepts
`KEEP_BASE` / `NO_ENTRY` no-op outcomes cleanly for Wave B's offline
Propose-Probe-Compose runner. Rejects unstructured walls of text, missing or
placeholder fields, oversized entries, contradictory KEEP_BASE diffs, and
lessons backed solely by confounded edits.

Exit 0 when valid (prints normalized JSON), 1 when invalid, 2 on I/O error.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import sys

KEEP_BASE = "KEEP_BASE"
NO_ENTRY = "NO_ENTRY"
VALID_DECISIONS = frozenset({KEEP_BASE, "MERGE", "ADOPT"})
VALID_VERDICTS = frozenset({"helped", "hurt", "no observed effect", "confounded"})
VALID_CONFIDENCE = frozenset({"high", "medium", "low"})
REQUIRED_FIELDS = ("cue", "lesson", "evidence")
ALLOWED_EXPERIENCE_FIELDS = frozenset({"cue", "lesson", "evidence", "confidence", "decision", "edits"})
ALLOWED_NOOP_FIELDS = frozenset({"decision", "reason", "edits", "changed_files"})
EDIT_ROW_FIELDS = ("component", "candidates", "change", "observed", "verdict")
MAX_FIELD_CHARS = 600
MAX_FIELD_LINES = 4
MAX_ENTRY_BYTES = 2048
PLACEHOLDER_VALUES = frozenset({"todo", "tbd", "n/a", "na", "none", "null", "unknown", "placeholder", "..."})

_EDITS_BLOCK_RE = re.compile(r"<edits>(.*?)</edits>", re.S | re.I)
_EXPERIENCE_BLOCK_RE = re.compile(r"<experience>(.*?)</experience>", re.S | re.I)
_NOOP_LINE_RE = re.compile(r"^(KEEP_BASE|NO_ENTRY)(?:\s*[:—-]\s*(.+))?$")
_KEY_LINE_RE = re.compile(r"^([a-z][a-z0-9_-]*)\s*:\s*(.*)$", re.I)
_TEMPLATE_VALUE_RE = re.compile(r"^<[^<>]+>$")


@dataclass(frozen=True)
class EditRow:
    """One per-component execution-contrast row from a Harness² round."""

    component: str
    candidates: str
    change: str
    observed: str
    verdict: str

    def to_dict(self) -> dict[str, str]:
        return {
            "component": self.component,
            "candidates": self.candidates,
            "change": self.change,
            "observed": self.observed,
            "verdict": self.verdict,
        }


@dataclass(frozen=True)
class ExperienceResult:
    """Validated Harness² round experience outcome."""

    kind: str
    decision: str | None = None
    cue: str | None = None
    lesson: str | None = None
    evidence: str | None = None
    confidence: str | None = None
    reason: str | None = None
    edits: tuple[EditRow, ...] = ()

    def to_dict(self) -> dict[str, object]:
        out: dict[str, object] = {"kind": self.kind}
        if self.decision is not None:
            out["decision"] = self.decision
        if self.cue is not None:
            out["cue"] = self.cue
        if self.lesson is not None:
            out["lesson"] = self.lesson
        if self.evidence is not None:
            out["evidence"] = self.evidence
        if self.confidence is not None:
            out["confidence"] = self.confidence
        if self.reason is not None:
            out["reason"] = self.reason
        if self.edits:
            out["edits"] = [row.to_dict() for row in self.edits]
        return out


def _parse_edits_text(block: str) -> list[dict[str, str]]:
    rows: list[dict[str, str]] = []
    current: dict[str, str] = {}
    for raw_line in block.splitlines():
        line = raw_line.strip()
        if not line:
            if current:
                rows.append(current)
                current = {}
            continue
        match = _KEY_LINE_RE.match(line)
        if not match:
            raise ValueError(f"unstructured line inside <edits>: {line[:80]!r}")
        key = match.group(1).lower()
        val = match.group(2).strip()
        if key not in EDIT_ROW_FIELDS:
            raise ValueError(f"unknown field {key!r} inside <edits>")
        if key == "component" and current:
            rows.append(current)
            current = {}
        if key in current:
            raise ValueError(f"duplicate field {key!r} in <edits> row")
        current[key] = val
    if current:
        rows.append(current)
    return rows


def parse_experience_text(text: str) -> dict[str, object]:
    """Parse JSON, KEEP_BASE/NO_ENTRY, or structured `cue/lesson/evidence` text."""
    stripped = text.strip()
    if not stripped:
        raise ValueError("empty experience payload")
    if stripped.startswith("{"):
        try:
            parsed = json.loads(stripped)
        except json.JSONDecodeError as error:
            raise ValueError(f"invalid JSON experience payload: {error}") from error
        if not isinstance(parsed, dict):
            raise ValueError("JSON experience payload must be an object")
        return parsed

    edits: list[dict[str, str]] | None = None
    remaining = stripped
    edits_match = _EDITS_BLOCK_RE.search(remaining)
    if edits_match:
        edits = _parse_edits_text(edits_match.group(1))
        remaining = (remaining[:edits_match.start()] + "\n" + remaining[edits_match.end():]).strip()

    if not remaining:
        raise ValueError("missing experience block or KEEP_BASE/NO_ENTRY decision after <edits>")

    lines = [line.strip() for line in remaining.splitlines() if line.strip()]
    if len(lines) == 1:
        noop = _NOOP_LINE_RE.match(lines[0])
        if noop:
            out: dict[str, object] = {"decision": noop.group(1)}
            if noop.group(2):
                out["reason"] = noop.group(2).strip()
            if edits is not None:
                out["edits"] = edits
            return out

    exp_match = _EXPERIENCE_BLOCK_RE.search(remaining)
    if exp_match:
        outside = (remaining[:exp_match.start()] + remaining[exp_match.end():]).strip()
        if outside:
            raise ValueError(f"unstructured text outside <experience> block: {outside[:80]!r}")
        body = exp_match.group(1).strip()
    else:
        body = remaining

    body_lines = [line.strip() for line in body.splitlines() if line.strip()]
    if len(body_lines) == 1 and (noop := _NOOP_LINE_RE.match(body_lines[0])):
        out = {"decision": noop.group(1)}
        if noop.group(2):
            out["reason"] = noop.group(2).strip()
        if edits is not None:
            out["edits"] = edits
        return out

    parsed_fields: dict[str, object] = {}
    for line in body_lines:
        match = _KEY_LINE_RE.match(line)
        if not match:
            raise ValueError(
                "unstructured wall-of-text experience payload; expected structured "
                "`cue: / lesson: / evidence:` fields or `KEEP_BASE` / `NO_ENTRY`"
            )
        key = match.group(1).lower()
        if key in parsed_fields:
            raise ValueError(f"duplicate field {key!r} in experience payload")
        parsed_fields[key] = match.group(2).strip()
    if edits is not None:
        parsed_fields["edits"] = edits
    return parsed_fields


def _validate_edits(raw_edits: object) -> tuple[EditRow, ...]:
    if raw_edits is None:
        return ()
    if not isinstance(raw_edits, list):
        raise ValueError("edits must be a list of edit rows")
    rows: list[EditRow] = []
    for index, item in enumerate(raw_edits):
        if not isinstance(item, dict):
            raise ValueError(f"edits[{index}] must be an object")
        unknown = sorted(set(item) - set(EDIT_ROW_FIELDS))
        if unknown:
            raise ValueError(f"edits[{index}] has unknown fields: {', '.join(unknown)}")
        values: dict[str, str] = {}
        for field_name in EDIT_ROW_FIELDS:
            val = item.get(field_name)
            if not isinstance(val, str) or not val.strip():
                raise ValueError(f"edits[{index}].{field_name} must be a non-empty string")
            values[field_name] = val.strip()
        verdict = values["verdict"].lower()
        if verdict not in VALID_VERDICTS:
            raise ValueError(
                f"edits[{index}].verdict {values['verdict']!r} must be one of {sorted(VALID_VERDICTS)}"
            )
        rows.append(EditRow(
            component=values["component"],
            candidates=values["candidates"],
            change=values["change"],
            observed=values["observed"],
            verdict=verdict,
        ))
    return tuple(rows)


def _validate_text_field(name: str, value: object, *, max_field_chars: int) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"missing or empty required field {name!r}")
    cleaned = value.strip()
    if cleaned.lower() in PLACEHOLDER_VALUES or _TEMPLATE_VALUE_RE.fullmatch(cleaned):
        raise ValueError(f"field {name!r} cannot be a placeholder value ({cleaned!r})")
    if len(cleaned) > max_field_chars:
        raise ValueError(
            f"field {name!r} is {len(cleaned)} chars, over {max_field_chars}-char limit (wall of text)"
        )
    if len(cleaned.splitlines()) > MAX_FIELD_LINES:
        raise ValueError(
            f"field {name!r} has {len(cleaned.splitlines())} lines, over {MAX_FIELD_LINES}-line limit"
        )
    return cleaned


def validate_experience(
    payload: str | dict[str, object],
    *,
    max_field_chars: int = MAX_FIELD_CHARS,
    max_entry_bytes: int = MAX_ENTRY_BYTES,
) -> ExperienceResult:
    """Validate a Harness² experience payload or KEEP_BASE / NO_ENTRY no-op outcome."""
    data = parse_experience_text(payload) if isinstance(payload, str) else payload
    if not isinstance(data, dict):
        raise ValueError("experience payload must be a dict or string")

    edits = _validate_edits(data.get("edits"))
    raw_decision = data.get("decision")
    decision: str | None = None
    if raw_decision is not None:
        if not isinstance(raw_decision, str) or not raw_decision.strip():
            raise ValueError("decision must be a non-empty string")
        decision = raw_decision.strip().upper()

    if decision in (KEEP_BASE, NO_ENTRY):
        unknown = sorted(set(data) - ALLOWED_NOOP_FIELDS)
        if unknown:
            raise ValueError(f"{decision} payload has unexpected fields: {', '.join(unknown)}")
        changed_files = data.get("changed_files")
        if decision == KEEP_BASE and changed_files:
            raise ValueError("KEEP_BASE no-op outcome must not include non-empty changed_files")
        reason: str | None = None
        if data.get("reason") is not None:
            reason = _validate_text_field("reason", data["reason"], max_field_chars=max_field_chars)
        return ExperienceResult(
            kind="keep_base" if decision == KEEP_BASE else "no_entry",
            decision=decision,
            reason=reason,
            edits=edits,
        )

    if decision is not None and decision not in VALID_DECISIONS:
        raise ValueError(f"invalid decision {decision!r}; expected one of {sorted(VALID_DECISIONS)}")

    unknown = sorted(set(data) - ALLOWED_EXPERIENCE_FIELDS)
    if unknown:
        raise ValueError(f"unknown experience fields: {', '.join(unknown)}")

    missing = [field for field in REQUIRED_FIELDS if field not in data]
    if missing:
        raise ValueError(f"missing required experience field(s): {', '.join(missing)}")

    cue = _validate_text_field("cue", data["cue"], max_field_chars=max_field_chars)
    lesson = _validate_text_field("lesson", data["lesson"], max_field_chars=max_field_chars)
    evidence = _validate_text_field("evidence", data["evidence"], max_field_chars=max_field_chars)
    if evidence.lower() in {"confounded", "only confounded"}:
        raise ValueError("evidence cannot be purely confounded; narrow the lesson or emit NO_ENTRY / KEEP_BASE")

    confidence: str | None = None
    if data.get("confidence") is not None:
        confidence = _validate_text_field("confidence", data["confidence"], max_field_chars=max_field_chars)
        tier = re.split(r"[\s,:;—-]+", confidence, maxsplit=1)[0].lower()
        if tier not in VALID_CONFIDENCE:
            raise ValueError(
                f"confidence must start with one of {sorted(VALID_CONFIDENCE)} (got {confidence!r})"
            )

    total_bytes = sum(
        len(value.encode("utf-8"))
        for value in (cue, lesson, evidence, confidence or "")
    )
    if total_bytes > max_entry_bytes:
        raise ValueError(
            f"experience entry is {total_bytes} bytes, over {max_entry_bytes}-byte limit"
        )

    if edits and not any(row.verdict in ("helped", "hurt") for row in edits):
        raise ValueError(
            "experience lesson cannot rest solely on confounded or no-observed-effect edits; "
            "emit NO_ENTRY or KEEP_BASE"
        )

    return ExperienceResult(
        kind="experience",
        decision=decision,
        cue=cue,
        lesson=lesson,
        evidence=evidence,
        confidence=confidence,
        edits=edits,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("source", help="Path to experience file (JSON or text), or '-' for stdin")
    args = parser.parse_args(argv)
    try:
        raw = sys.stdin.read() if args.source == "-" else Path(args.source).read_text()
    except OSError as error:
        print(f"experience: {error}", file=sys.stderr)
        return 2
    try:
        result = validate_experience(raw)
    except ValueError as error:
        print(f"experience: invalid: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result.to_dict(), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
