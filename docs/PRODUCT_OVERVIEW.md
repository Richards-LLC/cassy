# Cassy — Product Overview

> Auto-generated domain snapshot. Regenerate with `/project-overview` when the domain model drifts.

## Pitch

Cassy gives developers a local-first coding factory for Git repositories. It runs a supervisor and workers in isolated worktrees and keeps tasks, memories, rules, skills and repository knowledge available across sessions, with optional Cloud sync and browser control through Commander.

## Personas

- **Operator** — sets the epic's outcome, steers sessions from the terminal or Commander, and reviews delivery evidence before release.
- **Supervisor agent** — assigns tasks, coordinates with peer supervisors, and lands deliveries when CI and the plan allow it.
- **Worker agent** — starts one assigned task at a time, proves the change in an isolated worktree, and submits a committed delivery.
- **QA reviewer** — exercises affected journeys on the candidate build and records evidence in the QA ledger.

## Core Concepts

- **Factory session** — a terminal session with a supervisor and a worker fleet. Claude Code, Codex, Grok, Antigravity (`agy`) and OpenCode can serve in either role.
- **Epic and task** — an epic groups an outcome's work. A task has an owner, lease, notes, acceptance criteria and delivery requirements. Peer supervisors can negotiate an epic split.
- **Worktree and delivery branch** — the worker's isolated checkout and the Git branch that carries its committed proof to the merge target.
- **Close gate** — checks a delivery's required evidence and merge state. The review tier determines which changes need independent verification.
- **Memory, rule and skill** — durable context, versioned operating instructions and procedural playbooks that agents can retrieve across sessions.
- **Knowledge page** — distilled repository context with source links, complemented by the searchable code index.
- **Journey registry and QA ledger** — the registry maps user journeys to the files that own them. The ledger ties the affected journeys' verdicts and evidence to the candidate revision.
- **Commander pairing** — grants browser access to a machine for reading, control or session launch. Supervisor controls follow the harness and session state.
- **Deliverable evidence** — `cas deliverable capture` records before/after evidence, and `cas deliverable pairs` selects verified pairs by task or commit.
- **Narrated walkthrough** — a scene manifest ties words in the narration to browser actions. The walkthrough skill checks the captured results and audits the MP4 before export.
- **Commander themes** — A scene can draw offline with verified local assets and switch backgrounds with light and dark mode. Each machine verifies shared files and previews the theme on desktop and phone layouts before applying it.
- **Commander Stage and studios** — images, pages, PDFs, charts, diagrams and diffs open in one viewer. Video Studio adds chapters from a companion `.vtt`, frame stepping, speed, loop and synchronized Before and After playback. Audio Studio draws waveforms on reply cards and in the Stage.
- **Commander reply cards and decks** — pages size to their content, pictures keep their proportions, and Markdown renders quotes, rules, task lists and nested lists. A reply can show a single image from a project write root. Adjacent images labeled Before and After form a slider. Other groups form contact sheets. Refused images fall back to their own Markdown rows and are excluded from the count. A `deck` fence plays mixed media in the Stage with captions and a progress rail.
- **Commander pages** — published HTML and local HTML paths open in a hub sandbox with access to adjacent assets. An `html live` fence runs in the reply sandbox without an upload. The hub streams local video, audio, SVG and AVIF.
- **Broadcast** — the operator previews the live supervisors they can reach, sends one message, and sees a status for each session. An enrolled machine exposes Broadcast recipients only to devices in the same account.

## Primary Journeys

1. The operator launches `cas`, chooses an epic, and staffs workers. Each worker takes a task lease, proves its delivery, and pushes the branch for landing.
2. A reviewer runs `cas qa impact`, walks the affected journeys on the candidate build, and checks the ledger with `cas qa ledger check` before submitting verdicts. For Android, the reviewer leases a headless emulator with `cas qa android lease`, uses the numbered UI index or a YAML recipe, and hands in the evidence bundle. `cas qa android check-release` checks release source or an APK for test-only flags. Post-release checks exercise the released build.
3. An agent uses `cas serve` to find tasks, memories, rules, skills and source-linked knowledge while it works.
4. In Commander's New session sheet, the operator picks a paired machine and project, then launches a session or opens its existing supervisor. The Accounts view shows login and usage by machine and provider.
5. With a scene loaded, the operator presses Ctrl+Alt+A to hide the panels in Tank Mode or sets an idle timer in Appearance. A tap or key brings the panels back. A new request focuses the asking conversation’s visible thread or its Needs you shortcut.
6. A delivery author uses `cas deliverable` to collect before/after evidence or the `cas-walkthrough-video` skill to turn a scripted demo into an audited video.
7. The operator invokes the builtin `finish` skill to stop session-owned background work and save a handoff.

## Authoritative Sources

- Product entry points and workspace structure in `README.md`, `cas-cli/docs/ARCHITECTURE.md` and `.claude/CODEMAP.md`.
- Domain records in `crates/cas-types/src/task.rs`, `crates/cas-types/src/agent.rs`, `crates/cas-types/src/entry.rs`, `crates/cas-types/src/rule.rs` and `crates/cas-types/src/skill.rs`.
- Launch flags in `cas-cli/src/cli/factory/args.rs`, factory orchestration in `crates/cas-factory-runtime/src/` and MCP tools in `crates/cas-mcp-server/src/tools/`.
- Commander machine routes in `crates/cas-hub/src/server.rs` and browser journeys in `hub-web/src/launch-session.ts`, `hub-web/src/pairing-scopes.ts` and `hub-web/src/supervisor-controls.ts`.
- Commander theme previews, offline workers and Tank Mode in `docs/design/hub-web/agent-themes.md`. Local image access in `docs/design/hub-web/visual-replies-threat-model.md`.
- Commander Stage in `hub-web/src/stage.ts`, page serving in `crates/cas-hub/src/server/artifact_views.rs` and Broadcast in `crates/cas-hub/src/server/broadcast.rs`. The [codemap](../.claude/CODEMAP.md#factory-runtime-commander-and-slack) points to the studio and reply modules.
- QA registry in `crates/cas-factory-ops/src/qa_registry.rs`, QA workflow in `crates/cas-workflow/src/qa_impact.rs`, `crates/cas-workflow/src/qa_ledger.rs` and `crates/cas-workflow/src/qa_post_release.rs`, and journey declarations in `docs/qa/journeys.yaml`.
- Android QA commands in `cas-cli/src/cli/qa_android.rs` and instructions in `cas-cli/src/builtins/skills/cas-android-qa/SKILL.md`.
- Report evidence in `crates/cas-delivery/src/deliverable/` and narrated demos in `cas-cli/src/builtins/skills/cas-walkthrough-video/SKILL.md`.

<!-- cas:project-overview
# Product paths the G6 park gate and overview freshness watch. Keep when regenerating.
domain_paths = ["crates/cas-types/src/task.rs", "crates/cas-types/src/agent.rs", "crates/cas-types/src/entry.rs"]
watch_dirs = ["cas-cli/src/cli", "cas-cli/src/builtins/skills", "crates/cas-types/src", "crates/cas-mcp-server/src/tools", "crates/cas-factory-runtime/src", "crates/cas-hub/src", "crates/cas-workflow/src", "crates/cas-delivery/src/deliverable", "hub-web/src"]
-->
