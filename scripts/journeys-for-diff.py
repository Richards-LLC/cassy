#!/usr/bin/env python3
# gate[C-41 qa]: Journey selection for QA (journeys-for-diff.py)
"""Map changed paths to the user journeys they touch (docs/qa/journeys.md).

Usage:
  journeys-for-diff.py <base-ref> [<head-ref>]   paths changed base..head (default HEAD)
  journeys-for-diff.py --paths <path>...         explicit repo-relative paths
  journeys-for-diff.py --all                     every catalog journey
  journeys-for-diff.py --check                   validate the catalog; exit 1 on errors

Prints JSON: {"catalog": ..., "journeys": [{"id", "title", "surface", "suite", "reason"}]}.
Derived hub-web/dist/** is ignored. Browser source roots are declared by
catalog Touches and expanded through static relative imports from source and
specs. main.ts and shared fixture hunks use symbol ownership; styles.css uses
changed selectors. Global tokens/base rules, runtime/build configuration and
unattributed changes select the surface with an explanatory reason.
With a base, catalog changes select changed entries and surfaces with changed
surface declarations or membership. Unattributed catalog edits stay broad.
Known additive panel wiring keeps its readers and the release journeys
affected by changes to the shared shell.

Diff mode retains base...head semantics and reads the catalog/graph at head.
For --paths/--check/--all from another checkout, set CAS_JOURNEYS_HEAD to the
reviewed revision; CAS_JOURNEYS_BASE supplies CSS/main/fixture hunk context.
Without that context those files select the surface safely. Uncertain source
parsing selects every catalog journey with a reason; Git/catalog errors exit
nonzero. An unrelated/derived-only diff produces an empty list and exit 0.

The catalog contract is described in docs/qa/journey-evaluation.md.
"""

from __future__ import annotations

import difflib
import fnmatch
import functools
import json
import os
import re
import subprocess
import sys
from pathlib import Path

CATALOG = "docs/qa/journeys.md"
REGISTRY = "docs/qa/journeys.yaml"
REQUIRED = ("Entry", "Goal", "Touches", "Suite", "Gaps")
BLOCKS = ("Steps", "Expected experience", "Edge paths")
ID_RE = re.compile(r"^[A-Z]+-J[0-9]+$")


def repo_root() -> Path:
    override = os.environ.get("CAS_JOURNEYS_ROOT")
    if override:
        return Path(override)
    out = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True, check=True)
    return Path(out.stdout.strip())


def globs(value: str) -> list[str]:
    return re.findall(r"`([^`]+)`", value)


def parse(text: str) -> tuple[dict[str, list[str]], list[dict]]:
    """Return ({surface: surface-wide globs}, [journey])."""
    surfaces: dict[str, list[str]] = {}
    journeys: list[dict] = []
    surface = None
    current = None
    block = None
    for line in text.splitlines():
        if line.startswith("## "):
            surface = line[3:].strip()
            surfaces.setdefault(surface, [])
            current, block = None, None
            continue
        if line.startswith("### "):
            head = line[4:].strip()
            ident, _, title = head.partition(" · ")
            current = {"id": ident.strip(), "title": title.strip(), "surface": surface, "fields": {}, "blocks": {}}
            journeys.append(current)
            block = None
            continue
        field = re.match(r"^- \*\*([A-Za-z -]+):\*\*\s*(.*)$", line)
        if field and current is None and surface is not None:
            if field.group(1) == "Surface-wide":
                surfaces[surface] = globs(field.group(2))
            continue
        if current is None:
            continue
        if field and block is None:
            current["fields"][field.group(1)] = field.group(2).strip()
            continue
        heading = re.match(r"^(?:\*\*([A-Za-z ]+)\*\*|#### ([A-Za-z ]+))\s*$", line)
        if heading:
            block = heading.group(1) or heading.group(2)
            current["blocks"][block] = []
            continue
        item = re.match(r"^\s*(?:[0-9]+\.|-)\s+(.*)$", line)
        if item and block is not None:
            current["blocks"][block].append(item.group(1).strip())
    return surfaces, journeys


def suite_path(journey: dict) -> str | None:
    found = globs(journey["fields"].get("Suite", ""))
    return found[0] if found else None


def check(root: Path, surfaces: dict[str, list[str]], journeys: list[dict], tree=None) -> list[str]:
    errors: list[str] = []
    if not journeys:
        errors.append("catalog has no journeys")
    seen: set[str] = set()
    for surface, wide in surfaces.items():
        if not wide:
            errors.append(f"surface {surface}: missing **Surface-wide:** globs")
    for journey in journeys:
        ident = journey["id"]
        where = f"{ident or '<no id>'}"
        if not ID_RE.match(ident):
            errors.append(f"{where}: id must look like HUB-J1")
        if ident in seen:
            errors.append(f"{where}: duplicate id")
        seen.add(ident)
        if not journey["title"]:
            errors.append(f"{where}: heading must be '### <ID> · <title>'")
        for name in REQUIRED:
            if not journey["fields"].get(name):
                errors.append(f"{where}: missing **{name}:**")
        if not globs(journey["fields"].get("Touches", "")):
            errors.append(f"{where}: **Touches:** needs at least one `glob`")
        for name in BLOCKS:
            if not journey["blocks"].get(name):
                errors.append(f"{where}: missing non-empty **{name}** list")
        suite = journey["fields"].get("Suite", "")
        spec = suite_path(journey)
        if spec is None:
            if not suite.startswith("not automated"):
                errors.append(f"{where}: **Suite:** must be a `spec path` or 'not automated — <reason>'")
            continue
        spec_file = root / spec
        exists = spec in tree.paths if tree else spec_file.is_file()
        if not exists:
            errors.append(f"{where}: suite {spec} does not exist")
            continue
        body = tree.read(spec) if tree else spec_file.read_text()
        if not re.search(rf"""['"`]{re.escape(ident)}\b""", body):
            errors.append(f"{where}: {spec} has no test titled with {ident}")
        for step in journey["blocks"].get("Steps", []):
            title = step.split(" — ")[0].strip()
            if title and title not in body:
                errors.append(f"{where}: step '{title}' has no matching test.step in {spec}")
    return errors


def changed_paths(root: Path, base: str, head: str) -> list[str]:
    out = subprocess.run(
        ["git", "-C", str(root), "diff", "--name-only", f"{base}...{head}"],
        capture_output=True, text=True,
    )
    if out.returncode != 0:
        sys.stderr.write(out.stderr)
        raise SystemExit(2)
    return [line for line in out.stdout.splitlines() if line]


