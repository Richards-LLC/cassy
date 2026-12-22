### Fixed — Factory

- **A blank or misspelled agent role means the same thing everywhere** — Was:
  about 45 places read `CAS_AGENT_ROLE` for themselves, so `Worker` was a
  worker to the commit guard but not to the hub, the candidate builder or the
  worker proxy policy. Now: one reader decides. Case and surrounding space
  never matter, a blank value is no role, and an unrecognised value is an agent
  with neither worker nor supervisor permissions.
- **New direct reads of `CAS_AGENT_ROLE` are refused** — Was: nothing stopped a
  new reader from choosing its own answer. Now: the release gate names the line
  and the function to call instead.
