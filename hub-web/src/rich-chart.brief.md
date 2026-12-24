# Commander chart fences

A supervisor can show how CI durations changed across seven days, compare stage durations, or show what a run is made of, without leaving the reply. The title states the finding, axes name the unit, and the adjacent data table preserves every exact value.

| Kind | Shows | Shape |
| --- | --- | --- |
| `line` | change over ordered categories | `labels` and `series[].values` |
| `bar` | categories compared from a zero baseline, grouped | as `line` |
| `area` | change, with the volume under it | as `line` |
| `stacked` | parts of each category's total, as stacked bars | as `line`; no negative values |
| `scatter` | how two measures relate | `series[].points` as `[x, y]` pairs; no `labels` |
| `donut` | parts of one whole | up to 8 `labels` and one series; no negative values |
| `sparkline` | the shape of several signals, one row each on its own scale, with the last value | as `line` |

Every kind takes `kind`, `title`, `xLabel`, `yLabel` and 1–8 uniquely named series; `labels` are 1–256 unique names and a scatter series holds 1–256 points. The dialect is JSON only and at most 64 KiB. A v1 line or bar fence reads unchanged. Invalid or oversized fences retain the original selectable code.

The chart is drawn in CSS pixels at the width of its figure and redrawn when that width changes, so it fills a phone bubble, a desktop bubble or a full-bleed stage with type at one size. The figure carries `data-stage-kind="chart"` and is built by one call, `chart(document, source)`.

Moving a pointer or finger across the chart, or focusing it and pressing the arrow keys, Home or End, shows the values there in a mono, tabular line under the plot: every series at that category, the nearest scatter point, or a slice with its share.

Series take their colour from the theme's evidence and emphasis roles (`--ink-mid`, `--color-verdict`, `--color-action`, `--ink`, then mixes of those) in fixed order. Colour never carries identity alone: line and scatter series each have a mark shape and dash, sparklines name their rows, bars, stacks and slices are numbered in drawing order in the key, and a donut slice carries that number. Value axes run between round bounds in even steps. No categorical palette or chart dependency is added. The renderer uses DOM SVG nodes and reads no source markup as HTML.

Chart previews load only after a chart fence; the code frame's Source and Copy controls preserve the original text. Long category labels have full titles and remain exact in the data table, which scrolls inside the figure when it has many series or rows.

Design: `hub-web/DESIGN.md`. The chart uses Commander typography, spacing and semantic colors within the existing code frame; it adds no separate brand treatment.

## Visual proof

The existing HUB-J22 rich-content journey includes four chart parts (1280×800 and 390×844, light and dark). Set `REPLY_CHART_QA` to the task artifacts directory to retain eight line/bar screenshots there. It checks lazy loading, readable source fallback, keyboard table access, exact values and page/figure width. The unit contracts in `rich-chart.test.ts` cover v1 compatibility, every kind at eight series and 128 points, the readout, redrawing to a new width, and malformed, unsupported and oversized inputs. Execution logs, screenshots and the evidence ledger belong in the task artifacts directory.

## Critique

The score below is for the v1 line and bar captures; the kinds added since have not been scored.

Scored by cosmic-jaguar-47 on 2026-12-10 after inspecting all eight chart captures from implementation tip `4e9f1c6c7958f72deadfcc6d614f88569637f5a2`. The scoped run passed 24 unit tests across the chart and existing markdown renderer files, plus four chart journey parts. The first browser attempt could not launch because its Chromium version was absent; installing the matching Playwright browser resolved that fixture failure. No runtime assertions were weakened.

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | The chart stays in Commander's source/copy reading frame, with house type and evidence/verdict roles. |
| Fit | 4 | The descending CI lines support the title; grouped bars expose the largest stage with a zero baseline. |
| Hierarchy | 4 | Claim title leads, then quiet axes and marks, series identity, and exact values behind one disclosure. |
| Craft | 4 | All eight captures show whole titles, axis labels and legends with no observed overlap or clipping; browser width checks pass. |
| Accessibility | 4 | Accessible chart name, keyboard-operated table, exact values and shape/position series cues pass; forced colors and print remain unexercised. |