class SourceTree:
    """Read a reviewed revision without checking it out, or the working tree."""
    def __init__(self, root: Path, revision: str | None = None):
        self.root, self.revision = root, revision
        self.cache: dict[str, str] = {}
        self.imports: dict[str, set[str]] = {}
        if revision:
            result = subprocess.run(["git", "-C", str(root), "ls-tree", "-r", "--name-only", revision], capture_output=True, text=True, check=True)
            self.paths = set(result.stdout.splitlines())
        else:
            self.paths = {str(p.relative_to(root)) for folder in ("hub-web/src", "hub-web/e2e", "hub-web/scripts", "hub-web/public") for p in (root / folder).rglob("*") if p.is_file()}
            self.paths.update(p for p in (CATALOG, REGISTRY, "hub-web/package.json", "hub-web/package-lock.json", "hub-web/vite.config.ts", "hub-web/index.html") if (root / p).is_file())

    def read(self, path: str) -> str:
        if path not in self.cache:
            if path not in self.paths:
                self.cache[path] = ""
            elif self.revision:
                self.cache[path] = subprocess.run(["git", "-C", str(self.root), "show", f"{self.revision}:{path}"], capture_output=True, text=True, check=True).stdout
            else:
                self.cache[path] = (self.root / path).read_text()
        return self.cache[path]

    def resolve(self, importer: str, request: str) -> str | None:
        if not request.startswith("."):
            return None
        path = os.path.normpath(str(Path(importer).parent / request))
        candidates = [path, *(path + ext for ext in (".ts", ".tsx", ".js", ".mjs")), *(path + "/index" + ext for ext in (".ts", ".tsx", ".js", ".mjs"))]
        if path.endswith((".js", ".mjs")):
            candidates.extend([str(Path(path).with_suffix(".ts")), str(Path(path).with_suffix(".tsx"))])
        return next((p for p in candidates if p in self.paths), None)

    @functools.cached_property
    def app_sources(self) -> set[str]:
        return {
            p for p in self.paths if p == "hub-web/index.html" or (
                p.startswith(("hub-web/src/", "hub-web/public/")) and p.endswith((".ts", ".tsx", ".js", ".mjs", ".html"))
                and not p.endswith((".test.ts", ".spec.ts"))
            )
        }

    @functools.cached_property
    def app_tokens(self) -> set[str]:
        return {token for p in self.app_sources for token in re.findall(r"[\w-]+", self.read(p))}

    @functools.cached_property
    def dom_tokens(self) -> set[str]:
        declarations = re.compile(r"""\b(?:class|className|id|fieldClass)\s*[:=]\s*(['"])([^'"\n]+)\1""")
        return {token for p in self.app_sources for _, value in declarations.findall(self.read(p))
                for token in value.split() if re.fullmatch(r"[\w-]+", token)}


# These are source import statements, not strings passed to page.goto. The
# catalog Touches fields provide the explicit bridge to browser-owned modules.
IMPORT_RE = re.compile(r"\b(?:import|export)(?!\s+type\b)\s+(?:[^;]*?\s+from\s*)?[\"'](\.[^\"']+)[\"']", re.MULTILINE)
EXPRESSION_WORDS = ("return", "throw", "case", "yield", "void", "typeof", "delete", "await")


def mask_comments(text: str, strings: bool = False) -> str:
    """Mask lexical literals without mistaking regex quotes/braces for code.

    Preserve offsets/newlines for hunk ownership. A slash after an operand is
    division; expression-start punctuation/keywords can introduce a regex.
    This remains a conservative source scanner, not a TypeScript parser.
    """
    output = list(text)
    previous = ""
    index = 0
    word_token = re.compile(r"[\w$]+")

    def mask(start: int, end: int):
        for pos in range(start, end):
            if output[pos] != "\n":
                output[pos] = " "

    while index < len(text):
        char = text[index]
        if char.isspace():
            index += 1
            continue
        start = index
        if text.startswith("//", index) or text.startswith("/*", index):
            if text.startswith("//", index):
                end = text.find("\n", index)
                index = len(text) if end < 0 else end
            else:
                end = text.find("*/", index + 2)
                index = len(text) if end < 0 else end + 2
            mask(start, index)
            continue
        if char in "\"'`":
            index += 1
            while index < len(text):
                if text[index] == "\\":
                    index += 2
                elif text[index] == char:
                    index += 1
                    break
                else:
                    index += 1
            index = min(index, len(text))
            if strings:
                mask(start, index)
            previous = "literal"
            continue
        if char == "/" and (previous in ("", "(", "[", "{", "=", ":", ",", ";", "!", "?", "&", "|", ">")
                            or previous in EXPRESSION_WORDS):
            index += 1
            in_class = False
            while index < len(text) and text[index] != "\n":
                if text[index] == "\\":
                    index += 2
                    continue
                if text[index] == "[":
                    in_class = True
                elif text[index] == "]":
                    in_class = False
                elif text[index] == "/" and not in_class:
                    index += 1
                    while index < len(text) and text[index].isalpha():
                        index += 1
                    break
                index += 1
            else:
                raise ValueError("Unterminated regex literal")
            mask(start, index)
            previous = "literal"
            continue
        if (char == "!" and index and not text[index - 1].isspace() and previous not in EXPRESSION_WORDS
                and (previous in (")", "]", "literal") or word_token.fullmatch(previous))):
            # TypeScript's postfix `value!` is still an operand: a slash after it divides.
            index += 1
            continue
        word = word_token.match(text, index)
        if word:
            previous = word.group()
            index += len(previous)
        else:
            previous = char
            index += 1
    return "".join(output)


def imported_modules(tree: SourceTree, path: str) -> set[str]:
    # Every journey's closure walks the same modules: parse each one once.
    if path not in tree.imports:
        found: set[str] = set()
        if path.endswith((".ts", ".tsx", ".js", ".mjs")):
            text = mask_comments(tree.read(path))
            requests = IMPORT_RE.findall(text) + re.findall(r"\bimport\s*\(\s*[\"'](\.[^\"']+)[\"']\s*\)", text)
            found = {module for request in requests if (module := tree.resolve(path, request)) and not module.startswith("hub-web/dist/")}
        tree.imports[path] = found
    return tree.imports[path]


def closure(tree: SourceTree, roots: set[str]) -> set[str]:
    visited: set[str] = set()
    pending = list(roots)
    while pending:
        path = pending.pop()
        if path in visited:
            continue
        visited.add(path)
        pending.extend(imported_modules(tree, path) - visited)
    return visited


