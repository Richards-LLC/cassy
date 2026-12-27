---
name: cas-commander-themes
description: Use when the operator asks to restyle Commander (colours, corners, type, density, shadow, motion, icons, backdrop, CSS), a supervisor wants a mood theme, or the operator wants fireworks; drives the `theme` tool. Not for Strata or DESIGN.md.
metadata:
  managed_by: cas
---

# Commander themes

A theme is a set of Strata token values, optional surface knobs beyond colour (shape, type, density, depth, motion, icons), and optional CSS and one or two background images of your own. Code solves every colour for contrast, you see rendered captures before anything changes, and every paired browser repaints live. Start from the tokens; add CSS when the request needs something tokens cannot say, such as a gradient or a moving backdrop.

Any session can `read` and `preview`. Supervisors and interactive sessions can `set`, `revert`, `rename`, `delete`, `celebrate` and `play_show`. A factory worker gets `role_refused` for those actions, so ask the supervisor.

## Change the theme

1. `theme action=read`. Done when you can name `current` (with its author and intent), `owner`, `mood_themes` and the `vocabulary`. The vocabulary carries the bounds and an example spec; where it differs from this file, it wins.
2. Write a spec shaped like the vocabulary `example`. `name` and `seeds` are required; add `roles`, `radius`, `shadow`, `motion`, `surface`, `parts`, `css` or `background_image` only for what the request needs, because the solver derives the rest.
3. `theme action=preview spec={...}`. Done when you hold a `preview_id` and have looked at all four captures (desktop and phone, light and dark), not only the report. The solver guarantees contrast, not taste: check that the mood reads, that the amber needs-you card still stands out, and that your CSS draws what you meant at both sizes.
4. Adjust and preview again until the captures are right. Previews are not rate limited, so iterate here; one adjustment is normal.
5. `theme action=set preview_id=<id> intent=requested` (or `mood`, see below). Done when the result names the new `revision`. A raw spec is refused, and a preview older than 30 minutes expires.
6. Tell the operator in one line what is now current and how to undo it.

`set` also takes `history_id=<id>` (an earlier theme from `read`) or `colourway=<key>` (a built-in), each with an intent and no preview.

## Share themes across machines

The Cloud theme library uses the active team of the Cassy project. Sign in to Cloud and use a project linked to that team on each machine.

1. `theme action=save description="<mood or notes>"` saves the current custom theme. Pass `preview_id=<id>` to save a local preview instead. The spec's name is the library name unless you supply `name`. Saving the same name updates the entry and its description.
2. `theme action=list` shows names, descriptions, authors, machines and timestamps.
3. On the destination machine, call `theme action=apply_from_library name="<name>"` and look at the local captures. Call it again with the same `name`, the returned `preview_id`, and `intent=requested` or `mood`. An updated theme that changes the preview needs a new preview. The usual role and mood rules apply.
4. To rename in place, call `theme action=rename name="<old name>" new_name="<new name>"`. Use one line of 1 to 40 characters. Cloud refuses an occupied name with `library_name_taken`. The applied theme on this machine keeps its appearance and shows the new name.
5. To remove a saved theme, call `theme action=delete name="<name>"`. This removes the entry from the team's library. A machine already using the theme keeps its applied look.

Cloud accepts up to 2,000 characters per description. Explicit saves and autosaves share scene files and both backgrounds with the team. Cassy uploads verified copies from the hub, reuses identical files within the team and keeps local paths private. The destination verifies every download before capturing its own preview.

## Spec bounds

