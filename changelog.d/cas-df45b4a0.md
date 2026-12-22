### Changed — Developer builds

- **What reviewing a delivery reads has one home** — Was: a delivery's verdicts, the ruling its repeated rejections owe, its failing tests and its recorded proof lived in the MCP server, and the daemon, the hooks and the worker queue reached them through 14 functions the application filled in. Now: they live in `cas-review-facts`, a small library the daemon and the MCP server call directly, under the same strict review as before. The review engine and its prompt are unchanged.
