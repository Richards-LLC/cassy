### Fixed — CI runners

- **Keep sccache available on heavy runners** — The installer provisions
  `sccache` in `/usr/local/bin`, outside Cargo's cache. Heavy runner startup
  and Rust compilation use that executable by absolute path.
