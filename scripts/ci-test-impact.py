#!/usr/bin/env python3
"""Conservative CI test selection, additive failure history, and run receipts.

No builds are performed by plan/history/record. Unknown inputs select the workspace;
module uncertainty selects the affected crate, never an empty successful run.
"""
import argparse
from bisect import bisect_right
import io
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import signal
import subprocess
import statistics
import sys
import time
import tempfile
import tomllib
import urllib.request
from urllib.parse import urlparse
import zipfile

from ci_download import retry_download
from ci_rust_inputs import GAP, OPEN, SPACE, STRING, include_path, literal, referenced_sources, repo_path

VERSION = 1
SAFE = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_-]*$")
# The capped worker's positive named-filter grammar (factory_worker_check::named_filter).
WORKER_NAME = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_:.-]*")


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root, text=True).strip()


def write(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + "\n")


def workspace(root):
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    crates = {}
    for member in manifest["workspace"]["members"]:
        if any(char in member for char in "*?[ "):
            raise ValueError("unexpanded workspace member")
        data = tomllib.loads((root / member / "Cargo.toml").read_text())
        crates[data["package"]["name"]] = (member, data)
    edges = {name: set() for name in crates}
    common = manifest["workspace"].get("dependencies", {})
    for name, (_, data) in crates.items():
        sections = [data] + list(data.get("target", {}).values())
        for section in sections:
            for key in ["dependencies", "dev-dependencies", "build-dependencies"]:
                for dependency, config in section.get(key, {}).items():
                    if isinstance(config, dict) and config.get("workspace"):
                        config = common.get(dependency, config)
                    dependency = config.get("package", dependency) if isinstance(config, dict) else dependency
                    if dependency in crates:
                        edges[dependency].add(name)
    return crates, edges


def closure(seeds, edges):
    result = set(seeds)
    pending = list(seeds)
    while pending:
        for item in edges.get(pending.pop(), set()) - result:
            result.add(item)
            pending.append(item)
    return result


def package_owner(path, crates):
    return max((name for name, (member, _) in crates.items() if path.startswith(member + "/")),
               key=lambda name: len(crates[name][0]), default=None)


def inventory(root, data):
    helper = root / "scripts/cas-test-targets.py"
    if helper.exists():
        subprocess.check_call([sys.executable, str(helper), str(root / "cas-cli"), "--check"], stdout=subprocess.DEVNULL)
        output = subprocess.check_output([sys.executable, str(helper), str(root / "cas-cli")], text=True)
        mapping = dict(line.split("|", 1) for line in output.splitlines())
        # Retain source aliases in both layouts recognised by cas-test-targets.
        # Grouped harness names themselves are not source suites.
        tests = root / "cas-cli/tests"
        mapping = {stem: target for stem, target in mapping.items()
                   if (tests / f"{stem}.rs").is_file() or (tests / stem / "main.rs").is_file()}
        if not mapping or any(not SAFE.fullmatch(x) for pair in mapping.items() for x in pair):
            raise ValueError("invalid integration inventory")
        return mapping
    if data["package"].get("autotests", True) is False:
        raise ValueError("explicit harness inventory unavailable")
    return {path.stem: path.stem for path in (root / "cas-cli/tests").glob("*.rs")}


def modules(root):
    """Use top-level modules as conservative units, widening ambiguous imports.

    Reverse qualified imports and module-name references widen the production
    surface. Tests with opaque/root imports or subprocess entry points are
    always retained because their dependencies cannot be proved narrower.
    """
    edges = {}
    source = root / "cas-cli/src"
    names = {path.stem for path in source.glob("*.rs")} | {path.name for path in source.iterdir() if path.is_dir()}
    for path in source.rglob("*.rs"):
        relative = path.relative_to(source)
        owner = relative.parts[0].removesuffix(".rs")
        if owner in {"lib", "main"}:
            continue
        text = path.read_text()
        if re.search(r"\bcrate::(?:[A-Z]|\{|\*|[A-Za-z_]\w*\s*(?:;|,|\bas\b))", text):
            for dependency in names:
                edges.setdefault(dependency, set()).add(owner)
        for dependency in set(re.findall(r"\b([A-Za-z_][A-Za-z_0-9]*)\s*::", text)) & names:
            edges.setdefault(dependency, set()).add(owner)
    return edges


def version_only(root, base, path):
    """True when a manifest or Cargo.lock differs only in workspace versions."""
    def load(revision):
        data = tomllib.loads(subprocess.check_output(
            ["git", "show", f"{revision}:{path}"], cwd=root, text=True, stderr=subprocess.DEVNULL))
        rows = data.get("package")
        # A lockfile's workspace members are its packages without a source.
        for row in rows if isinstance(rows, list) else [rows, data.get("workspace", {}).get("package")]:
            if isinstance(row, dict) and "source" not in row:
                row.pop("version", None)
        return data
    try:
        return load(base) == load("HEAD")
    except (subprocess.CalledProcessError, tomllib.TOMLDecodeError):
        return False


def full(plan, reason):
    plan.update(mode="workspace", reasons=plan["reasons"] + [reason], commands=[{"package": "*", "args": ["--workspace"], "stems": None}])
    return plan


def explicit_sources(path, text):
    for relative in re.findall(r'(?:#\[\s*path\s*=|\binclude!\s*\()\s*"([^"]+)"', text):
        yield path.parent / relative


def library_test_owners(root, paths):
    """A test under tests/ can still compile inside a library module."""
    candidates = {(root / p).resolve(): p for p in paths if p.startswith("cas-cli/tests/") and p.endswith(".rs")}
    owners = {}
    if candidates:
        src = root / "cas-cli/src"
        for path in src.rglob("*.rs"):
            text = path.read_text()
            if "tests/" not in text:
                continue
            for source in explicit_sources(path, text):
                if changed := candidates.get(source.resolve()):
                    owners.setdefault(changed, set()).add(path.relative_to(src).parts[0].removesuffix(".rs"))
    return owners


def integration_sources(root, stem, *, tests=None, entry=None):
    """Conservatively map a suite's Rust modules and shared helpers to text."""
    tests = tests if tests is not None else root / "cas-cli/tests"
    pending = [entry or tests / f"{stem}.rs", *sorted((tests / stem).rglob("*.rs"))]
    base, sources = root.resolve(), {}
    while pending:
        path = pending.pop().resolve()
        key = path.relative_to(base).as_posix() if path.is_relative_to(base) else str(path)
        if key in sources or not path.is_file():
            continue
        text = sources[key] = path.read_text()
        pending.extend(explicit_sources(path, text))
        for module in re.findall(r"\bmod\s+(\w+)\s*;", text):
            # Both crate-root and ordinary module layouts; over-selection is safe.
            for directory in {path.parent, path.with_suffix("")}:
                pending.extend([directory / f"{module}.rs", directory / module / "mod.rs"])
    return sources


# A suite owns a test path it compiles (cas-2f1c) or that sits under its stem.
def owns(stem, path, files):
    return path in files or path == f"cas-cli/tests/{stem}.rs" or path.startswith(f"cas-cli/tests/{stem}/")


def startup_contract(stem, modules):
    return stem == "warning_hygiene_test" and bool({"cli", "bridge"}.intersection(modules))


INPUT_MACROS = {"include_str", "include_bytes", "include_dir"}
INPUT_MACRO = re.compile(rf"\w+{SPACE}!{SPACE}{OPEN}", re.S)


# cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
def referencing_tests(sources, paths, member, basenames, require_reader):
    """Follow explicit file literals, local helpers and constants to test bodies."""
    if not any(basenames.search(text) or "include_dir" in text for text in sources.values()):
        return set()
    from rust_test_source import tokens, pairs
    boundaries, directories, offset = [], [], 0
    for source, text in sources.items():
        boundaries.append(offset)
        directories.append(Path(source).parent.as_posix())
        offset += len(text) + 1
    text = "\n".join(sources.values())
    ts = tokens(text)
    ps = pairs(ts)
    wrappers = {
        ts[i + 2].value for i in range(len(ts) - 3)
        if ts[i].value == "macro_rules" and ts[i + 1].value == "!"
        and any(t.value in INPUT_MACROS and not t.string
                for t in ts[i + 4:ps.get(i + 3, i + 4)])
    } if require_reader else set()
    wrapper_args = [
        (i + 2, ps[i + 2]) for i in range(len(ts) - 2)
        if ts[i].value in wrappers and ts[i + 1].value == "!" and i + 2 in ps
    ]
    # Preserve source offsets while removing the whitespace/comment gaps
    # already recognized by the Rust tokenizer, including nested block comments.
    code, end = [], 0
    for token in ts:
        code.extend((" " * (token.start - end), text[token.start:token.end]))
        end = token.end
    tests = set()
    for match in re.finditer(r"((?:#\[[^]]*\]\s*)+)(?:async\s+)?fn\s+(\w+)\s*\(", "".join(code)):
        attrs = [[token.value for token in tokens(attr)] for attr in re.findall(r"#\[([^]]*)\]", match[1])]
        if is_test(attrs) and runs_here(attrs):
            tests.add(match.start(2))
    functions = []
    for i, token in enumerate(ts[:-1]):
        if token.string or token.value != "fn" or not SAFE.fullmatch(ts[i + 1].value):
            continue
        brace = next((j for j in range(i + 2, len(ts)) if not ts[j].string and ts[j].value in {"{", ";"}), None)
        if brace is not None and ts[brace].value == "{" and brace in ps:
            functions.append((ts[i + 1].value, brace, ps[brace], ts[i + 1].start in tests))
    hits = set()
    for i, token in enumerate(ts):
        if token.string and (item := STRING.fullmatch(text[token.start:token.end])):
            path = literal(item)
            if not require_reader and (("/" not in path and basenames.fullmatch(path))
                                       or any(candidate in path for candidate in paths)):
                hits.add(i)
                continue
            directory = directories[bisect_right(boundaries, token.start) - 1]
            # A fixture can quote a real path without reading it. Accept
            # literals in include wrappers and reads, not arbitrary mentions.
            reads = i >= 2 and ts[i - 1].value == "(" and ts[i - 2].value in {"read", "read_to_string"}
            if (not require_reader or reads or any(start < i < end for start, end in wrapper_args)) and (
                repo_path("", path) in paths or path.startswith(("./", "../")) and repo_path(directory, path) in paths
            ):
                hits.add(i)
        if token.string or token.value not in INPUT_MACROS:
            continue
        macro = INPUT_MACRO.match(text, token.start)
        if not macro:
            continue
        if token.value == "include_dir":
            item = STRING.match(text, GAP.match(text, macro.end()).end())
            if item:
                value = literal(item)
                path = repo_path(member, value.removeprefix("$CARGO_MANIFEST_DIR/"))
                if value.startswith("$CARGO_MANIFEST_DIR/") and path is not None and any(
                    not path or p == path or p.startswith(path + "/") for p in paths
                ):
                    hits.add(i)
        else:
            directory = directories[bisect_right(boundaries, token.start) - 1]
            if include_path(text, macro.end(), directory, member) in paths:
                hits.add(i)
    dependent = {name for name, begin, end, _ in functions if any(begin < i < end for i in hits)}
    for hit in hits:
        if any(begin < hit < end for _, begin, end, _ in functions):
            continue
        owner = next((i for i in range(hit - 1, -1, -1) if not ts[i].string and ts[i].value in {"const", "static", ";", "}"}), None)
        if owner is not None and ts[owner].value in {"const", "static"}:
            dependent.add(ts[owner + 1].value)
    while True:
        expanded = dependent | {name for name, begin, end, _ in functions if any(
            not ts[i].string and ts[i].value in dependent for i in range(begin + 1, end))}
        if expanded == dependent:
            return {name for name, _, _, test in functions if test and name in dependent}
        dependent = expanded


# cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
def file_contracts(root, paths, crates, mapping, sources, require_reader=False):
    commands, identities = [], []
    candidates = set(paths)
    names = "|".join(re.escape(name) for name in sorted({Path(path).name for path in candidates}))
    basenames = re.compile(names if not require_reader else rf'(?:/|")(?:{names})(?=")')
    for package, (member, manifest) in crates.items():
        units = set()
        for source in (root / member / "src").rglob("*.rs"):
            units.update(referencing_tests({source.relative_to(root): source.read_text()}, candidates,
                                           member, basenames, require_reader=require_reader))
        targets = {}
        suites = sources if package == "cas" else {
            harness: integration_sources(root, harness, tests=root / member / "tests", entry=entry)
            for harness, entry in harnesses(root, member, manifest).items()
        }
        for stem, files in suites.items():
            names = referencing_tests(files, candidates, member, basenames, require_reader=require_reader)
            if names:
                targets.setdefault(mapping[stem] if package == "cas" else stem, set()).update(names)
        args, expressions = ["-p", package], []
        if units:
            args.append("--lib")
            targets[None] = units
        for target, names in sorted(targets.items(), key=lambda item: item[0] or ""):
            if target is not None:
                args.extend(["--test", target])
            binary = package if target is None else f"{package}::{target}"
            for name in sorted(names):
                expression = f"(binary_id(={binary}) and test(/(^|::){name}$/))"
                expressions.append(expression)
                identities.append({"package": package, "binary": binary, "test": name, "filter": expression})
        if expressions:
            commands.append({"package": package, "args": args + ["-E", " or ".join(expressions)], "stems": [], "targets": sorted(target for target in targets if target is not None), "modules": []})
    return commands, identities


# cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
def plan(root, base, zero, history, delivery=False):
    result = {"version": VERSION, "mode": "scoped", "head": git(root, "rev-parse", "HEAD"), "reasons": [], "commands": [], "paths": []}
    try:
        if not base or set(base) == {"0"}:
            base = zero
        base = git(root, "rev-parse", "--verify", f"{base}^{{commit}}")
        parents = git(root, "rev-list", "--parents", "-n", "1", "HEAD").split()[1:]
        if not delivery and len(parents) > 1 and base == parents[0]:
            # On a merge push, GitHub's before SHA is the first parent. That
            # parent can already contain the changed source, so diffing from it
            # hides the change from this merge's selection. Compare from the
            # parents' common base to keep affected tests such as cli::update.
            result["base"] = git(root, "merge-base", "--octopus", *parents)
        else:
            result["base"] = git(root, "merge-base", base, "HEAD")
        # Treat renames as delete/add pairs so both sides seed package ownership.
        output = subprocess.check_output(["git", "diff", "--name-only", "--no-renames", "-z", result["base"], "HEAD"], cwd=root)
        result["paths"] = output.decode().split("\0")[:-1]
        # cas-9b47: a release bumps only `version = "..."` in Cargo.lock and the
        # member manifests. That is no build-policy change, so it neither forces
        # the workspace nor selects the bumped crates.
        result["version_bumps"] = [path for path in result["paths"] if (path == "Cargo.lock" or path.endswith("Cargo.toml"))
                                   and version_only(root, result["base"], path)]
        result["paths"] = [path for path in result["paths"] if path not in result["version_bumps"]]
        if any(path in {"Cargo.toml", "Cargo.lock", ".config/nextest.toml"} or path.startswith((".cargo/", "vendor/"))
               for path in result["paths"]):
            return full(result, "shared build/test policy changed")
        crates, edges = workspace(root)
        non_code_roots = (".claude/", ".codex/", ".grok/", "docs/", "changelog.d/")
        docs = {path for path in result["paths"] if path.startswith(non_code_roots) or path.endswith(".md")}
        embedded = set()
        # Preserve the CLI's existing named contracts for non-doc inputs. In
        # extracted crates, any recognized build/include input selects the package.
        for candidates, packages in ((docs, crates.keys()), (set(result["paths"]) - docs, crates.keys() - {"cas"})):
            for source in referenced_sources(root, result["head"], candidates):
                owner = package_owner(source, crates)
                if owner is None:
                    return full(result, "unmapped Rust input consumer: " + source)
                if owner in packages:
                    embedded.add(owner)
        if embedded:
            result["embedded_packages"] = sorted(embedded)
        mapping = inventory(root, crates["cas"][1])
        sources = {stem: integration_sources(root, stem) for stem in mapping}
        texts = {stem: "\n".join(files.values()) for stem, files in sources.items()}
        # Binary contracts depend on every cas source module, even when a
        # helper hides process construction behind command(). Keep a superset.
        subprocess_stems = sorted(stem for stem, text in texts.items() if re.search(
            r"\b(?:cargo_bin|cas_binary|Command|assert_cmd)\b|\bcommand\s*\(", text))
        result["subprocess_stems"] = subprocess_stems
        changes = {name: [] for name in crates}
        contract_paths = []
        for path in result["paths"]:
            if path.startswith(non_code_roots):
                continue
            # Commander e2e specs, helpers and the hub double never compile into
            # Rust; lane-journeys runs them. Only a Rust test naming one is
            # selected, so a journey-only diff runs no Rust (cas-a658).
            # hub-web/dist is the committed Commander bundle a release rebuilds;
            # classify-ci-diff.sh already treats hub-web-only diffs as Rust-
            # unaffected, so only a Rust test naming the bundle is selected.
            if path.startswith(("scripts/", ".github/", "hub-web/e2e/", "hub-web/dist/")):
                contract_paths.append(path)
                continue
            owner = package_owner(path, crates)
            if owner is None:
                # Markdown outside embedded source is not compiled input, nor
                # are Commander package scripts (cas-eac2: the script tier
                # owns them through one named worker-memory assertion).
                if path.endswith(".md") or path.startswith("docs/") or path == "hub-web/package.json":
                    continue
                return full(result, "unmapped changed path: " + path)
            changes[owner].append(path)
        direct = {name for name, paths in changes.items() if paths}
        # A local CLI edit can be narrowed only when it is the sole cause of
        # the CLI selection. A changed dependency can affect any CLI target.
        widened = closure((direct - {"cas"}) | embedded, edges)
        affected = widened | closure(direct & {"cas"}, edges)
        recorded = []
        if history and Path(history).exists():
            data = json.loads(Path(history).read_text())
            if data.get("uncertain"):
                return full(result, "failure history is incomplete")
            recorded = data["failures"]
            for failure in recorded:
                if failure["package"] not in crates or not SAFE.fullmatch(failure["binary"]):
                    return full(result, "failure history cannot be mapped")
                affected.add(failure["package"])
        for name in sorted(affected):
            paths = changes[name]
            if (name in widened or name != "cas" or not paths
                    or any(not p.startswith(("cas-cli/tests/", "cas-cli/src/")) or not (root / p).is_file() for p in paths)):
                result["commands"].append({"package": name, "args": ["-p", name], "stems": None})
                continue
            production = [p for p in paths if p.startswith("cas-cli/src/")]
            wide = any(p in {"cas-cli/src/lib.rs", "cas-cli/src/main.rs"} for p in paths) or any("macro_rules!" in (root / p).read_text() for p in production)
            direct_modules = {p.split("/")[2].removesuffix(".rs") for p in production}
            changed_modules = closure(direct_modules, modules(root)) if production else set()
            library_tests = library_test_owners(root, paths)
            test_paths = [p for p in paths if p.startswith("cas-cli/tests/") and p not in library_tests]
            shared_test_input = any(not any(owns(stem, p, sources[stem]) for stem in mapping) for p in test_paths)
            selected = {stem: "widened:shared-test-input" for stem in mapping} if shared_test_input else {}
            if production:
                selected.update({stem: "widened:binary-contract" for stem in subprocess_stems})
            for stem in mapping:
                text = texts[stem]
                imports = set(re.findall(r"\bcas::([A-Za-z_][A-Za-z_0-9]*)::", text))
                opaque = not imports or re.search(r"\b(?:cargo_bin|Command|assert_cmd)\b|\bcas::(?:[A-Z]|\{|\*|[A-Za-z_]\w*\s*(?:;|,|\bas\b))", text)
                if any(owns(stem, p, sources[stem]) for p in paths):
                    selected[stem] = "changed-test"
                elif wide:
                    selected[stem] = "widened:module-scope"
                # Startup contracts read the owning sources at test time.
                elif startup_contract(stem, direct_modules):
                    selected[stem] = "owner"
                elif production and imports & direct_modules:
                    selected[stem] = "owner"
                elif production and imports & changed_modules:
                    selected[stem] = "import-consumer"
                elif production and opaque:
                    selected.setdefault(stem, "widened:opaque-import")
            # Existing snapshot router remains an independent guarded target.
            # These archive/catalog guards protect embedded sources, not imports.
            if any(p.startswith("cas-cli/src/builtins/") for p in production):
                for stem in mapping:
                    selected.setdefault(stem, "widened:embedded-contract")
            if any(p.startswith("cas-cli/tests/") for p in paths):
                selected.setdefault("builtin_archive_portability_test", "widened:archive-contract")
            lib_failed = set()
            for failure in recorded:
                if failure["package"] == "cas" and failure["binary"] == "cas":
                    # A unit test in the cas lib: rerun exactly that test (cas-38ac).
                    lib_failed.add(failure["test"])
                elif failure["package"] == "cas":
                    matches = {stem for stem, target in mapping.items() if target == failure["binary"]}
                    if not matches:
                        return full(result, "historical binary missing from inventory")
                    for stem in matches:
                        selected.setdefault(stem, "widened:historical-failure")
            selected = {stem: cause for stem, cause in selected.items() if stem in mapping}
            args = ["-p", "cas"]
            expressions = []
            unit_modules = []
            if production or library_tests:
                args.append("--lib")
                changed_modules.update(*library_tests.values())
                declared = set(re.findall(r"\bmod\s+(\w+)\s*;", (root / "cas-cli/src/lib.rs").read_text()))
                root_uncertain = "#[path" in (root / "cas-cli/src/lib.rs").read_text() or re.search(r"\bmod\s+tests\s*\{", (root / "cas-cli/src/lib.rs").read_text())
                unit_modules = sorted(changed_modules) if not wide and not root_uncertain and changed_modules <= declared else None
                expressions.append("binary(cas)" if unit_modules is None else "(binary(cas) and (" + " or ".join(f"test({module}::)" for module in unit_modules) + "))")
            if lib_failed:
                if "--lib" not in args:
                    args.append("--lib")
                    unit_modules = []
                if unit_modules is not None:
                    unit_modules = sorted(set(unit_modules) | {test.split("::")[0] for test in lib_failed})
                expressions.append("(binary(cas) and (" + " or ".join(f"test(={test})" for test in sorted(lib_failed)) + "))")
            for target in sorted({mapping[stem] for stem in selected}):
                args.extend(["--test", target])
            for stem in sorted(selected):
                target = mapping[stem]
                expressions.append(f"binary({target})" if target == stem else f"(binary({target}) and test({stem}::))")
            if not expressions:
                return full(result, "no provable affected test target")
            args.extend(["-E", " or ".join(expressions)])
            result["commands"].append({"package": "cas", "args": args, "stems": sorted(selected), "reason": dict(sorted(selected.items())), "targets": sorted({mapping[s] for s in selected}), "modules": unit_modules})
        contracts, identities = file_contracts(root, contract_paths, crates, mapping, sources) if contract_paths else ([], [])
        result["file_contracts"] = identities
        for contract in contracts:
            previous = next((command for command in result["commands"] if command["package"] == contract["package"]), None)
            if previous is None:
                result["commands"].append(contract)
            elif previous["stems"] is not None:
                split = previous["args"].index("-E")
                prefix = previous["args"][:split]
                incoming = contract["args"][:contract["args"].index("-E")]
                for index, arg in enumerate(incoming[2:], 2):
                    if arg == "--lib" and arg not in prefix:
                        prefix.append(arg)
                    elif arg == "--test" and incoming[index + 1] not in previous.get("targets", []):
                        prefix.extend([arg, incoming[index + 1]])
                previous["args"] = prefix + ["-E", f"({previous['args'][split + 1]}) or ({contract['args'][-1]})"]
                previous["targets"] = sorted(set(previous.get("targets", [])) | set(contract["targets"]))
        if len(result["commands"]) > 1 and all(command["stems"] is None for command in result["commands"]):
            packages = sorted(command["package"] for command in result["commands"])
            result["commands"] = [{"package": "*", "packages": packages, "args": [arg for package in packages for arg in ["-p", package]], "stems": None}]
        result["selection_units"] = sum(len(command.get("packages", [command["package"]])) + len(command.get("stems") or []) for command in result["commands"])
        return result
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        return full(result, "uncertain graph/diff/history: " + str(error))


