### Fixed — Verification

- **An epic review stopped at missing QA evidence stays incomplete** — Was: when
  an epic verifier stopped before reviewing the implementation because the
  epic's QA batch receipt was missing, named another build or left out a child
  demo, its rejection could carry only theoretical findings, so the finding
  impact policy saved it as approved and queued close recovery. Replaying that
  rejection after a receipt arrived, or relying on a receipt whose ledger had
  changed, still approved it. Now: such a rejection is saved as an incomplete
  review unless one QA batch receipt at the reviewed head covers every child
  demo, still matches its published ledger and was recorded before the review
  started. The dispatch stays pending at the same head, no approval or close
  follow-up is sent, and the reply names the owed receipt and the call that
  starts a fresh review. Completed reviews keep the ordinary finding impact
  policy.
