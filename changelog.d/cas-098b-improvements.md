### Fixed — Text audit

- **The text-ablation leak audit counts a file as opened only when a command reads it** — Was: any existing file named by a shell token counted as opened, so `rg --files -g 'AGENTS.md'` labelled AGENTS.md opened and prompt-only versus actually-opened evidence was wrong. Now: only the file operands of cat, sed, head, tail, rg or grep with a pattern, and Read calls, count as opened; listings, option values such as `-g` globs and redirect targets do not, and a file named by a command the audit cannot classify is listed as `unresolved_text` instead of being claimed.
