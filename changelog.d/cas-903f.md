### Fixed — Bug reports

- **A refusal an agent reports with its own notes on the same line now counts toward filing** — Was:
  `report_cas_bug` keyed a report on the whole first line of `actual`, so an
  agent that ran its own notes on after the verbatim refusal gave every
  report a new key; six reports of one close-gate timeout each counted as
  "report 1 of 5" and never reached the filing threshold. Now: a report keys
  on its gate codes and the refusal head, which ends at the first sentence
  end or gate tag such as `[G-61]` that leaves a distinctive refusal. A ledger
  row counts only when it has the same gate codes and starts with that
  refusal, so rows recorded before this fix still count, while a report that
  merely mentions the refusal after another one does not. Different
  refusals under one gate keep separate counts; the threshold and window
  are unchanged.
