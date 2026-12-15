#!/usr/bin/env python3
"""No-build lint: every identifier an agent-facing doc or injected string names must exist.

Scans the markdown listed in scripts/doc-identifiers.json and every string literal in
non-test Rust under cas-cli/src and crates/*/src. Five classes of identifier must resolve:

  path     a repo path in a backticked span, fenced line or markdown link exists
  command  `cas <subcommand ...>` is in scripts/cli-command-surface.json
  tool     `tool action=name key=value` names an accepted action and field
           (scripts/check-call-shapes.py owns required fields)
  config   a `section.key` or `cas config get|set KEY` is a ConfigMeta key
  gate     a G/H/W/N/C-nnn gate code has a `gate[CODE stage]: title` declaration

The Rust tests cli::tests::cli_command_surface_snapshot_matches_the_clap_tree and
mcp_action_surface_test keep the two JSON snapshots equal to the live surfaces.
An identifier that is correct for a user's project, not this repo, goes in the
`allow` list of the config with a reason and, when one file owns it, that `origin`.
An `allow` entry that matches no claim is itself an offender.

Exit 0 when clean, 1 with offenders (each with a FIX: line), 2 on bad input.
"""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import posixpath
import re
import subprocess
import sys

CONFIG = "scripts/doc-identifiers.json"
COMMAND_SURFACE = "scripts/cli-command-surface.json"
CONFIG_SEEDS = "crates/cas-runtime/src/config/meta/seed"
GATE_ROOTS = ("cas-cli/src", "crates", "scripts")
GATE_SKIP_DIRS = {"target", "node_modules", "tests", "fixtures", "gates"}
GATE_SUFFIXES = {".rs", ".sh", ".py", ".registry"}
GATE_DECLARATION = re.compile(r"^\s*(?://[/!]?|#|<!--|\*)\s*gate\[([GHWNC]-\d{2,3})\s+[a-z-]+[^\]]*\]:")
GATE_CODE = re.compile(r"(?<![A-Za-z0-9_-])([GHWNC]-\d{2,3})(?![0-9A-Za-z_])")
BUILTINS = "cas-cli/src/builtins/"
RELATIVE_EXTENSIONS = {"md", "rs", "py", "sh", "yml", "yaml", "toml", "json", "mjs"}
GLOBAL_FLAGS = {"--json", "--full", "-v", "--verbose", "-h", "--help", "-V", "--version"}
BARE_WORD = re.compile(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)*")
COMMAND = re.compile(r"(?:^|&&|\|\||[|;(])\s*(?:[$>]\s+)?(?:[A-Z_]+=\S+\s+)*cas((?: [^\s`|&;)\"']+)+)")
SPAN = re.compile(r"(`+)([^`\n]+?)\1")
QUOTED_RECIPE = re.compile(r"(['\"])(cas(?: [^'\"\n]+)+)\1")
LINK = re.compile(r"\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
FENCE = re.compile(r"^\s*(`{3,}|~{3,})")
PATH_CHARS = re.compile(r"[A-Za-z0-9_.@+\-*?\[\]/]+")
CONFIG_KEY = re.compile(r"[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+")
CONFIG_COMMAND = re.compile(r"\bcas config (?:get|set|reset|describe|unset)\s+([a-z][a-z0-9_.]*[a-z0-9_])")
# `daemon.log` is a file, not the `daemon` section's `log` key.
NOT_A_KEY_SUFFIX = {"rs", "py", "sh", "ts", "md", "toml", "json", "yml", "yaml", "log", "sock", "pid", "lock", "db",
                    "com", "org", "net", "io", "dev"}
PLACEHOLDER = re.compile(r"YYYY|X\.Y\.Z")
SURFACES = {
    "path": "git ls-files",
    "command": COMMAND_SURFACE,
    "tool": "scripts/mcp-call-surface.json",
    "config": CONFIG_SEEDS,
    "gate": "the `gate[CODE stage]: title` declarations",
}
TEST_PATH_PART = re.compile(r"^(tests?|.*_tests?|tests?_.*|fixtures)$")


class Repo:
    """What exists: tracked paths, CLI tree, config keys, gate codes, MCP surface."""

    def __init__(self, root: Path):
        self.root = root
        listed = subprocess.run(
            ["git", "-C", str(root), "ls-files", "--cached", "--others", "--exclude-standard"],
            check=True, capture_output=True, text=True).stdout.split("\n")
        self.files = {line for line in listed if line}
        self.entries = set()  # every file and every ancestor directory
        for path in self.files:
            parts = path.split("/")
            self.entries.add(path)
            self.entries.update("/".join(parts[:index]) for index in range(1, len(parts)))
        self.top_level = {path.split("/")[0] for path in self.files}
        self.commands = json.loads((root / COMMAND_SURFACE).read_text())["commands"]
        self.config_keys = config_keys(root)
        self.config_sections = {key.split(".")[0] for key in self.config_keys}
        self.gates = gate_codes(root)
        spec = importlib.util.spec_from_file_location("call_shapes", root / "scripts/check-call-shapes.py")
        self.call_shapes = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.call_shapes)
        self.tools = json.loads((root / self.call_shapes.SURFACE).read_text())["tools"]

    def exists(self, path: str) -> bool:
        path = path.rstrip("/")
        if any(char in path for char in "*?["):
            regex = glob_regex(path)
            return any(regex.fullmatch(entry) for entry in self.entries)
        return path in self.entries


