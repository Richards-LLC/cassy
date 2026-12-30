# DESIGN.md first

This is the one rule for anything a person reads or sees: an HTML report,
page, chart, deck, release or customer notes, Commander or hub-web UI, CLI or
TUI output, drawing, or generated image. Every craft and report skill links
here; none restates it. It applies whether or not the brief mentions branding.

## 1. Name the target project

The target is the project the output is *for*, which is not always the
checkout you run in. A status report on a client app wears the client's
brand, even when a Cassy worker writes it. When the brief names no other
project, the target is the current project.

## 2. Resolve the brand source

- **Document deliverables** (HTML/PDF reports, SOW deliveries, client updates,
  release notes, customer release notes): resolve the target repo's root
  `brand-guide/` (or a centrally selected suite via `--brand-guide <dir>`) first
  through `cas deliverable brand --root <target>`:
  1. `brand-guide/README.md` sets the document rules (record its revision or digest).
  2. `brand-guide/DESIGN.md`, when present, sets document-specific tokens,
     type, and mark in the existing `DESIGN.md` format (and may `inherits:`
     the target checkout's `DESIGN.md`).
  3. Otherwise, the project's `DESIGN.md` (`PROFILE.md`, `docs/sow/DELIVERY.md`,
     nearest `--surface`, root, or single nested) supplies the identity behind
     the guide, preserving adoption for projects with a reviewed `DESIGN.md`
     and no `brand-guide/` yet.

  When a guide wins, a differing project `DESIGN.md` reference in
  `docs/sow/DELIVERY.md` or `docs/deliverables/PROFILE.md` warns rather than
  blocks (document and UI design may differ). Explicit `--tokens` remains
  supported outside guide-managed reports but never silently overrides a guide
  (refused for customer guide-managed runs, warned for internal). Customer
  deliverables refuse genuinely invalid or unresolved branding and never fall
  back to bundled Petrastella defaults.

- **Product UI, CLI/TUI, drawings, and images**: resolve the target project's
  `DESIGN.md` directly (nearest surface, root, or single nested).

## 3. Use all four parts

- **Tokens:** colours, spacing and radii by the role names in the frontmatter
  (`maps` gives the project variable). No hex or size the file lacks. When a
  role pair fails contrast, change the pairing, not the hex.
- **Type:** its display, body and mono families and its scale. Use the family
  stack from the token source; embed a font file only when the project ships
  it, since reports render offline.
- **Mark:** its `brand-mark` asset or the logo the file names.
- **Voice:** the tone and vocabulary rules in its Overview and Do's & Don'ts.

Plain-text formats (Slack, a terminal) still take the voice and the semantic
roles. Drafting conventions and the CLI output contract keep their own
mechanics; the project decides type, mark and palette within them.

## 4. Missing or stale

When the file is missing, say so in your reply or task note
(`no DESIGN.md in <project>`). Then run `design-spec` to create one and build
from it. Generic styling is never the fallback for customer output: bundled
Petrastella defaults are `internal`-audience only (and design-spec's
inheritance base, not a substitute for running it). When the
target cannot take a commit, write the file under the task's artifacts
directory and name that path. When the token source is newer than the file,
follow design-spec's Drift trigger first.

## 5. Record it

Name the resolved `brand-guide/README.md` (when present) and `DESIGN.md` in the
close reason or a decision note of the task that produced the output, as these
lines:

```text
guide: <repo-relative path>@<revision>
guide: <project>:<repo-relative path>@<revision>
design: <repo-relative path>@<revision>
design: <project>:<repo-relative path>@<revision>
design: none: created via design-spec at <path>
```

Use the `<project>:` form when the target is not the checkout you ran in.

This is required for a task with a `qa.user_facing_labels` label, a demo
statement, or a deliverable a person reads. Reviewers and QA check the output
against the recorded files.
