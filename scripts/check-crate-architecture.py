#!/usr/bin/env python3
"""Check Cargo workspace boundaries and Rust source budgets without invoking Cargo."""

import argparse
from dataclasses import dataclass
import glob
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib

from rust_test_source import pairs, tokens


POLICY_PATH = Path("scripts/crate-architecture-policy.toml")
FLAT_ROOT = Path("cas-cli/src")
DEPENDENCY_TABLES = (
    "dependencies", "build-dependencies", "dev-dependencies",
    "build_dependencies", "dev_dependencies",
)
VERSION_KEY = "CARGO_PKG_VERSION"
CALLBACK_KEY = "cas-cli-functions"
TEST_FEATURES = ('"test-support"', '"test-tui"')


@dataclass(frozen=True)
class Dependency:
    package: str
    alias: str
    table: str
    path: Path | None


def read_toml(path):
    try:
        with path.open("rb") as source:
            return tomllib.load(source)
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise ValueError(f"{path}: {error}") from error


def member_paths(root, patterns):
    return {
        (root / match).resolve()
        for pattern in patterns
        for match in glob.glob(pattern, root_dir=root)
    }


def dependencies(root, directory, manifest, workspace_dependencies):
    sections = [("", manifest)]
    sections.extend(
        (f"target.{selector!r}.", target)
        for selector, target in manifest.get("target", {}).items()
    )
    for prefix, tables in sections:
        for kind in DEPENDENCY_TABLES:
            for alias, config in tables.get(kind, {}).items():
                base = directory
                if isinstance(config, dict) and config.get("workspace"):
                    base = root
                    if alias not in workspace_dependencies:
                        manifest_path = directory.relative_to(root) / "Cargo.toml"
                        raise ValueError(
                            f"{manifest_path}: [dependency-direction] {prefix}{kind}.{alias} "
                            f"inherits a missing workspace dependency. Define "
                            f"[workspace.dependencies].{alias} in Cargo.toml."
                        )
                    config = workspace_dependencies[alias]
                details = config if isinstance(config, dict) else {}
                path = (base / details["path"]).resolve() if "path" in details else None
                yield Dependency(details.get("package", alias), alias, prefix + kind, path)


def workspace_packages(root):
    manifest = read_toml(root / "Cargo.toml")
    workspace = manifest["workspace"]
    pending = list(member_paths(root, workspace.get("members", [])))
    excluded = member_paths(root, workspace.get("exclude", []))
    if "package" in manifest:
        pending.append(root)

    packages = {}
    while pending:
        directory = pending.pop()
        if directory in packages or directory in excluded:
            continue
        data = manifest if directory == root else read_toml(directory / "Cargo.toml")
        edges = list(dependencies(root, directory, data, workspace.get("dependencies", {})))
        packages[directory] = data["package"]["name"], edges
        # In-tree path dependencies are Cargo workspace members even without a members entry.
        pending.extend(edge.path for edge in edges if edge.path and edge.path.is_relative_to(root))
    return packages


def dependency_violations(root, packages, policy):
    layer = {
        package: index
        for index, packages_in_layer in enumerate(policy["layers"])
        for package in packages_in_layer
    }
    transports = set(policy["transports"])
    same_layer = policy["same-layer"]
    sole_dependents = policy.get("sole-dependents", {})
    member_names = {package for package, _ in packages.values()}
    for directory, (package, edges) in sorted(packages.items()):
        manifest = directory.relative_to(root) / "Cargo.toml"
        if package not in layer:
            yield (
                f"{manifest}: [dependency-direction] package {package} has no assigned layer. "
                f"Classify it in {POLICY_PATH} before adding it to the workspace."
            )
        for edge in edges:
            target = edge.package
            if target in sole_dependents and package not in sole_dependents[target]:
                allowed = ", ".join(sole_dependents[target])
                fix = f"Only {allowed} may depend on {target}; reach it through {allowed}."
            elif target == "cas":
                fix = "Move shared code into a lower-layer library and depend on that library."
            elif package in transports and target in transports:
                fix = "Move shared code into a lower-layer library used by both transports."
            elif package in layer and target in member_names and target in layer:
                if layer[target] < layer[package]:
                    continue
                if layer[target] == layer[package] and target in same_layer.get(package, []):
                    continue
                fix = "Depend on a lower-layer package or move the shared code down a layer."
            else:
                continue
            yield (
                f"{manifest}: [dependency-direction] {package} -> {target} is forbidden "
                f"({edge.table}, dependency {edge.alias!r}). {fix}"
            )


