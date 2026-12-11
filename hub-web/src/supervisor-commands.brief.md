# Brief: supervisor commands

## Single idea

A command belongs to the selected supervisor, and its receipt says what that harness actually did.

## Hero form

An action ledger above the composer pairs each slash command with its effect; a header Commands button opens the same short list without taking another row on a phone.

## Emotional register

Quiet and deliberate: existing Glass surfaces, mono command names, plain consequence text, and explicit confirmation for clearing context, ending a session, or running Finish.

## Distinctive move

The command receipt separates submission from observed harness action, so a transport acknowledgement cannot masquerade as completion.

## Deliberately omitted

No terminal textbox, arbitrary arguments, or guessed support: the hub owns the allowlist, and the daemon chooses mappings from its supervisor's harness. The one exception is the operator's own `!` line, below. A busy supervisor refuses a command rather than breaking its turn.

## Component and state ownership

The command palette owns filtering and keyboard selection. The existing conversation boundary supplies the selected machine/session and sends only structured controls through its lease. The hub checks scope, lease, allowlist and confirmation before forwarding. The daemon resolves the actual supervisor, checks readiness and owns command identity and execution evidence. Receipts remain tied to their conversation across selection changes. Choosing autocomplete consumes its unchanged slash prefix; the header preserves unrelated draft text. Both paths show a content-width receipt. Finish keeps bounded read-only status recovery after the short confirmation timeout so a long native turn can settle without resending.

A submission progresses through queued, submitted, observed, refused (not sent), rejected (the CLI answered no) or unconfirmed. The command list comes from the supervisor's daemon on its Welcome frame; the client keeps only copy text, and a command the CLI lacks stays as an Unavailable row with its reason. Model and Usage are controls, not commands to type: the header's model pill and usage pill (the first two rows of the ⋯ sheet on a phone) open a picker and a usage card, and one tap on a model, effort or speed sends one structured pick. Only the harness's own confirmation line can claim a changed model. Exit follows the authenticated session-ended receipt. Finish requires its own completed native request; its receipt asks the operator to review the reply for the wrap-up result and does not imply session exit.

`/mcp`, or its alias `/reload-cassy`, means **Reload Cassy**. It never becomes chat text. A supervisor whose live MCP process already runs the installed build gets its loaded-build badge and nothing is sent. Otherwise the reload queues, with a three-dot waiting animation, until the native turn ends and the prompt is empty. Claude then receives the native `/mcp reconnect cas`. Codex has no MCP reconnect, so after a one-line confirmation the daemon restarts its supervisor on the installed build while workers keep running. The receipt requires a different live MCP PID whose version equals `cas --version`; a reconnect message alone cannot confirm it, and a mismatch names the next step. The supervisor card ("4.52.0 · 5:44 PM") and the open conversation's header ("cassy 4.52.0 · loaded 5:44 PM ET") show the durable result from the live catalog until the next reload; an older build keeps its update arrow instead. Grok and unknown harnesses get a named refusal. The owning daemon must already contain this action; older daemons require their normal update/relaunch.

A composer message that starts with `!` is the operator's own shell line, not chat. It is typed into a Claude Code pane exactly as at the terminal, so the harness's shell mode runs it as the operator's input and operator-only checks see what the terminal would show. It needs the same pane:input scope and lease as every command, asks no confirmation, and the daemon refuses it while the supervisor is mid-turn rather than queueing text it would have to store. Other harnesses have no shell mode: the composer refuses before sending and names the harness. The line is never stored, logged or audited; the receipt card, titled "! command", keeps the output read back from the harness's own transcript open, redacted and capped.

Usage reads from the session catalog; only Grok, which prints plan usage inside its own session, types `/usage` on an explicit Read from Grok.

## Design provenance

Uses hub-web/DESIGN.md, hub-web/src/tokens.css and hub-web/src/glass.css. Reuses the current header action, composer, dialog and receipt vocabulary in both schemes.

## Critique

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | Native command names and qualified outcome receipts sit inside the existing Glass conversation. |
| Fit to argument | 5 | One shared palette addresses the named supervisor; requested input and observed harness effects have separate receipts. |
| Hierarchy | 4 | The short action list leads above the composer; destructive consequence text replaces it for confirmation. |
| Craft | 4 | Strict 1280×800 and 390×844 light/dark live-DOM polish passed with zero findings; all six choices fit on the phone. |
| Accessibility | 4 | Keyboard selection and confirmation return focus; the existing Raw output skip route is preserved. Forced-colors, reduced-motion and more-contrast captures are in the task bundle. |

Scored by the implementation worker on 2026-10-28. Token sources: `tokens.css` and `glass.css`; real-build preview, four-view before/after captures and HUB-J27 provide evidence.