def rust_items(ts, ps, begin, end):
    """Yield each module and function as (kind, name, attributes, body), without entering module bodies."""
    attributes, index = [], begin
    while index < end:
        value = "" if ts[index].string else ts[index].value
        if value == "#" and index + 1 in ps:
            attributes.append([token.value for token in ts[index + 2:ps[index + 1]]])
            index = ps[index + 1]
        elif value in {"mod", "fn"} and index + 2 < end and SAFE.fullmatch(ts[index + 1].value):
            body = (index + 3, ps[index + 2]) if value == "mod" and index + 2 in ps else None
            yield value, ts[index + 1].value, attributes, body
            attributes, index = [], ps[index + 2] if body else index + 1
        elif value in {";", "{", "}"}:
            attributes = []
        index += 1


def cfg_enabled(expr, features):
    """Evaluate known host predicates. Unknown conditions cannot exclude an owner."""
    host = {"darwin": "macos", "win32": "windows"}.get(sys.platform, sys.platform)
    if expr[:1] in (["all"], ["any"], ["not"]) and expr[1:2] == ["("]:
        parts, depth, start = [], 0, 2
        for i in range(2, len(expr)):
            if depth == 0 and expr[i] in {",", ")"}:
                if i > start:
                    parts.append(cfg_enabled(expr[start:i], features))
                start = i + 1
            depth += (expr[i] == "(") - (expr[i] == ")")
        if expr[0] == "not":
            return None if None in parts else not any(parts)
        decisive = expr[0] == "any"
        return decisive if decisive in parts else None if None in parts else not decisive
    if expr[:2] == ["target_os", "="]:
        return expr[2] == f'"{host}"'
    if expr[:2] == ["feature", "="] and features is not None:
        return expr[2].strip('"') in features
    return {"test": True, "unix": host != "windows", "windows": host == "windows"}.get("".join(expr))


def runs_here(attributes, features=None):
    for row in attributes:
        if not row:
            continue
        if row[0] == "ignore" or row[0] == "cfg" and cfg_enabled(row[2:-1], features) is False:
            return False
        if row[0] == "cfg_attr" and row[-3:] == [",", "ignore", ")"] and cfg_enabled(row[2:-3], features):
            return False
    return True


def worker_features(root, crates, packages):
    """Follow default and dependency feature edges from the test build roots."""
    common = tomllib.loads((root / "Cargo.toml").read_text())["workspace"].get("dependencies", {})
    features = {name: set() for name in crates}
    pending = [(name, "default") for name in packages if name in crates]
    while pending:
        name, flag = pending.pop()
        if flag in features[name]:
            continue
        features[name].add(flag)
        manifest = crates[name][1]
        if flag == "default":
            for section in [manifest, *manifest.get("target", {}).values()]:
                for kind in ("dependencies", "dev-dependencies"):
                    if kind == "dev-dependencies" and name not in packages:
                        continue
                    for key, dep in section.get(kind, {}).items():
                        dep = dep if isinstance(dep, dict) else {}
                        shared = common.get(key, {}) if dep.get("workspace") else {}
                        shared = shared if isinstance(shared, dict) else {}
                        target = dep.get("package", shared.get("package", key))
                        if target in crates and not dep.get("optional"):
                            pending.extend((target, item) for item in [*shared.get("features", []), *dep.get("features", [])])
                            if dep.get("default-features", shared.get("default-features", True)):
                                pending.append((target, "default"))
        for item in manifest.get("features", {}).get(flag, []):
            dep, slash, feature = item.partition("/")
            if not slash:
                pending.append((name, item))
            elif dep.rstrip("?") in crates:
                pending.append((dep.rstrip("?"), feature))
    return features


def is_test(attributes):
    return any(row and row[0] not in {"cfg", "cfg_attr"} and "test" in row for row in attributes)


def module_tests(source, directory, features, body=None, parsed=None):
    """Whether a module holds a test that runs here (True), only others (False) or none (None)."""
    from rust_test_source import tokens, pairs
    if parsed is None:
        ts = tokens(source.read_text())
        parsed = ts, pairs(ts)
    found = None
    for kind, name, attributes, inner in rust_items(*parsed, *(body or (0, len(parsed[0])))):
        if kind == "fn":
            state = True if is_test(attributes) else None
        else:
            state = child_tests(source, directory, name, attributes, inner, parsed, features)
        if state is not None:
            found = found or (state and runs_here(attributes, features))
            if found:
                return True
    return found


def child_tests(source, directory, name, attributes, inner, parsed, features):
    if inner:
        return module_tests(source, directory / name, features, inner, parsed)
    path = next((row[2].strip('"') for row in attributes if row[:2] == ["path", "="]), None)
    if path:
        child = source.parent / path
        return module_tests(child, child.parent, features) if child.is_file() else None
    child = next((file for file in (directory / f"{name}.rs", directory / name / "mod.rs") if file.is_file()), None)
    return module_tests(child, directory / name, features) if child else None


def root_tests(source, features=()):
    """Name filters covering every test of a library or harness, and the ones that cannot run here.

    The capped worker runs named tests only and refuses a name that matches
    nothing, so a whole suite is the union of its root modules that hold tests.
    """
    from rust_test_source import tokens, pairs
    ts = tokens(source.read_text())
    parsed = ts, pairs(ts)
    names, skipped = [], []
    for kind, name, attributes, inner in rust_items(*parsed, 0, len(ts)):
        if kind == "fn":
            state = True if is_test(attributes) else None
        else:
            state = child_tests(source, source.parent, name, attributes, inner, parsed, features)
        if state is not None:
            (names if state and runs_here(attributes, features) else skipped).append(name + ("::" if kind == "mod" else ""))
    return names, skipped


def harnesses(root, member, manifest):
    """Integration harness names and their root files."""
    base = root / member
    found = {row["name"]: base / row["path"] for row in manifest.get("test", []) if "path" in row}
    if manifest["package"].get("autotests", True):
        for path in [*base.glob("tests/*.rs"), *base.glob("tests/*/main.rs")]:
            found.setdefault(path.parent.name if path.name == "main.rs" else path.stem, path)
    return {name: path for name, path in found.items() if path.is_file()}


# Text and snapshot tests of the embedded builtins (cas-7834).
ARCHIVE_HARNESS = "builtin_archive_portability_test"
TEXT_HARNESSES = ("integration_contracts", ARCHIVE_HARNESS)
# cas integration suites that test code living in another crate (cas-ca385c0e).
# The whole suite runs only when the change cannot be bounded to a module.
CRATE_SUITES = {
    "crates/cas-cloud/": "integration_cloud",
    "crates/cas-project/src/cloud/": "integration_cloud",
    "crates/cas-mcp-server/": "integration_factory",
    "crates/cas-workflow/": "integration_factory",
    "crates/cas-notices/": "integration_factory",
    "crates/cas-observe/": "integration_factory",
    "crates/cas-recovery/": "integration_factory",
    "crates/cas-repo-facts/": "integration_factory",
    "crates/cas-landing/": "integration_factory",
    "crates/cas-review-facts/": "integration_factory",
    "crates/cas-sessions/": "integration_factory",
}
# cas-7834: these cost 4 to 10 minutes per delivery and more machine time than
# they save, so a worker runs them only when their own module changed.
LANDING_ONLY = re.compile(r"(?:ui|\w+_app_tests)::")


def changed_modules(root, member, paths):
    """Root modules holding a crate's changed sources, or None when they do not bound the change."""
    library = root / member / "src/lib.rs"
    declared = set(re.findall(r"\bmod\s+(\w+)\s*;", library.read_text())) if library.is_file() else set()
    modules = set()
    for path in paths:
        parts = path.removeprefix(member + "/").split("/")
        if not path.startswith(member + "/") or parts[0] == "tests" or path.endswith(".md"):
            continue
        module = parts[1].removesuffix(".rs") if parts[0] == "src" and len(parts) > 1 else None
        if module not in declared:
            return None
        text = (root / path).read_text() if path.endswith(".rs") and (root / path).is_file() else ""
        # A macro another module can use is not bounded by the module defining it.
        if any("#[macro_export]" in text or re.search(rf"\buse\s+{name}\b", text)
               for name in re.findall(r"\bmacro_rules!\s*(\w+)", text)):
            return None
        modules.add(module)
    return modules


ROLE = re.compile(r"(?:_ops|_tools|_tests?)$")


def words(name):
    return {word.rstrip("s") for word in re.split(r"[^a-z0-9]+", name.lower()) if len(word.rstrip("s")) > 2} - {"test", "mod"}


def subject(module):
    """What a test of this module is named for: `guide` for `tools/service/guide_ops` and for `guide/model`."""
    stem = module.rsplit("/", 1)[-1]
    return ROLE.sub("", stem) if ROLE.search(stem) else module.split("/", 1)[0]


