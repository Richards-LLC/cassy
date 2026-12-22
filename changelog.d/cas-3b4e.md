### Fixed — Factory

- **A test run no longer breaks `gh` for every agent** — Was: a test that launched an agent pane rewrote `~/.cas/bin/gh` to run the test binary, and every agent's `gh` failed with `Unrecognized option: 'internal-gh-shim'`. Now: only the `cas` program writes that wrapper, and a `cas` updated while running points it at the new version.
