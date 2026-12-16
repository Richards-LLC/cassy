### Fixed — Commander

- **Bestow after a Cassy update** — Commander could reject a supervisor as offline even while it received messages. The replacement backend now verifies that it shares the previous backend’s session and keeps the supervisor’s Cloud heartbeat running. The supervisor’s focus and source claims survive the replacement.