def named_module(source, features):
    """The name a source file's tests carry, when its parent declares it plainly and this host builds it."""
    from rust_test_source import tokens
    module = source.parent if source.name == "mod.rs" else source.with_suffix("")
    for parent in (module.parent / "mod.rs", module.parent.with_suffix(".rs"), module.parent / "lib.rs"):
        declared = parent.is_file() and re.search(rf"((?:#\[[^]]*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?mod\s+{module.name}\s*;", parent.read_text())
        if declared:
            attrs = [[token.value for token in tokens(attr)] for attr in re.findall(r"#\[([^]]*)\]", declared[1])]
            return module.name if runs_here(attrs, features) and not any(row[:1] == ["path"] for row in attrs) else None
    return None


def test_names(text):
    """Names of the tests a suite's source declares and this host runs."""
    from rust_test_source import tokens
    for match in re.finditer(r"((?:#\[[^]]*\]\s*)+)(?:async\s+)?fn\s+(\w+)\s*\(", text):
        attrs = [[token.value for token in tokens(attr)] for attr in re.findall(r"#\[([^]]*)\]", match[1])]
        if is_test(attrs) and runs_here(attrs):
            yield match[2]


# cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
def lane_split(root, selection, *, cross_crate_readers=True):
    """Turn the selection into a suite filter and the worker's own commands.

    `lane` is what the main suite runs: `own` (changed modules, edited suites
    and changed crates) and everything else a scoped plan selected. `worker`
    is the set a worker runs once before hand-in, in one `batch` command: the
    unit tests of each changed module, edited suites, the cas suites and tests
    named for a changed module of another crate, tests that read a changed
    file, and the registry audits. A change no module bounds runs its crate
    and its CRATE_SUITES whole.
    """
    paths = selection["paths"]
    if selection["mode"] != "scoped":
        build, selected = ["--workspace"], "all()"
    else:
        build, selected = [], []
        multiple = len(selection["commands"]) > 1
        for command in selection["commands"]:
            packages = command.get("packages", [command["package"]])
            if command["stems"] is None:
                build += [arg for package in packages for arg in ("-p", package)]
                selected += [f"package({package})" for package in packages]
                continue
            args = command["args"]
            build += ["-p", command["package"]] if multiple else args[:args.index("-E")]
            selected.append(f"(package({command['package']}) and ({args[args.index('-E') + 1]}))")
        selected = " or ".join(selected)
    embedded_filters = [f"package({name})" for name in selection.get("embedded_packages", [])]
    own = [row["filter"] for row in selection.get("file_contracts", [])] + embedded_filters
    local, unrun, worker = [], [], {}
    def suite_of(package, source):
        names, skipped = root_tests(source, features[package])
        unrun.extend(f"{package} {name}: every test in it is ignored or needs a feature or another OS" for name in skipped)
        return names
    def prove(package, harness, *names):
        for name in names:
            if WORKER_NAME.fullmatch(name):
                worker.setdefault((package, harness), set()).add(f"test({name})")
            else:
                unrun.append(f"{package} {name}: the capped runner cannot name it")
    for row in selection.get("file_contracts", []):
        _, _, harness = row["binary"].partition("::")
        prove(row["package"], harness or None, row["test"])
    try:
        crates, _ = workspace(root)
        path_owners = {path: owner for path in paths if (owner := package_owner(path, crates))}
        direct = set(path_owners.values())
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        crates, direct, path_owners = {}, set(), {}
        unrun.append(f"changed crates: the workspace could not be read ({error})")
    try:
        mapping = inventory(root, crates["cas"][1]) if "cas" in crates else {}
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        mapping = {}
        unrun.append(f"integration inventory unavailable ({error})")
    embedded = set(selection.get("embedded_packages", []))
    # Root modules bounding each crate's change; None runs the crate whole.
    scope = {name: None if selection["mode"] != "scoped" or name in embedded else changed_modules(root, crates[name][0], paths)
             for name in direct | (embedded & crates.keys())}
    features = worker_features(root, crates, {*scope, "cas", "cas-runtime"}) if crates else {}
    sources = {}
    if cross_crate_readers and crates and path_owners:
        # The workspace fallback still emits scoped worker commands.
        try:
            sources = {stem: integration_sources(root, stem) for stem in mapping}
            _, readers = file_contracts(root, path_owners, crates, mapping, sources, require_reader=True)
            for row in readers:
                _, _, harness = row["binary"].partition("::")
                prove(row["package"], harness or None, row["test"])
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
            unrun.append(f"cross-crate readers: the Rust sources could not be read ({error})")
    roots = harnesses(root, *crates["cas"]) if "cas" in crates else {}
    # Cargo registers harness roots directly. The alias inventory can narrow
    # leaf edits, but a missing inventory cannot remove a registered owner.
    for target, entry in roots.items():
        if entry.relative_to(root).as_posix() in paths or not mapping and any(
                path in paths for path in integration_sources(root, target, entry=entry)):
            prove("cas", target, *suite_of("cas", entry))
    # Module-reading contracts pass a Rust module path to a helper, which
    # chooses between foo.rs, foo/mod.rs and the module's descendants.
    modules_read = {str(parent) for path in paths if path.endswith(".rs")
                    for parent in [Path(path).with_suffix(""), *Path(path).parents]
                    if len(parent.parts) >= 3 and parent.name not in {"src", "tests"}}
    for stem, files in sources.items():
        if any(f'"{module}"' in text for text in files.values() for module in modules_read):
            target = mapping[stem]
            prove("cas", target, *(suite_of("cas", roots[target]) if target == stem else [f"{stem}::"]))
    # A module-bounded source of another crate, by module path under src/: the
    # cas suites named for that path and the tests named for its subject own it.
    bounded_sources = {path: path.split("/src/", 1)[1].removesuffix(".rs") for path in paths if path.endswith(".rs") and "/src/" in path
                       and path_owners.get(path) != "cas" and scope.get(path_owners.get(path)) is not None}
    owned = set()
    for path, module in bounded_sources.items():
        named, start = words(module), re.compile(rf"{re.escape(subject(module))}(?:_.*)?")
        for stem, target in sorted(mapping.items()):
            suite = words(stem)
            if suite and (suite <= named or len(suite & named) > 1):
                names = suite_of("cas", roots[target]) if target == stem else [f"{stem}::"]
            else:
                names = [name for text in sources.get(stem, {}).values() for name in test_names(text) if start.fullmatch(name)]
            if names:
                owned.add(path)
                prove("cas", target, *names)
    for name in sorted(scope):
        member, manifest = crates[name]
        library = root / member / "src/lib.rs"
        if name != "cas":
            if name in direct:
                own.append(f"package({name})")
            if library.is_file():
                units = suite_of(name, library)
                # A changed module without tests of its own is tested elsewhere in the crate.
                bounded = scope[name] is not None and scope[name] <= {unit.removesuffix("::") for unit in units}
                if not bounded:
                    prove(name, None, *units)
                for path in sorted(path for path in paths if bounded and path_owners.get(path) == name
                                   and "/src/" in path and not path.endswith(".md")):
                    # Its own tests first, then its named owners, else its root module's.
                    source = root / path
                    flags = features[name]
                    directory = source.parent if source.name == "mod.rs" else source.with_suffix("")
                    has_tests = path.endswith(".rs") and source.is_file() and module_tests(source, directory, flags)
                    leaf = named_module(source, flags) if has_tests else None
                    if leaf in {"tests", "test"}:
                        parent = directory.parent
                        owner = parent.with_suffix(".rs")
                        leaf = named_module(owner if owner.is_file() else parent / "mod.rs", flags)
                    if has_tests or path not in owned:
                        module = leaf or path.split("/src/", 1)[1].split("/", 1)[0].removesuffix(".rs")
                        prove(name, None, module + "::")
            if any(path.startswith(member + "/tests/") for path in paths):
                for harness, source in harnesses(root, member, manifest).items():
                    prove(name, harness, *suite_of(name, source))
            continue
        modules = {p.split("/")[2].removesuffix(".rs") for p in paths if p.startswith("cas-cli/src/")}
        modules.update(*library_test_owners(root, paths).values())
        modules = [module for module in sorted(modules - {"lib", "main"}) if SAFE.fullmatch(module) and "-" not in module]
        parts = [f"(binary(cas) and test(/^{module}::/))" for module in modules]
        whole = name in embedded or scope[name] is None and any(
            path_owners.get(path) == "cas" and not path.startswith("cas-cli/tests/") for path in paths)
        prove("cas", None, *(unit for unit in suite_of("cas", library) if unit.removesuffix("::") in modules
                             or whole and not LANDING_ONLY.fullmatch(unit)))
        roots = harnesses(root, member, manifest)
        for stem, target in sorted(mapping.items()):
            files = integration_sources(root, stem)
            edited = any(owns(stem, p, files) for p in paths)
            if edited:
                parts.append(f"binary({target})" if target == stem else f"(binary({target}) and test({stem}::))")
            if edited or startup_contract(stem, modules):
                prove("cas", target, *(suite_of("cas", roots[target]) if target == stem else [f"{stem}::"]))
        if parts:
            own.append("(package(cas) and (" + " or ".join(parts) + "))")
    if "cas" in crates:
        prove("cas", None, "cli::tests::")
        unbounded = {name for name, modules in scope.items() if modules is None}
        suites = {suite for prefix, suite in CRATE_SUITES.items()
                  if any(path.startswith(prefix) and path_owners.get(path) in unbounded for path in paths)}
        if selection["mode"] != "scoped" or "cas" in unbounded or any(path.startswith("cas-cli/src/builtins/") for path in paths):
            suites.update(TEXT_HARNESSES)
        if any(path.startswith("cas-cli/tests/") for path in paths):
            suites.add(ARCHIVE_HARNESS)
        for target in sorted(suites):
            if target in roots:
                prove("cas", target, *suite_of("cas", roots[target]))
            else:
                unrun.append(f"cas::{target}: no such harness")
    # Existing whole-tree refusal audits belong in own for production Rust
    # changes, even when their module has no import edge to the edit.
    # Test fixtures cannot introduce a shipped refusal and keep their scope.
    if any(path.endswith(".rs") and "/tests/" not in path for path in paths):
        audit = "(package(cas) and binary(cas) and test(gates::registry_tests::))"
        own.append(audit)
        prove("cas", None, "gates::registry_tests::")
        selected = f"({selected}) or ({audit})" if selected else audit
        if not build:
            build = ["-p", "cas", "--lib"]
        elif "--workspace" not in build:
            if not any(build[index:index + 2] == ["-p", "cas"] for index in range(len(build))):
                build.extend(["-p", "cas"])
            if "--test" in build and "--lib" not in build:
                build.append("--lib")
    own = " or ".join(own) or None
    commands = []
    run = 'cas factory worker-check --cas-root "$CAS_ROOT" -- '
    for (package, harness), filters in sorted(worker.items(), key=lambda item: (item[0][0], item[0][1] or "")):
        args = ["nextest", "run", "-p", package, *(["--lib"] if harness is None else ["--test", harness]),
                "-E", " | ".join(sorted(filters))]
        commands.append({"args": args, "command": run + shlex.join(args)})
    # One run shares the guards and the build across every selection.
    batch = run + " --and ".join(shlex.join(row["args"]) for row in commands) if commands else None
    batch_packages = sorted({"cas", "cas-runtime", *(package for package, _ in worker)}) if len(commands) > 1 and "cas" in crates else []
    parts = [own, selected if selection["mode"] == "scoped" else None]
    lane = " or ".join(f"({part})" for part in parts if part) or None
    return {"build": build, "selected": selected, "own": own, "lane": lane, "worker": commands, "batch": batch,
            "batch_packages": batch_packages, "local": local, "unrun": unrun}


