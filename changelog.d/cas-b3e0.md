### Fixed — Factory

- **Run workspace guards once across crates** — Join complete named Nextest selections with `--and` in one Cassy worker check. Each crate keeps its own test count, log and receipt. The worker also verifies that the configuration guard ran in its new crate.
