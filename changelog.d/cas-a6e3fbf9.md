### Fixed — Skills

- **Asking Gemini Neon a one-shot question has a working recipe** — Was: no
  skill named the flags, and a shell command that headless `agy -p` could not
  ask permission for ended the run with no answer and exit 0. Now: the
  `cli-routing` skill gives one read-only command with its allow list, and
  reports an empty answer as a failure.
