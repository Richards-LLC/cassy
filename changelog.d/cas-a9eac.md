### Changed — Task start and park

- **Task start fits one response** — Was: close checks plus the test principle often overflowed the start response, so the worker got only "Start advisories exceed the response budget" and had to read the saved notes. Now: the start response keeps every check that can refuse a park and cuts the lowest-value lines first (test principle, Proof, Dead code, Close reason, then each remaining close check from the last up), names what it cut, and leaves the full list in the saved start context. Only when the warnings ahead of the close checks (blockers, unanchored task, worktree) overflow on their own does it still defer to the saved notes.

### Removed — Task start and park

- **Acceptance-criteria checklist advisory** — Was: every park without an `AC-CHECKLIST.md` returned a warning, and the start context asked for the file. Now: neither exists; check the criteria against the code and name any narrowing in the close note.
- **Missing-risk advisory** — Was: every task created without a `risk` carried a note saying risk was optional. Now: no note; `risk` and `proof_targets` stay optional declarations. `supervisor_override` on create no longer demands a reason for the risk check it no longer makes (it still waives the demo-statement rule).
- **Call-shape lint no longer demands `risk`** — Was: `scripts/check-call-shapes.py` flagged any documented `task action=create` without `risk`. Now: `risk` is optional there too.
