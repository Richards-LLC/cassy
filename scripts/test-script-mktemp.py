#!/usr/bin/env python3
"""Require portable mktemp templates and standalone scripts."""

from pathlib import Path
import re
import subprocess
import sys

SOURCE_SUFFIXES = {"", ".sh", ".bash", ".zsh", ".ksh", ".bats", ".py", ".js", ".mjs", ".yaml", ".yml"}
REMOVED_HELPER = re.compile(r"\b(?:cas-mktemp[.]sh|cas[_]mktemp)\b")
CALL_OR_LITERAL = re.compile(
    r"""(?P<call>(?:^|\x60|[;&|(]|\{(?=[ \t])|\b(?:if|elif|then|else|do)\b)[ \t]*"""
    r"""(?:(?:!|command|exec|env|[A-Za-z_]\w*=[^ \t]+)[ \t]+)*"""
    r"""["']?(?:[\w./-]*/)?mktemp["']?(?=$|[ \t)\x60;|&<>]))"""
    r"""|'(?:(?!\$\(|\x60)[^'])*'"""
    r'|"(?:\\.|(?!\$\(|\x60)[^"\\])*"'
)
TEMPLATE = re.compile(r'[ \t]+(?:-d[ \t]+)?"([^"]+)"(?=[ \t]*(?:$|[)\x60;|&#]|[0-9]*[<>]))')
TMPDIR_TEMPLATE = re.compile(r"\$\{TMPDIR:-/tmp\}/[\w.-]*X{6,}")
FIXED_LOCATION_TEMPLATES = {
    "scripts/check-operator-launch.sh": {"$scratch/job.XXXXXX"},
    "scripts/codemap-latency-receipt.sh": {"${TMPDIR:-/tmp}/codemap-latency.${temp_suffix}"},
    "scripts/fast-rows-pre-push.sh": {"$receipts/$local_sha.logs.XXXXXX"},
    "scripts/hub-pin.sh": {"$lib_dir/.stage.XXXXXX"},
    "scripts/install-cassy-actions-nextest.sh": {"${RUNNER_TEMP:?}/nextest.XXXXXX"},
    "scripts/release-gate.sh": {
        "$parent/.cas-release-gate-write.XXXXXX", "${archive_base}.XXXXXX", "${deep_base}.snap.XXXXXX",
    },
    "scripts/release-latency-receipt.sh": {
        "$run_dir/.main.landed.epoch.XXXXXX", "$run_dir/.gate.green.epoch.XXXXXX",
        "$run_dir/.release-latency.receipt.XXXXXX",
    },
    "scripts/release.sh": {"$parent/XXXXXX"},
    "scripts/test-release-scratch.py": {"$CAS_RELEASE_GATE_HOME_DIR.XXXXXX"},
    "scripts/violet-credentials.sh": {"${CREDENTIALS_FILE}.XXXXXX"},
}


def valid_template(path: Path, line: str, offset: int) -> bool:
    argument = TEMPLATE.match(line, offset)
    if argument is None:
        return False
    template = argument[1]
    return bool(
        TMPDIR_TEMPLATE.fullmatch(template)
        or template in FIXED_LOCATION_TEMPLATES.get(path.as_posix(), ())
    )


def main() -> int:
    tracked = subprocess.check_output(["git", "ls-files", "-z", "--", "scripts/"])
    failed = False
    for entry in tracked.split(b"\0"):
        if not entry:
            continue
        path = Path(entry.decode())
        if path.suffix not in SOURCE_SUFFIXES or not path.is_file():
            continue
        if REMOVED_HELPER.fullmatch(path.name):
            print(f"{path}: remove the temporary-file helper", file=sys.stderr)
            failed = True
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if line.lstrip().startswith("#"):
                continue
            if REMOVED_HELPER.search(line):
                print(f"{path}:{number}: remove the temporary-file helper reference", file=sys.stderr)
                failed = True
            if any(
                match.lastgroup == "call" and not valid_template(path, line, match.end())
                for match in CALL_OR_LITERAL.finditer(line)
            ):
                print(f"{path}:{number}: mktemp requires a quoted ${{TMPDIR:-/tmp}} template",
                      file=sys.stderr)
                failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
