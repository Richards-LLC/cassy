### Changed — QA

- **Rendered changes are checked visually once per release** — Was: a rendered
  delivery needed visual evidence, a walk or a waiver at park, at review and
  again at merge into the production branch. Now: under the new default
  `qa.visual_gate = "release"`, the release batch walk is the only visual check.
  It covers every rendered delivery merged since the last tag that has no walk,
  and it still holds the release when it fails. A delivery whose own sweep fails
  is still held at park. `qa.visual_gate = "delivery"` restores the old checks.
  Park-to-merge minutes for rendered deliveries, release-walk failures and bugs
  that name a merged rendered delivery are recorded in the quality ledger.
