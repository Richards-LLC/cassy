# Brand kit

Set `HITCHHIKER_HUB` and pull first, as in [SKILL.md](../SKILL.md). Then validate and push.

This records the brand guide that lives in the project's repository. To make one, use [cas-brand-guide](../../cas-brand-guide/SKILL.md).

```bash
hitchhiker brand-guide set <slug> --pdf <checkout>/brand-guide/brand-guide.pdf --title "<name>" --version <version> --source brand-guide/brand-guide.pdf
```

- `--pdf` renders page 1 as the cover and computes the digest. It needs `pdftoppm`.
- Without a PDF, pass `--thumbnail <file>`, a WebP or PNG 320 pixels wide and at most 512 KB, and `--digest sha256:<hash>`.
- `--source` is a link, or a path in the project's repository.
- An option you leave out keeps its value. Run it again with `--pdf` and the new `--version` whenever the guide changes.
- `--sync-push` also commits and pushes this project's entry and cover, in place of the separate push. It refuses while other hub files have changes to push.

`hitchhiker brand-guide clear <slug>` removes the record and its cover.
