### Fixed — Pre-push checks

- **An older installed `cas` no longer refuses a clean push** — Was: when the installed `cas` predated the branch's gate audit, the pre-push `gate-audit` row refused worker and epic branches over gaps the branch's own audit does not report. Now: if the audit sources differ and the change includes Rust outside `tests/`, the push goes through with those gaps printed as a notice, and the branch's own audit runs in CI before it lands. Matching sources, an unverifiable build and changes without such Rust are still refused.
