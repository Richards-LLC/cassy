# Pre-commit review checklist

Run this before committing the trio (markdown, concept brief, HTML). Anything unchecked is a defect,
not a nitpick. Section 0 gates the rest.

## 0. Plan alignment, concept brief and critique

Before scoring form, record `## Plan alignment` in the concept brief:

- [ ] Name the originating plan or request, its revision/section, goal and success criteria.
      Preserve the specified thresholds, population and time window. If the source is unavailable,
      mark alignment unverified and ask the supervisor; do not invent replacement criteria.
- [ ] Map each original criterion to the report's evidence and a met, unmet or unknown assessment.
      State the resulting plan verdict and check that the markdown and HTML verdict agree with it.
      For an explanatory request without success criteria, record that fact and check that the
      takeaway answers the originating question instead of inventing a pass/fail test.
- [ ] Label any author-added criteria or stricter statistical bar as additional analysis, with
      their source and rationale. They cannot silently veto a verdict that meets the plan.
      A different recommendation may follow, but must stay separate from the plan verdict.
      Adopting a new success criterion requires an explicit plan revision and its owner's decision.
- [ ] Reject a report whose conclusion contradicts its criterion assessments before scoring form.
      For example, if every routing criterion is met but an added confidence threshold is unmet,
      report that the plan criteria are met; present the extra uncertainty and any recommendation
      separately. A missing observation on an original criterion remains unknown, never a pass.

- [ ] `<basename>.brief.md` exists beside the markdown and names the single idea, the hero form with
      its reason, the emotional register, one distinctive move, and what was omitted.
- [ ] The hero is a figure that shows the argument, visible above the fold at 1280×800 and at 390×844.
      A paragraph, a row of numbers, or a table of everything is not a hero.
- [ ] The `cas-ui-craft` critique table is appended to the brief under `## Critique` with evidence per score.
- [ ] Only the small `visual-qa.md` is ever committed beside the report.
- [ ] The tokens in `:root` come from the target project's `brand-guide/` (when present) or
      `DESIGN.md`, by name; the task's `guide:` (when present) and `design:` lines record them.

## 2. Information architecture

- [ ] The verdict headline states the selected type's lead (conclusion for evaluative reports;
      capability or system takeaway for explanatory reports), and the hero figure follows it before
      any other section.

## 4. Responsive layout

- [ ] Charts scale with `viewBox` and `preserveAspectRatio`, not fixed pixel widths.

## 5. Accessibility

- [ ] Contrast ≥ 3:1 for graphical objects, in light and dark.

## 6. Interaction quality

- [ ] **JS disabled: reload — no content is lost.** Tabs become stacked sections; details render expanded.

## 9. Print readiness

- [ ] Print preview: every panel and `<details>` is expanded; nothing is hidden.

## 10. Visual emphasis

- [ ] The one thing the reader must take away is the most visually prominent thing on the page.
- [ ] Emphasis is used sparingly enough to still mean something.

## 11. Provenance and source of truth

- [ ] For client-facing reports: no internal ticket IDs, team names, tool names, or process narration
      anywhere in the HTML.
