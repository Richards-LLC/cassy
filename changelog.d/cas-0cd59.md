### Fixed — Commander delivery evidence

- **Verified push trail** — Commander records a push only after park confirms the exact delivery branch and SHA on live origin, including when a parked delivery advances. Local-only deliveries and stale or rejected pushes stay unreported, and CI green requires confirmed source-SHA evidence for the current published delivery. The macOS worker guidance distinguishes fast-row proof from Git authentication and documents the assigned-owner publication route.
