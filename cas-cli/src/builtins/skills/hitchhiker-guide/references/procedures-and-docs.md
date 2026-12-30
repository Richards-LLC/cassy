# Procedures & Docs

Set `HITCHHIKER_HUB` and pull first, as in [SKILL.md](../SKILL.md). Then validate and push.

```bash
hitchhiker registry set-doc <slug> "<title>" <url> --status verified
hitchhiker registry remove-doc <slug> "<title>"
hitchhiker registry set-procedure <slug> "<title>" --summary "<when to use it>" --step "<first step>" --step "<second step>" --doc-url <url> --verified
hitchhiker registry remove-procedure <slug> "<title>"
```

- Status is `verified`, `broken` or `unverified`, which is the default. Open the link before you call it verified.
- The title is the key. The same title updates a doc link and replaces a whole procedure, so pass every step again. To rename one, remove the old title.
- Add a procedure for each thing a stand-in would need: restart, roll back, rotate a key, restore data. Pass `--verified` only after someone has followed the steps.