def glob_regex(pattern: str) -> re.Pattern:
    out = []
    i = 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif pattern.startswith("**", i):
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    return re.compile("".join(out))


def matching(files, patterns) -> list[str]:
    regexes = [glob_regex(pattern) for pattern in patterns]
    return [path for path in sorted(files) if any(regex.fullmatch(path) for regex in regexes)]


def config_keys(root: Path) -> set[str]:
    keys = set()
    for path in sorted((root / CONFIG_SEEDS).glob("*.rs")):
        keys |= set(re.findall(r'"([a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+)"', path.read_text()))
    return keys


def gate_codes(root: Path) -> set[str]:
    """Codes declared as `gate[CODE stage]: title`, scanned like crates/cas-factory-ops/src/gates/declarations.rs."""
    codes = set()
    for base in GATE_ROOTS:
        for path in sorted((root / base).rglob("*")):
            parts = path.relative_to(root).parts
            if (not path.is_file() or path.suffix not in GATE_SUFFIXES or any(p in GATE_SKIP_DIRS for p in parts[:-1])
                    or path.name.endswith("_tests.rs") or path.name == "tests.rs"):
                continue
            text = path.read_text(errors="replace")
            if "gate[" in text:
                codes |= {match[1] for line in text.split("\n") if (match := GATE_DECLARATION.match(line))}
    return codes


# ----- text sources -------------------------------------------------------------------


def markdown_units(text: str):
    """(line, kind, text); kind is 'span', 'fence' or 'link'. Prose outside code spans is skipped."""
    fence = None
    for number, line in enumerate(text.split("\n"), 1):
        marker = FENCE.match(line)
        if marker:
            if fence is None:
                fence = marker[1][0]
            elif marker[1][0] == fence:
                fence = None
            continue
        if fence is not None:
            yield number, "fence", line
            continue
        for match in SPAN.finditer(line):
            yield number, "span", match[2]
        for match in LINK.finditer(SPAN.sub(" ", line)):
            yield number, "link", match[1]


def rust_literals(source: str):
    """(line, text) for every string literal outside comments and `#[cfg(test)]` blocks."""
    out = []
    i, n, line, depth = 0, len(source), 1, 0
    pending_test, test_exit_depth = False, None
    while i < n:
        c = source[i]
        if c == "\n":
            line, i = line + 1, i + 1
        elif source.startswith("//", i):
            while i < n and source[i] != "\n":
                i += 1
        elif source.startswith("/*", i):
            nest, i = 1, i + 2
            while i < n and nest:
                if source.startswith("/*", i):
                    nest, i = nest + 1, i + 2
                elif source.startswith("*/", i):
                    nest, i = nest - 1, i + 2
                else:
                    line += source[i] == "\n"
                    i += 1
        elif c == "'":
            if source.startswith("'\\", i):
                end = source.find("'", i + 3)
                i = end + 1 if end >= 0 else n
            elif i + 2 < n and source[i + 2] == "'":
                i += 3
            else:
                i += 1
        elif c in "rb" and (m := re.match(r'(?:br|r|b)(#*)"', source[i:i + 12])) and not (
                i and (source[i - 1].isalnum() or source[i - 1] == "_")):
            start, i = line, i + m.end()
            if m[0].startswith(("r", "br")):
                end = source.find('"' + m[1], i)
                end = n if end < 0 else end
                text, i = source[i:end], end + 1 + len(m[1])
                line += text.count("\n")
            else:
                text, i, line = read_escaped(source, i, line)
            if test_exit_depth is None:
                out.append((start, text))
        elif c == '"':
            start = line
            text, i, line = read_escaped(source, i + 1, line)
            if test_exit_depth is None:
                out.append((start, text))
        elif c == "{":
            depth += 1
            if pending_test:
                pending_test, test_exit_depth = False, depth - 1
            i += 1
        elif c == "}":
            depth -= 1
            if depth == test_exit_depth:
                test_exit_depth = None
            i += 1
        elif c == ";":
            pending_test, i = False, i + 1
        elif source.startswith("#[cfg(test)]", i):
            pending_test, i = True, i + len("#[cfg(test)]")
        else:
            i += 1
    return out


