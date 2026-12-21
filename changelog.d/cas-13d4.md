### Fixed — Factory

- **Retired candidates release CI runners** — Obsolete runs could keep building after the landing queue deleted their branches. The queue now requests cancellation when it can identify the exact active run. A failed request leaves the replacement free to proceed.
