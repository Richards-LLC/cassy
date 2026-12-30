#!/usr/bin/env bash
# Deterministic self-test for scripts/check-portable-x86_64-isa.sh.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
guard="$script_dir/check-portable-x86_64-isa.sh"
dependency_guard="$script_dir/check-portable-x86_64-dependencies.sh"
blake3_build_guard="$script_dir/check-blake3-no-avx512-build.sh"
# The fixtures are x86_64 Linux ELF objects. On a macOS or arm64 release
# host, `cc` builds for the host instead; use CC, the native cc on x86_64
# Linux, or zig's x86_64-linux-gnu target (cas-fed5).
# shellcheck source=scripts/release-portable.sh
source "$script_dir/release-portable.sh"
if ! release_portable_x86_64_linux_cc; then
  echo "error: no compiler for x86_64 Linux ELF fixtures: set CC, or install zig (ZIG or zig on PATH)" >&2
  exit 2
fi
compiler=("${RELEASE_PORTABLE_X86_64_CC[@]}")
tmpdir="$(mktemp -d "${TMPDIR:-/tmp}/test-check-portable-x86_64-isa.XXXXXX")"
trap 'rm -rf "$tmpdir"' EXIT

if [[ "$#" -gt 1 ]]; then
  echo "Usage: scripts/test-check-portable-x86_64-isa.sh [final-packaged-cas]" >&2
  exit 2
fi

cat >"$tmpdir/baseline.S" <<'EOF'
.text
.globl main
.type main, @function
main:
  xor %eax, %eax
  ret
EOF

cat >"$tmpdir/seeded-avx512.S" <<'EOF'
.text
.globl main
.type main, @function
main:
  # EVEX-encoded vcvttsd2usi %xmm0,%rcx, matching the incident instruction.
  .byte 0x62, 0xf1, 0xff, 0x08, 0x78, 0xc8
  xor %eax, %eax
  ret
EOF

"${compiler[@]}" "$tmpdir/baseline.S" -o "$tmpdir/baseline"
"${compiler[@]}" "$tmpdir/seeded-avx512.S" -o "$tmpdir/seeded-avx512"

baseline_output="$($guard "$tmpdir/baseline")"
grep -qF 'evex_avx512=absent' <<<"$baseline_output"
echo 'ok   baseline x86_64 artifact accepted'

set +e
seeded_output="$($guard "$tmpdir/seeded-avx512" 2>&1)"
seeded_status=$?
set -e
if [[ "$seeded_status" -ne 1 ]]; then
  echo "FAIL seeded AVX-512 artifact: expected exit 1, got $seeded_status" >&2
  echo "$seeded_output" >&2
  exit 1
fi
grep -qi 'vcvttsd2usi' <<<"$seeded_output"
echo 'ok   seeded AVX-512 artifact rejected'

# 0x62 as an immediate or displacement is data, so it must pass. Several MiB of
# it makes the audit split the file at addresses inside those immediates.
cat >"$tmpdir/data-62.S" <<'EOF'
.text
.globl main
.type main, @function
main:
  mov $0x62, %al
  mov 0x62(%rax), %ecx
  mov 0x62626262(%rax), %rcx
  .rept 300000
  movabs $0x6262626262626262, %rax
  xor %eax, %eax
  nop
  .endr
#ifdef PREFIXED_EVEX
  .byte 0x66, 0x48, 0x62, 0xf1, 0xff, 0x08, 0x78, 0xc8
#endif
  ret
EOF
"${compiler[@]}" "$tmpdir/data-62.S" -o "$tmpdir/data-62"
"${compiler[@]}" -DPREFIXED_EVEX "$tmpdir/data-62.S" -o "$tmpdir/prefixed-evex"

data_output="$($guard "$tmpdir/data-62")"
grep -qF 'evex_avx512=absent' <<<"$data_output"
echo 'ok   0x62 immediates and displacements accepted'