def flat_file_violations(root, stems):
    for path in sorted((root / FLAT_ROOT).glob("*.rs")):
        if path.is_file() and path.stem not in stems:
            yield (
                f"{path.relative_to(root)}: [flat-file-freeze] new flat Rust file. "
                "Move it into an existing module directory or its own workspace crate."
            )


def rust_paths(root):
    output = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "*.rs"],
        cwd=root,
    )
    return sorted({Path(os.fsdecode(path)) for path in output.split(b"\0") if path})


def version_invocation_lines(source):
    rust = tokens(source)
    for index, token in enumerate(rust[:-3]):
        if token.string or token.value != "env":
            continue
        bang, delimiter, argument = rust[index + 1:index + 4]
        if bang.value != "!" or delimiter.value not in ("(", "[", "{"):
            continue
        if argument.string and argument.value in (f'"{VERSION_KEY}"', VERSION_KEY):
            yield source.count("\n", 0, token.start) + 1


def test_cfg_lines(source):
    """Lines asking cfg!(test), which is false while another crate's tests run this one."""
    rust = tokens(source)
    closes = pairs(rust)
    for index, token in enumerate(rust[:-3]):
        if token.string or token.value != "cfg" or rust[index + 1].value != "!":
            continue
        if any(part.value == "test" and not part.string for part in rust[index + 2:closes[index + 2]]):
            yield source.count("\n", 0, token.start) + 1


def source_violations(root, paths, packages, policy):
    members = {path.relative_to(root): package for path, (package, _) in packages.items()}
    for path in paths:
        absolute = root / path
        if not absolute.is_file():
            continue
        contents = absolute.read_bytes()
        lines = contents.count(b"\n") + bool(contents and not contents.endswith(b"\n"))
        limit = policy["legacy-line-ceilings"].get(path.as_posix(), policy["max-lines"])
        if lines > limit:
            yield (
                f"{path}: [rust-file-size] {lines} lines exceeds its {limit}-line ceiling. "
                f"Extract at least {lines - limit} lines into smaller Rust files."
            )
        package = next((members[parent] for parent in path.parents if parent in members), None)
        if package not in (None, "cas") and b"cfg!" in contents:
            for line in test_cfg_lines(contents.decode("utf-8")):
                yield (
                    f"{path}:{line}: [library-cfg-test] cfg!(test) is false when another crate's tests "
                    "use this library. Ask cas_types::in_unit_test_process() instead."
                )
        if VERSION_KEY.encode() not in contents:
            continue
        if package in policy["version-packages"]:
            continue
        approved = policy["legacy-version-sites"].get(path.as_posix(), {})
        for index, line in enumerate(version_invocation_lines(contents.decode("utf-8")), start=1):
            if index > approved.get("max_occurrences", 0):
                yield (
                    f"{path}:{line}: [package-version] env!(\"{VERSION_KEY}\") reads the "
                    "local package version. Use cas_types::CAS_VERSION for the application version."
                )


def cfg_outcomes(rust):
    """The values a cfg predicate can take in a product build; platforms and features vary."""
    name = rust[0].value
    if name in ("all", "any", "not") and len(rust) > 1:
        arguments, start, depth = [], 2, 0
        for index in range(2, len(rust)):
            value = rust[index].value
            if depth == 0 and value in (",", ")"):
                if index > start:
                    arguments.append(cfg_outcomes(rust[start:index]))
                start = index + 1
            depth += (value == "(") - (value == ")")
        if name == "not":
            return {not value for value in arguments[0]}
        decisive = name == "any"
        outcomes = {decisive} if any(decisive in values for values in arguments) else set()
        if all((not decisive) in values for values in arguments):
            outcomes.add(not decisive)
        return outcomes
    if name == "test" or name == "feature" and rust[-1].value in TEST_FEATURES:
        return {False}
    return {True, False}


