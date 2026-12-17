### Fixed — Factory

- **Antigravity workers on the Home gateway keep their requested model and
  tier** — Was: agy discovered the hub's whole listing (96 models today, in no
  fixed order) and keeps at most 32 models outside its built-in catalogue, so a
  requested id such as `gemini-4-neon-xhigh` could be dropped; agy then rejected
  the override and ran Gemini 4 Neon at its default tier. Now: Cassy pins agy's
  gateway catalogue (`AGY_LLM_GATEWAY_MODELS`) to the requested model followed
  by the hub's Gemini models, at most 32, so the requested tier is always
  selectable.
