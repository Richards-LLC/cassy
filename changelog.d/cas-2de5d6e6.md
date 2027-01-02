### Fixed — Cloud sync

- **A refused task upload recovers from the task as it is now** — Was: once
  Cloud refused an upload, pulls judged the task by its old queued text, so a
  task closed here after the refusal, or still active, stayed parked with
  `revision_reconciliation_required`. Now: a later pull reads the whole Cloud
  copy once, rebuilds the upload from the local task and sends it. A task that
  still cannot be settled is read again only after its local status changes.
- **`cas cloud queue --verbose` gives safe steps for a revision conflict** —
  Was: it said to retry first, which could resend old text. Now: it says to run
  `cas cloud pull --full`, inspect, and then `cas cloud sync`. Other failures
  keep the retry step.
