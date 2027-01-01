### Fixed — Local-only projects

- **Image tool routing** — Was: a generic image tool could skip the local-only check when its server used a public alias. Now: Cassy checks the configured server and destination and uses the public ID in refusals.
- **Factory attach** — Was: a refused default supervisor recipe blocked attachment to a running session. Now: attaching reuses the session, and fresh launches still enforce the recipe policy.
