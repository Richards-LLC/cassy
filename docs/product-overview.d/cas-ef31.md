## Core Concepts

- **agy turn-start mail and urgent interrupts** - an agy pane's queued inbox mail is delivered by agy's `PreInvocation` hook (installed as `cas hook UserPromptSubmit`) on the first model call of each turn; agy's model ignores a message injected mid-turn, so `PostToolUse` leaves mail queued rather than receipting it unseen. An urgent message cancels a busy agy turn with `Esc`, then the message is read as a new turn.
