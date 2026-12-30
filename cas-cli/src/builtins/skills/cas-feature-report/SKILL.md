---
name: cas-feature-report
description: "Use when asked for a feature report, showcase or walkthrough of shipped work ('feature report for X'): one HTML/PDF in the target project's brand with real before/after views; analyses and audits are cas-html-reports."
metadata:
  managed_by: cas
---

# Feature report

A feature report shows a reader what shipped, who it helps and how to use it,
with real before/after views of the product. It is one HTML file and its PDFs,
in the brand of the project the feature belongs to.

- `cas-html-reports`: markdown first, the technical contract and the
  presentation rules.
- `cas-ui-craft`: concept brief, critique rubric and visual QA.
- `cas-qa-craft`: evidence from the real build and honest labels.

Nothing reaches a client or a channel without the operator's explicit go.

## Inputs

| Input | Source |
| --- | --- |
| Feature | The request, plus the tasks, PRs or release entries that shipped it |
| Target project | The project the feature belongs to, which may not be this checkout ([DESIGN.md first](../design-spec/references/design-md-first.md) §1) |
| Audience | `customer` when the request names a client, a customer or a person outside the team; `internal` otherwise |
| Example views | The delivering tasks' QA before/after pairs, when they exist |

## Steps

1. **Name the target project and the audience.** For a customer report, the
   client's name comes from the request or the project's
   `docs/deliverables/PROFILE.md`; never guess one. Done when both are
   written in the brief.
2. **Establish what shipped.** Read the delivering tasks and their diffs, and
   check every claim against the delivered code or the running product. Mark
   anything not yet available as planned or not included, as the contract
   says. Done when every change has a source you have checked.
3. **Collect the Example views.** Use only complete before/after pairs from
   the delivering tasks' QA bundle (`qa/pairs/` in each task's artifacts;
   `cas deliverable pairs --task <id>` when `cas deliverable --help` lists
   it). Copy their JPGs into `pairs/` beside the draft. A change without a
   pair gets no Example view: never shoot, mock or reconstruct one here. A
   report with no pairs is valid. Done when every pair has been viewed and
   none shows a loading state, an error or personal data.
4. **Write the markdown and finalize.** Write
   `docs/features/<date>-<feature-slug>.md` in the project the report is
   committed to, to the [contract](references/report-contract.md), then fill a
   copy of [references/report-template.html](references/report-template.html)
   keeping `/*cas:brand*/` and `<!--cas:brand-mark-->` and run
   `cas deliverable finalize <draft.html> --root <target> --audience <audience> --out <report.html> --pdf a4,letter`
   (adding `--brand-guide <dir>` for a central suite). The resolver loads the
   target's `brand-guide/` first, then `DESIGN.md`, and refuses invalid or
   unresolved branding for `customer`. Record
   the receipt's `guide` (when present) and `design` revisions in the close
   reason ([DESIGN.md first](../design-spec/references/design-md-first.md)).
   Done when every change appears exactly once and finalize exits 0.
5. **Critique and view every page.** Score the final HTML with the
   `cas-ui-craft` rubric and view every page PNG under `<artifacts_dir>/pdf`
   as `cas-release-report/references/pdf.md` describes. Done when visual QA
   passes and you have viewed every page.

## Boundaries

`cas-client-report` owns client findings and recommendations; `cas-html-reports` owns internal analyses, audits and decision briefs.
`cas-release-report` owns version releases, `cas-release-notes` owns merge
announcements and `cas-sow-delivery-report` owns statement-of-work
deliveries. This skill does not grant permission to post.