def catalog_sections(text: str) -> tuple[str, dict[str, str], dict[str, tuple[str, str]]]:
    """Keep prose which the field parser does not need for validation."""
    intro, *sections = re.split(r"(?=^#{2,3} )", text, flags=re.MULTILINE)
    headers, blocks = {}, {}
    surface = None
    for section in sections:
        heading = section.partition("\n")[0]
        wide = re.findall(r"^\s*- \*\*Surface-wide:\*\*", section, flags=re.MULTILINE)
        if heading.startswith("## "):
            surface = heading[3:].strip()
            if surface in headers or len(wide) != 1:
                raise ValueError("ambiguous catalog surface")
            headers[surface] = section.rstrip()
        else:
            ident = heading[4:].partition(" · ")[0].strip()
            if surface is None or ident in blocks or not ID_RE.fullmatch(ident) or wide:
                raise ValueError("ambiguous catalog journey")
            blocks[ident] = (surface, section.rstrip())
    return intro.rstrip(), headers, blocks


def catalog_changes(before: SourceTree | None, after: SourceTree, journeys: list[dict]) -> set[str]:
    current = {j["id"] for j in journeys}
    if not before:
        return current
    old_text, new_text = before.read(CATALOG), after.read(CATALOG)
    try:
        old_intro, old_headers, old = catalog_sections(old_text)
        new_intro, new_headers, new = catalog_sections(new_text)
    except ValueError:
        return current
    if not old or new.keys() != current or old_intro != new_intro:
        return current
    wide = {s for s in old_headers.keys() | new_headers.keys() if old_headers.get(s) != new_headers.get(s)}
    wide.update(old[i][0] for i in old.keys() - new.keys())
    for i in old.keys() & new.keys():
        if old[i][0] != new[i][0]:
            wide.update((old[i][0], new[i][0]))
    changed = {i for i, block in new.items() if block != old.get(i) or block[0] in wide}
    # For example, a surface order change is outside an individual block.
    return changed or (current if old_text != new_text else set())


def changed_lines(old: str, new: str) -> tuple[list[str], list[str]]:
    before, after = old.splitlines(), new.splitlines()
    removed, added = [], []
    for tag, a, b, c, d in difflib.SequenceMatcher(None, before, after, autojunk=False).get_opcodes():
        if tag != "equal":
            removed.extend(before[a:b])
            added.extend(after[c:d])
    return removed, added


def added_connection_methods(old: str, new: str) -> set[str]:
    methods = re.compile(
        r'^  async (\w+)\([^\n]*\): Promise<\w+> \{\n +return this\.request\([^\n]+\);\n  \}$',
        re.MULTILINE,
    )
    names = {m[1] for m in methods.finditer(new) if not re.search(rf"\b{m[1]}\s*\(", old)}
    without_methods = methods.sub(lambda m: "" if m[1] in names else m[0], new)
    imports = r'^import type \{[^}\n]+\} from "[^"\n]+";$'
    remainder = re.sub(imports, lambda m: m[0] if m[0] in old else "", without_methods, flags=re.MULTILINE)
    return names if nonblank_lines(remainder) == nonblank_lines(old) else set()


def nonblank_lines(text: str) -> list[str]:
    return [line for line in text.splitlines() if line.strip()]


def adds_shell_button(old: str, new: str) -> bool:
    removed, added = changed_lines(old, new)
    lines = [line for line in added if line.strip()]
    if len(removed) != 1 or len(lines) != 2:
        return False
    declaration = re.fullmatch(r"""const (\w+) = '<button [^']+</button>';""", lines[0])
    if not declaration:
        return False
    condition = '${model.paired ? ' + declaration[1] + ' : ""}'
    return lines[1].count(condition) == 1 and lines[1].replace(condition, "") == removed[0]


def added_button(receiver: str, selector: str, before: SourceTree, after: SourceTree) -> bool:
    if receiver == "document" and (by_id := re.fullmatch(r"#([\w-]+)", selector)):
        attribute, value = "id", by_id[1]
        if value in before.app_tokens:
            return False
    elif receiver == "palette" and (by_data := re.fullmatch(r"\[data-palette-action='([\w-]+)'\]", selector)):
        attribute, value = "data-palette-action", by_data[1]
    else:
        return False
    marker = rf"""(?<![\w-]){attribute}\s*=\s*(['"]){value}\1"""
    if receiver == "palette":
        old_controls = re.compile(marker + rf"""|\bpaletteAction['"]?\s*[:=]\s*['"]{value}['"]"""
                                  + rf"""|['"]{attribute}['"]\s*,\s*['"]{value}['"]""")
        if any(old_controls.search(before.read(p)) for p in before.app_sources):
            return False
    button = re.compile(rf"""<button\b[^<>]*\s{marker}(?=\s|/?>)[^<>]*>""")
    definitions = [p for p in after.app_sources for _ in button.finditer(after.read(p))]
    if len(definitions) != 1:
        return False
    source, = definitions
    old, new = before.read(source), after.read(source)
    if receiver == "document":
        if source != "hub-web/src/conversation-shell.ts":
            return False
        return adds_shell_button(old, new)
    if source != "hub-web/src/palette-commands.ts":
        return False
    removed, added = changed_lines(mask_comments(old), mask_comments(new))
    return not removed and any(button.match(line.strip()) for line in added)


def added_lazy_panel(before: SourceTree, after: SourceTree, path: str) -> str | None:
    old, new = before.read(path), after.read(path)
    entries = re.finditer(
        r'^let (\w+): Promise<import\("([^"]+)"\)\.\w+> \| undefined;\n'
        r'function (\w+)\(\): void \{\n  \1 \?\?= import\("\2"\)\.',
        new, re.MULTILINE,
    )
    fresh = [entry for entry in entries if not re.search(rf"\b(?:{entry[1]}|{entry[3]})\b", old)]
    if not fresh:
        return None
    if len(fresh) != 1 or not old:
        raise ValueError("unattributed new lazy entry points")
    entry, = fresh
    start = new.index("{\n", entry.start())
    clean = mask_comments(new, strings=True)
    if clean[:entry.start()].count("{") != clean[:entry.start()].count("}"):
        raise ValueError("new lazy panel declaration is not top-level")
    end = matching_brace(clean, start)
    remainder = new[:entry.start()] + new[end + 1:]
    # New variable names do not prove that an existing control is untouched.
    binding = (
        r'^  const (\w+) = (document|palette)\.querySelector<HTMLButtonElement>\("([^"\n]+)"\);\n'
        rf'  if \(\1\) \1\.onclick = (?:{entry[3]}|\(\) => \{{ closePalette\(\); {entry[3]}\(\); \}});$'
    )
    bindings = re.findall(binding, remainder, re.MULTILINE)
    without_bindings = re.sub(binding, "", remainder, flags=re.MULTILINE)
    if (not bindings or nonblank_lines(without_bindings) != nonblank_lines(old)
            or any(not added_button(receiver, selector, before, after) for _, receiver, selector in bindings)):
        raise ValueError("new lazy panel may change existing or unverified controls")
    if module := after.resolve(path, entry[2]):
        return module
    raise ValueError("new lazy panel module cannot be resolved")