def read_escaped(source: str, i: int, line: int) -> tuple[str, int, int]:
    """Body of a normal string from `i` (after the opening quote): text, next index, line."""
    out, n = [], len(source)
    while i < n and source[i] != '"':
        if source[i] == "\\" and i + 1 < n:
            nxt = source[i + 1]
            if nxt == "\n":
                i, line = i + 2, line + 1
                while i < n and source[i] in " \t\n":
                    line += source[i] == "\n"
                    i += 1
                continue
            out.append({"n": "\n", "t": "\t", '"': '"', "\\": "\\", "'": "'"}.get(nxt, "\\" + nxt))
            i += 2
            continue
        line += source[i] == "\n"
        out.append(source[i])
        i += 1
    return "".join(out), i + 1, line


# ----- checks -------------------------------------------------------------------------


def clean_path(token: str) -> str:
    token = token.lstrip("`'\"([<").rstrip("`'\",;:)]>.!").strip()
    return re.sub(r"(#L?\d+(-L?\d+)?|:\d+(-\d+)?(:\d+)?)+$", "", token)


def path_claim(token: str, roots: set[str], ignored: tuple[str, ...]) -> str | None:
    """The repo path a token claims, or None when it names no path inside `roots`."""
    path = clean_path(token)
    relative = path.startswith(("./", "../"))
    if (not PATH_CHARS.fullmatch(path) or "..." in path or path.endswith("/..") or path.startswith(ignored)
            or PLACEHOLDER.search(path)):
        return None
    parts = [part for part in path.split("/") if part not in ("", ".", "..")]
    if len(parts) < 2 and not (relative and parts):
        return None
    if not relative and parts[0] not in roots:
        return None
    return path


def link_candidates(origin: str, path: str) -> list[str]:
    """Repo paths a link or path claim may mean, relative to the repo root or the file."""
    beside = posixpath.normpath(posixpath.join(posixpath.dirname(origin), path))
    names = [] if path.startswith("../") else [path.removeprefix("./")]
    if origin.startswith(BUILTINS) and not path.startswith("/"):
        return names + installed_candidates(origin, path)
    return names + [beside]


def installed_candidates(origin: str, target: str) -> list[str]:
    """Repo files a builtin's relative link may mean: builtins install as `skills/<name>/SKILL.md`."""
    rel = origin.removeprefix(BUILTINS)
    flavor = rel.split("/")[0] + "/" if rel.startswith(("codex/", "grok/")) else ""
    canonical = rel.removeprefix(flavor)
    flat = re.fullmatch(r"skills/([^/]+)\.md", canonical)
    resolved = posixpath.normpath(posixpath.join(f"skills/{flat[1]}" if flat else posixpath.dirname(canonical), target))
    names = [resolved]
    if skill := re.fullmatch(r"(skills/[^/]+)/SKILL\.md", resolved):
        names.append(skill[1] + ".md")
    return [BUILTINS + prefix + name for prefix in (flavor, "") for name in names]


def command_hits(text: str, repo: Repo) -> list[str]:
    """Each `cas <subcommand ...>` prefix that is not in the CLI tree."""
    hits = []
    for match in COMMAND.finditer(text):
        node, path = {"subcommands": repo.commands}, ["cas"]
        for word in match[1].split():
            if word in GLOBAL_FLAGS:
                continue
            subs = node.get("subcommands")
            if word.startswith("-") or not subs:
                break
            found = word if word in subs else next((k for k, v in subs.items() if word in v.get("aliases", [])), None)
            if found is None:
                if BARE_WORD.fullmatch(word) and not node.get("args"):
                    hits.append(" ".join(path + [word]))
                break
            node = subs[found]
            path.append(found)
    return hits


def config_hit(key: str, repo: Repo) -> bool:
    """True when `key` is under a ConfigMeta section yet is neither a key nor a key group."""
    return (key.split(".")[0] in repo.config_sections and key.split(".")[-1] not in NOT_A_KEY_SUFFIX
            and key not in repo.config_keys and not any(real.startswith(key + ".") for real in repo.config_keys))


