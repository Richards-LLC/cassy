### Fixed — Bug reports

- **A refusal an agent reports with its own notes on the same line now counts toward filing** — Was:
  `report_cas_bug` keyed a report on the whole first line of `actual`, so an
  agent that ran its own narrative on after the verbatim refusal gave every
  report a new key; six reports of one close-gate timeout each counted as
  "report 1 of 5" and never reached the filing threshold. Now: a report keys
  on the line's leading sentences, only as many as make a distinctive
  refusal, and a ledger row counts when it carries the same gate codes and
  contains that refusal, so rows recorded before this fix still count.
  Different refusals under one gate keep separate counts; the threshold and
  window are unchanged.