def product_tokens(source):
    """Rust tokens without the items that only a test build compiles.

    A field or match arm ends at a comma; an item ends at its body or semicolon.
    """
    rust = tokens(source)
    closes = pairs(rust)
    kept, index = [], 0
    while index < len(rust):
        inner = rust[index].value == "#" and rust[index + 1].value == "!"
        bracket = index + 1 + inner
        if rust[index].string or rust[index].value != "#" or rust[bracket].value != "[":
            kept.append(rust[index])
            index += 1
            continue
        end = closes[bracket]
        if rust[bracket + 1].value != "cfg" or True in cfg_outcomes(rust[bracket + 3:end - 1]):
            kept.extend(rust[index:end + 1])
            index = end + 1
            continue
        if inner:
            return []
        index = end + 1
        while rust[index].value == "#":
            index = closes[index + 1] + 1
        if rust[index].value == "pub":
            index += 1
            if rust[index].value == "(":
                index = closes[index] + 1
        stops = (";", ",") if rust[index + 1].value == ":" else (";",)
        while index < len(rust) and rust[index].value not in (*stops, ")", "]", "}"):
            value = rust[index].value
            index = closes.get(index, index) + 1
            if value == "{":
                break
        else:
            index += index < len(rust) and rust[index].value in stops
    return kept


def product_sources(directory):
    """Every file the package's library and binary reach through product `mod` items."""
    pending = [(directory / "src" / name, directory / "src") for name in ("lib.rs", "main.rs")]
    seen = set()
    while pending:
        path, children = pending.pop()
        if path in seen or not path.is_file():
            continue
        seen.add(path)
        rust = product_tokens(path.read_text(encoding="utf-8"))
        yield path, rust
        closes = pairs(rust)
        scopes = [(len(rust), children)]
        for index, token in enumerate(rust[:-2]):
            while index > scopes[-1][0]:
                scopes.pop()
            if token.string or token.value != "mod":
                continue
            name, after = rust[index + 1].value, rust[index + 2].value
            nested = scopes[-1][1] / name
            if after == "{":
                scopes.append((closes[index + 2], nested))
            elif after == ";":
                attribute = "".join(part.value for part in rust[max(0, index - 12):index])
                override = re.search(r'#\[path="([^"]+)"\](?:#\[[^\]]*\])*(?:pub(?:\(\w+\))?)?$', attribute)
                if override:
                    target = Path(os.path.normpath(path.parent / override[1]))
                    pending.append((target, target.parent))
                else:
                    pending.append((nested.with_suffix(".rs"), nested))
                    pending.append((nested / "mod.rs", nested))


def top_level(rust, closes, begin):
    """Indexes directly inside the delimiter at begin, skipping nested groups."""
    index = begin + 1
    while index < closes[begin]:
        yield index
        index = closes.get(index, index) + 1


def body(rust, index):
    """The next `{`, or None when a `;` ends the item first."""
    for index in range(index, len(rust)):
        if not rust[index].string and rust[index].value in ("{", ";"):
            return index if rust[index].value == "{" else None
    return None


def function_names(rust, closes, begin):
    return {rust[index + 1].value for index in top_level(rust, closes, begin)
            if rust[index].value == "fn"}


def callback_fields(rust, closes, begin):
    """Struct fields that hold a function pointer or closure."""
    fields, name = set(), None
    for index in top_level(rust, closes, begin):
        if rust[index + 1].value == ":":
            name = rust[index].value
        elif rust[index].value in ("fn", "Fn", "FnMut", "FnOnce"):
            fields.add(name)
    return fields


def lower_interfaces(directories, names):
    """The named traits and structs of functions declared below cas-cli: [(path, functions)]."""
    interfaces = {}
    declaration = re.compile(r"\b(?:trait|struct)\s+(\w+)")
    for directory in directories:
        for path in sorted((directory / "src").rglob("*.rs")):
            source = path.read_text(encoding="utf-8")
            if names.isdisjoint(declaration.findall(source)):
                continue
            rust = tokens(source)
            closes = pairs(rust)
            for index, token in enumerate(rust[:-1]):
                if token.string or token.value not in ("trait", "struct"):
                    continue
                begin = body(rust, index)
                if begin is None:
                    continue
                find = function_names if token.value == "trait" else callback_fields
                functions = find(rust, closes, begin)
                key = token.value, rust[index + 1].value
                if functions:
                    interfaces.setdefault(key, []).append((path, functions))
    return interfaces


