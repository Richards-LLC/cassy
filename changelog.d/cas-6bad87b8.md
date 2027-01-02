### Fixed — Review and verification

- **Evidence-bound second-rejection rulings and pre-redaction repeat detection** —
  Was: redacted repeat blockers could collide across distinct routes or tokens,
  and second-rejection rulings could clear without citing exact delivered
  evidence or fail on supervisor-owned epics. Now: repeat-blocker fingerprints
  compute before redaction, second-rejection rulings require evidence bound to
  the rejected delivery, and supervisor-owned epics cite their bound dispatch
  head cleanly.
