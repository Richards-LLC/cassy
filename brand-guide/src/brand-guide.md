Cassy Document guide · v1.0
cas-src · draft for review · 29 December 2026

![The Cassy mark: three interlocking ribbons on a violet tile.](../../hub-web/public/favicon.svg)

# Cassy documents: *the verdict first,* on one quiet page

How Cassy's reports, progress updates and statements of work look, read and prove what they say. Commander's Strata identity, set for paper: one accent, tone instead of shadow, Inter for words and JetBrains Mono for numbers.

- 01 Foundation: three readers, six principles
- 02 Identity: the name and the mark
- 03 Colour: thirteen roles, measured
- 04 Type: two faces, one print scale
- 05 The page and its parts
- 06 Voice: write this, not that
- 07 In use: examples, limits, open decisions
How rules are marked: **Must** no exceptions; **Should** break it with a reason; **Open** not decided yet.

- Applies to: reports, updates, SOWs

- Inherits: DESIGN.md → hub-web/DESIGN.md

- Paper: US Letter, 15 mm

- Readers: internal only

01 · Foundation

## Three readers, one record

A Cassy document is read by people who were not in the room. Each reader comes for one thing; the same page serves all three because it puts them in order: the verdict, then the evidence, then the trail.

**The operator decides** Approves, holds or asks for changes, often from page 1 alone.

- Needs first: The verdict, the status of each outcome, the one decision with a recommendation.
- Never give them: A narrative of how the work went.

**The reviewer checks** A contributor or a verifier who must agree with the verdict before it stands.

- Needs first: The requirement quoted, the evidence beside it, the commands that reproduce it.
- Never give them: A status with no receipt.

**The next agent resumes** Picks the work up weeks later with none of today's context.

- Needs first: Source paths, commit IDs, the markdown source and what was not run.
- Never give them: “Latest”, “recently” or a home-directory path.

### Six principles the documents keep

- **Verdict first.** The first screen and the top of page 1 hold the conclusion as a sentence and a figure. Nothing above it but the lockup line.
- **Was → Now.** Every change is told as what was true before and what is true now, in plain sentences.
- **Evidence is quiet.** Captions, receipts and provenance sit in muted ink and mono. They are there to be checked, not admired.
- **Nothing floats.** Depth is a step in tone. No shadow, blur, glow or gradient on any page.
- **Every number is traceable.** Each figure names its source and command; an estimate says it is one; a check that did not run says so.
- **One accent per figure.** The decisive mark is blue; everything else in the figure is neutral.

02 · Identity

## The name and the mark

Names as they appear in Cassy's README, CHANGELOG and receipts.

| Write | Means | Rule |
| --- | --- | --- |
| Cassy | The product: factory, context system and knowledge in one binary. | **Must:** The name in prose, always capitalised. Not “CAS”, which survives only in old headings. |
| `cas` | The command a reader types. | **Must:** Lower case, in mono, only when it is the command. |
| Commander | The hub web client whose Strata look these documents wear. | **Should:** Name it when a document shows its screens. |
| `cas-src` | The project ID in receipts and the brand guide's `project:` key. | **Must:** Provenance only, never in a headline. |

### The mark

![The Cassy tile at 64 pixels, its 16px clear space dashed.](../../hub-web/public/favicon.svg)
![The Cassy tile at 32 pixels.](../../hub-web/public/favicon.svg)
![The Cassy tile at 16 pixels, its minimum.](../../hub-web/public/favicon.svg)
Cassy

**Must:** Use `hub-web/public/favicon.svg`, the one asset for every scheme. Never rebuild it from the PNG.

**Must:** 16px minimum. Keep a quarter of the tile clear on every side.

**Should:** In the lockup, the tile sits beside “Cassy” in Inter 500, page 1 only.

### Five ways to break it

![The mark stretched wide.](../../hub-web/public/favicon.svg)

Stretched

![The mark recoloured grey.](../../hub-web/public/favicon.svg)

Recoloured

![The mark on the blue accent fill.](../../hub-web/public/favicon.svg)

On the accent

![The mark rotated.](../../hub-web/public/favicon.svg)

Rotated

![The mark with a drop shadow.](../../hub-web/public/favicon.svg)

Shadowed

03 · Colour

## Thirteen roles, one accent

Documents declare no colour of their own. Each role below is a variable the resolver maps from Commander's tokens; the values are the light set every PDF prints.

Light values resolved from `DESIGN.md@9f8633afb8` through `hub-web/DESIGN.md@dd3f064717`, read from the finalized HTML under print media.

