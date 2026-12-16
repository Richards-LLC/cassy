### Fixed — Verification

- **An epic review stopped at missing QA evidence stays incomplete** — Was: when
  an epic verifier stopped before reviewing the implementation because the
  epic's QA batch receipt was missing, named another build or left out a child
  demo, its rejection could carry only theoretical findings, so the finding
  impact policy saved it as approved and queued close recovery. Replaying that
  rejection after a receipt arrived or a ledger was restored, or relying on
  another task's ledger, still approved it, and the held dispatch could never
  start a fresh review. Now: such a rejection is saved as an incomplete review
  unless one QA batch receipt at the reviewed head covers every child demo and
  attests the epic's own published `LEDGER.md`, unchanged and unrewritten since
  before the review started, with the receipt on this machine by then (a
  peer's receipt counts from when it arrived). The held review ends its
  dispatch: no approval or close follow-up is sent, a replay on that dispatch
  is refused, and the reply names the owed receipt and the close retry that
  mints a fresh dispatch at the same head for a fresh review. A peer receipt
  whose ledger has not reached this machine is reported as needing a sync,
  while a revoked, changed or invalid local copy no longer counts as a peer's
  recorded evidence. Completed reviews keep the ordinary finding impact policy.
