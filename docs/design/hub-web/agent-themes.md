# Agent-authored Commander themes

Status: design, December 6 2026. This file records decisions only; [DESIGN.md](../../../hub-web/DESIGN.md) stays the spec for Strata.

An agent restyles Commander by setting Strata tokens, and may add its own CSS and one or two background images on top (section 4). Code solves every colour for contrast, the agent sees rendered captures before it applies anything, and every paired browser repaints live. One action reverts.

## What we keep from T3 Code, and what we change

T3 (`~/src/t3code` at `28592454`) gets these right, and we keep them: two seed colours expanded into a full OKLCH palette (`createVividThemeColors`), lightness-only contrast solving (`solveOklchLightness`), a documented set of stylable surfaces, atomic publish with rollback, live push to open clients, and apply-once per set.

| T3 gap | Decision here |
| --- | --- |
| The agent is blind: `THEME_GUIDE` ends "You cannot see the result" | `preview` renders the real Commander specimen headlessly. It returns four captures and a contrast report. `set` accepts only a preview the agent has already received. |
| `colors` overrides are trusted | An override is a starting point. The solver moves its lightness until every pair it touches passes, and reports each move. |
| Free CSS is checked only for file loads, and nothing checks what it does to the text | The same freedom and the same refusal (section 4), checked once on the hub. The preview then measures every line of text on the rendered page and refuses a theme that leaves one unreadable. |
| Keyframes can ignore reduced motion, and CSS can repaint anything | Rails in the first cascade layer hold animation under reduced motion and pace `still`, and keep the needs-you card and the status colours. Theme CSS cannot outrank them. |
| One server's clients only; mobile excluded | Desktop, phone and hosted Commander all use the same machine-hub API. Changes made by hand spread to every paired hub. |
| Undo means "set the stock theme" | Revert goes back one step, a shortcut restores the default, and a history keeps the last ten themes. |

## 1. Theme schema

A **theme spec** is what an agent or the Appearance sheet sends. A **solved theme** is what gets stored and applied.

```json
{
  "name": "Forest night",
  "seeds": { "canvas": "#14201A", "accent": "#5FBF8A" },
  "roles": { "dark": { "link": "#7FD3A4" } },
  "radius": { "container": 14, "control": 8, "tag": 4 },
  "shadow": "soft",
  "motion": { "pace": "standard", "easing": "gentle", "effects": ["crossfade"] },
  "css": ".conversation-shell { background: linear-gradient(var(--bg-root), var(--bg-active)); }",
  "background_image": "<home>/Pictures/dusk.jpg"
}
```

