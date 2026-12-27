# Fallow CLI reference

Use `fallow <command> --help` for the installed flags, `fallow schema` for
the machine-readable command and MCP catalogue, and `fallow schema config`
for the v4 configuration schema. On v2, use `fallow config-schema`.

| Task | Fallow 4.1 command before output flags |
|---|---|
| Find unused project files and dependencies | `fallow dead-code` |
| Trace an apparently unused export | `fallow dead-code --trace <file>:<export>` |
| Find a TypeScript symbol's exact consumers | `fallow dead-code --type-aware --symbol-impact <file>:<export>` |
| Review import cycles or boundaries | `fallow architecture` |
| Find duplicate code | `fallow duplication` |
| Check complexity and refactoring hotspots | `fallow health --hotspots --targets` |
| Check CSS and CSS-in-JS for hardcoded values that bypass design tokens | `fallow health --only-rules css-token-drift` |
| Review weak tests | Enable `rules.low-signal-test` at `warn`, then run `fallow dead-code --only-rules low-signal-test` |
| Review a change against a Git base | `fallow audit --base <ref>` |
| Understand a rule | `fallow explain <rule>` |
| Analyze unused dependencies in a Rust workspace | `cargo fallow deps` |

Add `--format json --quiet` to analyses. Use `--only-rules` or
`--skip-rules` on individual analyses and `--only-analyses` or
`--skip-analyses` on combined and audit runs.
