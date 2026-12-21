# Brief: 2026-12-21-narrated-walkthroughs.html

Type: system and architecture explainer.

Audience: practitioner. Developers and engineering managers who already use Cassy.

Design source: `DESIGN.md@9f8633afb8`. The page uses its role tokens only, with the light set in print.

## Plan alignment

Originating request: a stand-alone technical PDF that answers one question. "How do we implement, configure, run and verify narrated walkthroughs in an existing Cassy project on macOS or Linux?"

Originating plan: GitHub issue #2959, phase 1, plus three approved additions: result validation, selective edits and optional subtitles.

The request is explanatory. Its success criteria are things the reader must be able to do, not thresholds. No pass or fail test was invented.

| Criterion from the request | Where the report answers it | Assessment |
| --- | --- | --- |
| Choose the right host | Section 1 host table, disk table, section 12 status table | Met for Linux x86_64. For macOS the answer is "not yet run", stated on the first screen. |
| Set up production dependencies | Section 1 dependency table, section 2 setup table, Kokoro start command, variables, preflight | Met on Linux, with one caveat the report states: install commands come from the skill file and were not rerun. macOS is unknown. |
| Run the example | Section 3 command, observed output, output tree, options, timings | Met. Run for this report on the verified host. |
| Adapt it | Section 4 complete manifest, validation rules, adaptation notes | Met. Rules are read from the runner's code. Loopback URL chapters and `scroll` are marked code only. |
| Verify results | Section 5 cue trace, section 6 click assertions and the three checking parties, section 9 audit thresholds and review files | Met. |
| Debug common failures | Section 10 failure table | Met. Four stops reproduced here, four by the runner's author, the rest read from the code. The report says which. |
| Ground the three additions in code and evidence | Sections 6, 7 and 8, each with an observed run | Met. |
| Separate verified runs from untested steps | Status marks in the host table, section 12, section 13 | Met. |
| Leave out viewing guidance, basic Cassy onboarding, private data and internal IDs | Whole report | Met. Host paths are replaced by `/path/to` placeholders. |

Plan verdict: the takeaway answers the question. One command produces an audited MP4, proven on one Linux x86_64 host and not yet run on macOS. The markdown and the HTML carry the same sentence.

Additional analysis, added by the author and separate from the verdict:

- Six portability gaps to close before relying on a Mac. Source: the runner's code and the hosts it has run on.
- No minimum CPU, memory or disk figure is given, because none has been established. Observed figures are labelled as one host's.

Neither addition changes the plan verdict.

## Single idea

A narrated walkthrough is one cue word carried through six stages. Every stage can stop the run, and only one Linux host has carried a cue to the end.

## Hero form

System flow. Six stages on one line, each showing what the cue word `first` is at that stage and what the stage hands on.

The shape is the claim. One line runs from manifest to audit, and the same cue sits at every node with a real value from the reference run. A reader sees the pipeline and one worked example at once.

Other forms, each with its reason:

- **Host comparison table.** Two platforms against the same requirement rows. A table is right because the reader compares cell to cell.
- **Vertical trace.** The same cue with its times, because order and timing matter in section 5.
- **Evidence figure.** The runner's own `sync-strip.png` from the reference run.
- **Three-party split.** Three adjacent panels for the capture stage, the audit and the reviewer. Only the reviewer's panel is outlined in the action colour.
- **Reuse matrix.** Runs against beats, filled where work was redone.
- **Component map by owner.** Grouped boxes with labelled interfaces, because ownership is the question in section 11.

## Emotional register

Exact and unhurried, like a runbook. The register comes from these choices:

- mono type for every command, path and message;
- colour kept for the cue thread, the reviewer's panel, redone work and status marks, with everything else ink on surface;
- status marks that never rely on colour alone.

## Distinctive move

The cue thread. A verdict-coloured line with a dot per stage carries `first` across the first screen. It returns as the vertical spine of the trace in section 5, with the same dots.

## Deliberately omitted

- **No KPI row.** Run time, size and loudness sit beside the command that produced them.
- **No fabricated screenshots.** The only image is the runner's own output from the reference run.
- **No before and after pair.** There is no earlier version of the runner to compare with.
- **No viewing or playback guidance, and no Cassy onboarding.** The reader already has both.
- **No resource minimums.** None are established.
- **No page tint in print.** The PDF uses a white page so tables and code stay legible on paper.
- **No long scroll on screen.** Reference sections start closed, so the screen page stays near ten screens while the PDF keeps all 17 pages.

## Critique

On screen the page opens with the verdict, the pipeline, the host comparison, setup, the sample run and the click checks. Sections 4, 5 and 7 to 13, plus three sub-tables, are collapsible reference. They ship open in the markup, a small script closes them on screen, and print opens them all. One control opens every section. With scripts off the page is fully expanded.

Reviewed with headless Chromium:

- 1280×800 and 390×844, light and dark, with `visual-qa.mjs --strict`, as loaded: PASS, no findings;
- the same four runs on the fully expanded page with the script removed: PASS, no findings;
- first screens at both sizes in both schemes: no page overflow, verdict and flow above the fold;
- page height as loaded at 1280 px: 7,411 px;
- Letter PDF from `cas deliverable finalize`: 17 pages, every section expanded, no findings, every page image inspected;
- text extraction from the PDF returns the commands and the manifest intact.

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | The cue thread carries `first` through six stages on the first screen. Its echo, the trace spine in section 5, is one click away on screen and always present in print. |
| Fit to argument | 4 | The flow's one line with the same cue at every node is the pipeline claim. The host verdict still needs the headline sentence above it. |
| Hierarchy | 4 | Verdict sentence, then the flow, then a rule, then the three status notes a step down. At 390 px the status notes fall below the first screen. |
| Craft | 4 | Strict visual QA passes in both schemes at both sizes, collapsed and expanded. Seams in print: page 13 ends short because the component map needs a whole page, and the rules list splits into uneven columns. |
| Accessibility | 4 | Contrast, clipping and overlap checks pass in light and dark. Nothing is lost with scripts off or in print. Collapsible sections are native `details` elements, and wide tables scroll inside labelled, focusable regions at 390 px. Caveat: the PDF is not tagged. |

Scored by the report author on 2026-12-21. Floors hold. No second reader scored it.