| Field | Bound |
| --- | --- |
| `name` | 1 to 40 characters, one line |
| `seeds.canvas`, `seeds.accent` | `#RRGGBB`. An accent with chroma 0.05 or more may not have an OKLCH hue from 45 to 100 degrees: amber means needs-you |
| `roles.light`, `roles.dark` | overrides of `canvas mark surface sunken line edge ink ink2 off action on-action link select you on-you`; each is a starting point the solver moves for contrast and lists in `adjusted` |
| `radius` | `container`, `control` and `tag` in whole px, held to the `radius.*` ranges in the vocabulary's `surface` entry. A `surface` radius knob replaces the field of the same name |
| `shadow` | `none`, `soft`, `standard`, `firm` |
| `motion` | `pace` `still`, `brisk` or `standard`; `easing` `standard`, `gentle`, `snappy`, `springy` or `linear`; `effects` only `crossfade`. Reduced motion always wins |
| `surface`, `parts` | optional knobs beyond colour, see Beyond colour. The vocabulary's `surface` entry lists every knob with its range and default, and every part |
| `css` | up to 100,000 characters. It cannot load a file: no `@import`, `image-set()` or `src()`, no backslash escape outside a string, and `url()` only for `#id` or a `data:` image |
| `background_image` | absolute path on this machine of a still PNG, JPEG or WebP, up to 16 MiB each, or `{"light": path, "dark": path}` for a different still in each scheme. It needs `css`, which shows the current scheme's still as `var(--theme-background-image)` |
| `scene` | One inline HTML document up to 100,000 bytes locally. The team library accepts 64 KiB of UTF-8 HTML including inline assets and 64 KiB of JSON for the remaining spec. Cassy transfers the HTML separately when needed. See Paint a live scene. |
| `scene_file` | Instead of `scene`, provide the absolute path of a UTF-8 `.html` or `.htm` file within the project's write roots. The same byte limits apply. |
| `scene_assets` | With either form of scene, map up to 32 flat names to absolute file paths within those roots, 16 MiB total. Use 1–64 ASCII letters, digits, dots, underscores or dashes. Avoid `.` and any `..` sequence. Supported files include still PNG, JPEG, WebP and AVIF images, KTX2 textures, GLB models, JSON, binary geometry (`.bin`) and WOFF2 fonts. Each name counts toward the byte limit, even when two names share the same file. |

## Beyond colour

Colour is half a look. `surface` turns knobs for the whole of Commander, and `parts` turns the same knobs on one named part (a badge, the buttons, the composer). Both are optional and sit beside `seeds` in the spec:

```json
{"surface": {"type.scale": 1.2, "border.style": "dashed", "type.ui": "rounded", "type.mono": "Fira Code, monospace"},
 "parts": {"badge.unread": {"radius.tag": 0}, "composer": {"density": 1.2}}}
```

The knobs come in six groups: shape (corner radii, including the pill every button wears, border width and style, the focus ring), type (size scale, leading, tracking, weights, and the interface, mono and display faces), density (one multiplier for gaps, padding and control heights), depth (shadows under panels and under buttons), motion (hover and reveal durations) and icons (stroke weight). The table behind them changes, so this file lists none: `theme action=read` returns the vocabulary's `surface` entry with every knob, its range, its default, what it paints, whether a part may set it, the font presets and the part names. A type face is a preset name or up to six family names, such as `"Fira Code, monospace"`.

Be bold when the request is. Two looks, as `surface` values:

- Brutalist: `{"border.width": 3, "radius.container": 0, "radius.control": 0, "radius.tag": 0, "radius.pill": 0, "shadow.raised": "hard", "shadow.control": "hard", "type.ui": "typewriter"}`. Square corners, thick edges, offset block shadows and a typewriter face.
- Soft: `{"radius.container": 28, "radius.control": 20, "radius.tag": 14, "density": 1.2, "shadow.raised": "soft", "type.ui": "rounded"}`. Big corners, roomier spacing, a rounded face.

Only values that would make Commander unreadable, unusable or break its layout are refused, such as text scaled too small, a focus ring too thin, or a symbol font for words. Everything else is the theme's taste: square buttons, dashed borders, hard shadows, a monospace interface. A refusal is `out_of_bounds` and names the knob, the value you gave and the allowed range or values, so fix that one value and preview again. Go as bold as the request asks and let the refusal, not a guess, tell you where the edge is.

