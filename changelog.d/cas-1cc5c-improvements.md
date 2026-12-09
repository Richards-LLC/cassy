### Fixed — Hooks

- **Remote ssh runs are bounded per statement** — Was: one `timeout` anywhere in a remote command (`timeout 1 true; python3 x.py`) let a long interpreter run orphaned, and `bash -lc '...'` payloads were not read. Now: each interpreter statement needs its own `timeout`, a shell payload inherits the `timeout` that wraps it, and a stdin-fed script is judged only from the ssh command, its heredoc, its pipeline and the file generator it reads, so an unrelated local `multiprocessing` import no longer refuses a plain `python3 -` heredoc.
