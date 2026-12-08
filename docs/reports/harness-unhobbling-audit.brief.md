# Brief: harness-unhobbling-audit.html

Type: audit.

Audience: practitioner (the supervisor and the operator approving the cuts).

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
| Distinctiveness | 4 | One bar whose accent block and large held-minutes numeral carry the claim; no KPI row, no generic chart grid |
| Fit to argument | 5 | The sliver against the 71% block is the argument (work is small, holding is large) and reads before any label |
| Hierarchy | 4 | Verdict line, then the bar, then answer bullets, then the ranked table; at 390 px the figure-data table pushes the bullets below the fold |
| Craft | 4 | Hub tokens inlined and roles mapped from DESIGN.md; system font fallbacks instead of inlined woff2, keeping the file at 59 KB; verifier segment labelled only in the figure data |
| Accessibility | 4 | SVG has title and description; real tables with scoped headers and captions; wide tables scroll inside focusable regions; colour paired with direct labels |
