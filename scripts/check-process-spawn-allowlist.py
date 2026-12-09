#!/usr/bin/env python3
"""Keep the staged native-process exceptions exact and shrink-only."""
import argparse
from pathlib import Path
import re
import subprocess
import tomllib

ALLOWLIST = "docs/qa/process-spawn-allowlist.toml"


def sites(text):
    entries = tomllib.loads(text).get("site", [])
    result = {entry["path"]: entry for entry in entries}
    if len(result) != len(entries):
        raise ValueError("duplicate process spawn exception path")
    return result


def constructors(source, function):
    signature = re.search(
        rf"(?m)^([ \t]*)(?:pub(?:\([^\n]*\))?\s+)?(?:async\s+)?fn {re.escape(function)}\b[^{{]*\{{",
        source,
    )
    if signature is None:
        raise ValueError(f"missing exception function {function}; remove its allowlist entry")
    body = source[signature.end():]
    end = re.search(rf"(?m)^{signature.group(1)}\}}", body)
    if end is None:
        raise ValueError(f"cannot locate end of exception function {function}")
    return len(re.findall(r"\bCommand::new\s*\(", body[:end.start()]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="")
    args = parser.parse_args()
    current = sites(Path(ALLOWLIST).read_text())
    if args.base:
        subprocess.run(["git", "rev-parse", "--verify", f"{args.base}^{{commit}}"], check=True, capture_output=True)
        # The initial migration creates the baseline; subsequent changes can
        # only remove functions/paths or reduce the number of constructors.
        exists = subprocess.run(
            ["git", "cat-file", "-e", f"{args.base}:{ALLOWLIST}"],
            capture_output=True,
        )
        if exists.returncode == 0:
            previous = sites(subprocess.check_output(
                ["git", "show", f"{args.base}:{ALLOWLIST}"], text=True,
            ))
            for path, entry in current.items():
                old = previous.get(path)
                if old is None or entry["remaining"] > old["remaining"] or not set(entry["functions"]).issubset(old["functions"]):
                    raise ValueError(f"process spawn exceptions must only shrink: {path}")
    total = 0
    for path, entry in current.items():
        count = sum(constructors(Path(path).read_text(), function) for function in entry["functions"])
        if count != entry["remaining"] or count <= 0:
            raise ValueError(f"{path}: {count} native constructors; update remaining={entry['remaining']} downward or migrate the new call")
        total += count
    print(f"Process spawn migration debt: {total} constructors in {len(current)} files; no growth allowed.")


if __name__ == "__main__":
    main()
