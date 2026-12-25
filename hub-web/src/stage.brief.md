# See everything a turn sent, full size, without leaving the conversation

Audience: the operator reading the evidence a supervisor sent in one turn: screenshots, a before and after pair, a report page, a PDF, a clip.
Decision: look closely at one item, compare it with its neighbour, walk to the next, then return to the same place in the conversation.
Hero form: one item in a full-bleed viewing well, its name and position above it, the viewer's own tools under it and a filmstrip of the turn along the bottom.
Distinctive move: one overlay for every kind of file. An image, a comparison, a page, a PDF and a clip share the same chrome, the same keys and the same filmstrip, so ← and → walk a delivery in the order the reply drew it.
Omitted: editing, downloads, cross-turn galleries, annotation, and any motion. A file with no viewer stays a card and opens its hosted copy; so does a card whose preview failed. Modified link clicks keep open-in-tab.

Design: hub-web/DESIGN.md, Strata. The Stage is an overlay: `--bg-panel` under `--shadow-overlay`, `--radius-container`, inset `--space-6` on desktop; on a phone it is a square full-screen sheet with no shadow, clear of the notch and the home bar. The well is `--bg-raised`; depth is tone. The one accent is the current filmstrip tile: `--bg-active` with a 2px inset `--color-action` edge. Position and zoom are mono, tabular. Before and After are tags. Cuts are instant. The dialog keeps the `image-viewer` class only as the theme surface it answers to (`surface-tokens.json`).

Boundary: `stage.ts` owns the dialog, the chrome, the filmstrip, the keys and one viewer's lifetime; `registerStageViewer(kind, factory)` names the viewer for a kind and a later registration replaces an earlier one. A viewer draws only inside the well and the tool bar it is handed, and asks the Stage for every address, so it never holds a ticket past its item. Each showing of an item gets a well and a bar of its own, and `host.signal` aborts when the Stage steps on or closes: the built-in viewers stop their downloads on it (a PDF's fetch and parse, a clip's buffering, a picture's bytes), and a viewer that draws late anyway writes to nodes that already left the document, never over its successor. A comparison's panes are opaque (`--bg-raised`) in swipe so After's bars and clear pixels hide Before; onion skin and difference clear After's ground on purpose. `stage-image.ts` is the image and comparison viewer; `image-compare.ts` is the comparison itself, the same node in the reply and in the Stage. `reply-images.ts` and `rich-attachment.ts` are the entry points and supply the turn, read from the reply's bubble as it stands when pressed, so a card kept through a redraw still walks with the pictures around it; the Stage cannot roam other turns or mint a path.

State: loading → ready, or a named failure with Try again; an item with no viewer says so and points at Open original. Walking to another item unmounts the viewer, aborts its signal and refuses its late address, so a slow item never draws over its successor. Closing invalidates pending work and restores focus and every ancestor's scroll position. Local state is the index and the viewer's own zoom, pan and compare mode; names and position derive from the item.

Image Studio: fit, zoom to 8× by button, wheel, pinch or + and −, pan by drag or Shift + arrows, 1:1 (one image pixel per CSS pixel, which may pass 8×), Fit width (a tall screenshot starts at its top) and a loupe that follows the pointer at twice the size. The loupe is a hover tool and is not offered where there is no hover. At fit, a sideways touch walks the turn.

Compare: swipe is the comparison with nothing pressed; 2-up, Onion skin and Difference are three toggles, one at a time. Onion skin keeps the slider as After's opacity; Difference blends After into Before so equal pixels go black. A comparison narrower than 30rem stacks 2-up, Before over After, each in the wider picture's shape and the two no taller than 80% of the screen; a wider one sets them side by side. Only 2-up changes the box's height. The handle is 44px.

Fences: a diagram, a chart, a diff and live HTML open from **Open in Stage** on their code frame and walk with the reply's pictures and files, in the order drawn. The Stage draws each again from the fence's own text (`fenceFigure` in `rich-code.ts`), so a diagram fills the well and a chart redraws at its width. They have no Open original: the source is the reply.

Deck: a `deck` fence names an ordered walkthrough of files and fences, each with a title and a caption (`rich-deck.ts`). Its card lists the items; Play deck, or any row, opens the Stage as a deck. The caption sits under the well and a progress rail of one step per item replaces the filmstrip: ahead, shown, and the one in the well, which alone takes the accent. ← → and the steps walk it and it stops at its ends; on a phone a sideways touch on the caption and rail walks it, because a page, a diagram and a diff in the well keep their own touches. A deck the Stage could not show in full stays source.

Live HTML: an `html live` fence runs in the reply and in the Stage in the same opaque frame as a machine page. The machine serves an empty page under the page policy (`stage-live`); its bridge asks the framing Commander for the document, which is posted to that frame's window alone. Nothing is uploaded or stored, the bridge keeps sizing the frame and takes Commander's scheme after the HTML runs, and a machine with no live page leaves the fence as source.

Contact sheet: three or more pictures with nothing but blank lines between them share one grid, each still its own button and its own Stage item, in cells of one 4:3 shape so the grid is even and holds still while pictures load. A Before and After pair is never a cell.

Inputs: ← → items (they stop at the ends), Escape close, the filmstrip, touch swipe; a slider, a field and a playing clip keep their own arrow keys. A page that has been clicked into keeps every key, Escape included: the browser gives a sandboxed frame's keys to the page alone, so Close is the way out until focus is back in Commander. Focus begins at Close, and a control that leaves with its viewer hands focus to the current tile. Every phone target is at least 44px.

Performance: the Stage, PDF Studio and the document reader each load on first use. Nothing new is fetched to open it: a tile reuses the picture the thread already drew.

## Critique

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | One Strata overlay replaces three shells; the filmstrip's single accented tile is the only colour on the chrome. |
| Fit to argument | 5 | The item owns the well; name, n / N and the filmstrip say what it is and where it sits in the delivery. |
| Hierarchy | 4 | Item, then name and position, then tools, then the turn. On a 390px phone the image tools wrap to two rows above the filmstrip. |
| Craft | 4 | Measured in headless Chromium at 1280×800 and 390×844, light and dark: 24px inset on desktop, a square sheet with no shadow on the phone, no horizontal scroll, no control under 44px on the phone. |
| Accessibility | 4 | Native modal named by its item; position is a polite live region; every tool is a named button and every toggle says whether it is pressed; forced colors and more contrast draw an edge. The loupe has no keyboard or touch equivalent beyond zoom. JavaScript is required by Commander. |

Scored by subtle-marten-10 on 2026-12-24 from the Vite fixture site with real renderers and from the production journeys. Protocol traffic is doubled; pinch and swipe use synthetic pointer events, not a physical phone. Evidence lives in the task's artifact directory.