set +e
prefixed_output="$($guard "$tmpdir/prefixed-evex" 2>&1)"
prefixed_status=$?
set -e
if [[ "$prefixed_status" -ne 1 ]] || ! grep -q '66 48 62' <<<"$prefixed_output"; then
  echo "FAIL prefixed EVEX instruction: expected exit 1 naming it, got $prefixed_status" >&2
  echo "$prefixed_output" >&2
  exit 1
fi
echo 'ok   prefixed EVEX instruction rejected'

set +e
wrong_arch_output="$($guard "$tmpdir/baseline.S" 2>&1)"
wrong_arch_status=$?
set -e
if [[ "$wrong_arch_status" -ne 2 ]]; then
  echo "FAIL non-ELF input: expected exit 2, got $wrong_arch_status" >&2
  echo "$wrong_arch_output" >&2
  exit 1
fi
# objdump reports a Windows PE32+ executable as i386:x86-64 too.
python3 - "$tmpdir/pe.exe" <<'PY_PE'
import struct
import sys

dos = b"MZ" + bytes(58) + struct.pack("<I", 64)
coff = b"PE\0\0" + struct.pack("<HHIIIHH", 0x8664, 1, 0, 0, 0, 240, 0x22)
optional = struct.pack("<HBBIIIII", 0x20B, 0, 0, 512, 0, 0, 0x1000, 0x1000)
optional += struct.pack("<QIIHHHHHHIIIIHH", 0x140000000, 0x1000, 512, 6, 0, 0, 0, 6, 0, 0, 0x2000, 512, 0, 3, 0)
optional += struct.pack("<QQQQII", 0x100000, 0x1000, 0x100000, 0x1000, 0, 16) + bytes(128)
text = struct.pack("<8sIIIIIIHHI", b".text", 1, 0x1000, 512, 512, 0, 0, 0, 0, 0x60000020)
with open(sys.argv[1], "wb") as pe:
    pe.write((dos + coff + optional + text).ljust(512, b"\0") + b"\xc3".ljust(512, b"\0"))
PY_PE
set +e
pe_output="$($guard "$tmpdir/pe.exe" 2>&1)"
pe_status=$?
set -e
if [[ "$pe_status" -ne 2 ]]; then
  echo "FAIL PE32+ input: expected exit 2, got $pe_status" >&2
  echo "$pe_output" >&2
  exit 1
fi
"${compiler[@]}" -c "$tmpdir/baseline.S" -o "$tmpdir/baseline.o"
python3 - "$tmpdir" <<'PY_ARCHIVES'
import pathlib
import struct
import sys

tmpdir = pathlib.Path(sys.argv[1])
x86_64 = (tmpdir / "baseline.o").read_bytes()
i386 = b"\x7fELF\x01\x01\x01" + bytes(9)
i386 += struct.pack("<HHIIIIIHHHHHH", 2, 3, 1, 0, 0, 0, 0, 52, 0, 0, 40, 0, 0)
for name, members in {"x86_64.a": [x86_64, x86_64], "mixed.a": [x86_64, i386]}.items():
    archive = b"!<arch>\n"
    for i, data in enumerate(members):
        archive += f"{f'm{i}.o/':<16}{0:<12}{0:<6}{0:<6}{644:<8}{len(data):<10}`\n".encode()
        archive += data + b"\n" * (len(data) % 2)
    (tmpdir / name).write_bytes(archive)
PY_ARCHIVES
"$guard" "$tmpdir/x86_64.a" >/dev/null
set +e
mixed_output="$($guard "$tmpdir/mixed.a" 2>&1)"
mixed_status=$?
set -e
if [[ "$mixed_status" -ne 2 ]]; then
  echo "FAIL archive with an i386 member: expected exit 2, got $mixed_status" >&2
  echo "$mixed_output" >&2
  exit 1
fi
echo 'ok   missing or wrong artifact fails closed'

cat >"$tmpdir/ring-tree.txt" <<'EOF'
cas v2.55.1
├── rustls feature "ring"
├── blake3 feature "no_avx512"
└── blake3 v1.8.6 (/repo/vendor/blake3-1.8.6)
EOF

