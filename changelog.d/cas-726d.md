### Changed — Factory

- **Antigravity workers and supervisors run Gemini 4 Neon** — Was: the `agy_default` recipe left `--model` off, so an agy spawn ran whatever model the signed-in account defaulted to and the spawn result named it "default". Now: the recipe and the registry's agy default pass `--model gemini-4-neon-xhigh` at xhigh effort, and the model-selection table and spawn result name that model. The recipe stays explicit-only, never lane-routed, and an explicit model still wins.
