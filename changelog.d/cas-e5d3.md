### Fixed — Reviews

- **Codex reviewers can't silently lose their own wording** — Was: rewording a shared reviewer line could leave Codex with Claude's wording and no error. Now: a replacement that no longer matches a text it is meant for fails a test and stops the generator. Both name the line and the text.