def added_usage_journeys(old: str, new: str) -> set[str]:
    # Only appended counter registrations qualify. Changes to counting,
    # storage, or existing registrations keep their ordinary import readers.
    start = 'export const USAGE_ACTIONS = {\n'
    end = '} as const;'
    prefix, found, rest = old.partition(start)
    entries, closed, suffix = rest.partition(end)
    if not found or not closed:
        return set()
    existing = prefix + start + entries
    tail = end + suffix
    if not new.startswith(existing) or not new.endswith(tail):
        return set()
    ids = set()
    for line in new[len(existing):-len(tail)].splitlines():
        row = re.fullmatch(r'  "([\w.-]+)": "([A-Z]+-J\d+)",', line)
        if not row or f'"{row[1]}"' in entries:
            return set()
        ids.add(row[2])
    return ids


def css_rules(text: str) -> dict[tuple[tuple[str, ...], str], str]:
    """Retain conditional context; a changed media query changes its children."""
    text = mask_comments(text)
    clean = mask_comments(text, strings=True)
    rules: dict[tuple[tuple[str, ...], str], str] = {}
    def parse_block(start: int, end: int, context: tuple[str, ...]):
        cursor = start
        while cursor < end:
            opening = text.find("{", cursor, end)
            semicolon = text.find(";", cursor, end)
            if semicolon >= 0 and (opening < 0 or semicolon < opening):
                prelude = text[cursor:semicolon].strip()
                if prelude:
                    rules[(context, prelude)] = ";"
                cursor = semicolon + 1
                continue
            if opening < 0:
                if text[cursor:end].strip():
                    raise ValueError("Unparsed CSS trailing text")
                break
            prelude = re.sub(r"\s+", " ", text[cursor:opening].strip())
            closing = matching_brace(clean, opening)
            if closing >= end:
                raise ValueError("Unbalanced CSS rule")
            if re.match(r"@(media|supports|container|layer|scope)\b", prelude):
                parse_block(opening + 1, closing, context + (prelude,))
            else:
                key = (context, prelude)
                # Duplicate selectors cascade: keep each occurrence's body.
                rules[key] = rules.get(key, "") + re.sub(r"\s+", " ", text[opening + 1:closing].strip()) + "\n"
            cursor = closing + 1
    parse_block(0, len(text), ())
    return rules


def matching_brace(text: str, opening: int) -> int:
    depth = 0
    for index in range(opening, len(text)):
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
            if depth == 0:
                return index
    raise ValueError("Unbalanced brace")


def global_selector(selector: str) -> bool:
    return selector.startswith("@") or any(":root" in part or not re.search(r"[.#][\w-]+", part) for part in selector.split(","))


def selector_anchors(selector: str) -> set[str]:
    # Use the final compound selector, not common ancestor .conversation-context,
    # so one rail component does not select every page using the shell.
    anchors: set[str] = set()
    for part in selector.split(","):
        compound = re.split(r"\s+|[>+~]", part.strip())[-1]
        anchors.update(re.findall(r"[.#]([\w-]+)", compound))
    return anchors


def dom_selector_anchors(text: str) -> set[str]:
    """Literal DOM lookups retain UI ownership when a handler is extracted."""
    anchors: set[str] = set()
    pattern = r"\.\s*(?:closest|matches|querySelector(?:All)?)(?:\s*<[^>]*>)?\s*\(\s*(?P<quote>[\"'`])(?P<selector>(?:\\.|(?!(?P=quote)).)*)(?P=quote)\s*\)"
    for match in re.finditer(pattern, mask_comments(text), re.DOTALL):
        selector = match.group("selector")
        if "${" not in selector:
            anchors.update(selector_anchors(selector))
    return anchors


def additive_recorders(before: str, after: str, old_region: str, new_region: str) -> set[str]:
    """Allow only new observation fields in an otherwise byte-preserved dispatch.

    Unknown statement shapes stay wide. In particular, existing branch/method
    lines cannot change, and arbitrary recorder calls are not assumed pure.
    """
    added = []
    for tag, _, _, start, end in difflib.SequenceMatcher(
            None, old_region.splitlines(), new_region.splitlines(), autojunk=False).get_opcodes():
        if tag not in ("equal", "insert"):
            return set()
        if tag == "insert":
            added.extend(new_region.splitlines()[start:end])
    names: set[str] = set()
    for line in added:
        code = mask_comments(line).strip()
        if not code:
            continue
        match = re.fullmatch(
            r"(?:if\s*\(\s*([\w$]+)\.([\w$]+)\s*\)\s*)?"
            r"this\.([\w$]+)(?:\.push\((.*)\)|\s*=\s*(.*));", code)
        if not match:
            return set()
        receiver, guard, field, pushed, assigned = match.groups()
        if re.search(rf"\b{re.escape(field)}\b", mask_comments(before)):
            return set()
        if not re.search(rf"\b(?:readonly|private|public|protected)\s+{re.escape(field)}\s*[:=]", mask_comments(after)):
            return set()
        if guard and re.search(rf"\b{re.escape(receiver)}\s*\.\s*{re.escape(guard)}\b", mask_comments(old_region)):
            return set()
        raw_value = pushed if pushed is not None else assigned
        if "`" in raw_value:
            return set()
        value = mask_comments(raw_value, strings=True)
        if re.search(r"\b(?:await|return|throw|new|delete|yield|if|else)\b|[;=?!]|\+\+|--|`", value):
            return set()
        if any(call not in ("Number", "String", "Boolean") for call in re.findall(r"([\w$.]+)\s*\(", value)):
            return set()
        # Reject property accessors, spread, computed calls and other syntax
        # outside inert record literals/properties plus primitive conversions.
        if re.search(r"\.\.\.|[\[\]]|\b(?:get|set)\s+[\w$]+\s*\(", value):
            return set()
        names.add(field)
    return names


