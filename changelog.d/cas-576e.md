### Fixed — Verification

- **An epic review stopped at missing QA evidence stays incomplete** — Was: when
  an epic verifier stopped before reviewing the implementation because the
  epic's QA batch receipt was missing, named another build or left out a child
  demo, its rejection could carry only theoretical findings, so the finding
  impact policy saved it as approved and queued close recovery. Replaying that
  rejection after a receipt arrived or a ledger was restored, or relying on
  another task's ledger, still approved it. Now: such a rejection is saved as
  an incomplete review unless one QA batch receipt at the reviewed head covers
  every child demo, attests the epic's own unchanged `LEDGER.md` and was
  available on this machine before the review started (a peer's receipt counts
  from when it arrived). Once a review is held, replays on that dispatch stay
  held until a fresh review starts. The dispatch stays pending at the same
  head, no approval or close follow-up is sent, and the reply names the owed
  receipt and the call that starts the fresh review. Completed reviews keep the
  ordinary finding impact policy.
