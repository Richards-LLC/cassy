### Fixed — Factory

- **Reviewers report every blocker in one pass** — Was: each verifier round
  could surface a new blocker in the same flow, so one task cycled through
  five rejections and repairs kept adding tests. Now: the first review checks
  related failure paths together and records every concrete blocker at once.
  A repair review rejects only an unresolved blocker, a regression from the
  repair, an affected caller or a directly evidenced missed defect. Coverage
  requests are advice and reuse existing proof. Claude, Codex, Grok and the
  daemon-owned verifier share this text.
- **Repeated rejections name the common failure** — Was: after two or more
  rejections the supervisor notice gave only a count and generic advice. Now:
  it names the files whose blocking findings recur (or the latest blockers)
  and the next step: one independent whole-flow review, one repair, other
  work prepared meanwhile and only affected evidence rechecked.
- **Ship-now stays now** — Was: a supervisor could turn "ship now" into
  "before the meeting" when a meeting was mentioned alongside it. Now: every
  supervisor harness treats a passing mention as context, an explicit time as
  binding, and the newest direction, correction or hold as the one to follow.
  It never waits silently for another identical review cycle, calls a branch
  live or sends the operator to finish a draft.
- **A successor supervisor sees the latest operator directions** — Was: a
  handoff carried only unread messages, so a direction, correction or hold the
  ending supervisor had already read, or one typed in the supervisor pane, was
  missing and an older "go" could look current. Now: the handoff lists every
  verified phone or pane direction from that session, newest first by when it
  happened, and tells the successor to reconcile them before acting. Their
  text stays in the local handoff receipt.