| Role | Value | Its job | Never for |
| --- | --- | --- | --- |
| bg | #E5E9EF | The page. | A card. |
| surface | #F8FAFC | Hero and section cards, Now. | Inner tiles. |
| card | #DCE2EA | Tiles, Was, notes, code wells. | The page. |
| line | #C9D1DC | Rules between rows. | Text or any line that carries meaning. |
| line-strong | #6C7889 | Table heads, totals, the rule above the closing block. | Body text. |
| ink | #1A2029 | Text. | Fills. |
| ink-muted | #4A5564 | Captions, eyebrows, provenance. | The verdict. |
| verdict | #2149A8 | The decisive phrase or mark; links. | A status. |
| emphasis | #2450B8 | One lead tile, the Now edge, Must chips. | A row of tiles. |
| good | #256F37 | Met, with a filled dot. | Decoration. |
| warning | #774C00 | Partial, with a half dot; ILLUSTRATIVE. | Decoration. |
| danger | #A53024 | Gap, with an open ring; misuse. | Decoration. |
| series-neutral | #677283 | Every chart mark but the decisive one. | Text. |

### Contrast pairs, measured

Aa

**15.65:1** ink on surface

Aa

**5.81:1** ink-muted on card

Aa

**7.77:1** verdict on surface

Aa

**7.21:1** on-emphasis on emphasis

Aa

**4.73:1** good on card

Aa

**5.72:1** warning on card

Aa

**5.29:1** danger on card

Aa

**1.47:1** line on surface: never text

**Must:** Never type a hex value into a document stylesheet. A colour the hub lacks becomes a hub token first. Ratios are WCAG 2 relative luminance from the values above.

04 · Type

## Two faces, one print scale

Inter · variable 100–900

Aa 87

Verdicts, headings and prose. ABCDEFGHIJKLM abcdefghijklm 0123456789

JetBrains Mono · variable 100–800

Aa 87

Eyebrows, IDs, figures, provenance. 053299dc10 1,356 15.65:1

Both vendored as Latin subsets from @fontsource-variable 5.3.0 under the SIL Open Font License 1.1 (`hub-web/src/fonts/`) and inlined into every document. No network font and no third face in the page; the one exception is the folio: Chromium's page footer cannot load the page's inlined faces, so it falls back to the machine's own monospace (Menlo on macOS).

The print scale, set here at its real size.

| Role | Specimen | Spec |
| --- | --- | --- |
| Title | Reports resolve *the guide* | Inter 400 · 26pt/1.1 |
| Section | Every requirement and its evidence | Inter 600 · 15pt |
| Sub-heading | Checks run while review runs | Inter 600 · 11pt |
| Body | A report wears the target's guide first and records its revision. | Inter 400 · 10pt/1.5 |
| Caption | Source: CHANGELOG.md at 3512f7f8c8, counted with changelog-tally.py. | Inter 400 · 8.5pt |
| Eyebrow | 02 / 05 · Delivery report | Mono 600 · 7.5pt · caps .08em |
| Figure | 1,356 | Mono 500 · tabular |

**Must:** Headings stop at weight 600. **Should:** Italic marks only the verdict's decisive phrase: Strata ships no italic face, so the browser slants Inter.

05 · The page

## One template, printed by Cassy

[Figure: Page 1 of a Cassy document on US Letter, with six numbered parts.]

- **Lockup line.** The tile, “Cassy”, then the document type and date in a mono eyebrow. Page 1 only; there is no running header.
- **Verdict.** One sentence as the title, its decisive phrase in verdict blue.
- **Figure and metadata.** Glance tiles with one lead, or the outcome strip; then source, window, date and reader in mono.
- **Section cards.** Numbered “02 / 05” eyebrows above 600-weight headings. Ledgers are ruled, never boxed.
- **Was → Now and evidence.** Was on card, Now on surface with a blue edge; screenshots in a tile frame with a caption below.
- **Folio.** On every page, title left and “n / N” right in 7px muted ink, printed by `cas deliverable finalize` in the `font-mono` stack. Chromium's page footer cannot load the page's inlined faces, so it falls back to the machine's own monospace (Menlo on macOS). The last card closes with sources, commands and the markdown path.

**Must:** US Letter, 15 mm margins, light set, backgrounds printed. Nothing breaks inside a card's tile, a table row, a figure or the closing block. Reports flow; only this guide starts each part on a new page.

05 · The page

## The parts, as they render

Outcome strip · one cell per requirement

- **R1 · Met** Measured, with a receipt
- **R2 · Partial** Part proven, the rest named
- **R3 · Gap** Not met, with the reason
- **R4 · Open** Waiting on a decision

Glance tiles · one lead per document

**87** versions, the lead figure

**1,356** listed changes

**73%** fixes

**9** unreleased merges

Was → Now · Commander's bubble shapes

**Was:** CI waited for approval even when the queue was idle.

**Now:** It tests one pending merge while review runs.

Code well · commands and receipts

```text
cas deliverable finalize --audience internal \
  --root . --pdf letter brand-guide/src/sow.html
```

Note panel · one decision

**Decision:** release the resolver. **Recommendation:** yes, after review.

Status words and markers

Met (measured) Partial Gap Awaiting review Illustrative · Must · Should · Open

Ledger · ruled, mono head, tabular figures

Example ledger. Source named in the caption, always.

| Area | Entries | Share |
| --- | --- | --- |
| Factory | 453 | 33.4% |
| Commander | 222 | 16.4% |
| All areas | 1,356 | 100% |