# cas-rule: rule-176 scope: "(4) Run tests only for what changed. Plumbing changes get a smoke check, not the full suite."
def lane_count(root, source, expression):
    """Count the non-ignored tests a filter selects, so no suite runs empty."""
    if not expression:
        return 0
    output = subprocess.check_output([os.environ.get("CARGO", "cargo"), "nextest", "list", *source, "-E", expression, "--message-format", "json"], cwd=root, text=True)
    suites = json.loads(output)["rust-suites"].values()
    return sum(1 for suite in suites for case in suite["testcases"].values() if case["filter-match"]["status"] == "matches" and not case.get("ignored"))


def github_fetcher():
    repo, token = os.environ["GITHUB_REPOSITORY"], os.environ["GH_TOKEN"]
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("invalid repository")
    class SafeRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, request, response, code, message, headers, url):
            redirected = super().redirect_request(request, response, code, message, headers, url)
            if redirected and urlparse(url).hostname != urlparse(request.full_url).hostname:
                redirected.remove_header("Authorization")
            return redirected
    opener = urllib.request.build_opener(SafeRedirect())
    def fetch(path):
        request = urllib.request.Request("https://api.github.com/repos/" + repo + path,
            headers={"Authorization": "Bearer " + token, "Accept": "application/vnd.github+json"})
        def read():
            with opener.open(request, timeout=15) as response:
                data = response.read(5_000_001)
                if len(data) > 5_000_000:
                    raise ValueError("proof response too large")
                return data
        return retry_download(read)
    return repo, fetch


def failure_key(failure):
    identity = failure["package"], failure["binary"], failure["test"]
    return identity + (failure["project"], failure["signature"]) if "signature" in failure else identity


def web_results(root, report):
    """Runtime identities and failure fingerprints, independent of checkout paths."""
    if report.get("errors"):
        raise ValueError("Playwright runner errors cannot be attributed")
    root = root.resolve()
    configuration = report.get("config", {})
    report_root = root / configuration.get("rootDir", str(root))
    output_dirs = {project["id"]: project.get("outputDir") for project in configuration.get("projects", [])}
    rows = []
    def visit(suites, ancestry=()):
        for suite in suites:
            names = ancestry + (suite["title"],) if ancestry or suite.get("column", 0) else ancestry
            for spec in suite.get("specs", []):
                # Playwright writes spec paths with Node's lexical path.relative
                # from an unresolved rootDir to the real file. Join them lexically
                # too; resolving `..` through a symlink (macOS /var) doubles /private.
                path = str(Path(os.path.normpath(report_root / spec["file"])).resolve().relative_to(root))
                for test in spec["tests"]:
                    attempts = test["results"]
                    if test.get("expectedStatus") != "passed" or len(attempts) != 1 or attempts[0].get("retry", 0):
                        raise ValueError("Playwright skipped, retried or expected-failing result")
                    result = attempts[0]
                    status = result["status"]
                    if status not in ("passed", "failed", "timedOut"):
                        raise ValueError("Playwright did not execute the requested test")
                    errors = result.get("errors", [result["error"]] if result.get("error") else [])
                    project = test.get("projectId", test.get("projectName", ""))
                    output_dir = output_dirs.get(project)
                    messages = [strip_ansi(error.get("message", "")) for error in errors]
                    if output_dir:
                        messages = [message.replace(output_dir, "<playwright-output>") for message in messages]
                    messages = [message.replace(str(root), "<repo>") for message in messages]
                    if status != "passed" and not any(messages):
                        raise ValueError("Playwright failure has no comparable error")
                    rows.append({"package": "playwright", "binary": path,
                                 "test": " ".join((*names, spec["title"])),
                                 "project": project,
                                 "signature": hashlib.sha256(json.dumps([status, messages]).encode()).hexdigest(),
                                 "errors": messages,
                                 "passed": status == "passed"})
            visit(suite.get("suites", []), names)
    visit(report["suites"])
    if not rows:
        raise ValueError("Playwright executed zero tests")
    return rows


