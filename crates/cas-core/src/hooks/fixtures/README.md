# Hook wire captures

`claude-2.1.265-user-prompt-submit.json` is the retained live capture from
`captured_265_prompt_payload_reaches_handler_and_records_turn` in
cas-cli's factory_inbox_surfacing tests. Only the transcript/cwd paths were
already sanitized to `/fixture/...`; ids, keys, prompt and session title remain.

`cas-f3e3-message-display.json` preserves the raw JSON retained by
`messagedisplay_payload_carries_text_under_delta` from the Claude Code 2.1.224
capture described in docs/analysis/2026-08-07-hook-wire-shape-audit.md.
The cas-5e46 files are the later interactive captures described by that audit.

`grok-1.0.70-session-start.json` was captured from the official Linux Grok
1.0.70 (`f50904eaee6c`) binary's native `SessionStart` with a command hook
teeing stdin. No prompt, model turn or tool call was submitted. Only session ids
and paths were sanitized. It preserves the differing snake_case/camelCase event
values; the snake_case value is authoritative when both spellings occur.

`claude-2.1.355-git-commit.jsonl` holds four Bash calls captured from one live
Claude Code 2.1.355 session: a commit, a commit with nothing to commit (a
`PostToolUseFailure`), the same failure swallowed by `|| true`, and a quiet
commit with nothing to commit followed by `git log`. Only the two paths were
sanitized to `/fixture/...`. Claude sends no exit code. Tests replace the SHA,
the branch and the paths with those of their own repository.

For a changed HookInput alias or rename, retain an independently captured raw
payload here and add its wire-key/consumed-field pair to `wire_contract.rs`.
The contract parses the same bytes through serde and checks the decoded value
against the wire value, including that it differs from the field's default.
Do not add a new spelling to the grandfathered legacy inventory: those entries
identify historical compatibility names with no retained capture evidence.
Handler-logic tests may keep struct literals; they are not wire-contract proof.

The source inventory reads only `HookInput` field serde metadata so that an added
alias or rename cannot silently escape the captured-payload contracts. It does
not assert handler source text, ordering or implementation. Expected bindings
are written independently of the declaration parser; values are checked by
deserializing these retained captures into the real `HookInput`. Unsupported
metadata syntax fails closed and needs an explicit parser update. The inventory
regressions cover additive aliases/renames, changed names, removed aliases and
the historical prompt-to-subagent alias move.

`cas-f3e3-stop.json` retains the raw Claude Code 2.1.224 Stop payload previously
embedded in `stop_payload_carries_stop_hook_active` in types.rs, from the same
2026-08-07 live audit. Its existing `last_assistant_message` value now has an
explicit wire-key/consumed-field parse binding in wire_contract.rs. No new live
capture was taken for this extraction.