dependency_output="$($dependency_guard --tree-file "$tmpdir/ring-tree.txt")"
grep -qF 'rustls_provider=ring aws_lc=absent blake3_patch=1.8.6 blake3_avx512=disabled' <<<"$dependency_output"
echo 'ok   ring-only release dependency graph accepted'

cat >"$tmpdir/aws-lc-tree.txt" <<'EOF'
cas v2.55.1
├── rustls feature "ring"
├── blake3 feature "no_avx512"
├── blake3 v1.8.6 (/repo/vendor/blake3-1.8.6)
└── aws-lc-sys v0.39.1
EOF

set +e
aws_lc_output="$($dependency_guard --tree-file "$tmpdir/aws-lc-tree.txt" 2>&1)"
aws_lc_status=$?
set -e
if [[ "$aws_lc_status" -ne 1 ]]; then
  echo "FAIL AWS-LC dependency graph: expected exit 1, got $aws_lc_status" >&2
  echo "$aws_lc_output" >&2
  exit 1
fi
echo 'ok   seeded AWS-LC release dependency graph rejected'

cat >"$tmpdir/blake3-avx512-tree.txt" <<'EOF'
cas v2.55.1
├── rustls feature "ring"
└── blake3 v1.8.6 (/repo/vendor/blake3-1.8.6)
EOF

set +e
blake3_output="$($dependency_guard --tree-file "$tmpdir/blake3-avx512-tree.txt" 2>&1)"
blake3_status=$?
set -e
if [[ "$blake3_status" -ne 1 ]]; then
  echo "FAIL BLAKE3 AVX-512 dependency graph: expected exit 1, got $blake3_status" >&2
  echo "$blake3_output" >&2
  exit 1
fi
echo 'ok   seeded BLAKE3 AVX-512 release feature graph rejected'

live_dependency_output="$($dependency_guard)"
grep -qF 'rustls_provider=ring aws_lc=absent blake3_patch=1.8.6 blake3_avx512=disabled' <<<"$live_dependency_output"
echo 'ok   locked Linux release dependency graph is ring-only and disables BLAKE3 AVX-512'

mkdir -p "$tmpdir/blake3-good/blake3-good/out"
printf '%s\n' \
  'cargo::rerun-if-env-changed=CARGO_FEATURE_NO_AVX512' \
  'cargo::rustc-cfg=blake3_sse2_ffi' \
  'cargo::rustc-cfg=blake3_sse41_ffi' \
  'cargo::rustc-cfg=blake3_avx2_ffi' \
  >"$tmpdir/blake3-good/blake3-good/output"
blake3_build_output="$($blake3_build_guard "$tmpdir/blake3-good")"
grep -qF 'avx512_inputs=absent' <<<"$blake3_build_output"
echo 'ok   BLAKE3 build without AVX-512 inputs accepted'

mkdir -p "$tmpdir/blake3-bad/blake3-bad/out"
printf '%s\n' \
  'cargo::rerun-if-env-changed=CARGO_FEATURE_NO_AVX512' \
  'cargo::rustc-cfg=blake3_avx512_ffi' \
  'cargo::rustc-link-lib=static=blake3_avx512_assembly' \
  >"$tmpdir/blake3-bad/blake3-bad/output"
touch "$tmpdir/blake3-bad/blake3-bad/out/libblake3_avx512_assembly.a"
set +e
blake3_bad_output="$($blake3_build_guard "$tmpdir/blake3-bad" 2>&1)"
blake3_bad_status=$?
set -e
if [[ "$blake3_bad_status" -ne 1 ]]; then
  echo "FAIL BLAKE3 AVX-512 build inputs: expected exit 1, got $blake3_bad_status" >&2
  echo "$blake3_bad_output" >&2
  exit 1
fi
echo 'ok   seeded BLAKE3 AVX-512 build inputs rejected'

if [[ "$#" -eq 1 ]]; then
  final_output="$($guard "$1")"
  grep -qF 'evex_avx512=absent' <<<"$final_output"
  echo "ok   exact final packaged executable accepted: $1"
fi

echo 'PASS: portable x86_64 ISA audit behavior verified.'
