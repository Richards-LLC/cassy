### Fixed — Factory

- **An agy supervisor's pane answer reaches Commander** — Was: the Commander mirror skipped agy, so a supervisor running on Antigravity answered an operator prompt in its pane and Commander showed no reply. Now: the mirror reads the agy supervisor's conversation log and mirrors the finished answer once, bound to the prompt it answers; a question typed in the pane is captured like Claude, Codex and Grok. Tool-call steps are progress and never mirror, and a `/clear` that starts a new conversation keeps mirroring.
