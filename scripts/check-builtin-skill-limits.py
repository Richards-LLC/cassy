#!/usr/bin/env python3
"""No-build Harness² surface and size limits for shipped builtin skills.

The embedded catalogs in crates/cas-runtime/src/builtins.rs are `include_str!` copies of
source files, so these limits are checked on the exact bytes Cassy ships
without compiling. Each size/description limit mirrors a Rust test that otherwise fails
only in the full suite at the release cut (cas-fa22: the violet SKILL.md grew past
12 KiB after merge admission). The Rust tests stay authoritative; keep this
table in step with them:

- skill descriptions: present, at most 1,024 chars (harness limit) and at
  most 250 chars (house budget); cas-cli/tests/builtin_skill_description_test.rs
- skills/violet/SKILL.md: at most 12 KiB and 80 lines in every catalog;
  crates/cas-runtime/src/builtins.rs test_builtin_violet_skill_body_under_12kb
- skills/cas-cli-craft/SKILL.md: at most 80 lines (claude);
  crates/cas-runtime/src/builtins.rs cas-cli-craft catalog test
- skills/cas-qa-craft/SKILL.md: at most 119 lines in every catalog;
  crates/cas-runtime/src/builtins.rs test_builtin_skills_contains_cas_qa_craft
- root AGENTS.md and CLAUDE.md: under 10,000 chars (Grok's cap);
  cas-cli/tests/builtin_flavor_drift_test.rs

Harness² deterministic surface lints (cas-8a1d, arXiv:2610.14224):
- always-on byte cap (`always_on_max`, default 16,384 B): shipped root
  AGENTS.md + CLAUDE.md plus the flavor's always-loaded skill catalog
  description bytes must stay within budget, printing exact bytes and largest
  offending paths on breach
- auto-trigger / opt-in lint: every shipped builtin skill across Claude, Codex,
  and Grok must declare an explicit trigger phrase in its description
  (`Use when/for/after/immediately/at` or `Triggers`) or opt-in classification
  (`disable-model-invocation: true`, `opt-in: true`, or Codex
  `agents/openai.yaml` `allow_implicit_invocation: false`)
- helper-script & reference existence lint: every local script or reference
  path referenced in a shipped SKILL.md (`scripts/...`, `references/...`,
  `<skills-dir>/...`, markdown links, or relative `.sh`/`.py`/`.mjs`/`.js`
  paths) must exist in the flavor's shipped catalog or the repository

Exit 0 with no findings, 1 with findings (each names the file and limit), 2
when the catalog cannot be read.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import posixpath
import re
import sys

CATALOGS = {
    "claude": "BUILTIN_SKILLS",
    "codex": "CODEX_BUILTIN_SKILLS",
    "grok": "GROK_BUILTIN_SKILLS",
}
DESCRIPTION_MAX_CHARS = 1024
HOUSE_DESCRIPTION_MAX_CHARS = 250
BODY_LIMITS = {
    # path: (catalogs, max bytes or None, max lines)
    "skills/violet/SKILL.md": (("claude", "codex", "grok"), 12 * 1024, 80),
    "skills/cas-cli-craft/SKILL.md": (("claude",), None, 80),
    "skills/cas-qa-craft/SKILL.md": (("claude", "codex", "grok"), None, 119),
}
ROOT_DOCS = ("AGENTS.md", "CLAUDE.md")
ROOT_DOC_MAX_CHARS = 10_000
# Hard always-on prompt byte cap (AGENTS.md + CLAUDE.md + skill catalog descriptions).
# Baseline at cas-8a1d: 2,859 B root + 10,475 B codex catalog = 13,334 B.
ALWAYS_ON_MAX_BYTES = 16_384
# The runtime crate owns the catalog; checkouts from before the split keep it in cas-cli.
CATALOG_SOURCES = ("crates/cas-runtime/src/builtins.rs", "cas-cli/src/builtins.rs")
ENTRY = re.compile(
    r'BuiltinFile\s*\{\s*path:\s*"([^"]+)"\s*,\s*content:\s*include_str!\(\s*"([^"]+)"\s*\)\s*,?\s*\}',
    re.S,
)
EXPLICIT_TRIGGER_RE = re.compile(
    r"^(?:use\s+(?:when|for|after|immediately|at)\b|triggers?(?:\s*[:\-—]|\s+(?:on|when)\b))"
    r"|(?:\btriggers?(?:\s*[:\-—]|\s+(?:on|when)\b))",
    re.IGNORECASE,
)
OPT_IN_FRONTMATTER_RE = re.compile(
    r"^(?:disable-model-invocation:\s*true|opt[-_]in:\s*true|classification:\s*opt[-_]in)\b",
    re.IGNORECASE,
)
CODEX_IMPLICIT_FALSE_RE = re.compile(r"^\s*allow_implicit_invocation:\s*false\b", re.IGNORECASE)
SPAN_RE = re.compile(r"(`+)([^`\n]+?)\1")
LINK_RE = re.compile(r"\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
FENCE_RE = re.compile(r"^\s*(`{3,}|~{3,})")
SKILLS_DIR_REF_RE = re.compile(r"<skills-dir>/([A-Za-z0-9_./\-]+)")
SIBLING_REF_RE = re.compile(r"(?<![A-Za-z0-9_./:-])([a-z0-9-]+/(?:scripts|references)/[A-Za-z0-9_./\-]+)")
LOCAL_DIR_REF_RE = re.compile(r"(?<![A-Za-z0-9_./:-])((?:\.\./|\./)?(?:scripts|references)/[A-Za-z0-9_./\-]+)")
CMD_SCRIPT_RE = re.compile(
    r"\b(?:python3?|node|bash|sh)\s+(?:(?:-(?!c\b|e\b|m\b)[A-Za-z0-9_]+)\s+)*[\"']?([./A-Za-z0-9_\-]+\.(?:sh|py|mjs|js))[\"']?"
)
REL_SCRIPT_RE = re.compile(r"(?<![A-Za-z0-9_./:-])((?:\.\./|\./)[A-Za-z0-9_./\-]+\.(?:sh|py|mjs|js))(?![A-Za-z0-9_./-])")
SLASH_SCRIPT_RE = re.compile(r"(?<![A-Za-z0-9_./:-])([A-Za-z0-9_.\-]+/[A-Za-z0-9_./\-]+\.(?:sh|py|mjs|js))(?![A-Za-z0-9_./-])")

# Strict zero-growth baseline for pre-existing off-limits findings under cas-cli/src/builtins/skills/.
# Each entry fails closed as stale once the underlying skill is fixed or updated.
LEGACY_TRIGGER_BASELINE = {
    "skills/cas-browser-audit/SKILL.md": (
        "pre-existing triggerless description slated for Wave B encode-as-gate removal (cas-6b72)"
    ),
}
LEGACY_REF_BASELINE = {
    ("skills/verify-before-claim/SKILL.md", "./scripts/export.sh"): (
        "illustrative user-project command example in prose"
    ),
    ("skills/cas-html-reports/SKILL.md", "references/critique-rubric.md"): (
        "pre-existing unqualified cross-skill shorthand for cas-ui-craft/references/critique-rubric.md"
    ),
    ("skills/cas-dataviz/SKILL.md", "references/critique-rubric.md"): (
        "pre-existing unqualified cross-skill shorthand for cas-ui-craft/references/critique-rubric.md"
    ),
}


def catalog(source: str, name: str) -> list[tuple[str, str]]:
    """(catalog path, include_str! path) pairs of one `&[BuiltinFile]` const."""
    start = re.search(rf"pub const {name}: &\[BuiltinFile\] = &\[", source)
    if not start:
        raise ValueError(f"builtins.rs has no {name} catalog")
    depth, index = 1, start.end()
    while depth and index < len(source):
        depth += {"[": 1, "]": -1}.get(source[index], 0)
        index += 1
    if depth:
        raise ValueError(f"{name} catalog is not closed")
    body = source[start.end():index - 1]
    entries = ENTRY.findall(body)
    if len(entries) != body.count("BuiltinFile {"):
        # A non-`include_str!` entry would otherwise go unchecked.
        raise ValueError(f"{name}: {body.count('BuiltinFile {')} entries, "
                         f"{len(entries)} readable as include_str!")
    return entries


def frontmatter(content: str) -> str | None:
    """The YAML frontmatter block between leading `---` fences, if present."""
    if not content.startswith("---\n"):
        return None
    end = content.find("\n---", 4)
    if end < 0:
        return None
    return content[4:end]


def description(content: str) -> str | None:
    """The single-line `description:` value, as the Rust test reads it."""
    block = frontmatter(content)
    if block is None:
        return None
    for line in block.splitlines():
        if line.startswith("description:"):
            return line[len("description:"):].strip()
    return None


def strip_yaml_quotes(value: str) -> str:
    """Unwrap one matching pair of single or double quotes around a YAML scalar."""
    if len(value) >= 2 and value[0] == value[-1] and value[0] in ("'", '"'):
        return value[1:-1].strip()
    return value


def has_explicit_trigger(desc: str) -> bool:
    """True when a skill description states an explicit trigger phrase."""
    return bool(EXPLICIT_TRIGGER_RE.search(strip_yaml_quotes(desc)))


def is_opt_in(path: str, content: str, catalog_contents: dict[str, str]) -> bool:
    """True when frontmatter or Codex agents/openai.yaml classifies a skill as opt-in."""
    block = frontmatter(content)
    if block is not None:
        for line in block.splitlines():
            if OPT_IN_FRONTMATTER_RE.match(line.strip()):
                return True
    if path.endswith("/SKILL.md"):
        openai_yaml = catalog_contents.get(f"{posixpath.dirname(path)}/agents/openai.yaml")
        if openai_yaml and any(CODEX_IMPLICIT_FALSE_RE.match(line) for line in openai_yaml.splitlines()):
            return True
    return False


def is_skill_body(path: str) -> bool:
    relative = path.removeprefix("skills/")
    return path.startswith("skills/") and (relative.endswith("/SKILL.md") or "/" not in relative)


def _clean_ref(raw: str) -> str | None:
    cleaned = raw.strip().rstrip(".,;:)'\"")
    if not cleaned or cleaned.endswith("/") or any(ch in cleaned for ch in "<>{}*"):
        return None
    return cleaned


def extract_skill_refs(content: str) -> list[tuple[int, str, str]]:
    """Extract local script and reference paths from a SKILL.md body.

    Returns deduplicated `(line_no, kind, raw_ref)` tuples where `kind` is one of
    `link`, `skills-dir`, `sibling`, `path`, or `script`.
    """
    body_start_line = 1
    body = content
    if content.startswith("---\n"):
        end = content.find("\n---", 4)
        if end >= 0:
            after = end + 4
            if after < len(content) and content[after] == "\n":
                after += 1
            body_start_line = content[:after].count("\n") + 1
            body = content[after:]

    refs: list[tuple[int, str, str]] = []
    seen: set[tuple[int, str]] = set()

    def add(lineno: int, kind: str, raw: str) -> None:
        key = (lineno, raw)
        if key not in seen:
            seen.add(key)
            refs.append((lineno, kind, raw))

    fence: str | None = None
    for offset, line in enumerate(body.splitlines()):
        lineno = body_start_line + offset
        marker = FENCE_RE.match(line)
        if marker:
            if fence is None:
                fence = marker.group(1)[0]
            elif marker.group(1)[0] == fence:
                fence = None
            continue
        if fence is None:
            for link_match in LINK_RE.finditer(SPAN_RE.sub(" ", line)):
                target = link_match.group(1).split("#", 1)[0].strip()
                if (not target or re.match(r"[A-Za-z][A-Za-z0-9+.-]*:", target)
                        or target.startswith(("#", "/", "~"))):
                    continue
                cleaned = _clean_ref(target)
                if cleaned:
                    add(lineno, "link", cleaned)
        units = [line] if fence is not None else [match.group(2) for match in SPAN_RE.finditer(line)]
        for unit in units:
            for match in SKILLS_DIR_REF_RE.finditer(unit):
                cleaned = _clean_ref(match.group(1))
                if cleaned:
                    add(lineno, "skills-dir", f"<skills-dir>/{cleaned}")
            for match in SIBLING_REF_RE.finditer(unit):
                cleaned = _clean_ref(match.group(1))
                if cleaned:
                    add(lineno, "sibling", cleaned)
            for match in LOCAL_DIR_REF_RE.finditer(unit):
                if match.start(1) > 0 and unit[match.start(1) - 1] == "/":
                    continue
                cleaned = _clean_ref(match.group(1))
                if cleaned:
                    add(lineno, "path", cleaned)
            for pattern in (CMD_SCRIPT_RE, REL_SCRIPT_RE, SLASH_SCRIPT_RE):
                for match in pattern.finditer(unit):
                    if match.start(1) > 0 and unit[match.start(1) - 1] == "/":
                        continue
                    prefix = unit[max(0, match.start(1) - 14):match.start(1)]
                    if "<skills-dir>/" in prefix:
                        continue
                    raw = match.group(1)
                    if raw.startswith("/") or "://" in raw:
                        continue
                    cleaned = _clean_ref(raw)
                    if cleaned:
                        add(lineno, "script", cleaned)
    return refs


def ref_exists(
    repo: Path,
    catalog_paths: set[str],
    skill_names: set[str],
    skill_path: str,
    kind: str,
    raw_ref: str,
) -> bool:
    """True when a referenced script or reference resolves in the catalog or repo."""
    skill_dir = posixpath.dirname(skill_path)
    if kind == "skills-dir":
        return f"skills/{raw_ref.removeprefix('<skills-dir>/')}" in catalog_paths
    if kind == "sibling":
        head = raw_ref.split("/", 1)[0]
        if head in skill_names:
            return f"skills/{raw_ref}" in catalog_paths
        return (repo / raw_ref).exists()
    if kind == "link":
        norm = posixpath.normpath(posixpath.join(skill_dir, raw_ref))
        return norm in catalog_paths or (
            not raw_ref.startswith("../") and (repo / raw_ref.removeprefix("./")).exists()
        )
    if kind == "path":
        norm = posixpath.normpath(posixpath.join(skill_dir, raw_ref))
        if norm in catalog_paths:
            return True
        if raw_ref.lstrip("./").startswith("scripts/") and not raw_ref.startswith("../"):
            return (repo / raw_ref.removeprefix("./")).exists()
        return False
    # kind == "script"
    head = raw_ref.split("/", 1)[0]
    if head in skill_names and f"skills/{raw_ref}" in catalog_paths:
        return True
    norm = posixpath.normpath(posixpath.join(skill_dir, raw_ref))
    return norm in catalog_paths or (
        not raw_ref.startswith("../") and (repo / raw_ref.removeprefix("./")).exists()
    )


def catalog_path(repo: Path) -> Path:
    """The first catalog source present, else the runtime crate's (for the error)."""
    paths = [repo / relative for relative in CATALOG_SOURCES]
    return next((path for path in paths if path.is_file()), paths[0])


