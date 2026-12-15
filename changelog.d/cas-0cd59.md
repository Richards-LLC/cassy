### Fixed — Commander delivery evidence

- **Verified push trail** — Commander records a push only after park confirms the exact delivery branch and SHA on live origin. Local-only deliveries and stale or rejected pushes stay unreported, and CI green requires matching publication and merge evidence. The macOS worker guidance distinguishes fast-row proof from Git authentication and documents the assigned-owner publication route.
