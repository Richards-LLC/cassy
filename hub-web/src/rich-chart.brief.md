# Commander chart fences

A supervisor can show how CI durations changed across seven days, or compare stage durations, without leaving the reply. Lines show change over ordered categories; grouped bars compare categories from a zero baseline. The title states the finding, axes name the unit, and the adjacent data table preserves every exact value.

Marks use the existing theme's evidence (`--ink-mid`) and verdict (`--color-verdict`) roles in fixed series order. Line shape/dashes and grouped-bar left/right labels repeat identity without relying on color. No categorical palette or chart dependency is added. The renderer uses DOM SVG nodes and reads no source markup as HTML.

The dialect is JSON only, with at most 24 points per series and two series. Invalid or oversized fences retain the original selectable code. Chart previews load only after a chart fence; the existing Source and Copy controls preserve the original text. Long category labels have full titles and remain exact in the data table.

Design: `hub-web/DESIGN.md`. The chart uses Commander typography, spacing and semantic colors within the existing code frame; it adds no separate brand treatment.

## Visual proof

The existing HUB-J22 rich-content journey includes four chart parts (1280×800 and 390×844, light and dark). Set `REPLY_CHART_QA` to the task artifacts directory to retain eight line/bar screenshots there. It checks lazy loading, readable source fallback, keyboard table access, exact values and page/figure width. The two public-fence unit contracts also cover malformed, unsupported and oversized inputs. Execution logs, screenshots and the evidence ledger belong in the task artifacts directory.

## Critique

Scored by cosmic-jaguar-47 on 2026-12-10 after inspecting all eight chart captures from implementation tip `4e9f1c6c7958f72deadfcc6d614f88569637f5a2`. The scoped run passed 24 unit tests across the chart and existing markdown renderer files, plus four chart journey parts. The first browser attempt could not launch because its Chromium version was absent; installing the matching Playwright browser resolved that fixture failure. No runtime assertions were weakened.

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | The chart stays in Commander's source/copy reading frame, with house type and evidence/verdict roles. |
| Fit | 4 | The descending CI lines support the title; grouped bars expose the largest stage with a zero baseline. |
| Hierarchy | 4 | Claim title leads, then quiet axes and marks, series identity, and exact values behind one disclosure. |
| Craft | 4 | All eight captures show whole titles, axis labels and legends with no observed overlap or clipping; browser width checks pass. |
| Accessibility | 4 | Accessible chart name, keyboard-operated table, exact values and shape/position series cues pass; forced colors and print remain unexercised. |