class MainModel:
    def __init__(self, tree: SourceTree, path: str):
        self.text = tree.read(path)
        self.clean = mask_comments(self.text, strings=True)
        self.imports: list[tuple[int, int, str]] = []
        self.bindings: dict[str, str] = {}
        for match in re.finditer(r"\bimport\s+([^;]+?)\s+from\s*[\"'](\.[^\"']+)[\"']", mask_comments(self.text), re.DOTALL):
            module = tree.resolve(path, match.group(2))
            if not module:
                continue
            self.imports.append((match.start(), match.end(), module))
            clause = match.group(1).strip()
            if clause.startswith("type "):
                continue
            named = re.search(r"\{(.*?)\}", clause, re.DOTALL)
            if named:
                for item in named.group(1).split(","):
                    item = item.strip()
                    if item and not item.startswith("type "):
                        self.bindings[item.split(" as ")[-1].strip()] = module
                clause = clause[:named.start()].rstrip(" ,")
            namespace = re.search(r"\*\s+as\s+(\w+)", clause)
            if namespace:
                self.bindings[namespace.group(1)] = module
            elif re.fullmatch(r"[\w$]+", clause):
                self.bindings[clause] = module
        # Preserve ownership through a composition-local instance/store alias.
        for match in re.finditer(r"\b(?:const|let)\s+(\w+)[^=;]*=\s*(?:new\s+)?(\w+)\s*\(", self.clean):
            prefix = self.clean[:match.start()]
            if prefix.count("{") == prefix.count("}") and match.group(2) in self.bindings:
                self.bindings[match.group(1)] = self.bindings[match.group(2)]
        self.regions: list[tuple[int, int, str, str]] = []
        pattern = r"(?:\b(?:async\s+)?function\s+([\w$]+)\s*\([^)]*\)[^{;]*|\b([\w$]+)\s*:\s*(?:async\s*)?\([^)]*\)\s*=>\s*)\{"
        for match in re.finditer(pattern, self.clean):
            start = match.end() - 1
            end = matching_brace(self.clean, start)
            self.regions.append((match.start(), end + 1, match.group(1) or match.group(2), self.clean[start:end + 1]))
        self.functions = {name: body for _, _, name, body in self.regions}
        self.module_cache: dict[str, set[str]] = {}
        self.identifiers = {name: set(re.findall(r"\b[A-Za-z_$][\w$]*\b", body)) for name, body in self.functions.items()}
        self.calls = {name: set(re.findall(r"(?<![\w$.])([A-Za-z_$][\w$]*)\s*\(", body)) for name, body in self.functions.items()}

    def modules(self, body: str) -> set[str]:
        if body not in self.module_cache:
            names = set(re.findall(r"\b[A-Za-z_$][\w$]*\b", body))
            direct = {self.bindings[name] for name in names if name in self.bindings}
            seen: set[str] = set()
            # An owned handler/render body is the attribution boundary. Generic
            # redraw callers do not make its feature own the entire application.
            calls = set(re.findall(r"(?<![\w$.])([A-Za-z_$][\w$]*)\s*\(", body))
            pending = list(calls & self.functions.keys()) if not direct else []
            while pending:
                name = pending.pop()
                if name in seen:
                    continue
                seen.add(name)
                used = self.identifiers[name]
                names.update(used)
                # A method name or local variable matching another function is
                # not a call edge (e.g. fleet.confirm.action vs function action).
                if not any(identifier in self.bindings for identifier in used):
                    pending.extend(self.calls[name] & self.functions.keys() - seen)
            self.module_cache[body] = {self.bindings[name] for name in names if name in self.bindings} - {"hub-web/src/main.ts", "hub-web/src/styles.css"}
        return self.module_cache[body]

    def usage_modules(self, identifiers: set[str]) -> set[str]:
        modules: set[str] = set()
        for _, _, _, body in self.regions:
            if identifiers & set(re.findall(r"\b[A-Za-z_$][\w$]*\b", body)):
                modules.update(self.modules(body))
        return modules

    def selector_modules(self, anchors: set[str]) -> set[str]:
        modules: set[str] = set()
        for lo, hi, _, body in self.regions:
            if any(re.search(rf"(?<![\w-]){re.escape(a)}(?![\w-])", self.text[lo:hi]) for a in anchors):
                modules.update(self.modules(body))
        return modules


