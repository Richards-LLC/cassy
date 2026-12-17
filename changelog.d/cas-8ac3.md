### Changed — Factory

- **Deliveries are tested on main before they land** — Was: a parked
  delivery ran CI on its own branch tip, the merge then added a merge commit
  and regenerated files that no run had tested, and main ran the full suite
  again. A branch behind main was refused until someone caught it up. Now: on
  a branch that takes landing receipts, Cassy merges each parked delivery
  onto current main with its generated files, pushes that commit to
  `factory/candidate/<worker>/<sha>` and runs the full suite on it once. Main
  fast-forwards to that exact commit, so main's own CI reuses the proof.
  Deliveries parked while a candidate is running go into the next candidate
  together. If main moves first, the candidate is rebuilt and proven again;
  the review approval is kept. A red batch drops the delivery whose own
  branch is red and proves the rest once more, or proves each alone when no
  single delivery is at fault. Nothing lands from a red run. Review starts
  when the candidate's build is green.
