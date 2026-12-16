### Fixed — Verification

- **Re-reviews keep the findings they answer and stop chasing unrelated callers** — Was:
  when a correction added a module or changed scope, the automatic re-review
  fell back to a full review without the previous verdict or its blocking
  findings, and a focused re-review listed every export of each touched file,
  so generic names matched hundreds of unrelated files. Now: a full re-review
  of a correction carries the previous verdict and blocking findings as
  context, with the reason for the full scope, while the current acceptance
  criteria and supervisor decisions stay authoritative. The focused re-review
  names only the declarations the repair actually changed, plus renamed,
  added and removed modules, so its caller hints point at affected code.
