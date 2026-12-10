# Supervisor controls

Design concept for the Commander controls that drive a running supervisor: model, effort, usage and the command set, on Claude Code, Codex, Grok and agy. This is a proposal awaiting operator approval; nothing here is built.

Rendered brief with the command matrix and mockups: `~/.cas/artifacts/cassy-bbb8e75581403d3edc2689512df64eaf37780d70a032cb0d79850218dfada14a/cas-0e24c/supervisor-controls.html` (captures in `captures/` beside it, visual QA output in `visual-qa/`).

Single idea: A model switch is one typed line in all four CLIs, so Commander should send that line on one tap instead of walking each CLI's chooser, and should read usage from Cassy instead of scraping the pane.
Hero form: Dumbbell, one row per harness, of writes to the supervisor's terminal for one model switch. The open end is today (5 on Claude, 10 on Codex, refused on Grok and agy) and the filled end is 1 on every row, so the collapse to a single column of dots is the claim.
Emotional register: Plain, measured. Earned by quoting each CLI's own answer in every matrix cell with its capture file, by labelling derived counts and code-read causes as such, and by using no status colour above the fold.
Distinctive move: The model label already in the conversation header becomes the control. At rest it reads as the fact it is today; pressed, it opens the list with the current model marked, so no new chrome is added to the header.
Deliberately omitted: The Previous, Next and Choose buttons (they exist only to walk a chooser); a session-only toggle (three of four CLIs cannot honour it by argument); a fixed five-hour and weekly usage pair (Claude reports one window, agy four); a disabled-button row for harnesses nobody measured.

## Plan alignment

The task asked for a command matrix grounded in measured CLI behaviour, mockups of the header controls, model picker and usage card on phone and desktop in light and dark, and a build split of two to four tasks with acceptance criteria.

| Criterion | Where it is met |
| --- | --- |
| Matrix cites the command and the observed result per cell | "What each CLI does when the command is typed": 12 controls by 4 harnesses, 48 cells, each with typed text, the CLI's answer and the capture file |
| Header controls, picker and usage card, phone and desktop, light and dark | "Where the controls live": five screens, each drawn twice with forced light and dark tokens. Desktop picker (Codex), desktop usage card (Claude Code), phone command sheet, phone model sheet (agy), phone usage sheet (Grok) |
| Placement, confirmation, receipts, unsupported harness | Placement paragraph; "Receipts, confirmation and the unsupported case" |
| Mapping to existing Cassy data | "Why usage is flaky today, and what Cassy already has" |
| Build split, two to four tasks with acceptance criteria | "Build split": four tasks |
| No production code | Only this file is committed |

## Measured findings the design rests on

- Model by argument works on all four: Claude `/model <id>`, Codex `/model <slug> --reasoning=<level> [--speed=<tier>]`, Grok `/model <id> [effort]`, agy `/model <id>` where effort is the id suffix. Each answers with a confirmation line and, for a bad id, an error line.
- Scope differs. Claude, Grok and agy save an argument pick as the default for new sessions. Codex keeps it to the session, and Clear resets it.
- Compact, Clear, Exit and Shell work on all four. Finish and Standby are listed as skills on all four (looked up, never run).
- Reload differs: Claude reconnects by one line, agy restarts the server from a keyed menu, Codex only lists servers, Grok's refresh gives no confirmation line.
- Grok and agy receive no commands today (`hub-web/src/supervisor-commands.ts:35-38`), and Shell is gated to Claude although the other three ran it.
- Usage: Cassy's own reading matched Claude's native screen (47% used, reset Dec 13 at 4:00 PM ET). Grok reports plan usage only inside its live session.
- Three recogniser mismatches explain the flaky Usage button, read from `cas-cli/src/ui/factory/daemon/runtime/supervisor_commands.rs:412-441` against the captured screens. They were not reproduced by running the daemon.

## Build split

1. Daemon and protocol: Model and Effort carry arguments on all four harnesses, a `rejected` receipt phase, recognisers from the captured lines, the Codex model-selection fix, and a per-session command list on the wire. Previous, Next and Choose are removed.
2. Daemon: the full command set on Grok and agy, Shell on all four, Reload per harness with the supervisor restart as fallback, Grok's usage read from its own panel, and removal of the Claude, Codex and agy usage scrape. After task 1.
3. Hub: `GET /v1/sessions/{session}/models`, and the supervisor's account key plus a usage block on the session row; a Grok usage provider reading the snapshot from task 2. Can run beside tasks 1 and 2.
4. Commander: header pills, model picker, usage card, command menu from the daemon's list, receipts, and journey HUB-J27 across four harnesses, phone and desktop, light and dark. After tasks 1 and 3.

Acceptance criteria for each task are in the rendered brief.

## Operator decision

D1, model scope: accept each CLI's native scope and state it under the picker (recommended), or force session-only everywhere, which brings back the chooser walk on Claude and a config rewrite on Grok and agy.

## Critique

Scorer: calm-jay-11, 2026-12-10. Design: hub-web/DESIGN.md@ef3624f6e3. No second blind reader scored this.

| Dimension | Score | Observed evidence |
| --- | --- | --- |
| Distinctiveness | 4 | The dumbbell with a dashed "no command reaches it" marker for Grok and agy is in the first screen at 1280x800 and 390x844; the matrix echoes it by citing a capture file in every cell. House tokens throughout. |
| Fit | 4 | Open dots at 5 and 10 collapse to a column of filled dots at 1. The Grok and agy rows need their label read to see that today is a refusal, not a count. |
| Hierarchy | 4 | Verdict sentence, then the one figure, then mockups a step down. At 390px the figure sits under the lede, still inside the first screen. |
| Craft | 4 | `visual-qa.mjs --strict` PASS in four modes (light and dark, 1280x800 and 390x844). Seams: the matrix scrolls sideways inside its own wrapper at 390px, and the three state panels are uneven in height. |
| Accessibility | 4 | No script, so nothing is lost without it. Table has a caption and scoped headers; the scroll region is focusable. Print media rendered headless to a 17-page Letter PDF with no element hidden and the table un-scrolled. Caveat: the PDF pages were not read one by one, and the mock controls are static text, not focusable. |

No dimension is zero; distinctiveness, fit and hierarchy meet the floor.