`parts` overrides one part for just its own elements, so the rest of the page keeps the global look: `{"parts": {"badge.unread": {"radius.tag": 0}}}` squares only the unread count. A part's knob beats the same knob in `surface`. The motion knobs are the exception and are set in `surface` only. A `surface` radius knob also beats the legacy `radius` field, and a motion knob replaces the pace's duration, while pace `still` and reduced motion still hold motion at zero. Preview shows the result in all four captures, so look at the parts you touched.

## Skin a part

A part in `parts` may also carry `skin` for its own look, sprites and motion, beyond the knobs. Every part takes all of it; the vocabulary's `skin` entry lists the colour roles, fills, sprite slots, motion properties and moments, and the vocabulary's `example_with_skin` is a working one.

```json
{"parts": {"project-card": {"skin": {
  "colors": {"surface": ["#FBF7EE", "#1F2A2B"]},
  "fill": {"gradient": {"kind": "linear", "angle": 160, "stops": [{"at": 0, "color": "#FFFFFF80"}, {"at": 100, "color": "#FFFFFF00"}]}},
  "sprites": {"seal": "data:image/svg+xml,..."},
  "motion": {"enter": {"keyframes": [{"at": 0, "opacity": 0, "y": 10}, {"at": 100, "opacity": 1, "y": 0}], "duration": 300}}}}}}
```

- Colours: a role and `#RRGGBB` or `[light, dark]`; it changes that part alone. Fill: a gradient and/or a pattern drawn behind the content.
- Sprites: a still image as a `data:` address, placed by a named slot (a corner, an edge strip, a tile, a mascot, a seal, a cursor). Each is at most 16 KiB and all together 40 KiB; an address on the network is refused as `image_refused`.
- Motion: keyframes of opacity, x, y, scale and rotate for a named moment (`enter`, `idle`, `hover`, `press`, and `new-message` or `success` on the parts that name them). There is no `exit`.
- Text stays readable: ink must read at 4.5 to 1 on every colour the skin paints, or the preview is refused as `contrast_unsolvable`. Check a picture behind text in the captures yourself.
- Reduced motion and the device's Calm switch stop every moment and turn `enter` into a fade. A skin Commander cannot use is dropped whole and the part keeps the global look.

## Paint with CSS

The page is solid canvas until your CSS draws on it. Your CSS is applied after Commander's own styles, so it can restyle anything; the vocabulary's `css` entry lists the stable selectors and the token custom properties to colour with. Use the tokens (`var(--bg-active)`, `var(--color-action)`) and not literal colours, so both schemes stay solved. Scope a rule to one scheme with `html[data-scheme="dark"]`.

Draw a backdrop on `.conversation-shell`, or on its `::before` and `::after` as fixed layers behind the panels. This is the vocabulary's `example_with_css`, two slow waves along the foot of the page:

```css
.conversation-shell::before, .conversation-shell::after {
  content: ""; position: fixed; z-index: -1; left: 0; bottom: 0;
  width: 200%; height: 44%; pointer-events: none;
  background: var(--bg-active);
  mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1200 200' preserveAspectRatio='none'%3E%3Cpath d='M0 80C200 0 400 0 600 80S1000 160 1200 80V200H0Z'/%3E%3C/svg%3E") repeat-x bottom / 50% 100%;
  opacity: 0.55;
  animation: rose-drift 60s linear infinite;
}
.conversation-shell::after { height: 30%; opacity: 0.4; animation-duration: 90s; animation-direction: reverse; }
@keyframes rose-drift { to { transform: translateX(-50%); } }
```

Commander keeps these whatever the CSS says, so do not spend rules on them:

- Reduced motion and pace `still` stop every animation and transition; a hidden tab pauses them. Captures are taken with motion reduced, so they show the still frame.
- On a phone, keyframes that animate anything but `transform` and `opacity` are dropped. Move a backdrop with `transform`.
- The open needs-you card and the status colours keep their own colours.

Preview measures every line of text on the rendered page, with and without your CSS. Text your CSS leaves below its floor refuses the preview with `render_unreadable`, naming the lines and the capture. Keep a backdrop quiet behind text: low opacity, the wash tokens, the edges of the page.

