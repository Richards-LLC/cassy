# Commander chart fences

A supervisor can show how CI durations changed across seven days, or compare stage durations, without leaving the reply. Lines show change over ordered categories; grouped bars compare categories from a zero baseline. The title states the finding, axes name the unit, and the adjacent data table preserves every exact value.

Marks use the existing theme's evidence (`--ink-mid`) and verdict (`--color-verdict`) roles in fixed series order. Line shape/dashes and grouped-bar left/right labels repeat identity without relying on color. No categorical palette or chart dependency is added. The renderer uses DOM SVG nodes and reads no source markup as HTML.

The dialect is JSON only, with at most 24 points per series and two series. Invalid or oversized fences retain the original selectable code. Chart previews load only after a chart fence; the existing Source and Copy controls preserve the original text. Long category labels have full titles and remain exact in the data table.

Design: `hub-web/DESIGN.md`. The chart uses Commander typography, spacing and semantic colors within the existing code frame; it adds no separate brand treatment.

## Visual proof ownership

Not yet visually verified. Per the assignment's no-local-Playwright constraint, the supervisor/QA owns execution and visual critique at the delivered tip. The existing HUB-J22 rich-content journey now includes four chart parts (1280×800 and 390×844, light and dark). Set `REPLY_CHART_QA` to the task artifacts directory to retain line and bar screenshots there. It checks lazy loading, readable source fallback, keyboard table access, exact values and page/figure width. No visual quality score is claimed before those images are inspected.
