### Fixed — Factory

- **Claude workers get each direct message once** — Was: an idle Claude Teams worker got the same message or detached check result twice, once typed into its pane and once as a teammate message, and answered both. Now: a busy worker reads it at its next tool call, and an idle worker gets one typed prompt. If a typed prompt starts no turn, Cassy types it again, then sends the full text as a teammate message after about three minutes, even if the factory restarted in between.