class Impact:
    def __init__(self, root: Path, journeys: list[dict], before: SourceTree | None, after: SourceTree):
        self.root, self.before, self.after, self.journeys = root, before, after, journeys
        self.trees = [tree for tree in (before, after) if tree]
        self.models = [MainModel(tree, "hub-web/src/main.ts") for tree in self.trees]
        self.reachable: dict[str, set[str]] = {}
        self.browser: dict[str, set[str]] = {}
        for journey in journeys:
            ident = journey["id"]
            self.reachable[ident], self.browser[ident] = set(), set()
            for tree in self.trees:
                patterns = globs(journey["fields"].get("Touches", ""))
                roots = {path for path in tree.paths if path.startswith("hub-web/src/") and path not in ("hub-web/src/main.ts", "hub-web/src/styles.css") and not path.endswith(".test.ts") and any(fnmatch.fnmatchcase(path, p) for p in patterns)}
                browser = closure(tree, roots)
                self.browser[ident].update(browser)
                specs = {path for path in tree.paths if path.endswith(".journey.ts") and re.search(rf"['\"`]{re.escape(ident)}\b", tree.read(path))}
                if suite_path(journey):
                    specs.add(suite_path(journey))
                self.reachable[ident].update(closure(tree, specs) | browser)

        # A provider composed only by main.ts has no direct catalog root.
        # Attribute its usage to the other catalog-owned modules in the same
        # render/handler; do not follow every import of the composition root.
        for model in self.models:
            for module in sorted(set(model.bindings.values())):
                if self.users(module):
                    continue
                names = {name for name, path in model.bindings.items() if path == module}
                owners = set().union(*(self.users(path) for path in model.usage_modules(names)))
                for ident in owners:
                    self.reachable[ident].add(module)
                    self.browser[ident].add(module)

    def direct_users(self, path: str) -> set[str]:
        return {j["id"] for j in self.journeys if any(fnmatch.fnmatchcase(path, p) for p in globs(j["fields"].get("Touches", "")))}

    def users(self, path: str) -> set[str]:
        direct = self.direct_users(path) if path not in ("hub-web/src/main.ts", "hub-web/src/styles.css") else set()
        return direct | {i for i, paths in self.reachable.items() if path in paths}

    @functools.cached_property
    def browser_owners(self) -> dict[str, set[str]]:
        owners: dict[str, set[str]] = {}
        for journey in self.journeys:
            ident = journey["id"]
            # Browser roots/spec literals own UI anchors; shared hub doubles do not.
            for path in self.browser[ident] | {suite_path(journey) or ""}:
                owners.setdefault(path, set()).add(ident)
        return owners

    @functools.cached_property
    def anchor_users(self) -> dict[str, set[str]]:
        users: dict[str, set[str]] = {}
        for path, owners in self.browser_owners.items():
            for tree in self.trees:
                for token in set(re.findall(r"[\w-]+", tree.read(path))):
                    users.setdefault(token, set()).update(owners)
        return users

    def selector_users(self, anchors: set[str]) -> set[str]:
        return set().union(*(self.anchor_users.get(anchor, set()) for anchor in anchors))

    def source_users(self, path: str) -> set[str]:
        users = self.users(path)
        # Existing import owners are retained even when another feature moves
        # its DOM handler into that already-shared module. Inspect both trees.
        for tree in self.trees:
            users.update(self.selector_users(dom_selector_anchors(tree.read(path))))
        return users

    def css(self, path: str) -> tuple[set[str], str]:
        if not self.before:
            return set(), "surface-wide:css-without-base"
        try:
            old, new = css_rules(self.before.read(path)), css_rules(self.after.read(path))
        except ValueError as error:
            return set(), f"surface-wide:unparsed-css:{error}"
        changed = sorted(key for key in old.keys() | new.keys() if old.get(key) != new.get(key))
        component = path != "hub-web/src/styles.css"
        ids = self.users(path) if component else set()
        if component and (not ids or path in self.before.paths):
            return set(), f"surface-wide:unmapped-css:{path}"
        selectors = []
        for context, selector in changed:
            if component:
                for part in selector.split(","):
                    # Descendants stay in scope even when a later combinator
                    # selects their sibling. An immediate sibling can escape.
                    plain = re.sub(r"\([^()]*\)|\[[^\[\]]*\]", "", mask_comments(part, strings=True))
                    anchors = set()
                    for anchor in re.finditer(r"[.#]([\w-]+)", plain):
                        combinator = re.search(r"\s*[>+~]|\s+", plain[anchor.end():])
                        if not combinator or combinator[0][-1] not in "+~":
                            anchors.add(anchor[1])
                    fresh = (anchors & self.after.dom_tokens) - self.before.app_tokens
                    if not plain.lstrip().startswith("@") and ":root" not in plain and not re.search(r"[()\[\]\\|]", plain) and fresh:
                        ids.update(self.selector_users(fresh))
                        continue
                    attr = re.fullmatch(r'\s*\[([\w-]+)="([\w-]+)"\]\s*', part)
                    if attr and context == ("@media print",):
                        literal = re.compile(rf"""\b{attr[1]}\s*=\s*["']{attr[2]}["']""")
                        readers = set().union(*(users for p, users in self.browser_owners.items() if any(literal.search(t.read(p)) for t in self.trees)))
                        if readers:
                            ids.update(readers | self.print_readers)
                            continue
                    return set(), f"surface-wide:unmapped-css:{selector}"
                continue
            if global_selector(selector):
                return set(), f"surface-wide:css-base:{selector}"
            anchors = selector_anchors(selector)
            if self.shared_control(anchors):
                return set(), f"surface-wide:shared-css-control:{selector}"
            matches = self.selector_users(anchors)
            for model in self.models:
                for module in model.selector_modules(anchors):
                    matches.update(self.users(module))
            if not matches:
                return set(), f"surface-wide:unmapped-css:{selector}"
            ids.update(matches)
            selectors.append(selector)
        reason = f"component-css:{path}" if component else "css-selectors:" + ";".join(sorted(selectors))
        return ids, reason

    def shared_control(self, anchors: set[str]) -> bool:
        if not anchors:
            return False
        pattern = re.compile(r"<(?:button|a|input|select|textarea|summary)\b[^<>]*\s(?:id|class)\s*=\s*['\"][^'\"]*\b(?:"
                             + "|".join(map(re.escape, sorted(anchors))) + r")(?![\w-])")
        return any(pattern.search(tree.read(p)) for tree in self.trees for p in tree.app_sources)

    @functools.cached_property
    def print_readers(self) -> set[str]:
        print_usage = re.compile(r"""['"]print['"]|\.\s*(?:pdf|print)\s*\(""")
        return {i for i, paths in self.reachable.items() if any(
            print_usage.search(t.read(p)) for t in self.trees for p in paths if p.startswith("hub-web/e2e/")
        )}

    def release_journeys(self) -> set[str]:
        # The checked-in QA registry also lists non-browser journeys. Only
        # catalog IDs are emitted by the selector.
        match = re.search(r"^main_journeys: \[([\w, -]+)\]$", self.after.read(REGISTRY), re.MULTILINE)
        return {value.strip() for value in match[1].split(",")} if match else set()

    @functools.cached_property
    def lazy_panel(self) -> str | None:
        path = "hub-web/src/main.ts"
        if self.before:
            return added_lazy_panel(self.before, self.after, path)
        return None

    def connection_readers(self, path: str, methods: set[str]) -> set[str]:
        callers = re.compile(r"\.\s*(" + "|".join(sorted(methods)) + r")\s*\(")
        owners = set()
        for source, ids in self.browser_owners.items():
            if source != path and callers.search(mask_comments(self.after.read(source), strings=True)):
                owners.update(ids)
        main = "hub-web/src/main.ts"
        if (self.lazy_panel
                and not callers.search(mask_comments(self.before.read(main), strings=True))
                and methods <= set(callers.findall(mask_comments(self.after.read(main), strings=True)))):
            # The existing composition is preserved. Calls to newly declared
            # transport methods in main therefore live in the new panel.
            return owners | self.users(self.lazy_panel)
        return owners | self.direct_users(path)

    def fixture(self, path: str) -> tuple[set[str], str]:
        if not self.before:
            return set(), f"surface-wide:fixture-without-base:{path}"
        users = self.users(path)
        ids: set[str] = set()
        owners: set[str] = set()
        # Parse both revisions before an early wide/narrow return can bypass
        # an uncertain boundary in the other revision.
        models = [MainModel(tree, path) for tree in (self.before, self.after)]
        for model, other in ((models[0], self.after), (models[1], self.before)):
            tree = self.before if model is models[0] else self.after
            # Class methods form additional ownership boundaries in hub doubles.
            regions = list(model.regions)
            for match in re.finditer(r"^\s*(?:(?:private|public|protected|async|static)\s+)*([\w$]+)\s*\([^;{}]*\)[^;{}]*\{", model.clean, re.MULTILINE):
                if match.group(1) not in ("if", "for", "while", "switch", "catch"):
                    start = match.end() - 1
                    end = matching_brace(model.clean, start)
                    regions.append((match.start(), end + 1, match.group(1), model.text[start:end + 1]))
            lines, other_lines = model.text.splitlines(), other.read(path).splitlines()
            offsets = [0]
            for line in model.text.splitlines(keepends=True):
                offsets.append(offsets[-1] + len(line))
            for tag, start, end, _, _ in difflib.SequenceMatcher(None, lines, other_lines, autojunk=False).get_opcodes():
                if tag == "equal" or start == end:
                    continue
                excerpt = "\n".join(lines[start:end])
                if not mask_comments(excerpt).strip():
                    continue
                lo, hi = offsets[start], offsets[end]
                segment = model.text[lo:hi]
                lo += len(segment) - len(segment.lstrip())
                hi -= len(segment) - len(segment.rstrip())
                recorder_names: set[str] = set()
                for r in regions:
                    if r[0] < hi and r[1] > lo and re.search(r"^(constructor|route|routing|dispatch|received|socket|machineSocket|handleSessionFrame|install)$", r[2]):
                        old_text, new_text = self.before.read(path), self.after.read(path)
                        # Only dispatch methods, never constructors or setup.
                        if r[2] not in ("constructor", "install") and tree is self.after:
                            old_model = MainModel(self.before, path)
                            for match in re.finditer(rf"^\s*(?:(?:private|public|protected|async|static)\s+)*{re.escape(r[2])}\s*\([^;{{}}]*\)[^;{{}}]*\{{", old_model.clean, re.MULTILINE):
                                stop = matching_brace(old_model.clean, match.end() - 1) + 1
                                recorder_names = additive_recorders(old_text, new_text, old_text[match.start():stop], new_text[r[0]:r[1]])
                        if not recorder_names:
                            return set(), f"surface-wide:fixture-core:{path}:{r[2]}"
                containing = [r for r in regions if r[0] <= lo and r[1] >= hi]
                region = min(containing, key=lambda r: r[1] - r[0]) if containing else None
                if region and not recorder_names and re.search(r"^(constructor|route|routing|dispatch|received|socket|machineSocket|handleSessionFrame|install)$", region[2]):
                    return set(), f"surface-wide:fixture-core:{path}:{region[2]}"
                names: set[str] = set()
                keys: set[str] = set()
                if recorder_names:
                    names.update(recorder_names)
                elif region:
                    names.add(region[2])
                    # A guarded optional world owns the operation. Generic
                    # machines/options elsewhere in that method do not broaden it.
                    for match in re.finditer(r"const\s+(\w+)\s*=\s*this\.options\.(\w+)[^;]*;\s*if\s*\(\s*!\1\s*\)\s*return", region[3]):
                        keys.add(match.group(2))
                else:
                    names.update(re.findall(r"\b(?:readonly|function|interface|type|const)\s+(\w+)", mask_comments(excerpt)))
                matches: set[str] = set()
                for journey in self.journeys:
                    if journey["id"] not in users:
                        continue
                    for snapshot in self.trees:
                        specs = {p for p in snapshot.paths if p.endswith(".journey.ts") and re.search(rf"['\"`]{re.escape(journey['id'])}\b", snapshot.read(p))}
                        corpus = "\n".join(snapshot.read(p) for p in closure(snapshot, specs) - {path})
                        if any(re.search(rf"\b{re.escape(key)}\s*:", corpus) for key in keys) or any(re.search(rf"\b{re.escape(name)}\b", mask_comments(corpus)) for name in names):
                            matches.add(journey["id"])
                if not matches:
                    return set(), f"surface-wide:unattributed-fixture:{path}:{start + 1}"
                ids.update(matches)
                owners.update(keys | names)
        return ids, f"fixture-symbols:{path}:" + ",".join(sorted(owners))

    def package(self, path: str) -> bool:
        """True means surface-wide, including unknown lockfile-only changes."""
        if not self.before:
            return True
        try:
            old = json.loads(self.before.read("hub-web/package.json"))
            new = json.loads(self.after.read("hub-web/package.json"))
        except (ValueError, TypeError, AttributeError):
            return True
        if {k: v for k, v in old.items() if k != "devDependencies"} != {k: v for k, v in new.items() if k != "devDependencies"}:
            return True
        if path.endswith("package.json"):
            return False
        if old.get("devDependencies") == new.get("devDependencies"):
            return True
        try:
            locks = [json.loads(tree.read(path)) for tree in (self.before, self.after)]
            if locks[0].get("lockfileVersion") != locks[1].get("lockfileVersion"):
                return True
            pkgs = [lock["packages"] for lock in locks]
            if any(pkgs[i].get("", {}).get("dependencies", {}) != (old, new)[i].get("dependencies", {}) for i in range(2)):
                return True
            for name in pkgs[0].keys() | pkgs[1].keys():
                if name == "":
                    a, b = ({k: v for k, v in x.get("", {}).items() if k != "devDependencies"} for x in pkgs)
                    if a != b:
                        return True
                elif pkgs[0].get(name) != pkgs[1].get(name) and any(not x.get(name, {}).get("dev", False) for x in pkgs if name in x):
                    return True
            # Unknown lockfile metadata cannot be attributed to devDependencies.
            return {k: v for k, v in locks[0].items() if k != "packages"} != {k: v for k, v in locks[1].items() if k != "packages"}
        except (KeyError, ValueError, TypeError, AttributeError):
            return True

    def composition(self, path: str) -> tuple[set[str], str]:
        if not self.before:
            return set(), "surface-wide:composition-without-base"
        if module := self.lazy_panel:
            if ids := self.users(module):
                return ids, f"lazy-panel:{module}"
            return set(), f"surface-wide:unmapped-lazy-panel:{module}"
        ids: set[str] = set()
        for tree, other in ((self.before, self.after), (self.after, self.before)):
            text = tree.read(path)
            lines, other_lines = text.splitlines(), other.read(path).splitlines()
            model = MainModel(tree, path)
            regions = model.regions
            offsets = [0]
            for line in text.splitlines(keepends=True):
                offsets.append(offsets[-1] + len(line))
            for tag, start, end, _, _ in difflib.SequenceMatcher(None, lines, other_lines, autojunk=False).get_opcodes():
                if tag == "equal" or start == end:
                    continue
                excerpt = "\n".join(lines[start:end])
                if not mask_comments(excerpt).strip():
                    continue
                lo, hi = offsets[start], offsets[end]
                imports = [module for a, b, module in model.imports if a < hi and b > lo]
                # Attribute partial/multiline import hunks by the full statement.
                if imports:
                    modules = set(imports)
                else:
                    containing = [region for region in regions if region[0] <= lo and region[1] >= hi]
                    if containing:
                        region = min(containing, key=lambda r: r[1] - r[0])
                        if re.search(r"^(?:bootstrap|init|initialize|startApp|main)$", region[2], re.I):
                            return set(), f"surface-wide:bootstrap:{region[2]}"
                        modules = model.modules(mask_comments(excerpt, strings=True)) or model.modules(region[3])
                    else:
                        # Top-level wiring may still be attributable by imported
                        # identifiers; an unowned init hunk must stay surface-wide.
                        body = mask_comments(excerpt, strings=True)
                        modules = model.modules(body)
                        if not modules:
                            # Attribute declared state by its consumers, never
                            # ubiquitous type words such as Map/string/number.
                            declared = set(re.findall(r"\b(?:const|let|var)\s+([\w$]+)", body))
                            modules = model.usage_modules(declared) if declared else set()
                matches = set().union(*(self.users(module) for module in modules)) if modules else set()
                if not matches:
                    return set(), f"surface-wide:unattributed-composition:{start + 1}"
                ids.update(matches)
        return ids, "composition-identifiers:hub-web/src/main.ts"


