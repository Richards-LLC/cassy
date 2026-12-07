### Fixed — MCP proxy

- **`cas mcp add` and `proxy_add` refuse a flag or URL scheme as the command** — Was: `cas mcp add serve --help` read `--help` as the server's command and registered it, so a probe that ran help on each subcommand left 19 upstreams (command `--help`, or `https --help`) that failed to spawn and kept preflight degraded. Now: both refuse a stdio command that is a flag or URL scheme and say what to pass instead, and `cas serve` removes any such entries already in `.cas/proxy.toml` or the user proxy config at startup, leaving every other server as written.
