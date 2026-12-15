#!/usr/bin/env python3
"""Check Cargo workspace boundaries and Rust source budgets without invoking Cargo."""

import argparse
from dataclasses import dataclass
import glob
import os
from pathlib import Path
import subprocess
import sys
import tomllib

from rust_test_source import tokens


POLICY_PATH = Path("scripts/crate-architecture-policy.toml")
FLAT_ROOT = Path("cas-cli/src")
DEPENDENCY_TABLES = (
    "dependencies", "build-dependencies", "dev-dependencies",
    "build_dependencies", "dev_dependencies",
)
VERSION_KEY = "CARGO_PKG_VERSION"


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
        if VERSION_KEY.encode() not in contents:
            continue
        package = next((members[parent] for parent in path.parents if parent in members), None)
        if package in policy["version-packages"]:
            continue
        approved = policy["legacy-version-sites"].get(path.as_posix(), {})
        for index, line in enumerate(version_invocation_lines(contents.decode("utf-8")), start=1):
            if index > approved.get("max_occurrences", 0):
                yield (
                    f"{path}:{line}: [package-version] env!(\"{VERSION_KEY}\") reads the "
                    "local package version. Use cas_types::CAS_VERSION for the application version."
                )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1],
                        help="repository root (defaults to the checker's repository)")
    root = parser.parse_args().root.resolve()
    try:
        policy = read_toml(root / POLICY_PATH)
        packages = workspace_packages(root)
        paths = rust_paths(root)
        violations = [
            *flat_file_violations(root, set(policy["flat-file"]["stems"])),
            *dependency_violations(root, packages, policy["dependency-direction"]),
            *source_violations(root, paths, packages, policy["rust-source"]),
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
