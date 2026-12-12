### Fixed — Factory

- **Working Claude workers are no longer stopped after five minutes** — Was: in
  a project whose path contains an underscore, a space or another special
  character, Cassy looked for each Claude worker's transcript under the wrong
  folder name, saw no first turn and stopped the worker 300 seconds after
  registration as "harness failed during boot", even mid-task. Now: Cassy names
  the folder the way Claude does, so the first turn is seen and the worker
  keeps running. A worker that never takes its first prompt is still stopped
  (GH #2343).
