### Fixed — Factory

- **Frozen pnpm installs on macOS** — Sandboxed Claude workers can install dependencies that include `.idea` files. The setup command uses the checkout’s private scratch directory for pnpm’s stores and locks. Project settings and Git hooks stay protected.
