### Fixed — CI

- **A candidate whose shipped program does not compile can no longer land** — Was: landing CI compiled `cas` only with test features, so code that failed a normal build passed. Now: the required suite archive build first runs `cargo check -p cas`, on both the heavy slot and the hosted runner, and fails when the normal build does not compile.
