### Fixed — Factory builds

- **Faster changed-test classification** — Worker checks reuse the base and head test inventories across changed files in each crate, reducing the wait before a build starts.
