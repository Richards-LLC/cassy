#!/usr/bin/env python3
"""No-build lint: agent-facing docs never name retired features.

Retired and gone from the code: the release train and its freeze, auto-cut,
ejection and merge-sweep machinery (git efecfc699d, 6253627f64, 9fa37c766a), and
every gate code in crates/cas-factory-ops/src/gates/retirements.json `baseline_codes` that no
`gate[CODE stage]:` declaration still declares. A doc that names one of them
describes behaviour the code no longer has.

Scope is SCOPE below; a doc added to it must already be clean. There is no
per-line escape: delete the sentence, or name the live thing.

Exit 0 when clean, 1 with offenders (each with a FIX: line), 2 on bad input.
"""

from __future__ import annotations

import json
from pathlib import Path
import re
import subprocess
import sys

SCOPE = (
    "AGENTS.md", "CLAUDE.md", "README.md", "CONTRIBUTING.md",
    "cas-cli/docs/*.md", "docs/PRODUCT_OVERVIEW.md", "docs/product-overview.d/*.md",
    "docs/branch-protection/*.md",
)
RETIREMENTS = "crates/cas-factory-ops/src/gates/retirements.json"
LIVE_CODES_COMMAND = ("python3", "scripts/check-test-shape.py", "--print-gate-codes")
TERMS = {
    "train": r"(?<![A-Za-z])[Tt]rains?(?![A-Za-z])",
    "auto-cut": r"(?i)auto[-_ ]?cut",
    "freeze": r"(?i)release[- ]freeze|freeze[- ]lift|train_freeze|frozen[- ]train|exact-tip freeze",
    "ejection": r"(?i)ejection (?:diagnosis|ledger|re-?enqueue)|integration-recover|merge_queue_recovery",
    "sweep": r"(?i)merge[_-]sweeps?|epic[_ ]gate|sweep_tasks|release_gate_home_dir|rolling integration",
}
LIVE_TOKENS = re.compile(r"release-train-announce|train-merge")
GATE_CODE = re.compile(r"(?<![A-Za-z0-9_-])([GHWNC]-\d{2,3})(?![A-Za-z0-9_-])")


def lint(text: str, retired: frozenset[str] = frozenset()) -> list[tuple[int, str, str]]:
    """(line, term, excerpt) for every retired term or retired gate code in `text`."""
    found = []
    for number, line in enumerate(text.split("\n"), 1):
        scrubbed = LIVE_TOKENS.sub("", line)
        hits = [name for name, pattern in TERMS.items() if re.search(pattern, scrubbed)]
        hits += [code for code in GATE_CODE.findall(line) if code in retired]
        found += [(number, hit, line.strip()[:120]) for hit in hits]
    return found


def retired_gate_codes(root: Path) -> frozenset[str]:
    """Baseline codes no declaration still declares; empty when the inputs are absent."""
    path = root / RETIREMENTS
    if not path.is_file() or not (root / LIVE_CODES_COMMAND[1]).is_file():
        return frozenset()
    live = subprocess.run(LIVE_CODES_COMMAND, cwd=root, capture_output=True, text=True, check=True).stdout.split()
    return frozenset(json.loads(path.read_text())["baseline_codes"]) - frozenset(live)


def scope_files(root: Path) -> list[Path]:
    return sorted({path for pattern in SCOPE for path in root.glob(pattern) if path.is_file()})


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    try:
        retired = retired_gate_codes(root)
        offenders = [(path.relative_to(root).as_posix(), *hit)
                     for path in scope_files(root) for hit in lint(path.read_text(), retired)]
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        print(f"removed-terms: cannot lint: {error}")
        return 2
    for origin, line, term, excerpt in offenders:
        print(f"{origin}:{line}: retired {term} — `{excerpt}`")
        print(f"FIX: {origin}:{line}: delete the sentence; the code no longer has `{term}`")
    if not offenders:
        print("removed-terms: no agent-facing doc names a retired feature")
    return 1 if offenders else 0


if __name__ == "__main__":
    sys.exit(main())
