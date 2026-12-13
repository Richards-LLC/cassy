---
name: cas-browser-audit
description: Audit a Cassy project's browser workflows for tool choice, costly calls, missing guardrails and flaky scripts. Route each workflow to guarded agent-browser or Playwright.
metadata:
  managed_by: cas
---

# Browser workflow audit

1. From the project root, inventory browser commands and their consumers in package scripts,
   CI, test configs and specs, capture and inspection scripts, MCP registrations and QA docs.
   Trace wrappers to what they run. Record each workflow's entry point, target, required browser
   capabilities and evidence output with `path:line` receipts. Mark categories with no source
   match as absent from the inventory and name the paths searched.
2. For each candidate for agent-browser, read the agent-browser row in `cas doctor` or run
   `cas integrate agent-browser verify`. Check `.cas/agent-browser/settings.json` for reviewed
   `allowedDomains` and a bounded `maxOutput`, and `.cas/agent-browser/policy.json` for a
   deny-by-default policy that permits the needed actions and keeps `close` available. Flag raw
   CLI or MCP callers because they do not inherit the managed policy. For Playwright, check the
   resolved target, network and auth controls in [cas-playwright-tests](../cas-playwright-tests/SKILL.md).
3. Flag repeated full MCP snapshots, saved snapshots read back into context, and schemas loaded
   solely for simple interactions. Cite counts or comparable output sizes where available and
   label unmeasured candidates. Look for fixed waits used as readiness checks, unstable selectors,
   and shared browser state in ad-hoc scripts. Cite the failing run for confirmed flakes and label
   source-only risks. Move recurring checks with an observable outcome into the existing Playwright
   suite using a user-visible assertion and a condition-based wait.

## Choose the tool per workflow

| Workflow | Route |
| --- | --- |
| Exploration, quick smoke and live-page inspection | Guarded agent-browser for a few navigations, interactive snapshots and clicks on a reviewed target. |
| Forms | Guarded agent-browser to inspect controls and try authorized clicks. Use Playwright for typing, uploads, submission and verified outcomes. |
| Authenticated admin inspection | Guarded agent-browser for read-only inspection when the managed session already has authorized access. Use the project's Playwright persona when login or storage state is required. |
| Scraping and inspection | Guarded agent-browser for small reads visible in the interactive snapshot. Use Playwright for structured extraction, pagination or waits. |
| Screenshots and PDFs | Playwright for actual capture, including viewport and evidence requirements. |
| Committed CI regression, trace debugging, network interception, complex waits and Firefox/WebKit | Playwright using the project's existing suite and configuration. |

## Use the guarded CLI

When setup is needed, run `cas integrate agent-browser init`, then
`cas integrate agent-browser verify`. The default hosts are `localhost` and `127.0.0.1`.
Review any additional hostname before adding it to the project's allowlist. The managed
entry point drives a headless session with four commands:

```sh
cas integrate agent-browser run open http://localhost:3000/
cas integrate agent-browser run snapshot -i
cas integrate agent-browser run click @e1
cas integrate agent-browser run close
```

Use a reference from the latest snapshot and refresh it after navigation. Close the session when
finished. If the workflow needs commands beyond this interface, route it to Playwright through
the project's existing controls. Use shell commands for compact exploration when shell access
is available. For an existing MCP-only workflow, record its own policy and any guardrail gaps.

## Report

Write one row per workflow with **Workflow | Source and current tool | Recommended tool and reason |
Finding | Next change**. Include findings for guardrails, output cost and flaky steps, or state
what the inventory could establish. Name the file or command to change and the evidence that should
still be produced. Preserve existing CI coverage and [delivery QA evidence](../cas-qa-craft/SKILL.md).
Keep a single owner for each existing test or capture.
