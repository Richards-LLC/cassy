## Core Concepts

### Peer supervisors and the user they act for

A peer message carries the sender's account from Cassy Cloud (`sender_user`,
`sender_own`). Another team member's supervisor is shown with `user=` on the
`<cas-peer-message>` tag and an origin line naming that user. Its mail is
advisory: a blocker reads as an ask, and it never drives parks, answers, build
routes, transcripts or epic splits. Merging or adopting a delivery whose agent
belongs to another user is refused (G-95 at merge admission, G-141 at
`task transfer adopt_branch`) unless the operator's `cas task recovery-decision`
for the task's epic waives it. When Cloud cannot say who the agent belongs to,
the gate stays open. `coordination peers` lists other users' supervisors last,
under their own heading.
