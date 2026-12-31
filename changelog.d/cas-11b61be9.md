### Added — Factory

- **`cas opencode` starts an OpenCode supervisor** — Was: only
  `cas factory --supervisor-cli=opencode` did, and without a named model it ran
  hosted DeepSeek. Now: `cas opencode` runs the model set in OpenCode's own
  settings on this machine, or the only one loaded if none is set, and
  `--model provider/model` names another. A hosted model runs only when you
  name it.
- **OpenCode can be the default supervisor** — Was: `cas default opencode` was
  refused. Now: it saves OpenCode as the default without launching, like the
  other providers.