def lint_text(text: str, origin: str, repo: Repo, roots: set[str], ignored: tuple[str, ...], kind: str,
              line: int) -> list[tuple[int, str, str, str]]:
    """(line, class, identifier, shown) for one markdown unit or Rust literal fragment."""
    found = []
    if kind == "link":
        target = text.split("#")[0]
        if (target and re.search(r"[./]", target) and not re.match(r"[A-Za-z][A-Za-z0-9+.-]*:", target)
                and not target.startswith(("/", "~", "<", "{")) and "*" not in target
                and not any(repo.exists(name) for name in link_candidates(origin, target))):
            found.append((line, "path", target, text))
        return found
    for token in text.split():
        claim = path_claim(token, roots, ignored)
        relative = claim is not None and claim.startswith(("./", "../"))
        if relative and (kind == "fence" or len(text.split()) > 1 or claim.rsplit(".", 1)[-1] not in RELATIVE_EXTENSIONS):
            continue  # an import, or a command or path in someone else's project
        if claim and not any(repo.exists(name) for name in link_candidates(origin, claim)):
            found.append((line, "path", claim, text))
    found += [(line, "command", command, text) for command in command_hits(text, repo)]
    keys = CONFIG_COMMAND.findall(text)
    head = re.split(r"\s*=\s*|\s+", text.strip().rstrip(".,;:"))[0].rstrip(".,;:")
    if CONFIG_KEY.fullmatch(head):
        keys.append(head)
    found += [(line, "config", key, text) for key in dict.fromkeys(keys) if config_hit(key, repo)]
    found += [(line, "gate", match[1], text) for match in GATE_CODE.finditer(text) if match[1] not in repo.gates]
    for _, defect, call in repo.call_shapes.lint(text, origin, repo.tools):
        if not defect.split(": ", 1)[1].startswith("missing "):
            found.append((line, "tool", defect, call))
    return found


def literal_units(literal: str, line: int):
    """Backticked spans and quoted `'cas ...'` recipes of an injected string; other prose names nothing checkable."""
    for pattern, group in ((SPAN, 2), (QUOTED_RECIPE, 2)):
        for match in pattern.finditer(literal):
            yield match[group], line + literal[:match.start()].count("\n")


def scan(repo: Repo, config: dict) -> list[tuple[str, int, str, str, str]]:
    allow = {(e["class"], e["identifier"], e.get("origin")) for e in config.get("allow", [])}
    used = set()
    skip = set(matching(repo.files, [entry["glob"] for entry in config.get("exclude", [])]))
    shipped = set(matching(repo.files, config["shipped"]))
    ignored = tuple(config.get("ignore_path_prefixes", []))
    sources = [(path, "doc") for path in matching(repo.files, config["docs"])]
    sources += [(path, "rust") for path in matching(repo.files, config["rust"])
                if not any(TEST_PATH_PART.match(part.removesuffix(".rs")) for part in path.split("/"))]
    offenders = []
    for path, source_kind in sources:
        if path in skip:
            continue
        # Shipped text and injected strings run in other people's repos: only this repo's own roots name its files.
        roots = set(config["shipped_roots"]) if path in shipped or source_kind == "rust" else repo.top_level
        text = (repo.root / path).read_text(errors="replace")
        if source_kind == "doc":
            units = markdown_units(text)
        else:
            units = ((number, "span", fragment) for start, literal in rust_literals(text)
                     for fragment, number in literal_units(literal, start))
        for number, kind, unit in units:
            for hit in lint_text(unit, path, repo, roots, ignored, kind, number):
                key = next((k for k in ((hit[1], hit[2], path), (hit[1], hit[2], None)) if k in allow), None)
                if key:
                    used.add(key)
                else:
                    offenders.append((path, *hit))
    # An allow entry that no longer matches a claim is dead weight: it would hide the next real one.
    offenders += [(CONFIG, 0, "allow", f"{klass} {identifier}", "no claim matches this entry; delete it")
                  for klass, identifier, origin in sorted(allow - used, key=str)]
    return offenders


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    try:
        config = json.loads((root / CONFIG).read_text())
        offenders = sorted(dict.fromkeys(scan(Repo(root), config)))
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"doc-identifiers: cannot lint: {error}")
        return 2
    for origin, line, klass, identifier, shown in offenders:
        if klass == "allow":
            print(f"{origin}: allow entry `{identifier}` matches no claim — delete it")
            continue
        print(f"{origin}:{line}: {klass} `{identifier}` does not resolve — {shown.strip()[:140]}")
        print(f"FIX: delete the claim or name a real {klass}; real ones: {SURFACES[klass]}")
    if not offenders:
        print("doc-identifiers: every named path, command, tool call, config key and gate code resolves")
    return 1 if offenders else 0


if __name__ == "__main__":
    sys.exit(main())
