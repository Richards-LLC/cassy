### Fixed — Factory preflight

- **Preflight no longer creates Antigravity files in your home folder** — Was: `cas factory preflight` ran `agy usage` in your own home, leaving `.gemini` files behind even if you had never opened Antigravity. Now: the sign-in check runs in a temporary home that is deleted afterwards, and still reports your real sign-in.