## Paint a live scene

Give the spec a `scene` or `scene_file`. Copy the vocabulary's `example_with_scene` for SVG with CSS motion or `example_with_weather` for a canvas that measures drawing time. Keep the message handling and the `css` that makes panels translucent so the scene shows through.

For a scene on disk, add these fields to your theme spec with your own paths.

```json
{
  "scene_file": "/project/reef.html",
  "scene_assets": {
    "reef.png": "/project/textures/reef.png",
    "mesh.bin": "/project/models/fins.bin"
  }
}
```

Write each `.bin` geometry file with an eight-byte header. Start with hex `89 47 45 4F`, then write the nonzero payload length as an unsigned 32-bit little-endian integer, then exactly that many bytes. The header counts toward 16 MiB. For example, to package six unsigned coordinates in Python, run this in the models directory.

```python
from pathlib import Path

payload = bytes([32, 32, 96, 32, 32, 96])
Path("fins.bin").write_bytes(b"\x89GEO" + len(payload).to_bytes(4, "little") + payload)
```

Preview copies the files. Preview again after editing them. In both preview and Commander, your first script can read each verified file by name from `window.sceneAssets`. Its `bytes` are a `Uint8Array`. For `.bin`, the array holds just the payload, so `mesh[0]` below is the first coordinate. In an async function, decode the image in memory and read the geometry directly.

```js
const { bytes, mediaType } = window.sceneAssets["reef.png"];
const texture = await createImageBitmap(new Blob([bytes], { type: mediaType }));
const mesh = window.sceneAssets["mesh.bin"].bytes;
```

Use the image and mesh in your draw function. The scene has no file paths, asset URLs or network access.

| Rail | The contract | Enforced in |
| --- | --- | --- |
| Frame | Fixed behind the page at window size; no click or key reaches it; hidden from screen readers | `scene-layer.ts`, `styles.css` |
| Sandbox | Scripts only: no network, storage, Commander access or popups. Only `data:` images and fonts load; no top navigation. A static trusted wrapper blocks navigation outside the exact scene ticket route; the inner frame stays opaque | `visual_pages.rs` (`scene_csp`), `scene-layer.ts` |
| Channel | Accept one `{scene: "hello", version: 1}` only from `parent` with exactly one transferred port, then remove the window listener. State, signals and ping/pong use that port only | `scene-layer.ts` |
| Time | `{scene: "signal", version: 1, type: "time-of-day", bucket}` where bucket is morning, afternoon, evening or night. Activity has two further fixed v1 shapes: `type: "merge-landed"` with no fields, and `type: "needs-you", count` (nonnegative integer). No names, ids or free text are sent | `scene-layer.ts` |
| State | `{scene: "state", still, lite, paused, dark, ambient}` on load and on every change. Be a still frame until it arrives | `scene-layer.ts` |
| Still | Reduced motion, or pace `still`: draw one frame and run no timer or animation. Previews photograph this frame, so it must paint at once, not on the first animation frame | `scene-layer.ts`, `capture.rs` |
| Lite | Phone width: draw less (fewer things, about 30 fps, pixel ratio 1) | `viewport.ts` |
| Paused | Hidden tab: stop | `scene-layer.ts` |
| Ambient | `true` in Tank Mode when Commander hides the panels. The same motion and frame budgets apply. | `scene-layer.ts` |
| Heartbeat | Answer each ping (every second) with `{scene: "pong", frames, work}`: frames drawn and ms spent drawing since your last pong, finite numbers of 0 or more. Silent for 3 seconds: removed | `scene-layer.ts` |
| Budget | Over a quarter of the time between pongs, or over 8 ms a frame, for 3 pongs in a row: removed. CSS transform and opacity animation costs no script, so it reports 0 | `scene-layer.ts` |

A removed scene leaves the header saying "scene paused"; Revert drops it too. Preview photographs the still frame (desktop and phone, light and dark; the phone shot is the lite one) and refuses `render_unreadable` where the scene leaves text below its floor, so keep it quiet behind text and raise the panels' opacity in `css` if it refuses.

