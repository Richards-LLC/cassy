### Fixed — OpenCode

- **Doctor checks the local models you have loaded** — Was: `cas factory doctor`
  asked OpenCode about one Qwen4 model whatever your settings said, and an
  `opencode` that serves another local model was reported as not listing its
  settings as JSON. Now: the OpenCode row reads your own settings, names each
  model loaded on this machine, and tells a model server that is offline apart
  from settings that can't be read.
- **DeepSeek's login is optional for local models** — Was: doctor asked for the
  DeepSeek login without saying what it was for. Now: it says only
  `deepseek/deepseek-flash` needs it.
