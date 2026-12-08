### Fixed — Text audit

- **The text-ablation leak audit no longer mistakes a quoted `>` for a redirect** — Was: `rg 'x>y' AGENTS.md` read the pattern as a redirect operator and dropped AGENTS.md, so the audit reported the prompt-loaded file as never opened. Now: only a bare operator token is a redirect, so a quoted pattern containing `>` keeps its file operands and the read is counted.
