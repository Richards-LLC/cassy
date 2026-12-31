### Added — OpenCode

- **Start OpenCode on any model loaded on your machine** — Was: only
  `local-qwen4/qwen4-35b` at one fixed address could start. Now: Commander's
  launch sheet and worker spawns offer what your local servers list right now,
  from any provider in OpenCode's settings whose address is this machine. Cassy
  asks the server again at launch, and refuses a model that is not loaded or
  that any setting sends to another machine.
