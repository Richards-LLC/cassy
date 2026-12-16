### Fixed — Verification

- **Re-reviews keep the findings they answer and stop chasing unrelated callers** — Was:
  when a correction added a module or changed scope, the automatic re-review
  fell back to a full review without the previous verdict or its blocking
  findings, and a focused re-review listed every export of each touched file,
  so generic names matched hundreds of unrelated files. Now: a full re-review
  of a correction carries the previous verdict and blocking findings as
  context, with the reason for the full scope, while the current acceptance
  criteria and supervisor decisions stay authoritative. The focused re-review
  names only the exported declarations the repair actually changed, read from
  the parsed source so a multi-line signature or `where` clause keeps its body
  and declarations quoted in strings or comments are ignored, plus renamed,
  added and removed modules, so its caller hints point at affected code. The
  reviewer is told those hints are not the full set: it checks both sides of
  renamed and removed declarations, and the callers of changed declarations
  the hints omit (such as Rust type aliases and plain TypeScript constants),
  from the diff itself, and the search-complete flag covers only the named
  hints.
