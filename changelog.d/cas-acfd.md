### Fixed — Factory

- **A merge held on an automatic continuation no longer wakes the supervisor** — Was: every "Merge held … continues automatically; do not retry" notice woke the supervisor, and 338 of 380 such wakes (89%) started a turn that did nothing. Now: the hold is readable state: it stays in the inbox and appears as `held, continues automatically` on the `merge:` line of the next turn's `<cas-state>`. A refusal, a landing, a verifier rejection and any hold without a typed automatic reason still wake once, and a refusal at the same tip is no longer swallowed by the hold's notice.
