## Core Concepts

- **Rejection repair mechanism**: After two or more distinct verifier rejections with blocking findings in the same file, re-park requires `FLOW.md` (outcomes × required result × code line) in the task artifacts (`G-184`) while keeping `request_changes` and `task start` advisory (`G-172`). The verifier dispatch receives `FLOW.md`, worker repair prompts carry the class-fix instruction, `recovery.md` adds `Repair after rejection`, and `close-gate.md` marks uncompiled or untested criteria `UNPROVEN` rather than naming CI as proof owner.