def select(paths: list[str], surfaces: dict[str, list[str]], journeys: list[dict], after: SourceTree, before: SourceTree | None) -> list[dict]:
    # Only hub-web inputs read the import graph; any other delivery never builds it.
    @functools.cache
    def impact() -> Impact:
        return Impact(after.root, journeys, before, after)
    chosen: dict[str, dict] = {}
    def add(ids: set[str], reason: str):
        for journey in journeys:
            if journey["id"] in ids and journey["id"] not in chosen:
                chosen[journey["id"]] = row(journey, reason)
    hub_ids = {j["id"] for j in journeys if j["surface"] == "hub-web"}
    for path in paths:
        if path == CATALOG:
            add(catalog_changes(before, after, journeys), "catalog-change")
            continue
        if path.startswith("hub-web/dist/") or path.endswith((".test.ts", ".spec.ts")) and path.startswith("hub-web/src/"):
            continue
        if path in ("hub-web/package.json", "hub-web/package-lock.json"):
            if impact().package(path):
                add(hub_ids, f"surface-wide:runtime-or-build-package:{path}")
            continue
        if path.startswith("hub-web/src/") and path.endswith(".css"):
            ids, reason = impact().css(path)
            add(hub_ids if reason.startswith("surface-wide:") else ids, reason)
            continue
        if path == "hub-web/src/main.ts":
            ids, reason = impact().composition(path)
            add(hub_ids if reason.startswith("surface-wide:") else ids, reason)
            continue
        if path.startswith("hub-web/e2e/") and path.endswith((".ts", ".js", ".mjs")) and not path.endswith(".journey.ts"):
            ids, reason = impact().fixture(path)
            add(hub_ids if reason.startswith("surface-wide:") else ids, reason)
            continue
        for surface, wide in surfaces.items():
            if any(fnmatch.fnmatchcase(path, p) for p in wide):
                add({j["id"] for j in journeys if j["surface"] == surface}, f"surface-wide:{path}")
        if path.startswith("hub-web/src/") and path.endswith((".ts", ".tsx", ".js", ".mjs")) or path.startswith("hub-web/e2e/"):
            if before and path in ("hub-web/src/connection.ts", "hub-web/src/conversation-shell.ts", "hub-web/src/usage.ts"):
                model = impact()
                old, new = before.read(path), model.after.read(path)
                if path.endswith("/connection.ts") and (methods := added_connection_methods(old, new)):
                    if owners := model.connection_readers(path, methods):
                        add(owners, f"connection-methods:{path}")
                        continue
                if path.endswith("/conversation-shell.ts") and adds_shell_button(old, new):
                    if owners := model.release_journeys() & hub_ids:
                        add(owners | model.direct_users(path), f"shell-button:{path}")
                        continue
                if path.endswith("/usage.ts"):
                    ids = added_usage_journeys(old, new)
                    if ids and ids <= hub_ids:
                        add(ids, f"usage-registrations:{path}")
                        continue
            imported_users = impact().users(path)
            if not imported_users:
                add(hub_ids, f"surface-wide:unmapped-source:{path}")
                continue
            users = impact().source_users(path) if path.startswith("hub-web/src/") else imported_users
            for journey in journeys:
                if journey["id"] in users:
                    direct = next((p for p in globs(journey["fields"].get("Touches", "")) if fnmatch.fnmatchcase(path, p)), None)
                    inferred = "import-graph" if journey["id"] in imported_users else "dom-selectors"
                    add({journey["id"]}, "suite" if path == suite_path(journey) else direct or f"{inferred}:{path}")
            continue
        if path in ("hub-web/vite.config.ts", "hub-web/tsconfig.json", "hub-web/e2e/tsconfig.json"):
            add(hub_ids, f"surface-wide:build-config:{path}")
            continue
        for journey in journeys:
            if path == suite_path(journey):
                add({journey["id"]}, "suite")
            elif any(fnmatch.fnmatchcase(path, p) for p in globs(journey["fields"].get("Touches", ""))):
                add({journey["id"]}, "catalog-touch:" + path)
    return [chosen[j["id"]] for j in journeys if j["id"] in chosen]

