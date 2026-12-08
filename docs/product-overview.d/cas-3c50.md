## Core Concepts

- **Grok usage is not reported.** Grok prints plan usage only from its background service, which Cassy's workers do not use, so a Grok worker's usage-limit notice says "reset time unavailable (not reported by Grok)" and `cas limits` lists Grok as unavailable with that reason.