def filled_interfaces(rust):
    """(kind, name, functions) for each trait impl and struct literal in product tokens."""
    closes = pairs(rust)
    for index, token in enumerate(rust[:-1]):
        if token.string:
            continue
        if token.value == "impl":
            begin = body(rust, index)
            header = rust[index:begin]
            depth, name = 0, None
            for position, part in enumerate(header):
                if part.value == "<":
                    depth += 1
                elif part.value == ">" and header[position - 1].value != "-":
                    depth -= 1
                elif depth == 0 and part.value == "for" and name:
                    yield "trait", name, function_names(rust, closes, begin)
                    break
                elif depth == 0 and part.value in ("(", ")", ",", "="):
                    break  # `impl Trait` in a signature, not an impl block.
                elif depth == 0 and part.value.isidentifier() and position:
                    name = part.value
        elif rust[index + 1].value == "{" and token.value.isidentifier():
            before = index
            while before > 1 and rust[before - 1].value == "::":
                before -= 2
            previous = rust[before - 1].value if before else ""
            if previous in ("struct", "enum", "union", "trait", "mod", "impl", "for", "let"):
                continue
            if previous == ">" and rust[before - 2].value == "-":
                continue
            yield "struct", token.value, {
                rust[field].value for field in top_level(rust, closes, index + 1)
                if rust[field + 1].value in (":", ",", "}")
                and rust[field - 1].value in ("{", ",", "]")
            }


def callbacks(root, packages):
    """Functions cas-cli's product code fills in for a lower crate: interface -> names."""
    application = next((path for path, (package, _) in packages.items() if package == "cas"), None)
    if application is None:
        return {}
    filled = []
    for _, rust in product_sources(application):
        text = [token.value for token in rust]
        aliases = {text[index + 1]: text[index - 1]
                   for index in range(1, len(text) - 1) if text[index] == "as"}
        declared = {(text[index], text[index + 1]) for index in range(len(text) - 1)
                    if text[index] in ("trait", "struct")}
        filled.extend((kind, aliases.get(name, name), functions)
                      for kind, name, functions in filled_interfaces(rust) if (kind, name) not in declared)
    lower = lower_interfaces(sorted(path for path in packages if path != application),
                             {name for _, name, _ in filled})
    found = {}
    for kind, name, functions in filled:
        for path, needed in lower.get((kind, name), []):
            if functions & needed and (kind == "struct" or functions <= needed):
                found.setdefault(f"{name} ({path.relative_to(root)})", set()).update(functions & needed)
                break
    return found


def callback_total(found):
    return sum(map(len, found.values()))


def committed_callbacks(root, limit):
    """The callbacks at the commit that set the limit, to name what changed since."""
    commit = subprocess.check_output(
        ["git", "log", "-1", "--format=%H", f"-S{CALLBACK_KEY} = {limit}", "--", POLICY_PATH],
        cwd=root, text=True,
    ).strip()
    if not commit:
        return {}
    with tempfile.TemporaryDirectory() as directory:
        base = Path(directory).resolve()
        with subprocess.Popen(["git", "archive", commit], cwd=root, stdout=subprocess.PIPE) as archive:
            with tarfile.open(fileobj=archive.stdout, mode="r|") as files:
                files.extractall(base, filter="data")
        return callbacks(base, workspace_packages(base))


