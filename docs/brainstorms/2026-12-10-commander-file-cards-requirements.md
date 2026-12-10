---
date: 2026-12-10
topic: commander-file-cards
---

# Commander file cards

## Problem Frame

Supervisors hand the operator screenshots, PDFs and HTML reports as file paths. Commander renders a path as plain text or inline code: no preview, no open, no copy. The reply contract tells supervisors to avoid paths and to use `![alt](...)` images, but that only works for PNG/JPEG/WebP/GIF under the artifacts root, so in practice agents link and the operator never sees the picture. The operator reads Commander in Chrome on another machine and on a phone, so "open the file" cannot mean a local file URL.

## Requirements

### Path cards in replies

- R1. When a supervisor reply contains a file path (bare text, inline code, or a Markdown link target) that the owning machine proves is inside the project's write roots and is a previewable type, Commander replaces it with a file card. Anything else stays exactly as today.
- R2. Write roots for this purpose: the project repo and its worktrees, the factory artifacts root, Downloads, and the operator's configured `factory.write_roots`. Session transcripts stay refused.
- R3. Previewable types: images (PNG, JPEG, WebP, GIF), PDF, HTML, Markdown. Every other type (including `.env`, keys, logs) is never served, whatever its root.
- R4. The card shows an inline preview (image, PDF first page, HTML or Markdown rendered), the file name, and two actions: Open and Copy path. Copy path copies the absolute path on the owning machine.
- R5. Old replies already in the thread get cards too (rendering is client-side), and a path the machine refuses falls back to its original text, never to an error box.

### Open behavior

- R6. When the browser is proven to run on the machine that owns the file, Open launches the file in that machine's native app.
- R7. Otherwise (another machine, the phone), Open shows the file full-screen in Commander's viewer, streamed from the owning machine through its existing session media path. No Cloud upload is required.
- R8. "Proven" means a check the browser cannot fake by name (the operator-set device label alone is not proof).

### Reply contract

- R9. After R1-R7 ship, the supervisor reply contract changes from "no file paths unless asked" to "paste the path of the screenshot, PDF or report; Commander shows it". Image Markdown stays valid.

## Success Criteria

- A supervisor reply that names a QA screenshot path and a PDF report path shows both as previews on the operator's phone, with no extra agent step.
- On the owning machine, tapping Open on a PDF card opens it in the native viewer.
- A path to a file outside the write roots, or a non-previewable type inside them, renders as plain text.

## Scope Boundaries

- No arbitrary file browser; cards appear only for paths a reply names.
- No editing files from Commander.
- The terminal pane stays plain text.
- No Cloud upload of local files to make cards work.

## Key Decisions

- Commander upgrades paths itself instead of relying on agents to write image Markdown: a paved path beats another instruction agents ignore.
- Reach = write roots: if an agent may write it, Commander may show it; the operator already controls that list.
- Type allowlist instead of a secret denylist: only previewable types are ever served.

## Dependencies / Assumptions

- Builds on the existing machine-side local image resolver (`cas-cli/src/hub/local_image.rs`), reply image placeholders (`hub-web/src/reply-images.ts`) and attachment previews for image/PDF (`hub-web/src/rich-attachment.ts`, `hub-web/src/rich-media.ts`, `hub-web/src/rich-pdf.ts`).
- Unverified: a page served over HTTPS can probe the machine's loopback port in current Chrome and Safari without a permission prompt that defeats R8.

## Outstanding Questions

### Resolve Before Planning

(none)

### Deferred to Planning

- Affects R4, technical: How HTML previews stay inert: sandboxed frame without scripts, separate origin.
- Affects R6 and R8, needs research: Same-machine proof mechanism and its browser permission behavior.
- Affects R1, technical: Path detection rules for relative paths and paths with spaces.

## Next Steps

→ Hand off to cas-supervisor for EPIC creation (done: epic cas-3c31).
