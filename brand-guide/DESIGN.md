---
version: "1.0"
project: cas-src
name: Cassy
description: How Cassy's own reports, progress updates and statements of work wear Strata on paper. Inherits the root DESIGN.md whole; adds page, folio and status rules and no palette.
inherits: ../DESIGN.md
---
## Overview

This is the document design for Cassy (project `cas-src`). `cas deliverable brand` and `cas deliverable finalize` resolve `brand-guide/` before any other design file, so every Cassy report, progress update and statement of work reads this file first.
It inherits [the root DESIGN.md](../DESIGN.md) without overriding a colour, a face or a radius, so a Cassy document carries Commander's Strata identity: a quiet page, opaque cards stepped by tone, one blue accent, Inter prose and JetBrains Mono figures. What this file adds is the paper: the page template, the folio, the status words, the evidence frame and the review rules. The full guide is [brand-guide.pdf](brand-guide.pdf); its source is [src/brand-guide.md](src/brand-guide.md).
Readers are internal: the operator who approves, the contributor or reviewer who checks, and the agent that resumes the work later. A Cassy document is never client-facing; client documents wear the client product's own `brand-guide/`.

## Colors

- No colour is declared here. Roles come from the root `maps` and resolve to the hub's light set in print. Measured on the light set: `ink` on `surface` 15.65:1, `ink-muted` on `card` 5.81:1, `verdict` on `surface` 7.77:1, `on-emphasis` on `emphasis` 7.21:1, `line-strong` on `surface` 4.28:1.
- `verdict` marks the one decisive figure or phrase per page; it is never a status.
- Status is a word with a shape: `good` with a filled dot is Met, `warning` with a half dot is Partial, `danger` with an open ring is Gap. Never colour alone.
- `line` (1.47:1 on `surface`) only separates; any line that carries meaning is `line-strong`.

## Typography

- Faces are the hub's: Inter (variable, 100–900) for display and prose, JetBrains Mono (100–800) for eyebrows, identifiers, figures and the closing block. Both are vendored OFL 1.1 latin subsets, inlined as data URIs. No other face in the page, no network font. The one exception is the folio: it asks for `font-mono`, but Chromium's page footer cannot load the page's inlined faces, so it falls back to the machine's own monospace (Menlo on macOS).
- Print scale (Letter, 15 mm margins): title 26pt/1.1 at 400; section heading 15pt at 600; sub-heading 11pt at 600; body 10pt/1.5; caption 8.5pt/1.4 in `ink-muted`; eyebrow 7.5pt mono 600 uppercase, .08em tracking; table 8.5pt with mono 7pt headers; figures mono 500 tabular.
- Strata ships no italic face. The browser slants Inter for the one verdict phrase; use italic nowhere else.

## Layout

- US Letter portrait, 15 mm margins, printed by `cas deliverable finalize --pdf letter`. The content column is 7.3 in wide; prose holds 68ch or less.
- The page template: page 1 opens with the lockup line (Cassy tile and product name, then the document type and date in a mono eyebrow) above the verdict hero. Every page, the cover included, carries the folio at the foot: the document title on the left and `n / N` on the right, 7px in `ink-muted`, set in the `font-mono` stack (it prints in the machine's monospace; see Typography). There is no running header.
- Reports and updates flow: sections continue on the same page and nothing breaks inside a card, row, figure or the closing block. The guide alone starts each part on a new page.

## Elevation & Depth

- Depth is tone only: page `bg`, then the hero and section cards on `surface`, then tiles and code wells on `card`. No shadow, blur or gradient in any document. Backgrounds print exactly.

## Shapes

- `radius-panel` 16px for the hero and section cards, `radius-tile` 10px for tiles and evidence frames, `radius-chip` 6px for chips, note panels and code wells.
- Rules: `line` 1px between rows, `line-strong` for totals, table heads and the rule above the closing block, a 3px left rule on note panels and code wells.

## Components

- **Lockup line.** The `brand-mark` tile at 26px beside "Cassy" in `font-display` 500 at 18px, then the mono eyebrow. Page 1 only.
- **Verdict hero.** Eyebrow, the verdict sentence as the title with its decisive phrase in `verdict`, then the outcome strip or the lead figure, then a metadata row in mono.
- **Outcome strip.** One cell per requirement: shape, `R1 · Met (measured)` in mono, then a few plain words. Partial cells take a dashed top rule.
- **Ledger.** Mono uppercase head, `line` row rules, `line-strong` closing rule, right-aligned tabular figures, a caption naming the source.
- **Was → Now.** Was on `card` in `ink-muted`; Now on `surface` with a 2px inset `action` edge.
- **Evidence figure.** Image in a `radius-tile` frame edged with `line`, caption below naming what it shows, where it came from and when.
- **Illustrative stamp.** Any estimate or sample price carries the word ILLUSTRATIVE in a `warning` chip beside it and in the section heading.
- **Approval block.** Ruled rows for name, role, decision and date, left blank until a person signs.

## Do's & Don'ts

- ✅ Resolve the brand with `cas deliverable finalize --root <cassy checkout>`; inline the faces and use `var(--role)` everywhere.
- ❌ Never type a hex value into a document stylesheet or add a palette here; a missing colour becomes a hub token first.
- ✅ State the verdict first, then the evidence, then the provenance with the commit and the command.
- ❌ Never put client names, client data, Slack text, credentials or home-directory paths in a Cassy document.
- ✅ Label every estimate as an estimate and every sample price as ILLUSTRATIVE.
- ❌ Never distribute a document before a person has reviewed the rendered PDF.