def check(
    repo: Path,
    *,
    always_on_max: int = ALWAYS_ON_MAX_BYTES,
    use_baseline: bool = True,
) -> list[str]:
    if always_on_max <= 0:
        raise ValueError(f"always_on_max must be positive, got {always_on_max}")
    source_path = catalog_path(repo)
    source = source_path.read_text()
    findings: list[str] = []

    root_sizes: list[tuple[str, int]] = []
    for doc in ROOT_DOCS:
        path = repo / doc
        if path.is_file():
            text = path.read_text()
            root_sizes.append((doc, len(text.encode("utf-8"))))
            if len(text) >= ROOT_DOC_MAX_CHARS:
                findings.append(f"{doc}: {len(text)} chars, not under {ROOT_DOC_MAX_CHARS}")
    root_bytes = sum(size for _, size in root_sizes)

    for flavor, name in CATALOGS.items():
        entries = catalog(source, name)
        catalog_contents = {
            path: (source_path.parent / include).read_text()
            for path, include in entries
        }
        catalog_paths = set(catalog_contents)
        skill_names = {
            path.split("/")[1]
            for path in catalog_paths
            if path.startswith("skills/") and len(path.split("/")) >= 3
        }
        desc_sizes: list[tuple[str, int]] = []
        used_ref_baselines: set[tuple[str, str]] = set()

        for path, include in entries:
            content = catalog_contents[path]
            where = f"{flavor}/{path} ({include})"
            if is_skill_body(path):
                value = description(content)
                if not value:
                    findings.append(f"{where}: no description")
                else:
                    desc_sizes.append((f"{flavor}/{path}", len(value.encode("utf-8"))))
                    if len(value) > DESCRIPTION_MAX_CHARS:
                        findings.append(f"{where}: description is {len(value)} chars, over {DESCRIPTION_MAX_CHARS}")
                    elif len(value) > HOUSE_DESCRIPTION_MAX_CHARS:
                        findings.append(f"{where}: description is {len(value)} chars, over the "
                                        f"{HOUSE_DESCRIPTION_MAX_CHARS}-char house budget")
                    triggered = has_explicit_trigger(value) or is_opt_in(path, content, catalog_contents)
                    if not triggered:
                        if not (use_baseline and path in LEGACY_TRIGGER_BASELINE):
                            findings.append(
                                f"{where}: missing explicit trigger phrase "
                                "(Use when/for/after/immediately/at or Triggers) and not opt-in "
                                "(disable-model-invocation: true)"
                            )
                    elif use_baseline and path in LEGACY_TRIGGER_BASELINE:
                        findings.append(
                            f"{where}: stale trigger baseline entry — skill now declares a trigger "
                            "or opt-in; remove from LEGACY_TRIGGER_BASELINE"
                        )
                for lineno, kind, raw_ref in extract_skill_refs(content):
                    if not ref_exists(repo, catalog_paths, skill_names, path, kind, raw_ref):
                        key = (path, raw_ref)
                        if use_baseline and key in LEGACY_REF_BASELINE:
                            used_ref_baselines.add(key)
                        else:
                            findings.append(
                                f"{where}:{lineno}: missing referenced {kind} `{raw_ref}`"
                            )
            limits = BODY_LIMITS.get(path)
            if limits and flavor in limits[0]:
                _, max_bytes, max_lines = limits
                size, lines = len(content.encode()), len(content.splitlines())
                if max_bytes is not None and size > max_bytes:
                    findings.append(f"{where}: {size} bytes, over the {max_bytes}-byte limit")
                if lines > max_lines:
                    findings.append(f"{where}: {lines} lines, over the {max_lines}-line limit")

        if use_baseline:
            for key in sorted(LEGACY_REF_BASELINE):
                skill_path, raw_ref = key
                if skill_path in catalog_paths and key not in used_ref_baselines:
                    findings.append(
                        f"{flavor}/{skill_path}: stale ref baseline entry `{raw_ref}` — "
                        "path now resolves or was removed; delete from LEGACY_REF_BASELINE"
                    )

        catalog_bytes = sum(size for _, size in desc_sizes)
        total_always_on = root_bytes + catalog_bytes
        if total_always_on > always_on_max:
            contributors = sorted(root_sizes + desc_sizes, key=lambda item: (-item[1], item[0]))[:5]
            offenders = ", ".join(f"{item_path} ({item_bytes} B)" for item_path, item_bytes in contributors)
            findings.append(
                f"{flavor}/always-on: {total_always_on} bytes "
                f"(root {root_bytes} B + catalog {catalog_bytes} B), "
                f"over always_on_max ({always_on_max} bytes); largest offenders: {offenders}"
            )

    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("repo", nargs="?", default=".")
    parser.add_argument(
        "--always-on-max",
        type=int,
        default=ALWAYS_ON_MAX_BYTES,
        help=f"Hard byte cap for root AGENTS.md/CLAUDE.md + skill catalog descriptions (default: {ALWAYS_ON_MAX_BYTES})",
    )
    parser.add_argument(
        "--no-baseline",
        action="store_true",
        help="Disable pre-existing legacy baseline allowlist (fail on all legacy offenders too)",
    )
    args = parser.parse_args(argv)
    try:
        findings = check(
            Path(args.repo),
            always_on_max=args.always_on_max,
            use_baseline=not args.no_baseline,
        )
    except (OSError, ValueError) as error:
        print(f"builtin-skill-limits: {error}", file=sys.stderr)
        return 2
    for finding in findings:
        print(f"builtin-skill-limits: {finding}")
    print(f"builtin-skill-limits: {len(findings)} finding(s)")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
