### Fixed — Factory

- **Automatic verifier tries other Codex accounts before changing provider** —
  Was: when the chosen Codex account's model catalogue listed none of the
  verifier's models, the review left Codex at once, even with a second
  logged-in Codex account that could run it. Now: that account is skipped for
  this review and the next eligible Codex account runs it, on its own
  catalogue's model; the review moves to Claude only once no Codex account can.
