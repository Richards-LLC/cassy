---
name: cas-brand-guide
description: Use when setting up a new branded product, internal or client, that has no brand-guide/README.md, or when its guide needs refreshing; not for the UI design file (design-spec) or a single client report.
metadata:
  managed_by: cas
---

# Brand guide

Give the target repository its own `brand-guide/`: the document rules, sources and sample PDFs
every later report wears. The project supplies the identity. This skill supplies the order of
work; [design-spec](../design-spec/SKILL.md) writes design files and `cas deliverable` renders.

```text
brand-guide/
  README.md          document rules, provenance, supplied files, open gaps
  DESIGN.md          document tokens, type and mark, inheriting the project's DESIGN.md
  assets/            copies of approved marks, fonts with their licences, cleared images
  sources/           {brand-guide,delivery-report,client-update,sow}.html, brand-guide.brief.md, built.txt
  rebuild             renders only the PDFs this project generates
  brand-guide.pdf
  examples/          delivery-report.pdf, client-update.pdf, sow.pdf
```

Every new product with its own identity gets one at setup, internal or client, even if no report
is planned: other tools read the theme. Before staffing it, the supervisor searches open tasks for
`brand-guide` and joins one already underway, then creates one task in that product's repository.
Write only in the repository the task names. A library, script or scratch repository without a
product identity needs no guide.

## Steps

1. **Read what exists.** Run `git status --short brand-guide/` and read any files there.
   - Uncommitted edits belong to someone: leave the folder alone and ask their owner to commit.
   - A committed guide is refreshed, never regenerated. Keep its layout, wording and extra files.
     Compare the source revisions in its README with `git log -1 --format=%h -- <source>`, then
     edit only what a changed source, a missing file or the request calls for, then follow steps
     5 to 7. If nothing does, report it current and stop.
   - A file the operator or a designer supplied is an original: a guide, an example, a
     `DESIGN.md`, a font or a mark. A PDF with no source here counts as supplied, and so does any
     file whose maker you cannot tell. Never overwrite, move or re-render an original. Follow its
     rules and list it as supplied in the README.
   - A supplied guide PDF stays the only guide. Wherever this skill says `brand-guide` source or
     PDF, make `document-supplement` instead, covering only what the original leaves out for
     documents, and link both from the README.
   - A supplied example fills its place in the set: write no source for it.

   Done when you can list each file as supplied, keep, edit or add.
2. **Establish the identity.** From the target repository or the operator, name the file behind
   each of these: product name, palette, typefaces and their licences, mark, and voice.
   - No `DESIGN.md`, but a token source exists: run `design-spec` first. With neither, the palette
     and typefaces are missing; `design-spec` would fill them with Petrastella's.
   - Tokens inherited from Petrastella identify the product only when it is Petra Stella's own.
   - Copy a mark; never draw, trace or generate one. A mark is approved when the product ships it
     or the operator says so.

   If any item has no source, write nothing. Record a blocker listing
   each missing item, where you looked and the file or answer that would supply it, then ask the
   operator. An operator may approve the name set in type as the mark; cite that approval as its
   source. Done when every item has a source path and revision, or the operator's answer.
