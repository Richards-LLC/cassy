### Changed — CI

- **Pinned Zig is verified and reused** — Was: every CI job downloaded Zig
  from ziglang.org and ran it unchecked, and a slow origin added 161–507 s to
  a job. Now: `scripts/bootstrap-zig.sh` checks the release archive against a
  pinned SHA-256 before extracting or running it and keeps the verified
  archive in `~/.cache/cassy/zig`. Hosted CI and release jobs restore that
  archive from a cache only `main` writes; self-hosted runners keep it in
  the runner home. A corrupt or mismatching archive is downloaded again and
  never run.