def replay_web(checkout, failures, settings, destination, phase, run):
    """Only replay the failing identities."""
    package = checkout / settings["package"]
    executable = checkout / settings["executable"]
    if phase == "base":
        install = package
        while not (install / "package-lock.json").is_file() and install != checkout:
            install = install.parent
        if (install / "package-lock.json").is_file():
            if run(["npm", "ci"], "build_seconds", Path(destination).with_suffix(".npm.log"), dict(os.environ), cwd=install):
                raise RuntimeError("base npm install failed")
        if not executable.is_file():
            raise RuntimeError("base Playwright executable unavailable")
    at_revision = set()
    for index, failure in enumerate(failures):
        report = Path(destination).with_suffix(f".{phase}-{index}.json")
        output = report.with_suffix(".output")
        log = report.with_suffix(".log")
        args = [str(executable), "test"]
        if settings.get("config"):
            args += ["--config", str(checkout / settings["config"])]
        args += ["--repeat-each", "1", "--retries", "0", "--workers", "1", "--max-failures", "0", "--reporter=json",
                 "--output", str(output), "--grep", r"(?:^|\s)" + re.escape(failure["test"]) + "$",
                 re.escape(str(checkout / failure["binary"]))]
        if failure["project"]:
            args += ["--project", failure["project"]]
        env = dict(os.environ, CI="1", PLAYWRIGHT_JSON_OUTPUT_FILE=str(report), JOURNEY_OUTPUT=str(output))
        env.pop("JOURNEY_RECEIPTS", None)
        status = run(args, "test_seconds" if phase == "base" else "head_test_seconds", log, env, cwd=package)
        rows = web_results(checkout, json.loads(report.read_text()))
        selected = [row for row in rows if (row["binary"], row["test"], row["project"]) ==
                    (failure["binary"], failure["test"], failure["project"])]
        if len(selected) != 1 or bool(status) != (not selected[0]["passed"]):
            raise RuntimeError("Playwright replay did not prove the requested identity and outcome")
        at_revision.update(failure_key(row) for row in selected if not row["passed"])
    return at_revision


# cas-rule: rule-176 scope: "(3) Remove steps before adding them. A new check must fit an existing stage budget or replace something."
def web_attribute(root, base, failures, destination, web):
    """Replay failed journeys at the merge base, and fail closed on incomplete work."""
    started = time.monotonic()
    # A bound for the whole replay, never permission to inherit a missing test.
    deadline = started + 20 * 60
    failures = list({failure_key(f): f for f in failures}.values())
    result = {"base": base, "inherited": [], "caused": [], "unattributed": [], "unresolved": failures,
              "status": "pending", "timings": {}}
    def save():
        result["elapsed_seconds"] = time.monotonic() - started
        write(destination, result)
    save()  # Durable even if preparation is interrupted.
    def remaining():
        return max(0.001, deadline - time.monotonic())
    def timed_command(command, phase, log, env, cwd):
        phase_start = time.monotonic()
        try:
            with open(log, "a") as handle:
                process = subprocess.Popen(command, cwd=cwd, env=env, stdout=handle, stderr=subprocess.STDOUT, start_new_session=True)
                handlers = {}
                def stop(signum, _frame):
                    # Worker cancellation must reach the replay's owned group,
                    # including npm/browser descendants in their own session.
                    if process.poll() is None:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait()
                    raise RuntimeError(f"web replay interrupted by signal {signum}")
                for signum in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
                    handlers[signum] = signal.signal(signum, stop)
                try:
                    return process.wait(timeout=remaining())
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
                    raise
                finally:
                    for signum, handler in handlers.items():
                        signal.signal(signum, handler)
        finally:
            result["timings"][phase] = time.monotonic() - phase_start
            save()
    with tempfile.TemporaryDirectory(prefix="cas-web-base-") as temporary:
        work = Path(temporary) / "checkout"
        try:
            if not base:
                raise RuntimeError("base unresolved")
            preparation = time.monotonic()
            try:
                subprocess.check_call(["git", "worktree", "add", "--detach", str(work), base], cwd=root, timeout=remaining())
                subprocess.check_call(["git", "submodule", "update", "--init", "--recursive"], cwd=work, timeout=remaining())
            finally:
                result["timings"]["worktree_seconds"] = time.monotonic() - preparation
                save()
            at_base = replay_web(work, failures, web, destination, "base", timed_command)
            result["inherited"] = [f for f in failures if failure_key(f) in at_base]
            passed_at_base = [f for f in failures if failure_key(f) not in at_base]
            if passed_at_base:
                # cas-ae6ae: one failure here and one pass at base is not causal proof.
                at_head = replay_web(root, passed_at_base, web, destination, "head", timed_command)
                result["caused"] = [f for f in passed_at_base if failure_key(f) in at_head]
                result["unattributed"] = [f for f in passed_at_base if failure_key(f) not in at_head]
            result["unresolved"] = []
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, RuntimeError) as error:
            result["error"] = str(error)
            print(f"Web attribution: unresolved: {error}", file=sys.stderr)
        finally:
            try:
                subprocess.run(["git", "worktree", "remove", "--force", str(work)], cwd=root, capture_output=True, timeout=15)
            except (OSError, subprocess.SubprocessError) as error:
                result["cleanup_error"] = str(error)
    result["status"] = ("unresolved" if result["unresolved"] else "caused" if result["caused"]
                        else "unattributed" if result["unattributed"] else "inherited")
    save()
    for label, reason in [("inherited", f"fails at base {base[:12]} too"), ("caused", "fails again here, passes or is absent at base"),
                          ("unattributed", "passed on a rerun here and at base; not proof this delivery caused it"),
                          ("unresolved", "no answer from the base")]:
        for failure in result[label]:
            print(f"Web attribution: {label} ({reason}): {failure['binary']} {failure['test']}")
    # An unattributed failure still happened: it stays red, under an honest label.
    return 1 if result["caused"] or result["unattributed"] or result["unresolved"] else 0


# A shard of fewer tests costs more in setup than it saves.
SHARD_TESTS = 500
# cas-9b47: the main suite keeps its six hosted shards at most (cas-6758: was three).
SUITE_SHARDS = 6


