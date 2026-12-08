### Fixed — Peer supervisors

- **A raw GitHub merge of another team member's PR now needs the operator's decision** — Was: the ownership guard ran only for a merge that named its task, and the supervisor's raw `gh pr merge` returned early when no peer ask was open, so another user's PR merged without the operator. Now: every raw merge resolves its PR to the delivery it carries (by recorded PR number or head branch, within the repository being merged), whether or not an ask is open, and refuses until the operator records a decision for that delivery's epic.
