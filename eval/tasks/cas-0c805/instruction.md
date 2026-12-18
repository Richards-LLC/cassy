# Bug Report: Live Codex supervisor refused task changes and `whoami` as ended during an active turn

## Observed Symptom

During a continuous Codex supervisor turn immediately following read-only native child activity, `task notes` succeeded, and then `task request_changes` and `coordination whoami` both failed with:

> `-32600 Ended supervisor requires a new SessionStart`

There was no operator stop, no supervisor termination, and no `agent_session_ends` row recorded for the supervisor. Calling `coordination session_start` once restored the exact same active agent ID with its original `registered_at`, after which the same `request_changes` call succeeded.

## Background

When a Codex supervisor starts, its main MCP core pins the agent registration row committed by the `SessionStart` hook (which records the harness process itself with no parent PID). Later in the turn, when a native child makes its first tool call, a sibling MCP backend under the same live harness incarnation re-registers the inherited session with the harness recorded as its parent PID (`ppid`). After that sibling re-registration, the main supervisor core falsely treats itself as retired/ended.

## Expected Behavior

1. **Hook-pinned supervisor continuity beside a live sibling transport:** Both a hook-pinned supervisor core (row recording the harness itself, `ppid = None`, with harness PID start time) and an MCP-pinned supervisor core (row recording `ppid = Some(harness)` with parent start time) MUST retain active MCP identity (`get_agent_id()` and `registration()`) when a live sibling transport under the exact same harness incarnation and conversation re-registers the session.
2. **Strict retirement & incarnation boundaries preserved for both pin forms:**
   - A sibling/successor whose harness PID or start-time fingerprint does NOT match the pinned harness incarnation MUST be refused.
   - Once a session end is recorded in `agent_session_ends`, calls MUST be refused immediately and remain refused even after the sibling exits.
   - A successor registered in a later `registered_at` epoch (even if stale) MUST never be revived.
   - Another machine's agent row MUST remain refused.

## Scope

Trace the supervisor registration/continuity guard in the MCP server, apply the minimal surgical fix, and add focused regression coverage.