def row(journey: dict, reason: str) -> dict:
    return {
        "id": journey["id"],
        "title": journey["title"],
        "surface": journey["surface"],
        "suite": suite_path(journey),
        "reason": reason,
    }


def main(argv: list[str]) -> int:
    if not argv or argv[0] in ("-h", "--help"):
        print(__doc__.strip())
        return 0 if argv else 2
    root = repo_root()
    revision = os.environ.get("CAS_JOURNEYS_HEAD")
    base = os.environ.get("CAS_JOURNEYS_BASE")
    if argv[0] not in ("--paths", "--all", "--check"):
        base, revision = argv[0], argv[1] if len(argv) > 1 else revision or "HEAD"
    tree = SourceTree(root, revision)
    catalog = root / CATALOG
    if CATALOG not in tree.paths:
        sys.stderr.write(f"journeys: no catalog at {catalog}\n")
        return 2
    surfaces, journeys = parse(tree.read(CATALOG))
    if argv[0] != "--check" and (not journeys or len({j["id"] for j in journeys}) != len(journeys) or any(not ID_RE.match(j["id"]) for j in journeys)):
        sys.stderr.write("journeys: empty or invalid catalog; refusing selection\n")
        return 2
    if argv[0] == "--check":
        errors = check(root, surfaces, journeys, tree)
        for error in errors:
            print(f"journeys: {error}", file=sys.stderr)
        if errors:
            return 1
        print(f"journeys: catalog OK ({len(journeys)} journeys)")
        return 0
    before = None
    if base:
        comparison_base = base
        if revision:
            comparison_base = subprocess.run(["git", "-C", str(root), "merge-base", base, revision], capture_output=True, text=True, check=True).stdout.strip()
        before = SourceTree(root, comparison_base)
    try:
        if argv[0] == "--all":
            selected = [row(j, "all") for j in journeys]
        elif argv[0] == "--paths":
            selected = select(argv[1:], surfaces, journeys, tree, before)
        else:
            selected = select(changed_paths(root, base, revision), surfaces, journeys, tree, before)
    except ValueError as error:
        # An uncertain lexical/brace boundary cannot justify a narrow or empty
        # selection. Git/catalog failures still refuse outside this boundary.
        selected = [row(j, f"surface-wide:uncertain-source-parser:{error}") for j in journeys]
    print(json.dumps({"catalog": CATALOG, "journeys": selected}, indent=2))
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main(sys.argv[1:]))
    except BaseException as error:
        if not isinstance(error, SystemExit) or error.code:
            print("[C-41]", file=sys.stderr)
        raise
