### Fixed — Usage limits

- **Grok usage-limit notice and `cas limits` row** — Was: a usage-limit report for a Grok worker failed with "unsupported usage-limit provider", and `cas limits` said nothing about Grok. Now: the supervisor's notice names the worker and its held tasks and says "reset time unavailable (not reported by Grok)", and `cas limits` lists Grok as unavailable with the same reason, because Grok prints plan usage only from its background service, which Cassy's workers do not use.