def callback_violations(root, packages, policy):
    """The callback rule. It never stops the other rules from reporting.

    A release head cut before the limit existed, or a workspace without cas-cli, has nothing to check.
    """
    if "callbacks" not in policy or "cas" not in {package for package, _ in packages.values()}:
        return
    try:
        limit = policy["callbacks"][CALLBACK_KEY]
        found = callbacks(root, packages)
    except (OSError, ValueError, LookupError) as error:
        yield f"{POLICY_PATH}: [cas-cli-callbacks] could not count the functions: {error!r}"
        return
    total = callback_total(found)
    if total < limit:
        yield (
            f"{POLICY_PATH}: [cas-cli-callbacks] cas-cli now fills in {total} functions for the "
            f"lower crates, down from {limit}. Set {CALLBACK_KEY} = {total} in this delivery."
        )
    if total <= limit:
        return
    try:
        before = committed_callbacks(root, limit)
    except (OSError, ValueError, LookupError, subprocess.CalledProcessError, tarfile.TarError):
        before = {}
    gains = []
    for name, functions in sorted(found.items()):
        moved = [old for old in before if old not in found and old.split()[0] == name.split()[0]]
        source = name if name in before or len(moved) != 1 else moved[0]
        gained = functions - before.get(source, set())
        if gained:
            gains.append(f"{name} gained {', '.join(sorted(gained))}")
    grown = "; ".join(gains) if before else "No earlier count to compare; list them with --callbacks"
    yield (
        f"{POLICY_PATH}: [cas-cli-callbacks] cas-cli fills in {total} functions for the lower "
        f"crates, above the committed {limit}. {grown}. Move the code the callback reaches into "
        f"a lower crate and call it there. Do not raise {CALLBACK_KEY}."
    )


def constant_paths(source, name):
    """The strings holding a `/` in one constant's value, or [] without the constant."""
    rust = tokens(source)
    for index, token in enumerate(rust[:-1]):
        if not token.string and token.value == "const" and rust[index + 1].value == name:
            end = next(end for end in range(index, len(rust)) if rust[end].value == ";")
            return [part.value.strip('"') for part in rust[index:end] if part.string and "/" in part.value]
    return []


def lost_section_violations(root, policy):
    """Sections a bad merge or edit dropped, which would switch their rules off.

    A release head whose own checker predates a rule has no section for it.
    """
    checker = root / "scripts/check-crate-architecture.py"
    known = checker.read_text(encoding="utf-8") if checker.is_file() else ""
    for section, key in (("callbacks", CALLBACK_KEY), ("review-paths", "lists")):
        if f'"{section}"' in known and policy.get(section, {}).get(key) in (None, []):
            yield f"{POLICY_PATH}: [{section}] has no {key}, so its rule checks nothing. Restore the section."


def review_path_violations(root, policy):
    """Paths in the review-strictness lists that name nothing any more."""
    policy = policy.get("review-paths", {})
    for entry in policy.get("lists", []):
        listed, constant = root / entry["file"], entry["constant"]
        paths = constant_paths(listed.read_text(encoding="utf-8"), constant) if listed.is_file() else []
        if not paths:
            yield f"{entry['file']}: [review-paths] {constant} is missing. Update its entry in {POLICY_PATH}."
        for path in paths:
            if entry["match"] == "module":
                module = root / path.removesuffix("/").removesuffix(".rs")
                exists = module.is_dir() or module.with_name(f"{module.name}.rs").is_file()
            else:
                exists = any(root.glob(f"{path.removesuffix('/')}*"))
            if not exists and path not in policy["historical"]:
                yield (
                    f"{entry['file']}: [review-paths] {constant} names {path}, which does not exist. "
                    f"List its new path. If the old one must stay for older diffs, add it to "
                    f"[review-paths] historical in {POLICY_PATH}."
                )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1],
                        help="repository root (defaults to the checker's repository)")
    parser.add_argument("--callbacks", action="store_true",
                        help="list the functions cas-cli fills in for the lower crates, then exit")
    arguments = parser.parse_args()
    root = arguments.root.resolve()
    try:
        policy = read_toml(root / POLICY_PATH)
        packages = workspace_packages(root)
        if arguments.callbacks:
            found = callbacks(root, packages)
            for name, functions in sorted(found.items(), key=lambda item: (-len(item[1]), item[0])):
                print(f"{len(functions):4} {name}")
            print(f"{callback_total(found)} functions in {len(found)} interfaces")
            return 0
        paths = rust_paths(root)
        violations = [
            *flat_file_violations(root, set(policy["flat-file"]["stems"])),
            *dependency_violations(root, packages, policy["dependency-direction"]),
            *source_violations(root, paths, packages, policy["rust-source"]),
            *callback_violations(root, packages, policy),
            *lost_section_violations(root, policy),
            *review_path_violations(root, policy),
        ]
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"crate architecture: {error}", file=sys.stderr)
        return 1
    if violations:
        print("\n".join(violations), file=sys.stderr)
        return 1
    print(f"crate architecture: OK ({len(packages)} workspace packages, {len(paths)} Rust paths)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
