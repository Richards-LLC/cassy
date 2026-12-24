# Commander multimedia presentation layer: 4x spike

Read-only code audit at `8d09354273`, December 24, 2026. Nothing here was run in a browser; every claim cites the line that shows it, and the two that rest on browser behaviour rather than code are marked **unverified**. Effort figures are estimates for one factory worker.

## Verdict

Commander shows agent evidence through **three HTML pipelines, four ticket routes and three full-screen shells**, each built as if the page author were a stranger on the public internet. For three people on a tailnet, one wall earns its keep: **agent bytes never run with Commander's origin**, because that origin holds the device key that drives every agent on every paired machine. Everything else is a cap, a strip-list or a wrapper that costs presentation and buys nothing the agent's own shell does not already have.

**Phase 1 recommendation: open the frame and build one Stage.** Change one policy line so pages run script in the same opaque sandbox theme scenes already use, serve local pages and their sibling files through that one route, delete the sanitize-and-`srcdoc` pipeline, and replace the image dialog, the file dialog and the new tab with one full-bleed Stage. Four parallel work packages, about three worker-days, and the capability count below goes from 8 to 17.

| Scorecard (34 capabilities, listed in [the matrix](#2-media-type-matrix)) | Today | After Phase 1 | After Phase 2 | After Phase 3 |
| --- | --- | --- | --- | --- |
| Capabilities that work | 8 | 17 | 32 | 34 |
| HTML render pipelines | 3 | 2 | 2 | 1 |
| Full-screen shells | 3 | 1 | 1 | 1 |

The scorecard counts capabilities; 8 to 32 is the "4x". Whether it reads as 5x is a taste call the operator makes on the built thing.

## 1. Over-engineering audit

### What exists

About 4,140 lines carry presentation: 2,166 in `hub-web/src` (16 modules) and 1,976 in `crates/cas-hub/src` (`visual_pages.rs` 586, `server/artifact_views.rs` 315, `artifact_proxy.rs` 642, `local_image.rs` 433).

| Duplicated thing | Count | Where |
| --- | --- | --- |
| HTML render pipelines | 3 | Published page in a scriptless frame (`attachment-sheet.ts:236-278`); local file card through DOMPurify into `srcdoc` (`reply-documents.ts:31-49`); theme scene behind a hashed wrapper (`visual_pages.rs:49-78`, `scene-layer.ts:53-60`) |
| Ticket and URL routes | 4 | Cloud signed URL `/url` (`artifact_views.rs:21-74`); media `/ticket` + `/content?t=` (`artifact_proxy.rs:217-348`); page `/page` + `/v1/pages/…` (`artifact_views.rs:81-202`); scene `/v1/scenes/…` (`theme_routes.rs:264-336`) |
| Full-screen shells | 3 | Image dialog (`image-viewer.ts`, 157 lines); file dialog (`reply-file-viewer.ts`, 39); a new browser tab (`artifact-open.ts:149-181`) |
| Inline image loaders | 2 | Attachment custom element (`rich-media.ts:6-55`, `rich-attachment.ts:26-99`); Markdown placeholder button (`reply-images.ts:40-101`). Each has its own loading, failure and gallery code |
| PDF modes | 2 | Page 1 inline; 20 pages in the dialog (`rich-pdf.ts:19`) |
| Sanitizers | 4 | Two DOMPurify configs (`reply-documents.ts:35-40`, `rich-diagram.ts:26-31`) and two regex passes (`reply-documents.ts:4-6`, `rich-diagram.ts:10-21`) |
| The same URL re-check | 3 | `rich-media.ts:86-88`, `image-viewer.ts:83-85`, `reply-file-viewer.ts:28-30`, on a URL Commander built itself from the paired machine's base |

The same report therefore looks different by how it was named: attached as an artifact it keeps its CSS and SVG in a fixed 440px box; named by path it loses every `<style>`, every inline SVG and every clip (GH #2987, fix in flight on another lane).

### Trust model for three people on a tailnet

The authors of this content are agents, not the three operators, and a prompt injection can steer an agent. So the question for each wall is: *what can a steered agent do through a page that it cannot already do from its shell on the machine?*

| Keep (real hygiene, near-zero cost) | Where | Why it survives |
| --- | --- | --- |
| Agent bytes never run with Commander's origin | `sandbox` without `allow-same-origin` in the page policy; Commander's own `script-src 'self'` (`server.rs:642`) | The device key lives in that origin's IndexedDB. Script there can drive every session on every paired machine. This is the only thing a page could gain that the agent lacks |
| Device and tailnet auth; tickets for frames | DPoP on `/page` and `/ticket`; ticket in the path (`visual_pages.rs:377-427`) | A frame cannot send DPoP headers, so the ticket is plumbing, not ceremony |
| No top navigation; framed only by the minting origin | No `allow-top-navigation`; `frame-ancestors` | One omitted token and one directive |
| Private paths stay out of file roots | `.git`, `.cas`, `transcripts`, `sessions` refused; canonical path opened beneath a write root (`local_image.rs:121-152`) | Secrets and transcripts never become a card |
| Session scoping; recorded type with `nosniff` | `artifact_proxy.rs:84-139`; `server.rs:617-620` | Free |

| Delete or relax | Where | What it blocks today |
| --- | --- | --- |
| Script ban on pages | `visual_page_csp.txt` (`sandbox;`), `attachment-sheet.ts:255` | Interactive charts, canvas, WebGL, tabs, sort, filter, live demos. Scenes already run agent script in an opaque sandbox (`visual_pages.rs:54-63`), so the boundary is proven in this repo |
| Network ban (`default-src 'none'`) | `visual_page_csp.txt` | CDN libraries, web fonts, remote images. The agent can already `curl` from the machine; the page holds only the agent's own content |
| Passive-only sibling list | `visual_pages.rs:92-93` | Sibling script, JSON, CSV, WASM, a second HTML page |
| Siblings must be attached artifacts | `artifact_proxy.rs:117-133` | A report folder with `assets/`. Everything must be inlined as `data:` URIs today |
| Pages must round-trip through Cloud | `artifact_proxy.rs:123-132` (only `committed` with a cloud id) | A page on the machine's own disk cannot render until uploaded |
| DOMPurify document pipeline | `reply-documents.ts:35-47` | Strips `script`, `link`, `form`, `input`, `button`, `select`, `svg`, `math`, every `href`, every non-`data:` `src`, any style with `url()` |
| `srcdoc` with a meta policy | `reply-documents.ts:48` | A `srcdoc` frame inherits Commander's `style-src 'self'`, and a meta policy cannot relax it, so all inline CSS is blocked (GH #2987) |
| Raster-only PDF with caps | `rich-pdf.ts:15-26` | 20 pages, at most 640px wide, no text selection, links or search |
| Size caps | `local_image.rs:18` (10 MiB local), `crates/cas-types/src/artifact.rs:15` (25 MiB) applied at `artifact_proxy.rs:118-122` | Any real screen recording. The 25 MiB cap is Cloud's contract and stays for uploads only |
| Local type list | `local_image.rs:21-33,157-171`; `reply-images.ts:15,122,151`; `rich-attachment.ts:30` | Local video, audio, SVG and AVIF never become a card |
| Remote images stay text | `reply-images.ts:30-31` | A plain `https` image in a reply |
| Diagram strip-list and limits | `rich-diagram.ts:10-21,25,30` | HTML labels, links, animation, graphs over 200 edges |
| Chart dialect caps | `rich-chart.ts:22-28` | More than 2 series or 24 points; any type but line and bar |
| Scene wrapper choreography | `scene_wrapper.js`, `visual_pages.rs:65-78`, `scene-layer.ts`, `e2e/scene-sandbox.spec.ts` (230 lines) | Nothing visual; it guards self-navigation exfiltration, which the relaxed network policy makes moot |
| Scheme rewriting parser | `visual_pages.rs:95-372` | Exists only because a scriptless page cannot be told its theme. Leave it until reports adopt `light-dark()` |
| `no-store` on every byte | `artifact_proxy.rs:141-147` | Scrolling back refetches every image and clip |
| Five-minute media tickets, ten-minute page tickets | `auth/media.rs:5`, `visual_pages.rs:35` | A page left open in the Stage loses its assets mid-read. Permission is rechecked per fetch anyway |

What a steered agent could do after these changes: run script in a box with no origin, call out to an `https` host with what is on its own page, and draw whatever it likes inside its frame. What it still cannot do: read the device key, reach Commander's storage or DOM, drive a session, or move the top window.

## 2. Media-type matrix

Numbers in brackets are the scorecard capabilities; **bold** ones work today.

| Type | Current pipeline | Pain | Target, desktop | Target, 390px phone |
| --- | --- | --- | --- | --- |
| HTML report | Published: ticketed frame, 720×440 fixed (`styles.css:2560-2562`). Local: DOMPurify + `srcdoc` | Letterboxed; local copy unstyled; opens only in a tab | [**1**] styled inline, [2] local path identical, [7] frame sizes to content up to 80dvh, [8] Stage, [9] multi-page | Full-width card; Stage is a square full-screen sheet with safe-area insets |
| Interactive web, canvas, JS | None; script is refused | No interactivity at all | [3] script, canvas, WebGL, [4] sibling files, [5] CDN libraries and fonts, [6] links and forms | Same frame; touch events pass through; fullscreen allowed |
| SVG, Mermaid, charts | `pele` + DOMPurify in the bubble; a JSON dialect drawn at 320×250 | No zoom; small charts; two types | [**26**] Mermaid, [27] zoom, pan, Stage, [**28**] line and bar, [29] area, stacked, scatter, donut, sparkline, 8 series, hover values | Pinch to zoom; chart fills the bubble; data table one tap away |
| Images, before/after, galleries | Two loaders, forced 16:9 box (`styles.css:2574,3713,3721`); dialog with 8× zoom | Phone screenshots letterboxed; compare needs adjacent `Before…`/`After…` alt text (`reply-images.ts:52-72`) and has two modes (`image-compare.ts:36-40`) | [10] natural aspect, [**11**] zoom, pan, gallery, [**12**] swipe and 2-up, [13] onion-skin and difference, [14] local SVG and AVIF, [15] contact sheet for 3+ images, [16] remote `https` image | Swipe between images; compare stacks vertically in 2-up; handle is 44px |
| MP4, WebM, audio | Native `<video controls>` in 640×360, `preload="none"` (`rich-media.ts:131-143`); published artifacts only | No local clips, no chapters, no poster; agent audio cannot upload (`crates/cas-factory-ops/src/artifacts/cloud.rs:76-78`) | [**17**] inline playback, [18] local path, [19] chapters from a sibling `.vtt`, [20] frame step, speed, loop, [21] synced A/B, [22] waveform audio | Chapters as a horizontally scrolled rail under the clip; scrub with a 44px thumb |
| PDF | pdf.js to PNG `<img>` per page | Blurry, capped, not selectable | [**23**] page 1 inline, [24] every page, lazily, [25] device-pixel canvases, text layer, search, thumbnails | Fit-width pages, pinch zoom, page n / N in mono |
| Markdown | Small dialect built node by node (`markdown-renderer.ts`); file previews drop images to text (`reply-documents.ts:20-27`) | No quotes, rules, strikethrough or task lists; three list levels become text | [32] file previews with images through the session resolver; the missing block types | Reading measure and 16px prose kept |
| Diffs | Unified, coloured lines, folded past 24 lines (`rich-diff.ts:48`) | No side-by-side, no word-level change, no syntax | [**30**] unified, [31] side-by-side from 60rem, intra-line highlights, syntax from `rich-syntax.ts` | Unified only, wrapping off, horizontal scroll inside the frame |
| Deliveries | Attachments stacked in the thread | No way to walk a delivery | [33] deck: the Stage plays a turn's items in order with captions; [34] live artifact that updates while open | Swipe through the deck |

## 3. Unified target architecture

Delete before add: one serving route for documents, one media route for bytes, one Stage for everything full-size. The inline card and the Stage are the same viewer at two sizes.

```mermaid
flowchart LR
  A[Reply: attachment, path or fence] --> B[Card in the thread]
  B -->|tap or Enter| S[Stage: one full-bleed dialog]
  B --> V[Viewer registry]
  S --> V
  V --> P[page: opaque script frame]
  V --> I[image and compare]
  V --> M[video and audio]
  V --> D[pdf, diagram, chart, diff]
  P --> R1["/v1/pages: documents and sibling files"]
  I --> R2["/content: media bytes with Range"]
  M --> R2
  D --> R2
```

**Serving.** `/v1/pages/{ticket}/{*path}` becomes the one document route. It serves the page, an attached artifact by id (as today), and, for a page on the machine's disk, any file beside it under the existing root checks. It answers under one **stage policy**:

`sandbox allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-downloads allow-pointer-lock allow-presentation; default-src 'self' data: blob: https:; script-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob: https:; style-src 'self' 'unsafe-inline' https:; worker-src 'self' blob:; base-uri 'self'; frame-ancestors {frame_ancestor}`

Absent on purpose: `allow-same-origin` and every `allow-top-navigation` token. Two browser behaviours here are **unverified** by this audit. First, that `'self'` matches the hub for a sandboxed page: today's policy already depends on it for sibling images and clips, and the report fixture names both (`read-history.journey.ts:690-691`), but the journey asserts only the inline `data:` image (line 747). Second, a sandboxed page has a null origin, so module scripts, `fetch()` and fonts from `'self'` are cross-origin requests; the route should answer sub-assets with `Access-Control-Allow-Origin: *` instead of removing the header (`artifact_views.rs:174-175`). The ticket in the path stays the capability and no credential is sent. WP 1.1's first journey settles both. `/content?t=` stays as the media route. The Cloud `/url` route stays only for "Open original".

**Bridge.** The hub adds one static script after the doctype, as it adds a style rule today (`visual_pages.rs:145-149`). It posts `{stage: 1, type: "size", height}` from a `ResizeObserver`; Commander accepts it only from that frame's own window and clamps it. That is the whole protocol in Phase 1.

**Presentation.** `stage.ts` exports `openStage(opener, items, index)`, a superset of today's `openImageViewer(opener, images, selected)` (`image-viewer.ts:15`), and `registerStageViewer(kind, factory)`. A viewer receives a viewport element, the item and a density (`card` or `stage`). Chrome is Commander's and a page cannot paint over it: file name, position, Close, Open original, and a filmstrip of the turn's items.

| Viewer | As a card | In the Stage |
| --- | --- | --- |
| Page | Frame sized to its content, up to 80dvh | Full-bleed frame; fullscreen allowed; multi-page links stay inside it |
| Image | Natural aspect; 3 or more become a contact sheet | Zoom to 8×, pan, loupe, 1:1; compare as swipe, 2-up, onion-skin or difference |
| Video | Poster frame, duration, chapter count | Chapter timeline, scrub, frame step (`,` and `.`), speed, loop, synced A/B |
| Audio | Waveform strip with play | Waveform with scrub and markers |
| PDF | Page 1 at device pixels, page count | Every page, lazily; thumbnails, search, selectable text |
| Diagram, chart, diff | Inline in the bubble, as today | Zoom and pan; side-by-side diff; chart with hover values and its data table |

**Design language (DESIGN.md, hub-web/DESIGN.md).** The Stage is an overlay: `--bg-panel` with `--shadow-overlay` over the scrim, `--radius-container`, inset `--space-6` on desktop, square and full-screen on a phone (`hub-web/DESIGN.md:244`). The viewing well is `--bg-raised`; depth is tone, with no blur and no gradient. One accent: the current filmstrip item takes `--bg-active` with a 2px inset `--color-action` edge, as Now does in a Was → Now pair. Timecode, page n / N and zoom are `--font-mono`, tabular. Before and After are facts, so they are tags, not pills. Cuts are instant; Strata adds no motion. Every phone target is at least 44px.

**Deleted by the end:** `reply-file-viewer.ts`, the HTML half of `reply-documents.ts` and its DOMPurify import, `image-viewer.ts` as a separate dialog, the three URL re-checks, the passive sibling allowlist, the 16:9 boxes, the PDF caps, and (Phase 3) the scene wrapper and its route.

## 4. Ranked roadmap

Ordered by visual impact per changed line. Hot files have one owner per phase so lanes do not collide: `hub-web/src/main.ts` (WP 1.3), `hub-web/src/styles.css` (WP 1.4). New CSS goes in a module's own file, as `image-viewer.css` and `rich-chart.css` do.

### Phase 1: open the frame, one Stage (about 3 worker-days, four lanes)

| WP | Outcome | Owns | Deletes | Effort |
| --- | --- | --- | --- | --- |
| 1.1 Hub stage route | Pages run script in an opaque sandbox; local pages and sibling files serve from disk; bridge script added | `crates/cas-hub/src/visual_page_csp.txt`, `visual_pages.rs`, `server/artifact_views.rs`, `artifact_proxy.rs`, `local_image.rs`, route line `server.rs:379`, new `stage_bridge.js`, `cas-cli/src/hub/tests/content.rs` | `SUB_ASSET_MIME_ALLOWLIST`; the local-HTML-as-plain-text admission (`artifact_proxy.rs:68-72`) | M |
| 1.2 One page renderer | Attachment and path cards show the same frame; it sizes to its content | `attachment-sheet.ts`, `reply-documents.ts`, `rich-media.ts:112-119`, `reply-images.ts:143-186`, `connection.ts:860-878`, their unit tests, the page stages of `e2e/journeys/read-history.journey.ts` | DOMPurify + `srcdoc` (`reply-documents.ts:1-6,31-49`), HTML cases in `reply-documents.test.ts` | M |
| 1.3 Stage shell | One full-bleed dialog for images, pages, PDFs and clips, with filmstrip and keyboard | new `stage.ts`, `stage.css`, `stage-image.ts` (moved from `image-viewer.ts`); call sites `rich-attachment.ts:49-61`, `reply-images.ts:91-99,177`; the artifact click handler `main.ts:7125-7165` | `reply-file-viewer.ts`, `image-viewer.ts`, `image-viewer.css`, the three URL re-checks | M |
| 1.4 Card craft | Images and compares at natural aspect; frames up to 80dvh | `styles.css:2560-2579,2813,3713-3740,4048-4059`, `rich-attachment.ts:62-71`, `image-compare.ts` | Forced 16:9 and the 440px frame height | S |

Contracts so the lanes start together: 1.2 codes against `POST …/artifacts/{ref}/page` accepting `art-…` and `file-…` references, and `GET /v1/pages/{ticket}/{*path}`; 1.2 and 1.4 call `openStage` with today's `openImageViewer` argument shape. `scene_csp` derives from the page template by string replacement (`visual_pages.rs:54-63`), so 1.1 gives scenes their own literal first; `a_scene_policy_adds_inline_script_and_drops_the_hub_origin` must stay green unchanged.

Phase 1 removes one pipeline and two shells but is net additive: 71 measured lines go (`reply-file-viewer.ts` 39, the HTML path of `reply-documents.ts` 23, three URL re-checks 9) and the Stage shell adds an estimated 250.

Acceptance, each a browser journey at 1280×800 and 390×844:

1. A page with an inline script that draws on a canvas shows the drawing in the frame and in a tab.
2. From that page, reading `localStorage`, `indexedDB` or `parent.document` throws, and `top.location` is unchanged. This replaces the hostile-page stage as the one retained wall.
3. A local `report.html` with `./assets/app.js` and `./data.json` renders the same as its published copy, with no upload.
4. A page taller than the card grows the frame to its content, to at most 80dvh.
5. Every image, page, PDF and clip in a turn opens in the Stage; ← and → walk them; Escape returns focus to the opener.
6. `rg dompurify hub-web/src` names only `rich-diagram.ts`; `reply-file-viewer.ts` and `image-viewer.ts` are gone.

### Phase 2: media studio (about 6 worker-days, seven lanes)

WP 2.4, 2.5 and 2.6 touch no Phase 1 file and can be staffed now; only their "open in Stage" buttons wait for 1.3. The others register a viewer with the Stage and start when 1.3 lands.

| WP | Outcome | Owns | Effort |
| --- | --- | --- | --- |
| 2.0 Hub: types, sizes, cache | Local video, audio, SVG and AVIF become cards; local files stream by Range without the 10 and 25 MiB caps; a plain `https` image loads in a reply; content-addressed bytes cache privately; tickets last a working session | `local_image.rs`, `artifact_proxy.rs`, `auth/media.rs`, `img-src` at `server.rs:642`, `reply-images.ts:15,30-31,122,151`, `rich-attachment.ts:23,30` | M |
| 2.1 Video and audio | Chapters from a sibling `.vtt`, frame step, speed, loop, synced A/B, waveform | new `stage-video.ts`, `stage-audio.ts`, CSS; `rich-media.ts:128-149` | L |
| 2.2 PDF studio | All pages, lazily, at device pixels; text layer, search, thumbnails | `rich-pdf.ts` rewrite, new `stage-pdf.css` | M |
| 2.3 Image studio | Loupe, 1:1, fit-width, onion-skin and difference compare, contact sheet | `stage-image.ts`, `image-compare.ts` | M |
| 2.4 Diagrams and charts | Zoom and pan; chart dialect v2 with six types, 8 series and hover values; limits raised | `rich-diagram.ts`, `rich-chart.ts`, `rich-chart.css`, `rich-content.css` | M |
| 2.5 Diff studio | Side-by-side, intra-line change, syntax | `rich-diff.ts`, new `rich-diff.css` | S |
| 2.6 Markdown craft | Quotes, rules, strikethrough, task lists, three list levels; file previews keep images | `markdown-renderer.ts`, `reply-documents.ts` (Markdown half) | S |

Acceptance: a 200 MiB local `.mp4` plays and seeks from a path in a reply; a clip with a `.vtt` shows named chapters and steps one frame per key press; a 60-page PDF shows page 60 with selectable text; a before/after pair offers four compare modes; a six-series chart shows values on hover; a 300-line diff reads side by side at 1280px and unified at 390px. Agent audio upload also needs Cloud's type list widened, which is outside this repository.

### Phase 3: theater and live (about 4 worker-days)

| WP | Outcome | Owns | Effort |
| --- | --- | --- | --- |
| 3.1 Deck mode | A reply names an ordered deck; the Stage plays it with captions and a progress rail | `stage.ts`, a `deck` fence in `markdown-renderer.ts` | M |
| 3.2 Live artifacts | An `html` fence renders as a page frame; the bridge gains theme and session-event messages | `stage_bridge.js`, `artifact_views.rs`, `rich-code.ts` | L |
| 3.3 Fold scenes into the stage route | Scenes become ordinary stage frames | deletes `scene_wrapper.js`, `scene_wrapper.html`, the wrapper route, `e2e/scene-sandbox.spec.ts`; shrinks `scene-layer.ts` | M |
| 3.4 Retire scheme rewriting | Reports use `light-dark()`; the bridge sets the scheme | deletes `visual_pages.rs:95-372` | S |

Phase 3 is the net-negative phase: 3.3 and 3.4 remove 560 measured lines (`scene_wrapper.js` 49, `scene_wrapper.html` 3, `e2e/scene-sandbox.spec.ts` 230, `visual_pages.rs:95-372` 278) plus their unit tests.

Acceptance: a five-item deck plays start to finish with → alone, on desktop and phone; an `html` fence in a reply renders as a running frame with no attachment; a theme scene still animates and still cannot read Commander's storage, with one frame instead of two; a `light-dark()` report follows Commander's scheme in Safari.

## Decisions for sign-off

1. **Approve Phase 1 as written.** Recommended: yes.
2. **Outbound `https:` from pages** (CDN libraries, fonts, remote images). Recommended: allow. Rollback is removing one word from the policy file.
3. **Rewrite the threat model** to the one retained wall. Recommended: yes, as part of WP 1.1. The current note is already stale: it places the policy at `cas-cli/src/hub/visual_page_csp.txt` (line 38; the file is in `crates/cas-hub/src`) and says video cannot upload (line 109; `crates/cas-factory-ops/src/artifacts/cloud.rs:76-78` allows WebM and MP4).

## Known overlap

GH #2987's in-flight fix edits `reply-documents.ts`, which WP 1.2 mostly deletes. Land that fix first or fold it into WP 1.2; do not run both lanes at once.
