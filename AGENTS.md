<!-- CAS:BEGIN - This section is managed by CAS. Do not edit manually. -->
## Cassy: tasks, memory and context

Track work and knowledge in Cassy; tasks and memories persist across sessions.
Cassy's MCP tools are `task`, `memory` and `search`, named with your harness's prefix: `mcp__cas__` in Claude Code, `mcp__cs__` in Codex, `cas__` in Grok, `cas_` in OpenCode, `mcp_cas_` in Antigravity. Call them directly.

- `task`: action=create, start, close, ready.
- `memory`: action=remember.
- `search`: action=search.

Slack transport: use the `violet` skill and the Violet proxy for every Slack read (`violet.violet_read`) and post (`violet.violet_post`). Never use the Claude Slack connector or Codex Slack app.

Bug routing (`issues.repo` for project bugs; `issues.components.{cassy,violet,cloud}` for components): a Cassy defect that blocks your task: `system action=report_cas_bug`, refusal first in `actual`, then continue. It records the report locally and reaches GitHub only when the same refusal recurs, so never file per refusal, apology or workaround; in Cassy's source repo, find or staff a fix task.
Deliverables: use `cas-sow-delivery-report` for SOW deliveries, `cas-feature-report` for feature reports, `cas-release-notes` + `cas-release-report` for internal releases, `cas-client-report` for client findings, and `cas-customer-release-notes` for customer product updates; when setting up a new branded product, internal or client, staff its missing `brand-guide/` with `cas-brand-guide`; follow DESIGN.md and use real before/after pairs.
Release notes: when a merge reaches `staging` or `main` and docs/release-notes/RUBRIC.md exists, use the `cas-release-notes` skill and follow docs/release-notes/RUBRIC.md.
<!-- CAS:END -->

# Cassy source repository

`CLAUDE.md` imports this canonical file. Rust 1.88+, edition 2024.

- Build/check/test work: read [CONTRIBUTING](cas-cli/docs/CONTRIBUTING.md#build-and-test-policy). This repository has no CI: no test or check runs on a push, pull request or merge, so run the tests that cover your change. Park reads evidence and runs no checks.
- Module/store/hook work: [ARCHITECTURE](cas-cli/docs/ARCHITECTURE.md); navigation: [.claude/CODEMAP.md](.claude/CODEMAP.md).
- CLI/MCP/migration/skill changes: [CONTRIBUTING](cas-cli/docs/CONTRIBUTING.md).
- Bug diagnosis: trace the real handler or data and cite the confirming line or reproduced behavior before fixing; use `cas-diagnosing-bugs` for the loop.
- CAS runtime, verifier, hook, factory or builtin-skill bugs belong here, including incidents in downstream projects. Create an in-repo fix task.
- Releases and harness diaries: publication to Slack is mandatory; read [RELEASE_SLACK_RUBRIC](docs/RELEASE_SLACK_RUBRIC.md) before preparing either.