```html
<!doctype html>
<meta charset="utf-8">
<style>
  html, body { margin: 0; height: 100%; overflow: hidden; background: #cfe0ee; }
  html.dark body { background: #101826; }
  html.lite .extra { display: none; }
  html.paused * { animation-play-state: paused !important; }
  html.ready:not(.still) .mover { animation: drift 20s linear infinite; }
  @keyframes drift { to { transform: translateX(120px); } }
</style>
<svg viewBox="0 0 160 90" style="width:100%;height:100%"> <!-- the still frame, drawn by attributes -->
  <circle class="mover" cx="20" cy="40" r="6" fill="#e8735c"/>
</svg>
<script>
  const root = document.documentElement;
  addEventListener("message", function hello(event) {
    if (event.source !== parent || event.data?.scene !== "hello" || event.data.version !== 1 || event.ports.length !== 1) return;
    removeEventListener("message", hello);
    const port = event.ports[0];
    port.onmessage = ({ data: m }) => {
      if (m?.scene === "state") {
        for (const k of ["still", "lite", "paused", "dark", "ambient"]) root.classList.toggle(k, !!m[k]);
        root.classList.add("ready");
      } else if (m?.scene === "ping") {
        port.postMessage({ scene: "pong", frames: 0, work: 0 }); // canvas: count frames, time your draw
      }
    };
    port.start();
  });
</script>
```

```css
/* the theme's css: panels the scene shows through */
.conversation-context, .conversation-context > *, .conversation-heading, .conversation-composer {
  background: color-mix(in oklab, var(--bg-panel) 60%, transparent) !important;
}
```

## Fire a show

`theme action=celebrate show={...}` plays a firework show in every Commander open on this machine's hub, within a couple of seconds. A show is a list of `shells` (1 to 12, at most 900 sparks in all), each one burst you place and shape. Nothing is previewed or kept as the theme: a show is a moment.

1. `theme action=read` and open `vocabulary.show`. Done when you know the `shapes` (`peony`, `ring`, `willow`, `palm`, `heart`, `star`, `spiral`, `crossette`, or `custom` with your own `[angle, speed]` pairs), the `limits` and the `colour_roles`; where it differs from this file, it wins.
2. Write the shells. `shape` is required (and `custom` pairs for a custom shell); `x` and `y` place the burst (0 to 1 of the window from its top left), `delay` is when its rocket leaves (milliseconds, up to 8000), `size` scales it, `spread` squeezes it into an arc and `rotation` turns it (degrees), `gravity`, `trail` and `fade` set how the sparks fall and glow, and `colours` are theme roles (`action`, `link`, `ok`, `you`) or `#RRGGBB`. Anything left out takes the shape's own default.
3. Fire it, and tell the operator in one line what you launched. `show` may also be a preset name such as `release`.

This is the vocabulary's `example`: a heart, then three willows crossing over it.

```json
{
  "name": "Heart, then three willows",
  "shells": [
    { "shape": "heart", "x": 0.5, "y": 0.4, "size": 1.3, "rotation": 8 },
    { "shape": "willow", "x": 0.22, "y": 0.3, "delay": 1800, "size": 1.2, "spread": 140, "rotation": 35 },
    { "shape": "willow", "x": 0.78, "y": 0.3, "delay": 2000, "size": 1.2, "spread": 140, "rotation": -35 },
    { "shape": "willow", "x": 0.5, "y": 0.22, "delay": 2300, "size": 1.5, "spread": 200 }
  ]
}
```

One show every 10 seconds: `show_rate_limited` gives `retry_at`. Commander plays nothing under reduced motion or in a hidden tab, and a show takes no clicks; a page opened later does not replay it. `read` lists the recent shows with their authors.

## Save and replay team shows

