---
name: cas-commander-themes
description: Use when the operator asks to restyle Commander (colours, corners, shadow, motion, a backdrop or other CSS) or a supervisor wants a mood theme; drives the `theme` tool. Not for editing Strata or DESIGN.md.
metadata:
  managed_by: cas
---

# Commander themes

A theme is a set of Strata token values, plus optional CSS and one background image of your own. Code solves every colour for contrast, you see rendered captures before anything changes, and every paired browser repaints live. Start from the tokens; add CSS when the request needs something tokens cannot say, such as a gradient or a moving backdrop.

Any session can `read` and `preview`. Supervisors and interactive sessions can `set` and `revert`. A factory worker gets `role_refused`, so ask the supervisor.

## Change the theme

1. `theme action=read`. Done when you can name `current` (with its author and intent), `owner`, `mood_themes` and the `vocabulary`. The vocabulary carries the bounds and an example spec; where it differs from this file, it wins.
2. Write a spec shaped like the vocabulary `example`. `name` and `seeds` are required; add `roles`, `radius`, `shadow`, `motion`, `css` or `background_image` only for what the request needs, because the solver derives the rest.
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

Cloud accepts up to 64 KiB of JSON per spec and 2,000 characters per description. Use a CSS data image for portable artwork because `background_image` points to a file on one machine.

## Spec bounds

| Field | Bound |
| --- | --- |
| `name` | 1 to 40 characters, one line |
| `seeds.canvas`, `seeds.accent` | `#RRGGBB`. An accent with chroma 0.05 or more may not have an OKLCH hue from 45 to 100 degrees: amber means needs-you |
| `roles.light`, `roles.dark` | overrides of `canvas mark surface sunken line edge ink ink2 off action on-action link select you on-you`; each is a starting point the solver moves for contrast and lists in `adjusted` |
| `radius` | `container` 8 to 20, `control` 4 to 12, `tag` 2 to 8, strictly container > control > tag |
| `shadow` | `none`, `soft`, `standard`, `firm` |
| `motion` | `pace` `still`, `brisk` or `standard`; `easing` `standard` or `gentle`; `effects` only `crossfade`. Reduced motion always wins |
| `css` | up to 100,000 characters. It cannot load a file: no `@import`, `image-set()` or `src()`, no backslash escape outside a string, and `url()` only for `#id` or a `data:` image |
| `background_image` | absolute path on this machine of a still PNG, JPEG or WebP, up to 16 MB. It needs `css`, which shows it as `var(--theme-background-image)` |
| `scene` | one self-contained HTML document, up to 100,000 bytes, run in a sandboxed frame behind the panels: no network, no Commander access. It shows only where your `css` made a panel translucent. The vocabulary's `scene` entry has its messages and rails (still, lite, paused, heartbeat) and `example_with_scene` is a working one |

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
| `out_of_bounds` | The message names the field. Also raised for no `intent`, more than one of `preview_id`, `history_id`, `colourway`, or an unknown id |
| `role_refused` | You are a worker; ask the supervisor to set or revert |
| `mood_themes_off` | The operator has not opted in; leave the theme alone |
| `operator_holds_theme` | The operator chose the current theme; mood waits for Hand back |
| `mood_rate_limited` | Wait until `retry_at` |
| `hub_state_unwritable` | Nothing was saved. The machine's theme folder cannot be written; tell the operator |
| `library_not_found` | List the active team's library and pick an existing name |
| `library_spec_too_large` | Shorten the spec to fit Cloud's 64 KiB limit |
| `library_unavailable` | Follow the message to check the Cloud login, team access or connection |

A preview without captures is not a refusal: its `captures_unavailable` names the cause and a `fix` (a headless browser, or `CAS_THEME_BROWSER`). Apply the fix and preview again. Set unseen only for a requested change, and say you could not see it. A theme with `css`, an image or a scene cannot be set unseen at all (`preview_required`), because nothing checked that its text reads. A set that reports `hub_running: false` is saved and shows when Commander next connects.
