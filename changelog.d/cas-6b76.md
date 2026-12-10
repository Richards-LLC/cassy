### Fixed — Antigravity (agy)

- **An agy launch keeps the model Cassy picked** — Was: Cassy passed both `--model gemini-4-neon-xhigh` and `--effort xhigh`, agy refused the override, and the session ran on agy's default model (or the bare `gemini-4-neon`, which the gateway rejects). Now: a tiered model id is passed alone, and a bare model plus an effort becomes the matching tiered id; `--effort` is sent only when no model is chosen.