- `theme action=save_show name="Encore" description="Three crossing willows" show_seq=12` saves a recent show from `read`. For a new show, supply `show={...}` in place of `show_seq`. Saving a name already in the team library replaces that entry.
- `theme action=list_shows` lists the built-in `release` and the team's saved names and descriptions. If Cloud is unavailable, the result keeps `release` and includes `library_error`.
- `theme action=rename_show name="Encore" new_name="Finale"` renames the entry. `library_name_taken` means both entries were kept. `theme action=delete_show name="Finale"` removes the saved entry.
- `theme action=play_show name="Finale"` finds the show in the team library from any machine logged in to that team and plays it on that machine's hub. The same firework bounds, rate limit and reduced-motion behavior apply as for `celebrate`.

Names are case-sensitive and have 1 to 40 characters on one line. The optional description has up to 2,000 characters. `theme action=play_show name=release` works offline. The built-in cannot be overwritten, renamed or deleted.

## Requested or mood

`intent` is your claim. It is recorded in history and shown to the operator beside your name, so the honest label is the only useful one.

- `requested`: the operator asked for this change in the conversation. It makes the operator the owner, so later mood sets are refused until they press Hand back to supervisors in Appearance.
- `mood`: your own initiative, to reflect the session. It needs all three: `mood_themes` is on in `read` (the operator's opt-in), `owner` is `open`, and `next_mood_set_at` is empty or past (one mood set per five minutes). Preview first, as for any set.

A mood refusal is final for now. Keep the current theme, wait out `retry_at`, and do not ask the operator to change a setting for your mood.

## Undo

`theme action=revert` goes back one step, and a second revert redoes it; `to=default` applies the default colourway. When the operator says undo, go back or put it back, revert at once, with no preview.

The operator has their own routes: Revert on the Commander header chip or Appearance sheet, Ctrl+Alt+0 (Cmd+Option+0 on macOS) for the default, and `cas theme read` and `cas theme revert [--to default]` in a terminal.

## Refusals

| Code | Fix |
| --- | --- |
| `preview_required` | Preview the spec and set from its `preview_id`; an id this machine never made lands here too |
| `preview_expired` | Preview again; the id was over 30 minutes old |
| `contrast_unsolvable` | The refusal names the pairs. Drop the `roles` overrides on them first, then change the seeds, and preview again |
| `accent_reserved_hue` | Pick an accent outside the amber band, or one with chroma under 0.05 |
| `css_loads_file` | The message quotes the place. Inline the asset as a `data:` image, or draw it with gradients and masks |
| `image_refused` | Use a still PNG, JPEG or WebP (an SVG only inside a `data:` address, with no animation); convert a GIF or an animated image to one frame |
| `render_unreadable` | `pairs` names each line, its capture and its measured ratio. Open that capture, then lower the opacity or move the layer away from the text, and preview again |
| `out_of_bounds` | The message names the field or knob and what is allowed. Also raised for no `intent`, more than one of `preview_id`, `history_id`, `colourway`, or an unknown id; for a show it names the shell and field outside the table |
| `role_refused` | You are a worker; ask the supervisor to set, revert or fire a show |
| `show_rate_limited` | A show fired less than 10 seconds ago; fire again at `retry_at` |
| `mood_themes_off` | The operator has not opted in; leave the theme alone |
| `operator_holds_theme` | The operator chose the current theme; mood waits for Hand back |
| `mood_rate_limited` | Wait until `retry_at` |
| `hub_state_unwritable` | Nothing was saved. The machine's theme folder cannot be written; tell the operator |
| `library_not_found` | List the active team's library and pick an existing name |
| `library_spec_too_large` | Shorten the scene or the rest of the spec to fit the team library limits in Spec bounds |
| `library_unavailable` | Follow the message to check the Cloud login, team access or connection |

A preview without captures is not a refusal: its `captures_unavailable` names the cause and a `fix` (a headless browser, or `CAS_THEME_BROWSER`). Apply the fix and preview again. Set unseen only for a requested change, and say you could not see it. A theme with `css`, an image or a scene cannot be set unseen at all (`preview_required`), because nothing checked that its text reads. A set that reports `hub_running: false` is saved and shows when Commander next connects.
