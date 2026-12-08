# Brief: harness-unhobbling-audit.html

Type × audience: audit × practitioner (the supervisor and the operator approving the cuts).

## Plan alignment (section 0)

The spike asked for five things:

- a ranked removal table with measured cost per row;
- a named boundary for each keep;
- the top ten removals with their savings;
- the three riskiest cuts with before and after checks;
- raw audit outputs, with nothing changed.

The markdown carries all five. Two narrowings are named in the report:

- Tokens per task by role cannot be computed, because 93% of turns carry no task id.
- The Quality phase's share of verifier spend is not separable, so that row is labelled a hypothesis.

## Single idea

Cassy's cost is in holding finished work at the door, not in the models doing it. A fix that took 8 minutes spent 202 minutes reaching main.

## Hero form

The hero is one horizontal bar of the close-button fix's 202.2 minutes, split into its measured buckets. The visual and QA hold is the only mark in the accent.

The bar's shape is the claim. The work is a sliver at the left edge, and the hold fills most of the length before any number is read.

## Emotional register

Sober and accountable. The register comes from these choices:

- the verdict line in the display face, with its second sentence in verdict italic;
- one accent, used only for the hold segment;
- no status reds, because this is a budget audit, not an outage.

## Distinctive move

The held minutes and their share are printed in large mono numerals directly under the accent segment. That number reappears as the "Visual-evidence and QA holds" row in the figure data and as rank 1 in the cut table.

## Deliberately omitted

- **No KPI card row.** The headline counts (2,560 refusals, 42% invalidated dispatches) stay in the answer bullets, where each sits next to its meaning.
- **No chart per gate code.** The ranked table is the ledger. A bar per code would rank by refusal count, and refusal count is not the saving.
- **No raw audit text.** It lives in the task artifacts directory. The report links to it but does not inline it.

## Critique

Renders reviewed with a headless Chromium shell:

- 1280×800, light and dark;
- 390×844, light and dark;
- A4 PDF print, 7 pages.

| Dimension | Score | Evidence |
|---|---|---|
| Argument visible above the fold | 4/5 | The verdict line and bar fit in the first screen at both sizes. On a phone, the figure-data table pushes the bullets below the fold |
| Hero shape is the claim | 4/5 | The sliver against the 71% block reads without labels. The verifier segment is unlabelled in the SVG and appears in the figure data instead |
| Provenance | 5/5 | The figure caption names the query and database. The footer section gives the commit, window and verbatim query files |
| Brand fidelity | 4/5 | Hub tokens are inlined and roles are mapped from DESIGN.md. Fonts fall back to system faces; the woff2 files are not inlined, to keep the file at 59 KB |
| Copyability and access | 4/5 | Real tables with scoped headers and captions. The SVG has a title and description. Wide tables scroll inside a focusable region on a phone |
