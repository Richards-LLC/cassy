# Cassy document guide

The brand guide for Cassy's own documents: reports, progress updates and statements of work. It sets Commander's Strata identity for paper and shows it in three examples built from real Cassy records.

> **Review gate:** These documents are internal. The examples are samples: the SOW's hours and prices are **ILLUSTRATIVE**, and nothing here is shared before a person has reviewed the rendered PDF.

## What lives here

| Path | What it is |
| --- | --- |
| [`DESIGN.md`](DESIGN.md) | Document design in the DESIGN.md format, `project: cas-src`. Inherits [`../DESIGN.md`](../DESIGN.md) whole and adds page, folio, status and review rules. No palette of its own. |
| [`brand-guide.pdf`](brand-guide.pdf) | The guide, 10 US Letter pages: readers and principles, name and mark, colour roles with measured contrast, type scale, page template and parts, voice, examples, limits and open decisions. |
| [`examples/delivery-report.pdf`](examples/delivery-report.pdf) | Delivery report: judge a delivery. The guide-first resolver on the brand-guide epic, with requirement ledger, before and after, and receipts. |
| [`examples/client-update.pdf`](examples/client-update.pdf) | Progress update: see progress. December 2026 from the CHANGELOG: 87 versions, 1,356 entries. The file name follows the shared suite layout; Cassy has no clients. |
| [`examples/sow.pdf`](examples/sow.pdf) | Statement of work: decide what to approve. Releasing guide-first branding, with acceptance checks, rounds, an ILLUSTRATIVE estimate, assumptions and a blank approval block. |
| [`src/`](src/) | Editable sources: `<name>.html` drafts (what the PDFs are built from), `<name>.md` reading copies with the same words, `shared.css`, `build.sh` and `data/` (the CHANGELOG tally behind the progress update). |
| [`assets/evidence/`](assets/evidence/) | Page images the documents embed, rendered from committed PDFs by `build.sh`. |

## Rules in brief

1. **Strata only.** Colours, faces and radii are `var(--role)` values the resolver declares from `hub-web/`. Never type a hex value into a document stylesheet.
2. **Verdict first.** The top of page 1 holds the conclusion and its figure; then evidence; then provenance with commits and commands.
3. **Status is a word with a shape.** Met is a filled dot, Partial a half dot, Gap an open ring, Open a dashed ring. Never colour alone.
4. **Every number is traceable.** Each figure names its source; estimates say so; a check that did not run says where it runs.
5. **Internal only, nothing private.** No client names or data, Slack text, credentials or home-directory paths.
6. **Print.** US Letter, 15 mm margins, light set, backgrounds printed, folio on every page from `cas deliverable finalize`.

## How documents find this guide

`cas deliverable brand` and `cas deliverable finalize` resolve the target's `brand-guide/` first, then its `DESIGN.md` chain. That resolver is on the brand-guide epic branch (`crates/cas-delivery/src/deliverable/assets/brand.py`) and not yet in a release: cas 5.36.0 still resolves the root `DESIGN.md`. For Cassy both paths give the same 150,732-byte stylesheet, because this guide overrides nothing; only the receipt differs. Check it at the epic head:

```bash
python3 crates/cas-delivery/src/deliverable/assets/brand.py --root . --audience customer \
  --defaults cas-cli/src/builtins/skills/design-spec/references/design-tokens.json
```

The receipt names `brand-guide/README.md` (`found_by: repo`) and `brand-guide/DESIGN.md` (`found_by: brand-guide`). In a checkout with `.cas/config.toml`, `project` reads `cas-src`.

## Rebuild

From the repository root, with `cas`, `python3` (with `pymupdf`), `pdftoppm` and the `hub-web` Playwright install:

```bash
brand-guide/src/build.sh [OUT_DIR]
```

It copies `src/shared.css` into each draft, confirms the brand resolves from Strata, runs `cas deliverable finalize --audience internal --pdf letter` for each document, writes the PDFs here and re-renders `assets/evidence/`. Finalized HTML, receipts and page checks go to `OUT_DIR` (a new temporary directory by default), never into the repository. Inside the macOS worker sandbox, `cas` needs the single-process print retry from f8849f2343, which is on main but not yet released.

Edit a document in its `.html` draft and keep its `.md` copy in step. To refresh the progress update's numbers:

```bash
git show <commit>:CHANGELOG.md | python3 brand-guide/src/data/changelog-tally.py
```

## Before anything is shared

- [ ] Every page rendered and read: no clipped text, orphaned heading or empty page.
- [ ] `pdffonts` shows the embedded Inter and JetBrains Mono subsets, plus the printing machine's mono face for the folio (Chromium's footer cannot use the page's inlined faces; Menlo on macOS). No other face. `pdftotext` matches the source wording.
- [ ] Each finalize receipt shows `brand_source: design-md-css` with no findings, dropped images or bounds findings.
- [ ] Sample numbers still carry ILLUSTRATIVE, and the approval block is blank.
