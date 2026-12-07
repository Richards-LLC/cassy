---
name: cas-servers
description: Use when starting, inspecting, or stopping a long-lived local server, watcher, API stub, preview, or Playwright webServer.
metadata:
  managed_by: cas
---

# Long-running servers go through the registry

## Rules

1. **Always pass `task_id`.** An unattributed server is the thing this registry exists to end.
2. **Stop what you started**, especially anything `shared=true`. `server_stop` before you
   close your task, or name it explicitly in your handoff.
3. **One-shot commands do not belong here.** Builds, tests, migrations, scripts that exit on
   their own — run them normally and wait for them.
4. **Take every port from your range.** A worker's pane has `CAS_PORT_BASE` and `CAS_PORT_COUNT`
   (20 ports, never shared, kept across a recycle). Give `server_start` a `port` inside it; a
   port in another worker's range or one a live server of another owner expects is refused,
   naming the holder and a free port of yours. A fixed port outside the range is shared by
   every worker on the machine, so a second worker's stack stalls behind the first: make the
   project derive its ports from `CAS_PORT_BASE` (offset 0, 1, 2 …) instead of waiting.

## Not for

- Commands that finish by themselves (`npm run build`, `cargo test`, `pytest`).
- Anything you need the output of *right now* — the registry captures output to a log
  rather than returning it.
- Background work that is really a task: use a factory worker, not a server.
