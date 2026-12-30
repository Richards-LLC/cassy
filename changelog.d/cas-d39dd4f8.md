### Fixed — Deliverables

- **A broken logo path stops a customer report** — Was: when a brand guide named
  a logo file that was missing or unsupported, the report silently used the
  parent project's logo or none. Now: the customer report is refused and the
  message names the file. A guide that names no logo still inherits one.
