### Fixed — Tasks

- **A supervisor's priority stays as set** — Was: a supervisor's P0 task that
  mentioned a verifier finding was filed as a finding and dropped to P4, and
  label corrections reported success without being saved. Now: a supervisor's
  task is a finding only when it says so, and a label update is either saved or
  refused with the reason. An update also records `repro`, so a finding can be
  reclassified in one step.
