### Changed — Developer builds

- **What landing a delivery reads has one home** — Was: a delivery's CI reading, its merge and close target, which commits are the task's own and the close facts recorded for it lived in the MCP server, and the workflow, delivery and factory crates reached them through 47 functions the application filled in. Now: they live in `cas-landing`, a small library those crates and the MCP server call directly, under the same strict review as before. The merge, close and worktree handlers stay in the MCP server. Nothing about how a delivery lands changes.
