#!/usr/bin/env bash
# Reject final x86_64 release artifacts containing EVEX instructions.
#
# EVEX uses opcode-map prefix 0x62 and is the encoding used by AVX-512. CAS's
# distributed x86_64 baseline does not require AVX-512, so an EVEX instruction
# in executable code is a release-blocking portability defect.

set -euo pipefail

usage() {
  echo "Usage: scripts/check-portable-x86_64-isa.sh <x86_64-elf-or-archive>" >&2
}

if [[ "$#" -ne 1 ]]; then
  usage
  exit 2
fi

artifact="$1"
if [[ ! -f "$artifact" ]]; then
  echo "error: ISA audit input is not a file: $artifact" >&2
  exit 2
fi

for tool in file awk grep python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: required ISA audit tool is unavailable: $tool" >&2
    exit 2
  fi
done
# The audit parses GNU objdump's output. macOS's objdump is LLVM's, so find a
# GNU one (Homebrew binutils: gobjdump or opt/binutils) instead (cas-fed5).
# shellcheck source=scripts/release-portable.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/release-portable.sh"
if ! objdump="$(release_portable_gnu_objdump)"; then
  echo "error: required ISA audit tool is unavailable: GNU objdump (on macOS: brew install binutils)" >&2
  exit 2
fi

file_description="$(file -Lb -- "$artifact")"
member_formats="$("$objdump" -f -- "$artifact" 2>/dev/null | sed -n 's/^.*: *file format //p' | sort -u)" || member_formats=""
if [[ "$member_formats" != elf64-x86-64 ]]; then
  echo "error: ISA audit requires an x86_64 ELF object or archive; got: $file_description" >&2
  exit 2
fi

offenders="$(mktemp "${TMPDIR:-/tmp}/check-portable-x86_64-isa.XXXXXX")"
trap 'rm -f "$offenders"' EXIT

# One objdump pass over the 140 MB release .text takes half a minute, so
# disassemble address ranges in parallel. A range can begin inside an
# instruction, so each one also decodes the first page of the next: from the
# first instruction address both print there, their decodes are identical, and
# the seam is cut at that address. The result is the serial pass's findings
# exactly. Input that cannot be cut this way (an archive or relocatable object,
# whose sections share addresses, or a seam that never agrees) gets one pass.
if ! LC_ALL=C python3 - "$objdump" "$artifact" >"$offenders" <<'PY_AUDIT'
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

objdump, artifact = sys.argv[1:]
PAGE = 4096
MIN_RANGE = 1 << 20
MAX_JOBS = 16  # each objdump holds the whole section in memory

# GNU objdump prints one instruction as ADDRESS: BYTE... MNEMONIC. Walk only
# leading instruction bytes and allow legacy prefixes before 0x62; never scan
# immediates or data bytes, which would create false positives.
EVEX = (
    "^[[:space:]]*[[:xdigit:]]+:[[:space:]]*"
    "((f0|f2|f3|2e|36|3e|26|64|65|66|67|4[0-9a-f])[[:space:]]+)*62[[:space:]]"
)
EVEX_LINE = re.compile(EVEX.replace("[[:space:]]", r"\s").replace("[[:xdigit:]]", "[0-9a-f]"))
HEX_BYTE = re.compile("[0-9a-f]{2}")


def is_evex(line):
    # A real decoded instruction has a mnemonic after its bytes. Ignore
    # objdump continuation/data rows that contain bytes only.
    return EVEX_LINE.match(line) and not all(
        HEX_BYTE.fullmatch(field) for field in line.split(":", 1)[1].split()
    )


def disassemble(start=None, stop=None, seams=()):
    """Return [(address, line)] for EVEX candidates and every seam-page row."""
    command = [objdump, "-d", "--insn-width=15"]
    if start is not None:
        command += [f"--start-address={start:#x}", f"--stop-address={stop:#x}"]
    grep = ["grep", "-E", "-e", EVEX]
    for seam in seams:
        grep += ["-e", f"^ *{seam // PAGE:x}[0-9a-f]{{3}}:"]
    with subprocess.Popen(command + ["--", artifact], stdout=subprocess.PIPE) as dump:
        rows = subprocess.run(grep, stdin=dump.stdout, stdout=subprocess.PIPE)
        dump.stdout.close()
    if dump.returncode != 0 or rows.returncode not in (0, 1):
        sys.exit("error: disassembly pipeline failed")
    lines = rows.stdout.decode("utf-8", "replace").splitlines()
    return [(int(line.split(":", 1)[0], 16), line) for line in lines]


def ranges():
    """Split the code sections' address span, or return [] for one pass."""
    headers = subprocess.run(
        [objdump, "-hw", "--", artifact], stdout=subprocess.PIPE, check=True
    ).stdout.decode("utf-8", "replace")
    row = re.compile(r"\s*\d+ .*?\s([0-9a-f]+)  ([0-9a-f]+)  [0-9a-f]+  [0-9a-f]+  2\*\*.*\bCODE\b")
    code = []
    for match in filter(None, map(row.match, headers.splitlines())):
        size, address = (int(value, 16) for value in match.groups())
        if size:
            code.append((address, address + size))
    code.sort()
    if not code or any(a[1] > b[0] for a, b in zip(code, code[1:])):
        return []
    low, high = code[0][0], code[-1][1]
    jobs = min(os.cpu_count() or 1, MAX_JOBS, (high - low) // MIN_RANGE)
    if jobs < 2:
        return []
    cuts = [(low + (high - low) * i // jobs) // PAGE * PAGE for i in range(1, jobs)]
    return list(zip([low] + cuts, cuts + [high]))


def audit_parallel(parts):
    last = len(parts) - 1

    def run(i):
        start, stop = parts[i]
        if i == last:
            return disassemble(start, stop, [start])
        return disassemble(start, stop + PAGE, [start, stop] if i else [stop])

    with ThreadPoolExecutor(len(parts)) as pool:
        rows = list(pool.map(run, range(len(parts))))
    seams = [parts[0][0]]
    for i in range(1, len(parts)):
        cut = parts[i][0]
        # The earlier range's last bytes may decode as a truncated instruction.
        before = {a for a, _ in rows[i - 1] if cut <= a < cut + PAGE - 64}
        agreed = [a for a, _ in rows[i] if a in before]
        if not agreed:
            return None
        seams.append(min(agreed))
    seams.append(parts[-1][1])
    return [row for i, part in enumerate(rows) for row in part if seams[i] <= row[0] < seams[i + 1]]


parts = ranges()
found = audit_parallel(parts) if parts else None
if found is None:
    found = disassemble()
for _, line in found:
    if is_evex(line):
        print(line)
PY_AUDIT
then
  echo "error: objdump could not disassemble ISA audit input: $artifact" >&2
  exit 2
fi

if [[ -s "$offenders" ]]; then
  echo "error: x86_64 release artifact contains forbidden EVEX/AVX-512 instruction encoding: $artifact" >&2
  echo "The portable x86_64 release baseline must run without AVX-512. First findings:" >&2
  head -n 10 "$offenders" >&2
  exit 1
fi

checksum="$(release_portable_sha256sum -- "$artifact" | awk '{print $1}')"
echo "portable x86_64 ISA audit passed: evex_avx512=absent sha256=$checksum artifact=$artifact"