3. **Write `brand-guide/DESIGN.md`.** Use the `design-spec` format with `inherits: ../DESIGN.md`
   (or the frontend app's path), `brand-mark` and only the values documents need to differ. Copy
   the approved files into `assets/` under names not already taken. Use a supplied
   `brand-guide/DESIGN.md` as it is, and list what it lacks as an open gap. For a mark set in type,
   leave out `brand-mark`. When the project keeps its colours in a CSS file, name that
   file in `source`, with `brand-guide/assets/fonts.css` for the `@font-face` rules and
   `--font-display`, `--font-body` and `--font-mono`, and fill `maps`. Each face needs exactly
   this form: `src: url("./fonts/<file>.woff2") format("woff2")`. Colours then stay in one place
   and every weight is embedded.

   Save this as `brand-guide/rebuild` and fill in its three settings:

   ```bash
   #!/usr/bin/env bash
   # Rebuild this project's generated PDFs: bash brand-guide/rebuild [--brand]
   set -euo pipefail
   cd "$(dirname "$0")/.."
   product="<product>"
   # Only PDFs with a source here. Leave out every supplied one.
   own="brand-guide delivery-report client-update sow"
   # The guide, plus every file its DESIGN.md inherits or names outside it.
   inputs="brand-guide DESIGN.md web/theme.css"

   built=brand-guide/sources/built.txt
   pdf() {
     case $1 in
       brand-guide | document-supplement) echo "brand-guide/$1.pdf" ;;
       *) echo "brand-guide/examples/$1.pdf" ;;
     esac
   }
   stamp() { echo "$(git hash-object --no-filters "$1") $1"; }

   # Stop at a PDF the last build did not write: it may be someone's original.
   for n in $own; do
     f=$(pdf "$n")
     if [ -e "$f" ] && ! grep -qsxF "$(stamp "$f")" "$built"; then
       echo "$f is not from the last build. If it was supplied, take $n out of own." >&2
       echo "If this project generated it, commit it, delete it and run this again." >&2
       exit 1
     fi
   done

   # Render from a copy holding only the inputs, so no other brand setting applies.
   out=$(mktemp -d "${TMPDIR:-/tmp}/brand-guide.XXXXXX")
   work=$(mktemp -d "$PWD/.brand-guide.XXXXXX")
   trap 'rm -rf "$work"' EXIT
   tree=$work/root # one level down, so ../DESIGN.md cannot reach the live file
   mkdir "$tree"
   tar -cf - $inputs | tar -xf - -C "$tree"
   wear=(--root "$tree" --surface brand-guide --audience customer)
   cas deliverable brand "${wear[@]}" --json | tee "$out/brand.json"
   [ "${1:-}" != --brand ] || exit 0
   for n in $own; do
     cas deliverable finalize "$tree/brand-guide/sources/$n.html" "${wear[@]}" \
       --author "$product" --pdf letter --out "$out/$n.html" --check-dir "$out/pages/$n"
   done

   mkdir -p brand-guide/examples
   for n in $own; do cp "$out/$n-Letter.pdf" "$(pdf "$n")"; done
   for n in $own; do stamp "$(pdf "$n")"; done > "$built"
   echo "pages: $out/pages"
   ```

   Then run `bash brand-guide/rebuild --brand`. Done when it exits 0, `design.path` is
   `brand-guide/DESIGN.md`, no warning names a missing file or a typeface that fell back, and
   `tokens.from` is that same file if you filled `maps`. `mark` is the
   approved file, or null for a mark set in type. If a file appears there instead, the project's
   `DESIGN.md` names one: ask the operator which is right.
4. **Write a source for each PDF in `own`.** One HTML draft each, keeping the `/*cas:brand*/`
   and `<!--cas:brand-mark-->` markers and relative asset paths. For a mark set in type, replace the
   second marker with the product name in `var(--font-display)`. These drafts are the editable source;
   keep no second copy of their text, and drop a skeleton's `Markdown source:` line. Write a [cas-ui-craft](../cas-ui-craft/SKILL.md) brief for
   the guide as `sources/brand-guide.brief.md`; the examples reuse its design move.

   | Source | Content |
   | --- | --- |
   | `brand-guide` | Mark use and misuse, palette with roles and contrast, type specimens, voice with real product phrases, cover, header, footer, table and figure patterns, each shown rather than described |
   | `delivery-report` | [cas-sow-delivery-report](../cas-sow-delivery-report/SKILL.md)'s contract and skeleton |
   | `client-update` | [cas-client-report](../cas-client-report/SKILL.md)'s rules: outcome first, then progress, next steps and requests |
   | `sow` | Scope, exclusions, deliverables with acceptance criteria, schedule, price, assumptions, sign-off |

   Examples show form, not history. Label each one "Illustrative example" on its first page and
   beside every invented price, date, name or result. Use no real client's data. Use a screenshot
   only if it is the product's; otherwise say no capture exists yet. An internal product keeps the
   same three samples, addressed to its own readers. Done when every unlabelled
   claim traces to a file in the repository.
5. **Render.** Run `bash brand-guide/rebuild`. It writes beside the guide only after every
   draft passes. Add `--allow "<word>"` to its `finalize` call when the text check refuses a word
   from the product's own vocabulary. Done when it prints the `pages` directory, a second run also
   succeeds and `git status --short` shows no change to a supplied file.
6. **Look at every page** in the printed `pages` directory. Fix clipped or stranded content, wrong
   or missing marks, fallback type and unlabelled invention in the source, then render again.
   For a new or redesigned guide, score the printed pages with the `cas-ui-craft` critique rubric
   in the brief; its screen checks do not apply to a PDF. Done when every remaining finding needs
   someone else, such as a corrected mark, and is listed as an open gap in the README.
7. **Write the README and commit.** State the document rules, a table of source path and revision
   for each identity item, the supplied files, `bash brand-guide/rebuild` and any open gaps.
   Commit the folder through the repository's normal review. Done when `git status --short brand-guide/` is empty and the
   operator has the PDF paths. Sending any of it to a client needs their explicit approval.
