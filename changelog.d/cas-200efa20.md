### Fixed — Reviews

- **Without a factory, you can settle a task that was rejected twice** — Was: after a second rejection only a supervisor's decision released the task, so a session without a factory could neither close it nor get another review. Now: the session working on the task, or a later one once that session has ended, records `approach: keep <why>`, `approach: simplify` or `approach: drop` itself, and the next close gets a normal review. After a third rejection only `simplify` or `drop` counts. The refusal gives the exact command. Nothing changes inside a factory.