| Field | Values | Bound |
| --- | --- | --- |
| `name` | text | 1 to 40 characters, no newlines |
| `seeds.canvas`, `seeds.accent` | `#RRGGBB` | Required. If accent chroma is 0.05 or more, its OKLCH hue may not fall between 45° and 100°, because amber means "needs you" ([DESIGN.md Colors](../../../hub-web/DESIGN.md#colors)). |
| `roles.light` / `roles.dark` | any of the 15 colourway roles: `canvas mark surface sunken line edge ink ink2 off action on-action link select you on-you` | Optional. Each override is re-solved (section 2). |
| `radius.container`, `.control`, `.tag` | whole px | The `radius.*` ranges of section 1a (container 0 to 32, control 0 to 24, tag 0 to 16), in any order. The pill is `surface["radius.pill"]`. |
| `shadow` | `none`, `soft`, `standard`, `firm` | A preset sets `--shadow-overlay` and `--overlay-backdrop` from a fixed table. Strata's one shadow stays the only shadow. |
| `motion.pace` | `still` (0/0 ms), `brisk` (80/140 ms), `standard` (120/200 ms) | chrome/reveal durations. `surface["motion.chrome"]` and `["motion.reveal"]` replace them (section 1a); `still` and reduced motion still hold both at 0. |
| `motion.easing` | `standard` = (0.2, 0, 0, 1); `gentle` = (0.4, 0, 0.2, 1); `snappy` = (0.1, 0.9, 0.2, 1); `springy` = (0.34, 1.56, 0.64, 1); `linear` | The curves live in `easings` of `hub-web/surface-tokens.json`. |
| `motion.effects` | subset of `["crossfade"]` | Adding an effect requires a DESIGN.md decision. |
| `surface`, `parts` | `{knob: value}` and `{part: {knob: value}}` | Optional. Every other look beyond colour: shape, type, density, depth, motion and icons (section 1a). |
| `css` | CSS text | Optional, up to 100,000 characters. It may not load a file (section 4). |
| `background_image` | absolute path on the agent's machine, or `{light, dark}` with one path each | Optional, and only with `css`. A still PNG, JPEG or WebP of up to 16 MiB each (section 4). |
| `scene` | one offline HTML document | Up to 100,000 bytes locally or 64 KiB in the team library, including inline assets. The rest of the JSON spec has its own 64 KiB limit. |
| `scene_file` | absolute path in a project write root | Use a UTF-8 HTML file instead of `scene`. The same size limits apply. |
| `scene_assets` | flat names mapped to absolute paths in project write roots | Up to 32 textures, models, fonts and data files totaling 16 MiB, counting aliases. The sandbox receives them in `window.sceneAssets`. |

**Solved theme:** `{ solver: 1, name, light: {15 roles: hex}, dark: {15 roles: hex}, radius, shadow, motion, surface?, parts?, css?, background?: {id, media_type} or {light: {id, media_type}, dark: {id, media_type}}, scene?, scene_assets?: {name: {id, media_type, bytes}} }`. Token values are hex, whole px, numbers, enums and font names, and nothing else; `surface` and `parts` are the spec's, checked against the table; `css` and `scene` are the spec's text as sent, and `background.id` names the image the hub kept. Status colours (`needs`, `ok`, `danger`, …) and layout sizes are not part of a theme.

**How a client applies it.** Commander keeps an adopted stylesheet with a single rule, `html[data-theme="custom"]`. It writes each allow-listed property name with `style.setProperty`: `--light-*`, `--dark-*`, `--radius-container|control|tag`, `--shadow-overlay`, `--overlay-backdrop`, `--theme-motion-*` and the surface knobs of section 1a. The browser re-checks each value's shape and never parses style text for the tokens. The theme's `css` goes into a second adopted sheet (section 4). This is the same mechanism as `html[data-colourway]`, so the scheme blocks, print set, more-contrast and forced-colours rules in `tokens.css` keep working unchanged.

**Built-in colourways are themes too.** The current choice is either `{ colourway: "moss" }` or `{ custom: <solved theme> }`. The colourway choice moves from `localStorage` into the same synced state. `localStorage` remains only as a boot cache so the page doesn't flash. Scheme (system, light, dark) stays per device: a theme always carries both schemes.

## 1a. Surface beyond colour

Colour was half a look. Every Commander component now draws its corners, edges, type, spacing, depth, motion and icon strokes from tokens, and a theme may turn all of them. `hub-web/surface-tokens.json` is the one table: the knobs and their bounds, the font presets, the elevation presets, the paces, easings and icon strokes, and the named parts. `hub-web/scripts/generate-tokens.mjs` writes the derived tokens from it, `hub-web/src/theme-surface.ts` checks and writes a theme's values, `cas-cli/src/theme/surface.rs` refuses a bad spec and tells an agent the vocabulary. No other file lists a knob or a part; adding one is a change to that table.

```json
{
  "surface": { "radius.pill": 0, "border.width": 3, "type.ui": "typewriter", "density": 1.2, "shadow.raised": "hard" },
  "parts": { "badge.unread": { "radius.tag": 12 }, "composer": { "density": 1.4, "type.scale": 1.2 } }
}
```

`surface` is global. `parts` rebinds the same tokens on one part's own elements, so the rest of the page keeps the global look; the derived tokens (`--fs-*`, `--space-*`, control heights) are declared again on every part, so a scale or a density set on a part re-resolves inside it. A part's knob beats the surface's, and a surface knob beats the legacy field it names (`radius`, `motion`). The motion knobs are surface-only. A theme with neither field stores neither, so existing themes do not change.

**What is refused.** A bound exists only to keep Commander usable: type that stays readable (scale 0.92 to 1.5, weights 300 to 900, leading 1.2 to 2), hit targets that stay tappable (density 0.8 to 1.5 on spacing, with control heights floored at 28px and 44px on touch), a focus ring that stays visible (2 to 6px), a hairline that stays a line (1 to 4px), motion held at 0 by `still` and reduced motion, and no symbol or icon font in place of words (more than six families, or a name that is not a family, is refused too). A refusal is `out_of_bounds`, names the knob, quotes the value and says what is allowed. Radius 0, dashed borders, hard shadows, a monospace interface and a 999px pill are taste, and pass.

**What reaches a stylesheet.** Only table text: a number inside its bounds, an enum key mapped to its table value, a font name matching the table's pattern. The hub's text never becomes style text, and the boot cache (`theme-bootstrap.js`) applies the same shapes as `theme-paint.ts`; `theme.test.ts` runs both on the same inputs.

**Lint.** `npm run lint:css` (stylelint) refuses a literal radius, shadow or transition in component CSS. `npm run lint:surface` refuses a literal font size, line height, family, weight, tracking, spacing, border width or style, or animation duration, and `npm run lint:markup` refuses an icon `stroke-width` not in the table. Each takes a named, counted exception (a CSS triangle, a 16px input floor, a decorative loop) and fails when the count drifts either way.

**Inventory.** Every knob, what it writes and what it reaches:

| Knob | Writes | Range (default) | Reaches |
| --- | --- | --- | --- |
| `radius.container` | `--radius-container` | 0 to 32px (16px) | Panels, cards, dialogs, sheets, the composer and code frames. |
| `radius.control` | `--radius-control` | 0 to 24px (10px) | List rows, menu items, wells nested in a card. |
| `radius.tag` | `--radius-tag` | 0 to 16px (6px) | Facts that cannot be pressed (status labels, counts, key hints, fields). |
| `radius.pill` | `--radius-pill` | 0 to 999px (999px) | Everything you can press (buttons, chips). 0 makes every button square. |
| `border.width` | `--line-width` | 1 to 4px (1px) | Hairlines, card edges and control outlines. |
| `border.rule` | `--state-rule-width` | 1 to 6px (2px) | The heavier rules: critical edges and the open row's edge. |
| `border.style` | `--line-style` | solid, dashed, dotted, double (solid) | How every hairline and control outline is drawn. |
| `focus.width` | `--focus-ring-width` | 2 to 6px (2px) | The keyboard focus ring. It never goes under 2px. |
| `type.scale` | `--type-scale` | 0.92 to 1.5 (1) | Multiplies every text size (12 to 21px steps). Below 0.92 text stops being readable. |
| `type.leading` | `--line-ui` | 1.2 to 2 (1.43) | Line height of interface text. |
| `type.tracking` | `--tracking-label` | -0.02 to 0.2em (0.08em) | Letter spacing of the small uppercase eyebrow labels. |
| `type.weight.regular` | `--weight-regular` | 300 to 900 (400) | Body text weight, in steps of 100. |
| `type.weight.medium` | `--weight-medium` | 300 to 900 (500) | The emphasised weight (names, counts), in steps of 100. |
| `type.weight.semibold` | `--weight-semibold` | 300 to 900 (600) | The heading weight, in steps of 100. |
| `type.ui` | `--font-ui` | preset or up to 6 families (inter) | The interface face. A preset name, or up to six family names; Inter follows as the fallback. |
| `type.mono` | `--font-mono` | preset or up to 6 families (jetbrains-mono) | Identifiers, codenames, paths, code and raw output. Same forms as type.ui. |
| `type.display` | `--font-display` | preset or up to 6 families (inter) | Titles: the wordmark, the list title and the connection verdict. Same forms as type.ui. |
| `density` | `--density` | 0.8 to 1.5 (1) | Multiplies every gap, padding, margin and control height. Hit targets keep their floor (28px, 44px on touch). |
| `shadow.raised` | `--shadow-raised` | none, soft, standard, firm, hard (none) | Panels, cards, bubbles and code frames. Overlays use the top-level shadow. |
| `shadow.control` | `--shadow-control` | none, soft, standard, firm, hard (none) | Buttons and chips. |
| `motion.chrome` (surface only) | `--theme-motion-chrome` | 0 to 400ms (120ms) | Hover and focus changes. Replaces the pace's value. Reduced motion and pace still hold it at 0. |
| `motion.reveal` (surface only) | `--theme-motion-reveal` | 0 to 800ms (200ms) | Dialogs, sheets and disclosures opening. Replaces the pace's value. |
| `icon.weight` | `--icon-weight` | 0.6 to 2 (1) | Multiplies the stroke of every line icon (1.5 to 2.3 units at 1). |


Every part, the elements it selects and the depth level it draws with. A part may set every knob except the surface-only ones; the knobs a part's elements read are the ones above, so this table is the component to token map:

| Part | Selector | Depth | Skin moments beyond enter, idle, hover and press | Covers |
| --- | --- | --- | --- | --- |
| `list` | `.conversation-sidebar` | none | none | The conversation list column. |
| `list-row` | `.conversation-row` | none | `new-message` | One conversation in the list. |
| `project-card` | `.project-card` | raised | none | A project's card in the list. |
| `badge.unread` | `.conversation-unread` | none | none | The unread count on a row. |
| `chip.status` | `.status-chip` | none | none | Status labels on cards, rows and the team. |
| `chip` | `.chip` | control | none | Filter, machine and project chips. |
| `button` | `.btn` | control | none | Every button. |
| `icon-button` | `.icon-button, .btn-icon` | control | none | Icon-only buttons. |
| `header` | `.conversation-heading` | raised | none | The open conversation's header panel. |
| `context-rail` | `.conversation-context` | raised | none | The context rail. |
| `thread` | `.thread` | none | none | The whole message column. |
| `bubble.supervisor` | `.thread .turn:not(.you) .bub` | raised | `new-message` | The supervisor's messages. |
| `bubble.operator` | `.thread .turn.you .bub` | raised | `new-message` | Your messages. |
| `composer` | `.conversation-composer` | raised | none | The composer panel. |
| `field` | `.field-control` | none | none | Labelled form fields. |
| `ask` | `.obj.t-a, .pinned-ask` | raised | none | Needs-you question cards. Their colours stay fixed; their shape and type are yours. |
| `attention` | `.attention-item` | raised | none | Attention timeline items. |
| `work-row` | `.work-row` | none | none | Work steps in the thread and the worker timeline. |
| `code-frame` | `.code-frame` | raised | none | Code and diff frames. |
| `rich-content` | `.rich-media, .rich-diagram, .rich-attachment, .rich-diff` | raised | none | Images, diagrams, attachments and diffs in replies. |
| `palette` | `.command-palette` | none | none | The command palette. |
| `dialog` | `dialog` | none | none | Every dialog. |
| `sheet` | `.launch-sheet, .accounts-sheet, .appearance-sheet, .quality-sheet` | none | none | Full sheets: new session, accounts, appearance, quality. |
| `menu` | `.accounts-menu, .fleet-ops-menu-items` | none | none | Pop-up menus. |
| `toast` | `#toast` | none | `enter` (when it is shown), `success` | The toast. |
| `emoji-picker` | `.emoji-picker` | none | none | The emoji picker. |
| `image-viewer` | `.image-viewer` | none | none | The image viewer. |
| `team` | `.team-panel` | raised | none | The Team panel and its lanes. |
| `release-firework` | `.firework-show` | none | none | The release celebration and the supervisor's shows (a full-window canvas while one plays). |
| `theme-chip` | `.theme-chip` | control | none | The look control in the list header. |
| `crown` | `.project-card-crown, .team-crown` | none | none | The crown line: which session holds a project. |
| `empty-state` | `.conversation-empty, .attention-empty, .launch-empty, .empty-pane-slot` | none | none | Empty states: no conversations, no attention, no sessions. |
| `progress` | `.release-progress` | none | none | A release's progress block. |
| `loading` | `.conversation-loading, .conversation-skeleton, .launch-skeleton` | none | none | Loading states: opening a conversation, the list and the launch sheet filling in. |

Cassy's agent-facing text (the `theme` tool's vocabulary and the `cas-commander-themes` skill) is generated from or points at the same table.

**Demo.** `hub-web/fixtures/solved-print-shop.json` turns the knobs the other way: square everything, 3px edges, hard shadows, a typewriter interface with slab titles, wide tracking, heavy weights, loose density, no hover motion, and a roomier, larger composer. `docs/design/hub-web/captures/surface/print-shop-{desktop,phone}-{light,dark}.png` are the specimen under it (1280×800 and 390×844); `default-{desktop,phone}-light.png` are the same page with no theme. Regenerate them with the specimen's `?fixture=theme-specimen&theme=served` address and that fixture served as `preview-theme.json`.

## 1b. Component skins

A part may carry one more key, `skin`: its own colours, a fill, sprites and motion, beyond the global tokens. Every part in the table of section 1a exposes all of it; the vocabulary lives in `hub-web/surface-tokens.json` (`skin`, and each part's `moments`), is checked by `cas-cli/src/theme/skin.rs` and `hub-web/src/theme-skin.ts` (`parseSkin`) and is read to agents by the `theme` tool. `hub-web/fixtures/skin-demo-spec.json` is a theme ("Paper stage") that uses all three on eleven parts; `docs/design/hub-web/captures/skins/` holds the specimen under it, `skin-demo-{desktop,phone}-{light,dark}.png` (1280×800 and 390×844), one view per skinned part (`skin-{empty-state,team,toast,sheet}-desktop-light.png`) and a short recording, `skin-demo.webm`. Regenerate them with the recipe at the end of section 1a, serving `hub-web/fixtures/solved-skin-demo.json` as `preview-theme.json`.

```json
{ "parts": { "project-card": { "skin": {
  "colors": { "surface": ["#FBF7EE", "#1F2A2B"] },
  "fill": { "gradient": { "kind": "linear", "angle": 160, "stops": [{ "at": 0, "color": ["#FFFFFF80", "#00000040"] }, { "at": 100, "color": ["#FFFFFF00", "#00000000"] }] } },
  "sprites": { "seal": "data:image/svg+xml,...", "corner-br": "data:image/svg+xml,..." },
  "motion": { "enter": { "keyframes": [{ "at": 0, "opacity": 0, "y": 10 }, { "at": 100, "opacity": 1, "y": 0 }], "duration": 300, "easing": "gentle" } }
} } } }
```

| Hook | What a theme gives | Placed by |
| --- | --- | --- |
| Skin | `colors` (a role, `#RRGGBB` or `[light, dark]`: `surface`, `sunken`, `mark`, `select`, `line`, `edge`, `ink`, `ink2`, `action`, `on-action`, `you`, `on-you`), rebound on that part alone; `fill` (a `linear`, `radial` or `conic` gradient of 2 to 6 stops, and/or a pattern: `stripes`, `dots`, `grid` or `checks`, 4 to 64px) | the part's own selector |
| Sprites | `sprites`, a still PNG, JPEG, WebP or SVG as a `data:` address, 16 KiB each and 40 KiB together | the slots `mascot`, `seal`, `corner-tl`, `corner-tr`, `corner-bl`, `corner-br`, `edge-top`, `edge-bottom`, `tile`, `cover` and `cursor` |
| Motion | `motion`, keyframes of `opacity`, `x`, `y` (px), `scale` and `rotate` (deg), 2 to 8 frames, 40 to 800 ms (1 to 8 s for a loop), an easing from the table, repeat up to 3 | the moments `enter`, `idle`, `hover`, `press` on every part, and `new-message`, `success` on the parts that name them (the column of the part table) |

**Rails.** A skin changes no layout (it paints behind the content and moves only the compositor's properties) and loads nothing: a sprite is stored with the theme, an address on the network or a path is refused as `image_refused`, as is a sprite over its size. Ink must read on what a skin paints: the shipped contrast pairs are checked with the part's own colours, and ink is checked against every gradient stop and pattern colour laid over the part's surface (alpha included), in both schemes. A picture behind text is measured by the preview's captures, in every view that shows the part (section 5). The skin is refused as `contrast_unsolvable` when ink reads below 4.5 to 1. The page's CSP does not change: images are `data:` addresses and the stylesheet is built from table text. A skin that fails the check on the device is dropped whole, and the part keeps the global tokens; the theme still loads. Under forced colours a skin is not painted.

**Over the component's own CSS.** A skin's wash and cursor are `!important` in the theme's sheet, so a component's own `background:` at higher specificity cannot reset them; the first-layer rails of section 4 still outrank them (an open needs-you card keeps its fill). Colours only rebind tokens, and motion rides custom properties on the part, so neither fights a component's rules.

**Motion yields.** A skin moves only when the system's reduced-motion setting and the device's "Calm" switch (Appearance, Motion; `html[data-calm]`, kept per device) both allow it. Under either, every moment stops and a part's `enter` becomes a 200 ms fade. There is no `exit` moment: a part leaves the page at once, and CSS cannot play a leave. An `enter` ends where the part rests, so end its last frame on the part's own look (opacity 1, no offset); a part that rests hidden, like the toast, plays its `enter` when it is shown.

## 2. OKLCH contrast solver contract

- **One pair list.** The `PAIRS` and wash checks in `hub-web/scripts/generate-tokens.mjs` move into a `$contrast` block in `hub-web/design-tokens.json`. Two readers use it: the generator, which still refuses a bad built-in colourway, and the Rust solver. Neither keeps its own copy.
- **Pure and deterministic.** `solve(spec) -> Solved | Refusal`. The same spec always gives the same bytes, and output carries `solver: 1`.
- **Derivation.** Neutral fields take the canvas hue, with chroma capped at 0.05 to keep the flat look. They sit at Slate's measured lightness offsets from canvas: in light, surface is above canvas, and mark and sunken are below; in dark, surface is above mark, mark above canvas, and sunken lowest. Accent roles take the accent hue. The scheme that the canvas does not anchor is mirrored in lightness with the same hues.
- **Order.** Fields are solved first (`canvas mark surface sunken select you action`), then the foregrounds on them. Status colours are fixed, so a field's lightness is also constrained by the status inks that must read on it.
- **Moves.** Only lightness moves, by bisection as in T3; hue and chroma stay, mapped into the sRGB gamut. Every pair in `$contrast` must pass in both schemes: text at least 4.5:1, marks at least 3:1, plus the washes. Each pair of adjacent tone steps must differ by at least 0.02 ΔL, so depth stays tone.
- **Report.** `{ pairs: [{fg, bg, scheme, ratio, floor, pass}], adjusted: [{role, scheme, from, to, because: "<fg> on <bg>"}] }`.
- **Refusal.** When no lightness satisfies a constraint, nothing is saved. The refusal has code `contrast_unsolvable` and names the pairs. An amber-band accent is refused with `accent_reserved_hue`, and an out-of-range bound with `out_of_bounds`.

## 3. MCP tool `theme`

`theme` is a new deferred Cassy MCP tool, backed by one Rust module, `cas-cli/src/theme/` (schema, solver, store and captures). The hub routes and the `cas theme` CLI call the same module, so the module is the seam and these three are its only callers.

| Action | Input | Output |
| --- | --- | --- |
| `read` | none | `current` (colourway or solved theme, author, intent, revision, set_at), `owner` (`operator` or `open`), `mood_themes` (on/off), `next_mood_set_at`, `history` (up to 10: id, name, author, set_at), the built-in colourways, and `vocabulary` (every role with one line on where it paints, the bounds table and the pair list). |
| `preview` | a theme spec | `preview_id` (content hash), the solved theme, the contrast report, and `captures`: four PNGs (desktop 1280×800 and phone 390×844, light and dark). These come back as MCP image blocks plus file paths. If no headless browser is available, `captures_unavailable` explains why and how to fix it, and the report still comes back. |
| `set` | exactly one of `preview_id` (from the last 30 minutes), `history_id` or `colourway`; plus `intent` = `requested` or `mood` | `revision`, `applied` (`hubs_written`, and `browsers_paired`: browsers paired to this hub with a credential it still accepts; an open page or a repaint is not claimed, because only the running hub knows it), and a revert hint. A raw spec is refused (`preview_required`): the agent has to look first. |
| `revert` | `to` = `previous` (default) or `default` | `revision`, plus what is now current |
| `save` | optional `preview_id` to save a local preview, otherwise the current custom theme. Optional `name` and `description` | The active team's Cloud entry with its name, description, author, machine and timestamps. Saving the same name replaces the entry's spec and metadata. |
| `list` | none | The active team's Cloud entries, ordered by name, with the description and other metadata for each entry. |
| `rename` | Existing `name` and `new_name` of 1 to 40 characters on one line | The same Cloud entry under the new name. `library_name_taken` leaves both entries intact. An applied copy on this machine keeps its look and updates its name. |
| `delete` | Exact saved `name` | `deleted: true` when Cloud removes that entry. Any applied copy stays in use until changed. |
| `celebrate` | `show`: a firework show, or the name of a preset | `seq`, `name`, `author`, `fired_at`, `shells`, `duration_ms` and `hub_running` (false: no hub is running here, so nothing played). Not a theme: it changes nothing a page keeps. |
| `apply_from_library` | `name` to preview. After viewing the captures, call again with `name`, `preview_id` and `intent`. | The first call returns the local preview and library metadata. The second applies through `set` when the current library spec still solves to the matching local preview. |

- **Roles.** Any session can call `read` and `preview`. Supervisors and interactive sessions can call `set`, `revert`, `rename`, `delete` and `celebrate`. Factory workers get `role_refused` for those actions.
- **Shows.** `celebrate` fires a firework show in every open Commander. `hub-web/firework-show.json` is the one table behind it: the same bounds, shape defaults, colour roles and presets are read by `cas-cli/src/theme/show.rs` to refuse a show naming the field and by `hub-web/src/firework-pattern.ts` to draw it. The hub keeps the last 10 shows with their authors (listed by `read`), allows one every 10 seconds (`show_rate_limited`, with `retry_at`) and announces each as a `show_fired` machine event. A page plays a show it receives live, never one replayed to a new connection, and plays nothing under reduced motion or in a hidden tab. The release firework is the table's `release` preset.
- **Author.** The author is the caller's agent name and role, taken from the MCP session, never from input. Commander shows it.
- **Library.** Sign in to Cloud and use a project linked to the team. Cloud checks team membership and records the author and saving machine. Explicit saves and autosaves upload verified files from the hub. Each background can be up to 16 MiB. The team reuses matching files across names and saves. The library stores artifact references and keeps local paths private.
- **Gallery pictures.** Appearance shows each team theme as a 16:9 picture of the desktop page in the scheme on screen. `GET /v1/theme/library` gives every entry a `thumbnail` key naming this version of its pictures, and `GET /v1/theme/library/thumbnail?name=&key=&scheme=` answers with one. The hub answers from its own copy in `theme/thumbnails`, else the picture saved with the entry, else a desktop capture it makes itself, one theme at a time. It answers `204` when the key is an older one or no browser can photograph the theme, and the card keeps its palette sketch. A save from a preview uploads a compact 640x400 JPEG for each scheme only when Cloud advertises `capabilities.theme_thumbnails`. An entry without pictures, or with ones this machine cannot read, still reads, previews and applies. Reading the catalog removes the hub's copies for entries that left the library or changed.
- **Size limits.** If the serialized spec exceeds 64 KiB, Cassy transfers the scene HTML as a separate team artifact. If either the UTF-8 scene or the remaining JSON exceeds 64 KiB, `library_spec_too_large` reports the measured size and limit before upload. Cloud must advertise `capabilities.scene_assets` before Cassy saves a bundle, a separate HTML file or paired backgrounds.
- **Import.** The receiving machine checks team, purpose, type, size and SHA-256 before storing the files and capturing a local preview. Applying checks the preview ID and the saved bytes again. Legacy inline scenes and single backgrounds still work.
- **Automatic saves.** Applying a custom theme queues a save on that machine. Agent applies use the project's linked team and Commander choices use the selected user team. The hub retries while Cloud is unavailable or signed out. A theme already in the library keeps its ID and a different look sharing the same name gets a suffix. Appearance and `theme read` show the save status alongside the applied look. To recover reviewed history, use `cas theme save-history --team <selected-team-id> --history-id <id>` with one flag per history entry. Recovery leaves the applied look in place.
- **Refusal codes:** `preview_required`, `preview_expired`, `contrast_unsolvable`, `accent_reserved_hue`, `out_of_bounds`, `css_loads_file`, `image_refused`, `render_unreadable` (with the lines as `pairs`), `role_refused`, `mood_themes_off`, `operator_holds_theme`, `mood_rate_limited` (with `retry_at`), `show_rate_limited` (with `retry_at`), and `hub_state_unwritable`.

### Mood themes: the supervisor's own path

The supervisor uses the same tool, with `set intent=mood`.

| Rule | Decision |
| --- | --- |
| Opt-in | The `mood_themes` setting is off by default. The operator turns it on in Appearance ("Let supervisors theme Commander to their mood"). While it is off, `mood_themes_off`. |
| Operator's choice wins | Any manual choice in Commander sets `owner=operator`, and so does an agent `set intent=requested`, because the operator asked for it in the conversation. Mood sets then get `operator_holds_theme` until the operator presses **Hand back to supervisors**, which sets `owner=open`. |
| Rate limit | At most one mood set every 5 minutes per hub, counted from the last mood set. Previews are not limited, but they run one at a time per hub and are cached by `preview_id`. |
| Visible | While an agent's theme is current, the Commander header shows a chip: "Theme: Forest night · agile-hawk-33 · mood", with **Revert**. The same line heads the Appearance sheet. |
| One-step revert | **Revert** on the chip, `theme revert`, or the shortcut. |
| Honesty | Whether `intent` says `requested` or `mood` is the agent's claim. It is recorded in history and shown on the chip, and the skill says when each applies. The operator can always see who did what and undo it. |

## 4. A theme's own CSS and image

The operator asked for T3 Code's freedom (December 6): the agent that sets the theme writes real CSS, so it can draw gradients, shapes and moving backdrops. The page itself is solid `--bg-root`; the fixed bands that used to sit behind it are gone, so a theme with no CSS is a solid page.

- **Who.** Only a session that may `set` can apply one: supervisors and interactive sessions. A worker's `set` is `role_refused` as for any theme.
- **The one refusal, as in T3.** The CSS may not load a file: no `@import`, no `image-set()` or `src()`, and `url()` only for `#id` or a `data:` image. `cas-cli/src/theme/css.rs` reads the text as a browser tokenizes it. A backslash escape outside a string is refused as well, because it can spell `url` where the reader would not see it; so an escaped class name such as `.sm\:flex` cannot be used. The refusal is `css_loads_file` and quotes the place.
- **Images are still.** A `data:` image and the background image must be a PNG, JPEG or WebP that does not animate, or (in a `data:` address only) an SVG with no animation, `<image>` or `<foreignObject>`. Anything else is `image_refused`. The motion rails stop CSS animation, and an image that animates itself would move regardless.
- **Background image.** `preview` copies the file into `~/.cas/hub/theme/images/<content hash>`, and the solved theme carries `{id, media_type}`. Commander fetches it from `GET /v1/theme/image/{id}` and exposes it to the CSS as `var(--theme-background-image)`. A `{light, dark}` pair keeps both files and both ids; the variable follows the page's scheme, so a scheme change switches the still without applying the theme again. `preview` refuses the spec if either file does not decode and measures each scheme's text over its own still. `set` and `revert` change nothing if a kept half is missing or altered. Images no applied theme, history entry or kept preview shows are removed.
- **How a client applies it.** `hub-web/src/theme-css.ts` puts the text into one adopted stylesheet, after the app's styles and unlayered, so it can restyle anything the rails do not hold. The preview specimen paints through the same function.
- **Rails.** These sit in an anonymous first cascade layer of `tokens.css` and `styles.css` with `!important`. An important declaration in the first layer outranks every later layer and all unlayered CSS, and an anonymous layer cannot be reopened, so the theme's sheet never wins:
  - under `prefers-reduced-motion: reduce`, and when the theme's pace is `still`, every animation and transition is `none`;
  - while the tab is hidden, animations are paused;
  - the status colours, and the fill and ink of an open needs-you card, keep their values.
  On a phone, `theme-css.ts` also drops keyframes that animate anything but `transform` and `opacity`, so a moving backdrop costs the compositor only.
- **Checked on the page.** The solver proves the tokens; it cannot know what the CSS puts behind the text. `preview` therefore measures the rendered page (section 5) and refuses with `render_unreadable`, naming each line and its capture. A theme with CSS or an image can be `set` only from a preview that was captured, so one is never applied unseen.

Known limits. The rails answer rules aimed at what they hold; they are not a sandbox, and CSS that hides a whole ancestor of the needs-you card hides the card. The rendered check measures the still frame the captures show, not every frame of an animation. The hub is the only place the CSS is checked; Commander relies on that check, the constructable sheet and the hub's content security policy.

### Scenes

A scene is a live picture behind the panels: one offline HTML document with optional scene files the agent supplies (people, things, weather), run in a sandboxed frame. It is the part of the theme that can run script, so it is the part with the most rails (`visual-replies-threat-model.md`, T5).

- **Served apart.** `POST /v1/theme/scene/{id}` (DPoP, machine read) mints a ticket from a ticket store of its own, so a scene ticket cannot open a visual reply and the reverse. `GET /v1/scenes/{ticket}/{id}/wrapper` serves fixed trusted wrapper bytes; its sibling `scene` serves the document under the visual-reply page policy plus `sandbox allow-scripts; script-src 'unsafe-inline'`, without the hub's origin as a source, framed only by the origin that minted the ticket and the hub wrapper (`frame-ancestors` additionally includes `'self'`). Both routes recheck the minting device on every fetch.
- **Framed behind the panels.** `hub-web/src/scene-layer.ts` puts the frame at the back of the page with `pointer-events: none`, `aria-hidden` and `sandbox="allow-scripts"`, on the inner scene, inside a trusted `allow-scripts allow-same-origin` wrapper, and makes the page canvas transparent. The wrapper intersects its deny-network hashed-script response CSP with an exact scene-path `frame-src` policy before creating the child. The scene shows only where the theme's own CSS made a panel translucent. Forced colours hides it.
- **Rails.** Accept a versioned `{scene: "hello", version: 1}` from `parent` with one transferred `MessagePort`, then remove the window listener. All subsequent state, ping/pong and the fixed v1 signals use that port; window replies are ignored. Signals are `time-of-day` with a local bucket, `merge-landed` without extra fields, and `needs-you` with a nonnegative integer count. Names, ids and free text stay in Commander. The trusted wrapper blocks self-navigation outside its exact scene ticket route before relaying the port (threat model T5). The scene is told `{scene: "state", still, lite, paused, dark, ambient}` and answers a once-a-second `{scene: "ping"}` with `{scene: "pong", frames, work}`. `still` (reduced motion, or pace `still`) means one still frame; `lite` is a phone; `paused` is a hidden tab, which is never judged; `ambient` is Tank Mode, when the panels are hidden and the scene has the whole page, under the same budget. A bundled scene has up to 30 s for the initial frame load. Once the wrapper loads and receives its port, the usual 3 s heartbeat deadline applies. A scene silent for 3 s, over budget (more than a quarter of the time, or 8 ms a frame) on 3 beats in a row, or that loads a second document is taken away, and the header chip adds "scene paused". Any other look, Revert included, removes the scene.
- **Tank Mode.** `hub-web/src/tank-mode.ts` hides Commander so the whole scene shows: Ctrl/Cmd+Alt+A, the look control's Tank Mode button (drawn only while a scene is), or this device's idle time from Appearance, which is off until chosen. `html[data-ambient]` fades `#app` out and makes it inert, and one cover over the page takes every pointer. `data-scene` is set when the scene's frame loads, so none of these start the mode over a frame still loading. Any key, click or tap brings Commander back with focus where it was, and the input that woke it does nothing else. A modifier wakes on its own release, when no other key was pressed with it, because it may start the shortcut. A notice (`#toast`) stays above the cover but takes no pointer, so the click that wakes Commander cannot dismiss it. Replies that arrive meanwhile in the open conversation stay unread until that conversation is on screen: Commander is back, Team is not over it and the tab is visible. Each key that started or ended the mode is spent until its own keyup; no other key frees it, and a fresh press of the same key is what frees one whose keyup was missed. The second press of a double-click is spent whole: `pointerdown` comes before the click count is known, so on `mousedown` the press is cancelled with a `pointercancel` for whatever armed on it (a conversation row opens on the press alone), and its `pointerup`, `mouseup`, `click` and `dblclick` go nowhere. Requests are compared by identity (conversation and request id), not by count, so a request that takes another's place still wakes Commander; a request on an ended session is not in Needs you and is not counted. Focus lands on the request only once it is on screen: the asking conversation's Needs you shortcut while it is on the page (a machine filter gives way, a search only when it hides it), or on a phone the open asking conversation's thread when it is in view, else the list and the shortcut. A request's wake has no other focus target and opens, answers and sends nothing. The scene going out of sight wakes Commander too, whether `data-scene` is removed or forced colours hides the frame. A request that was already waiting stays on the exit button with its count, and idle time never starts the mode over one. The hiding and the exit button are rails in the first cascade layer, so a theme's CSS can neither keep the chrome up nor remove the way back. The rendered check of section 5 is unchanged: it measures the panels as they are when shown.
- **Captured and checked.** The specimen mounts the scene through the same layer, told to hold still, and waits for its first frame. A scene is a thing that paints freely, so the rendered check of section 5 runs for it: the plain baseline has no scene, the themed shots have it, and text the scene leaves below its floor refuses the preview. Without a photographed preview a scene cannot be set.
- **Two example scenes.** `hub-web/scenes/claw-clip.html` is the vocabulary's `example_with_scene` ("Blustery day"): the operator's steel-blue claw clip tumbling across a windy sky, a small person chasing it. SVG moved by CSS transform only, so it costs no script and answers every ping with zero work. `hub-web/scenes/rain-walk.html` is `example_with_weather` ("Rainy walk"): a person with a red umbrella walking into slanted rain and hopping puddles, drawn on a canvas, so it reports honest `work` (about 1% of a core on desktop). Both are one blessed path for a new scene: still frame first, `lite` crop or lighter draw on a phone, nothing running while paused. Their captures, desktop and phone, light and dark, are in `docs/design/hub-web/captures/scenes/`, named `<scene>.<kind>.<viewport>-<scheme>.png`: `preview` is the real `theme preview` (the still frame under reduced motion, and the lite draw on the phone), `moving` is the scene playing alone. The `cas-commander-themes` skill states the contract in one table and a copyable skeleton.

## 5. Captures: where and how they are rendered

- **Specimen.** `hub-web/fixtures/theme-specimen` is composed from existing visual-QA fixture renderers. It has the list with an open row, a thread with supervisor and operator bubbles, the amber ask card, a code frame, the composer, pills and tags, and a dialog over the scrim. Together these paint every themed role, all four radii and the overlay shadow. It is built as a second Vite entry into `hub-web/dist/theme-specimen.html` and embedded in `cas` like the rest of `dist`. It is also added to `FIXTURE_NAMES`, so the strict visual-QA gate covers it in every built-in colourway and it cannot rot.
- **Renderer.** The theme module serves the embedded specimen from a temporary loopback listener (`127.0.0.1:0`). It is up only for the capture and doesn't need the hub running. It passes the solved theme in the query string and the scheme as `html[data-scheme]`, so no media emulation is needed.
- **Browser.** Lookup order: `CAS_THEME_BROWSER`, then Playwright's `chromium-headless-shell`, then system Chrome or Chromium on Linux and macOS. Each run is `--headless=new` with a throwaway `--user-data-dir`, `--hide-scrollbars`, `--window-size` and `--screenshot`. On Linux it also gets `--ozone-platform=headless`. `DISPLAY` and `WAYLAND_DISPLAY` are removed from the child's environment, so it never touches `:0`. Each capture has a 20-second timeout, and the four run in parallel.
- **Output.** Captures go to `~/.cas/hub/theme/previews/<preview_id>/{desktop,phone}-{light,dark}.png`, next to `report.json`, and only the last 20 previews are kept.
- **Rendered contrast check.** For a theme with CSS, an image, a scene or a skin, each of the four views is photographed four more times: with and without the theme's CSS, each once as it is and once with every glyph transparent. The specimen lists where its lines of text are (`data-theme-probes`) with the thread already at its newest message and entrances finished; a pixel that differs between the two shots is a glyph pixel, and a line's contrast is its ink against the ground under those pixels, taken at the tenth percentile so antialiased edges do not decide it. A line fails below nine tenths of its floor (4.5, or 3 for large text), or of what the same theme measures without its CSS when that is lower, so the CSS answers only for what it changed. A second view, `conversation-show-work`, is always measured the same way: progress notes and work rows have no room on the specimen's one screen. Up to four browsers run at once, and the verdict is saved as `unreadable.json` beside the captures, with the views it measured: a folder whose verdict measured fewer views than the theme now needs is photographed again. The specimen shows no toast, sheet or empty state, and closes its dialog while it measures, so a part whose skin carries a sprite and that the specimen does not show is measured the same way in the view that does: its `view` in `hub-web/surface-tokens.json` (`?view=` on the specimen page). A line it leaves unreadable names that view, and the themed shot of the view is kept beside the captures as `<view>-<viewport>-<scheme>.png`.

## 6. Storage and sync

- **Machine hub state.** `~/.cas/hub/theme/state.json` holds `{ revision, set_at, current, owner, mood_themes, last_mood_set_at, history[10] }`. It sits beside the pairing store, following the same precedent as `dismissed-sessions`. Writes are atomic, using a temporary file and a rename under a lock, and a failed write leaves the previous state in place.
- **Routes.** `GET /v1/theme`, `PUT /v1/theme` (a manual choice, or a settings or hand-back change), `POST /v1/theme/revert` and `GET /v1/theme/image/{id}` (a theme's background image, immutable under its content hash) all use `Scope::MachineRead`, a read-level scope like the `Scope::SessionRead` that dismissals use. A theme is the operator's own cosmetic preference, not fleet control.
- **Live push.** The hub watches `theme/` with the `notify` crate it already depends on, and emits a new `MachineEventKind::ThemeChanged` on `/v1/events`, with `{ revision, set_at }` in its `payload`. Browsers then `GET /v1/theme`, and they also fetch it when they connect. A browser applies a revision only once, so replayed events are ignored. Re-setting identical content still bumps the revision.
- **Across machines.** A browser paired to several hubs applies the newest `set_at` among them, so one operator sees one look everywhere. Agent writes go only to the hub on the agent's own machine. Manual choices, the mood toggle and hand-back go to every hub the browser can reach, so a hold on one machine can't be beaten by a mood set on another.
- **Hosted Commander** (`hub.petrastella.io`) is a static origin that talks to the same machine hubs, so it gets themes with no extra work and stores nothing. Using CSSOM `setProperty` on an adopted sheet needs no CSP change.

## 7. Reduced motion

A theme writes `--theme-motion-chrome`, `--theme-motion-reveal` and `--theme-motion-easing`, never the product motion tokens. `--motion-easing` becomes `var(--theme-motion-easing, cubic-bezier(0.2, 0, 0, 1))`, and `generate-tokens.mjs` emits:

```css
@media (prefers-reduced-motion: no-preference) {
  :root { --motion-chrome: var(--theme-motion-chrome, 120ms); --motion-reveal: var(--theme-motion-reveal, 200ms); }
}
@media (prefers-reduced-motion: reduce) {
  :root { --motion-chrome: 0ms; --motion-reveal: 0ms; }
}
```

The `crossfade` effect uses `document.startViewTransition` only when reduced motion is not requested; otherwise the repaint is instant, and atomic as in `scheme.ts`. The literal 100 to 200 ms transitions in `styles.css` move to `var(--motion-chrome)` or `var(--motion-reveal)`. A new stylelint rule then requires `transition` and `transition-duration` values to use `var(--motion-*)` or be `none`. Infinite status loops such as the pulses and spinners are not theme motion. They keep their existing reduced-motion `none`. A theme's own CSS can add animations; the rails in section 4 hold them under reduced motion and pace `still`.

## 8. Revert, shortcut and history

- **Revert** goes back to the previous history entry, and that becomes a new revision, so a second revert redoes. `revert to=default` applies Slate.
- **Shortcut.** Ctrl+Alt+0 (⌘⌥0 on macOS) applies the default in this browser at once, even with no hub reachable. Then it writes the revert to every reachable hub. The command palette also offers "Appearance · Default theme", for phones and for keyboards that swallow the shortcut.
- **History** keeps the last 10 applied themes, de-duplicated by content hash. Any entry can be applied again from the Appearance sheet or with `set history_id`.
- **Appearance sheet.** It opens from the palette and from the header menu. It shows the scheme, the built-in colourways, the current custom theme with its author, the history, Revert, Default, the mood toggle and Hand back. Its brief is written with cas-ui-craft before it is built.

## 9. Refused, on purpose

- CSS that loads a file, images that move, and CSS or an image that leaves a line of text unreadable on the rendered page.
- Anything the table does not bound for usability: type below 0.92 of scale, a focus ring under 2px, hit targets under their floor, symbol or icon fonts, and layout sizes.
- Status colours, and amber or orange accents.
- Motion over 800 ms, and any way to turn reduced motion off, to move while the pace is `still`, or to repaint the needs-you card or a status colour.
- An agent `set` without a preview; worker sets; mood sets without opt-in, faster than every 5 minutes, or while the operator holds the theme.
- An agent writing another machine's hub, or another person's Commander.

## Alternatives rejected

1. **A closed backdrop vocabulary instead of CSS** (the first design here). It kept Strata's lint guarantees, but the operator wanted the agent free to make things the vocabulary's author had not thought of. Free CSS with rails and a rendered check replaced it.
2. **Solve in the browser.** The agent couldn't get a contrast report without a browser, and every client would have to agree on the solver version. Solving once in Rust, and having clients apply stored values, removes both problems.
3. **Store themes on the hosted origin.** It is static by design. Machine hubs already hold per-operator state and push events.

## Build order

1. Theme core and hub state.
2. Commander apply, sync and Appearance, and captures, in parallel.
3. The MCP tool and CLI.
4. The skill and discoverability, landing with step 3.

Task acceptance criteria live on the epic's children.
