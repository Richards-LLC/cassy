## Primary Journeys

- A re-parked delivery can reuse its approval after a clean merge of its target. Cassy replays the first-parent merge commits, compares the worker's source patch, and requires green lane CI on the new tip. Set `verification.carry_target_catch_up = false` to require fresh review after a catch-up.
