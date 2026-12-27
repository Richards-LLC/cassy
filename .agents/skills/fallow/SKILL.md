---
disable-model-invocation: true
name: fallow
description: Use when analyzing JavaScript or TypeScript for dead code, unused dependencies, duplication, architecture, complexity, CSS drift, weak tests, or PR risk with Fallow. Route Rust workspace analysis to cargo-fallow.
license: MIT
metadata:
  managed_by: cas
  author: Bart Waardenburg
  version: 1.4.365
  homepage: https://docs.fallow.tools
  upstream: https://github.com/fallow-rs/fallow-skills
---

# Fallow

This skill targets Fallow 4.1.0 and adapts [fallow-skills v1.4.365](https://github.com/fallow-rs/fallow-skills/tree/v1.4.365) for Cassy.

## Procedure

1. Run `fallow --version` and choose the smallest relevant analysis from the
   [CLI reference](references/cli-reference.md). If given `$ARGUMENTS`, use it
   as the project `--root` or the command target. For a Rust workspace, use
   `cargo fallow` from the `cargo-fallow` package.
2. Run analyses with `--format json --quiet`, keeping stderr and the exit
   status separate from JSON stdout. In v4, inspect `kind`, `protocol_version`
   and `schema_version`. Read `findings` by rule and `summary.by_rule` for
   counts on the relevant report or section.
3. Check `gate_outcomes` even when there is valid JSON. Exit 0 means no
   enforced gate failed, 1 means a gate failed, and 2 means the tool could
   not complete the requested analysis. Use `--report-only` for an advisory
   run that retains gate outcomes without enforcing them.
4. Verify findings against entry points, consumers and runtime evidence.
   Add `--type-aware` for exact TypeScript symbol use or impact. Use
   `tsc --noEmit` for compiler diagnostics. Keep findings with incomplete
   checker evidence open.
5. Preview supported edits with `fallow fix --dry-run`. Apply the approved
   plan with `fallow fix --plan <file>` using the same scope and policy flags.
   Report the command, counts, gate outcome and unresolved findings.

## Cassy-managed files

Never run `fallow setup-hooks` or `fallow agent install`, including their
`fallow setup hooks` and `fallow setup agent` install forms. These can
overwrite or conflict with Cassy's hooks, skills and AGENTS.md guidance.

## MCP

The v4 `fallow-mcp` server exposes 15 tools. When connected, use typed
`analyze`, `audit`, `inspect` or `trace` for individual queries. Use
`code_execute` to compose read-only calls in sandboxed JavaScript. Read
`structuredContent`, `exit_code` and `gate_outcomes`. Discover the full
catalogue via `fallow://tools`.

## References

- [CLI reference](references/cli-reference.md) for command and rule selection.
- [Gotchas](references/gotchas.md) for version differences and evidence gaps.
- [Patterns](references/patterns.md) for audit, fix and monorepo workflows.
