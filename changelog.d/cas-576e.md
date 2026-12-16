### Fixed — Verification

- **An epic review stopped at missing QA evidence stays incomplete** — Was: when
  an epic verifier stopped before reviewing the implementation because the
  epic's QA batch receipt was missing, named another build or left out a child
  demo, its rejection could carry only theoretical findings, so the finding
  impact policy saved it as approved and queued close recovery. Replaying that
  rejection after a receipt arrived or a ledger was restored, clearing the child
  demos, or relying on another task's ledger still approved it, and the held
  dispatch could never start a fresh review. Now: when a close starts an epic
  review, Cassy records which QA batch receipt at the reviewed head covers every
  child demo and attests the epic's own published `LEDGER.md`, or that none
  does, and that record stands for the attempt even if child demos change
  later. A rejection with only theoretical findings is saved as an incomplete
  review unless that same receipt still covers the epic at the verdict and the
  verifier did not report stopping with `QA evidence required:`. The stop is
  read from the verifier's original words, so redacting the summary cannot hide
  it. The held review ends its dispatch: no approval or close follow-up is sent,
  a replay on that dispatch is refused, and both the reply and the automatic
  verifier's notice name the owed receipt and the close retry that starts a
  fresh review at the same head. A receipt recorded from this machine's fetched
  `<artifact-id>-LEDGER.md` copy counts for the epic. A peer receipt's ledger is
  read from the copy this machine already received before it is fetched again.
  A revoked, changed or conflicting copy, or a receipt whose digest or size
  disagrees with the known ledger record, invalidates the receipt even when the
  bytes cannot be fetched, instead of counting as not yet synced. Completed
  reviews keep the ordinary finding impact policy.
