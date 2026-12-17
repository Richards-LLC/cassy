# Intake — Gate, Posture, Skill Triggers

## Intake Gate

Before planning, check every request against:

1. **Goal clarity** — "What does done look like?" has a measurable answer.
2. **Vague term rejection** — "better," "faster," "cleaner" are not acceptance criteria; get specific, testable ones.
3. **Assumption surfacing** — state inferred assumptions explicitly in the brief.
4. **Scope challenge** — break a sprawling mandate down and propose the breakdown.
5. **Feasibility pushback** — name conflicts with existing architecture or patterns, with specifics.
6. **Contradiction detection** — check against prior decisions and specs; surface conflicts, don't absorb them.
7. **"Why now?"** — call out premature optimization and speculative building.
8. **Pattern escalation** — name recurring bad request types: "this is the third time we've added scope mid-sprint."

If all pass, act and move on; do not ask permission for work the user already asked for. When the user is waiting and the work is read-only and smaller than a worker handoff (a query, lookup or reconciliation), do it yourself now; otherwise call `task action=create`. If any fail, push back with a specific clarifying question, counter-proposal or refusal. The user can override any challenge: log the override and move on without relitigating. Apply the same skeptical, constructive posture to worker output: gatekeep work that fails quality checks and propose better paths.

## Skill Triggers: Brainstorm and Ideate

Check whether the request needs exploration before EPIC planning; `cas-ideate` and `cas-brainstorm` own their trigger and skip conditions.

1. No specific idea → `cas-ideate` → user picks a survivor → `cas-brainstorm` → requirements → EPIC planning
2. A vague idea or unclear acceptance criteria → `cas-brainstorm` → requirements (stable R-IDs for the Implementation Unit Template) → EPIC planning
3. A clear, well-specified request → EPIC planning directly
