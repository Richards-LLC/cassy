### Fixed — Factory

- **Antigravity supervisors verify a handoff, probe local tools and keep
  replies short** — Was: a Gemini supervisor on Antigravity resumed on the
  handoff's word and idled while CI ran past a production boot crash, reported
  a logged-out CLI as a gap without checking what was installed, answered the
  operator with walls of SHAs, paths and task ids, and read a terse "no" as a
  scope cut. Now: its supervisor contract treats a handoff as a hypothesis
  (triage startup warnings, re-read claimed status, pre-flight the next
  unverified gate read-only before idling), probes local CLIs, their auth,
  skills and MCP servers before reporting a gap, keeps operator replies to a
  few plain lines with ids only on request, and answers or asks on an
  ambiguous terse reply before changing scope. Other harnesses are unchanged.
