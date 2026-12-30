---
name: cas-customer-release-notes
description: Use when release notes, a product update or a changelog are for customers or a client ("customer release notes for X", "send the client the October update"); builds a client-branded HTML/PDF with real before/after screenshots.
metadata:
  managed_by: cas
---

# Customer release notes

Customer release notes tell one client's users what changed in their product,
in their words, wearing their brand. The target repo's `brand-guide/` (when
present) and `DESIGN.md` decide how the notes look. This skill decides only what
they must say, and `cas deliverable finalize --root <target> --audience customer`
makes the file safe to send.

Use [cas-walkthrough-video](../cas-walkthrough-video/SKILL.md) for a narrated demo.
General client findings belong to `cas-client-report`; shipped-feature walkthroughs to `cas-feature-report`.
Team release notes for Slack belong to `cas-release-notes`; a version's
internal report belongs to `cas-release-report`; an SOW completion report
belongs to `cas-sow-delivery-report`. Nothing reaches the client, or the
client's channel, without the operator's explicit go.

## Steps

1. **Ensure the profile exists.** Read `docs/deliverables/PROFILE.md` in the
   product's repo. If it is missing, copy
   [references/PROFILE-template.md](references/PROFILE-template.md) there and
   ask the operator for every `<<...>>` value. Never guess the client's name,
   brand or channel. Commit the file. Done when
   `grep -nE '<<[^>]+>>' docs/deliverables/PROFILE.md` prints nothing.
2. **Collect the period's changes.** Take every user-visible change since the
   previous customer notes. Drop internal-only work: refactors, CI, tooling and
   anything the client's users cannot see. Done when each kept change names the
   user who notices it.
3. **Write the source** as
   `docs/deliverables/customer-notes/<date>-<slug>.md` to
   [references/notes-contract.md](references/notes-contract.md): one Was → Now
   item per change, written in the client's vocabulary, with its pair when one
   exists. Done when every kept change appears exactly once.
4. **Shape and finalize the page from `brand-guide/` and `DESIGN.md`.** Read
   `brand-guide/README.md` (when present) and the resolved `DESIGN.md`'s
   Overview, Layout, Components and Do's & Don'ts, then compose the draft HTML
   from [references/notes-skeleton.html](references/notes-skeleton.html). The
   skeleton fixes the content order and the brand markers only. Hierarchy,
   density, imagery, component shapes and voice come from the client's files.
   Another client's notes are never the layout. Write the `cas-ui-craft`
   brief first; it names the design move this client's file argues for. Finalize
   with `cas deliverable finalize <draft.html> --root <target> --audience customer --out <notes.html>`
   (adding `--brand-guide <dir>` for a central suite; invalid or unresolved
   branding is refused). Done when the draft keeps `/*cas:brand*/` and every
   contract section, and finalize exits 0.
5. **Critique and view every page.** Run the strict visual QA from the
   `cas-ui-craft` critique rubric on `<notes.html>` and view every page PNG in
   `<artifacts_dir>/pdf`. This is a public surface: distinctiveness, fit and
   hierarchy each score at least 4. Done when visual QA prints PASS and you
   have viewed every page.

Record `guide: <path>@<revision>` (when present) and `design: <path>@<revision>` from `cas deliverable brand` ([DESIGN.md first](../design-spec/references/design-md-first.md)) in the task's close reason.