def suite(root, args):
    """Main-push and merge-queue suite selection (cas-9b47): archive and
    shard only the tests the push base selects. A whole-workspace plan, or a
    selection that counts zero tests, leaves the full archive to the job."""
    selection = plan(root, args.base_sha, args.zero_base_ref, args.history, delivery=True)
    split = lane_split(root, selection, cross_crate_readers=False)
    scope, tests, shards, expression = "full", 0, SUITE_SHARDS, ""
    if selection["mode"] == "scoped" and not split["lane"]:
        scope, shards, why = "selected", 0, "no affected test"
    elif selection["mode"] == "scoped":
        status = subprocess.run([os.environ.get("CARGO", "cargo"), "nextest", "archive", *split["build"],
                                 "--archive-file", args.archive], cwd=root).returncode
        if status:
            return status
        try:
            tests, why = lane_count(root, split["build"], split["lane"]), "the selection counts zero tests"
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
            why = f"the selection could not be counted: {error}"
        if tests:
            scope, shards, expression = "selected", min(SUITE_SHARDS, -(-tests // SHARD_TESTS)), split["lane"]
            why = f"{tests} affected tests"
    else:
        why = "; ".join(selection["reasons"]) or "workspace plan"
    base = "merge-queue base" if os.environ.get("GITHUB_EVENT_NAME") == "merge_group" else "push before"
    print(f"::notice title=Suite selection::{scope}: {why}; {shards} shard(s); base {args.base_sha or 'none'} ({base})")
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as handle:
            handle.write(f"\n### Suite selection\n\n- Scope: **{scope}** ({why}); {tests} tests in {shards} shard(s)\n"
                         f"- Base: `{args.base_sha or 'none'}` ({base}); merge-base `{selection.get('base', 'unresolved')}`\n"
                         f"- Plan: {selection['mode']} ({'; '.join(selection['reasons']) or 'delivery range'}); "
                         f"{len(selection['paths'])} changed paths; version bumps ignored: {len(selection.get('version_bumps', []))}\n"
                         f"- Filter: `{expression or 'all()'}`\n")
    if args.github_output:
        values = {"scope": scope, "shards": json.dumps(list(range(1, shards + 1))), "filter": expression, "tests": str(tests)}
        with open(args.github_output, "a") as handle:
            handle.writelines(f"{key}={value}\n" for key, value in values.items())
    return 0


def lane(root, args):
    """Print the tests a worker runs before hand-in, or select the main suite."""
    if args.phase == "suite":
        return suite(root, args)
    selection = plan(root, args.base_sha, args.zero_base_ref, args.history, delivery=True)
    split = lane_split(root, selection)
    write(args.out, {"plan": selection, "split": split})
    print(f"Base: {selection.get('base', args.base_sha)} (target merge-base); plan: {selection['mode']} ({'; '.join(selection['reasons']) or 'delivery range'})")
    print(f"Run this one command once, on the final commit, before hand-in. It covers {len(split['worker'])} selections with one build:")
    print(split["batch"] or "(no Rust test selected)")
    for row in split["unrun"]:
        print(f"Not run: {row}")
    for command in split["local"]:
        print(f"Runs them outside the factory: {command}")
    print("Lane CI runs no Rust tests. The landing run is the first full suite, and the first to run app tests and the tests of crates that only use the changed ones.")
    print("Subprocess suites: " + ", ".join(selection.get("subprocess_stems", [])))
    return 0


def collect_history(destination):
    """Read bounded recent artifacts. History only adds tests or widens scope."""
    records = []
    uncertain = False
    try:
        _, fetch = github_fetcher()
        artifacts = json.loads(fetch("/actions/artifacts?per_page=100"))["artifacts"]
        selected = [a for a in artifacts if a["name"].startswith("ci-test-impact-") and not a["expired"]][:16]
        for artifact in selected:
            # Construct the endpoint from a numeric ID, not artifact-controlled URLs.
            archive = zipfile.ZipFile(io.BytesIO(fetch(f"/actions/artifacts/{int(artifact['id'])}/zip")))
            logged = []
            receipt_uncertain = False
            for info in archive.infolist():
                if info.filename.endswith("receipt.json") and info.file_size <= 1_000_000:
                    receipt = json.loads(archive.read(info))
                    records.extend(receipt["failures"])
                    receipt_uncertain |= receipt.get("uncertain", False)
                elif info.filename.endswith(".log") and info.file_size <= 50_000_000:
                    logged.extend(parse_failures(strip_ansi(archive.read(info).decode(errors="replace"))))
            # Receipts written before the progress-counter fix recorded a failed
            # run as uncertain; its uploaded log still names the failures.
            if receipt_uncertain and logged:
                records.extend(logged)
            else:
                uncertain |= receipt_uncertain
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, zipfile.BadZipFile) as error:
        print("History unavailable; widening selection: " + str(error), file=sys.stderr)
        uncertain = True
    unique = {json.dumps(record, sort_keys=True): record for record in records}
    write(destination, {"failures": list(unique.values()), "uncertain": uncertain})


def selected_failure(plan, failure):
    for command in plan["commands"]:
        packages = command.get("packages")
        includes_package = failure["package"] in packages if packages is not None else command["package"] in {"*", failure["package"]}
        if includes_package:
            if command["stems"] is None:
                return True
            if failure["binary"] == "cas" and "--lib" in command["args"]:
                unit_modules = command.get("modules")
                return unit_modules is None or any(failure["test"].startswith(module + "::") for module in unit_modules)
            if failure["binary"] in command.get("targets", []):
                return any(failure["test"].startswith(stem + "::") or stem == failure["binary"] for stem in command["stems"])
    return False


def strip_ansi(text):
    return re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", text)


def parse_failures(text):
    """Unsuccessful-test lines of an ANSI-stripped nextest log: FAIL, TIMEOUT,
    a signal (SIGSEGV, SIGABRT, ...), ABORT and LEAK-FAIL (cas-2e1b). nextest
    0.9.100+ prints a `( 3528/11850)` progress counter after the duration
    (cas-38ac)."""
    failures = []
    for binary, test in re.findall(r"^\s*(?:FAIL|TIMEOUT|SIG[A-Z]+|ABORT|LEAK-FAIL)\s+\[[^\]]*\]\s+(?:\(\s*\d+/\d+\)\s+)?(\S+)\s+(\S+)\s*$", text, re.M):
        package, separator, target = binary.partition("::")
        if not separator:
            target = package
        if SAFE.fullmatch(package) and SAFE.fullmatch(target):
            failures.append({"package": package, "binary": target, "test": test})
    return failures


def record(plan, logs, status, elapsed, destination, role):
    count = 0
    failures = []
    for path in logs:
        text = strip_ansi(Path(path).read_text())
        count += sum(map(int, re.findall(r"Summary\s+\[.*?\]\s+(\d+) tests? run:", text)))
        failures.extend(parse_failures(text))
    misses = [failure for failure in failures if not selected_failure(plan, failure)] if role == "full" else []
    receipt = {"version": VERSION, "head": plan["head"], "base": plan.get("base"), "role": role, "plan": plan, "selected_test_count": count, "elapsed_seconds": elapsed, "status": status, "failures": failures, "uncertain": status != 0 and not failures, "post_merge_missed": misses, "recall": (len(failures) - len(misses)) / len(failures) if failures and role == "full" else None}
    write(destination, receipt)
    print(f"CI impact: {plan['mode']}, {count} tests, {elapsed:.2f}s, status={status}, misses={len(misses)}, recall={receipt['recall']}")
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as handle:
            handle.write(f"\nCI impact ({role}): {count} tests; {elapsed:.2f}s; selection={plan['mode']}; post-merge misses={len(misses)}; recall={receipt['recall']} (null means no observed full-suite failures).\n")
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["plan", "run", "history", "record", "summarize", "lane", "web-attribute"])
    parser.add_argument("--web-report")
    parser.add_argument("--web-run")
    parser.add_argument("--phase", choices=["plan", "suite"], default="plan")
    parser.add_argument("--archive", default="lane-impact.tar.zst")
    parser.add_argument("--github-output", default="")
    parser.add_argument("--base-sha", default=os.environ.get("BASE_SHA", ""))
    parser.add_argument("--zero-base-ref", default=os.environ.get("ZERO_BASE_REF", ""))
    parser.add_argument("--history", default="target/ci-impact/history.json")
    parser.add_argument("--out", default="target/ci-impact/receipt.json")
    parser.add_argument("--log", action="append", default=[])
    parser.add_argument("--status", type=int, default=0)
    parser.add_argument("--elapsed", type=float, default=0)
    parser.add_argument("--role", choices=["full", "selected"], default="full")
    args = parser.parse_args()
    if args.mode == "summarize":
        receipts = [json.loads(Path(path).read_text()) for path in args.log]
        roles = {}
        for role in sorted({"scoped", "full"} | {receipt["role"] for receipt in receipts}):
            rows = [receipt for receipt in receipts if receipt["role"] == role]
            failures = sum(len(row["failures"]) for row in rows)
            misses = sum(len(row["post_merge_missed"]) for row in rows)
            roles[role] = {"runs": len(rows), "median_seconds": statistics.median(row["elapsed_seconds"] for row in rows) if rows else None, "failures": failures, "misses": misses, "recall": (failures - misses) / failures if failures and role == "full" else None}
        write(args.out, roles)
        return 0
    if args.mode == "history":
        collect_history(args.history)
        return 0
    root = Path(git(Path.cwd(), "rev-parse", "--show-toplevel"))
    if args.mode == "web-attribute":
        report = json.loads(Path(args.web_report).read_text())
        failures = [row for row in web_results(root, report) if row.pop("passed") is False]
        if not failures:
            raise ValueError("failed Playwright command has no attributable test failures")
        return web_attribute(root, args.base_sha, failures, Path(args.out), json.loads(Path(args.web_run).read_text()))
    if args.mode == "lane":
        return lane(root, args)
    selection = plan(root, args.base_sha, args.zero_base_ref, args.history)
    if args.mode == "plan":
        write(args.out, selection)
        return 0
    if args.mode == "record":
        record(selection, args.log, args.status, args.elapsed, args.out, args.role)
        return 0
    started = time.monotonic()
    logs = []
    status = 0
    for index, command in enumerate(selection["commands"]):
        log = Path(args.out).parent / f"run-{index}.log"
        log.parent.mkdir(parents=True, exist_ok=True)
        env = dict(os.environ, VERIFIED_TEST_LOG=str(log.resolve()))
        run = subprocess.run([str(root / "scripts/run-verified-tests.sh"), "nextest", "run", *command["args"], "--no-fail-fast"], cwd=root, env=env)
        logs.append(str(log))
        counts = re.findall(r"Summary\s+\[.*?\]\s+(\d+) tests? run:", log.read_text())
        if run.returncode and counts and not any(map(int, counts)) and "-E" in command["args"]:
            selection["reasons"].append("zero selected tests: widened " + command["package"])
            command.update(args=["-p", command["package"]], stems=None)
            retry_log = log.with_name(f"retry-{index}.log")
            env["VERIFIED_TEST_LOG"] = str(retry_log.resolve())
            run = subprocess.run([str(root / "scripts/run-verified-tests.sh"), "nextest", "run", *command["args"], "--no-fail-fast"], cwd=root, env=env)
            logs.append(str(retry_log))
        status = status or run.returncode
    record(selection, logs, status, time.monotonic() - started, args.out, "scoped")
    return status


if __name__ == "__main__":
    sys.exit(main())
