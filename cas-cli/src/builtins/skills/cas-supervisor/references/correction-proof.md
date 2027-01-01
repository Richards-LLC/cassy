# Proof after a correction

Use when a reviewed delivery changes before merge. Compare the old reviewed
tip with the new one, including build scripts, dependencies, generated inputs,
catalogs and runners, and classify the actual delta rather than the commit
title or file extension: a Markdown fixture or CLI help string can change the
product.

## Choose the affected proof

Keep source review, runtime proof, implementer bundle validation, independent
QA and CI as separate records.

| Delta | Repeat | Preserve when unaffected |
| --- | --- | --- |
| Product behavior, build/dependency or browser-test inputs | Review changed behavior; build a new candidate when its inputs changed; run affected checks and QA cells | Evidence for unrelated inputs; use the affected browser-test selection, not a new full matrix |
| CLI help text only | Inspect the exact rendered help from the revised candidate and any affected snapshots; build once if compiled help changed | Prior runtime/terminal cells outside help; a source comment that cannot affect output needs source review only |
| Tests only | Compile affected test targets, run the named regression and, where the project has CI, require code CI on the new tip | Original runtime captures as proof of their executed revision when product/build inputs are unchanged |
| Documentation/ledger only | Review the document and validate any supported bundle rebind | Original execution when the rebind validator accepts ancestry and unchanged protected inputs; a catalog or rendered fixture edit is not exempt |
| Pure rebase | Compare source patch-ids and inspect base changes for affected inputs/integration; require current CI where the project has it | Source review for an identical patch; runtime evidence only if relevant base/build inputs also stayed unchanged |

## Binding limits

- **If a gate rejects reuse:** name the gate, its missing proof and owner, and
  use its correction path.