06 · Voice

## Write this, not that

Facts first, short, plain. Numbers before adjectives. The reader should be able to act on page 1 and check everything after it.

Lines from the three examples in this guide, beside what they replace.

| The moment | We write | We never write |
| --- | --- | --- |
| The verdict | “Reports now resolve the project's brand guide first; what is left is a release.” | “Great progress on branding this sprint!” |
| A status | “The fifth is half proven: a missing guide is refused, but the two-project render test was not run for this report.” | “Mostly done.” |
| A change | “Was: CI waited for approval even when the queue was idle. Now: it can test one pending merge while review runs.” | “Improved CI performance.” |
| An estimate | “Hours are a judgement by analogy with the three resolver commits already on the epic; they are not measured.” | “About a day.” |
| A source | “CHANGELOG.md @ 3512f7f8c8” | “The latest changelog.” |
| What did not run | “Not run here: the Rust test that renders two fictional projects; it runs in CI.” | Leaving it out. |

- **Spelling is UK.** Strata's design files write colour and colourway; the CHANGELOG at 3512f7f8c8 has 31 “colour” to 14 “color”, counted as whole words in any case. One spelling per document.
- **Dates and times are plain.** “29 Dec 2026”, “12:22 PM ET”. Eastern, 12-hour, never UTC in prose.
- **Plain words.** Sentence case, no emoji, no exclamation marks, no hype words.
- **Identifiers go to provenance.** Commit IDs, task IDs and file paths belong in captions and the closing block, not in headlines.

07 · In use

## Three documents, three decisions

![Page 1 of the example delivery report: verdict, outcome strip with four Met and one Partial, and the requirement ledger.](../assets/evidence/delivery-report-p1.jpg)

**Delivery report: judge a delivery.** Verdict, outcome strip, quoted requirements with evidence, Was → Now, before and after, receipts, one decision. `examples/delivery-report.pdf`

![Page 1 of the example progress update: verdict about December's 87 versions, four glance tiles and the weekly unit-dot chart.](../assets/evidence/client-update-p1.jpg)

**Progress update: see progress.** Verdict and glance tiles, one chart with its table, three changes as Was → Now, what is in flight, one decision. `examples/client-update.pdf`

![Page 1 of the example statement of work: the ask, an illustrative estimate tile and the problem stated as today and after.](../assets/evidence/sow-p1.jpg)

**Statement of work: decide what to approve.** The ask, scope with acceptance checks, rounds, an ILLUSTRATIVE estimate, assumptions and an unsigned approval block. `examples/sow.pdf`

### Limits every Cassy document keeps

- **No client content.** No client names, data, screens or documents. Client work wears the client product's own guide.
- **No Slack text.** Quote the repository, never a message.
- **No secrets or local paths.** No credentials, tokens, account IDs or home-directory paths.
- **Estimates say so.** A modelled number never looks like a measured one; sample prices carry ILLUSTRATIVE.
- **Screenshots crop to the claim.** Public or fictional data only, captioned with source and date.
- **Every status has a receipt.** Or it says what was not run and where it will run.
- **No network.** Faces, marks and images are inlined; the printer blocks every request.
- **A person reviews the PDF.** Nothing is shared before someone has read the rendered pages.

07 · In use

## What still needs a decision

- **Open:** **Release the guide-first resolver.** Released cas 5.36.0 resolves `DESIGN.md`, not this guide. For Cassy the stylesheet is identical (150,732 bytes either way), but the receipt cannot record the guide until a release carries it.
- **Open:** **An italic face.** Strata ships none, so the verdict phrase is a slanted Inter. Ship Inter Italic, or drop italics from documents.
- **Open:** **Font export.** Chromium embeds the variable faces as Type 3 subsets. Text extracts cleanly, but the PDFs are untagged. Decide whether static instances are worth their bytes.
- **Open:** **Paper.** This suite prints US Letter; release reports print both A4 and Letter. Pick one default for every document type.
- **Open:** **Dark documents.** Commander has a dark scheme on screen; paper is light only. Decide whether a dark PDF is ever wanted.
- **Open:** **One spelling.** Design files write UK English; parts of the CHANGELOG write US. Confirm UK for all documents.

Cassy document guide · v1.0 · draft for review · 29 December 2026 · cas-src. Scope: Cassy's own internal documents; client documents use their product's guide.

Design: `brand-guide/DESIGN.md` inherits `DESIGN.md@9f8633afb8` and `hub-web/DESIGN.md@dd3f064717`; mark `hub-web/public/favicon.svg`; faces `hub-web/src/fonts.css`. Contrast computed from the resolved light values with the WCAG 2 formula. Examples built from CHANGELOG.md at 3512f7f8c8 and the brand-guide epic at 053299dc10.

Markdown source: brand-guide/src/brand-guide.md. Rebuild: `brand-guide/src/build.sh`, which runs `cas deliverable finalize --audience internal --pdf letter` for each document.
