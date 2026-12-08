### Fixed — Codex worker spawn

- **The code-mode host check finds Codex 0.174.0's npm host** — Was: Codex 0.174.0 from npm keeps its platform package inside the `@openai/codex` package's own `node_modules`, so the check found no host and allowed the spawn unchecked. Now: it looks where Codex itself resolves the package (nested first, then the sibling layout), picks this machine's platform, and refuses a spawn when that host never starts.
