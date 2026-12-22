#!/usr/bin/env python3
"""No-build lint: only cas_core::agent_role reads CAS_AGENT_ROLE (cas-c193).

A direct read decides for itself what a blank, misspelled or oddly cased role
means, and the readers then disagree. Runtime Rust calls harness_policy instead.

It sees the name as a call's only argument (`remove` calls excepted) and as a
string constant. It can't see a name built at run time or a comparison with the
key of a launch environment: cas_pty's launch_role is that reader.

Exit 0 when clean, 1 with offenders (each with a FIX: line).
"""

from __future__ import annotations

import importlib.util
from pathlib import Path
import re
import sys

SPEC = importlib.util.spec_from_file_location("call_shapes", Path(__file__).with_name("check-call-shapes.py"))
CALL_SHAPES = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CALL_SHAPES)

READER = "crates/cas-core/src/agent_role.rs"
NAME = r'"CAS_AGENT_ROLE"'
READ = re.compile(rf"\b(?!\w*remove\()\w+!?\(\s*{NAME}\s*,?\s*\)|\b(?:const|static)\s+\w+\s*:\s*&[^=\[]*=\s*{NAME}")


def lint(text: str) -> list[int]:
    """The line of every direct read in runtime text."""
    return [text.count("\n", 0, match.start()) + 1 for match in READ.finditer(text)]


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
    offenders = 0
    for origin, text in CALL_SHAPES.sources(root):
        if not origin.endswith(".rs") or origin == READER:
            continue
        for number in lint(text):
            offenders += 1
            print(f"{origin}:{number}: direct read of CAS_AGENT_ROLE")
            print(f"FIX: {origin}:{number}: call harness_policy::is_worker_from_env, is_supervisor_from_env, "
                  "role_from_env or role_name_from_env (inside cas-core: crate::agent_role)")
    if not offenders:
        print("agent-role-reads: every CAS_AGENT_ROLE read goes through harness_policy")
    return 1 if offenders else 0


if __name__ == "__main__":
    sys.exit(main())
