### Fixed — Scorecard

- **Antigravity supervisor turns are recorded** — Was: every agy supervisor
  turn was read and then dropped, so the scorecard had no agy row in Spend by
  harness and agy no-op wakes, actions and wake starts were unmeasured while
  `turn_spend` still reported OK. Now: each agy turn is one turn row with
  harness `agy`, its model, input (including cached) and output tokens from
  every planner response, and the CAS, shell and file-edit actions whose tool
  steps finished. Each `/clear` conversation keeps its own turns.
