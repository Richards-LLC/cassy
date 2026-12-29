### Fixed — Guide

- **Avoid desktop 1Password prompts during agent setup** — Was: an agent checking a vault could interrupt the operator with a sign-in prompt. Now: Cassy stops the command before it runs without machine authentication and points the agent to `cas guide preview`. Help and offline dry runs still work.
