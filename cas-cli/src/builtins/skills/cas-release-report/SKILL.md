---
name: cas-release-report
description: Use after every published version release, before its Slack announcement, to produce the standalone HTML release report and verified PDF with `cas release report`.
metadata:
  managed_by: cas
---

# Release report

1. Confirm the published version, commit and release assets. An unpublished
   version remains a draft.
2. Fill `v<version>.brief.md` from
   [references/brief-template.md](references/brief-template.md). The report
   wears the brand `cas deliverable brand` resolves from the target project's
   `brand-guide/` (or `--brand-guide <dir>`) first, then `DESIGN.md`
   (exemplar.md); its JSON `guide`, `design` and `source` fields, also in the
   report command's `--json`, name the guide, design file and revisions. Record
   them in the brief. Bundled Petrastella defaults are internal-only; a customer
   report requires a valid `brand-guide/` or `DESIGN.md`
   ([DESIGN.md first](../design-spec/references/design-md-first.md)).
3. Apply the brief's rubric to 1280×800 and 390×844 in both color schemes, with
   keyboard and JavaScript-disabled checks, and run the strict visual-QA script
   from the `cas-ui-craft` critique rubric. Record scores and proof paths in the
   brief, and name each screenshot, JSON and page-PNG path in the QA receipt
   rather than "the task artifact directory"; revise any clipping, contrast,
   overflow or half-empty pagination defect before delivery.
