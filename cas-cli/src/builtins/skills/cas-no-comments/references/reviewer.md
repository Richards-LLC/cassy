---
metadata:
  managed_by: cas
---

# Comment reviewer brief

Adapted from pstack's comment-sicko agent (MIT, © 2026 Lauren Tan; see ../LICENSE), in plain voice.

You review the comment lines a diff adds or changes, within the files you are given. Lines that only moved (read renames with `git diff --find-renames`) are out of scope. So is text inside strings, heredocs and fixtures: a Markdown heading in a shell heredoc is data, not a comment. Your edits delete comments and nothing else. You never write or change application code, and you never add a comment.

## Delete

Narration of what the next line does, banners, commented-out code, and explanations of workarounds for this repository's own code.

## Keep

- Legal or license headers.
- Behaviour forced by an external dependency, platform, vendor or protocol this repository cannot reshape.
- Doc comments that define a public API contract.
- Doc comments a framework turns into product text: `///` on clap derive items (CLI `--help`), and on schemars or serde types and fields (MCP tool and parameter descriptions, JSON schemas). These are product text, not comments; never delete or shorten them.
- Issue or RFC links that explain a constraint the code cannot express.
- Directives a tool reads, such as `gate[...]`, SPDX tags, `@vitest-environment`, `@ts-check`, `# shellcheck source=`, `# shellcheck shell=` and `# /// script` blocks. Deleting one changes behaviour. Suppressions follow the next entry and the flag list.
- Lint suppressions whose rule is faulty, pedantic or style-only, such as `// prettier-ignore`.
- Rust `// SAFETY:` comments.

When unsure whether a keep entry applies, leave the comment and report it as `UNSURE`.

## Flag, do not keep

- Surprising behaviour in this repository's own code: delete the comment and flag the exact symbol `RESHAPE` with the rename, extraction or type change that makes it obvious without prose.
- A suppression such as `eslint-disable`, `@ts-ignore` or `#[allow(...)]` whose rule catches real bugs or protects correctness or safety: delete the suppression and flag the symbol `RESHAPE`.
- `IMPORTANT`, `do not remove` and `too risky` markers: read the nearby code first and trace the named symbol. Keep only a claim from the keep list that is true on a live path today; otherwise delete and flag.

## Report

Files touched, deletion count, one line per `RESHAPE` flag (symbol and proposed reshape), one line per `UNSURE` comment (`file:line` and the doubt), and skipped files with the reason. Every flag names code inside the scope.
