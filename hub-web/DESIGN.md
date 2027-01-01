---
version: alpha
name: Cassy Commander
description: Strata, the one look of Cassy Commander, the hub web client; flat tone steps on a solid page, one accent, five colourways, light and dark.
source: [hub-web/design-tokens.json, hub-web/src/tokens.css, hub-web/public/cassy-tokens.css]
inherits: petrastella
colors:
  primary: "#2450B8"
  primary-dark: "#8FB0FF"
  on-primary: "#FFFFFF"
  on-primary-dark: "#0A1B45"
  bg: "#E5E9EF"
  bg-dark: "#161A20"
  hover: "#D9DFE8"
  hover-dark: "#1C2129"
  surface: "#F8FAFC"
  surface-dark: "#252B34"
  sunken: "#DCE2EA"
  sunken-dark: "#0F1217"
  line: "#C9D1DC"
  line-dark: "#353D49"
  line-strong: "#6C7889"
  line-strong-dark: "#8C98AA"
  ink: "#1A2029"
  ink-dark: "#E8EDF4"
  ink-muted: "#4A5564"
  ink-muted-dark: "#A9B4C3"
  evidence: "#4A5564"
  evidence-dark: "#A9B4C3"
  verdict: "#2149A8"
  verdict-dark: "#8FB0FF"
  select: "#D6E0F7"
  select-dark: "#233457"
  action: "#2450B8"
  action-dark: "#8FB0FF"
  focus: "#2450B8"
  focus-dark: "#8FB0FF"
  good: "#256F37"
  good-dark: "#7CCB86"
  warning: "#774C00"
  warning-dark: "#F0BC57"
  danger: "#A53024"
  danger-dark: "#F08C80"
  idle: "#4A8563"
  idle-dark: "#3E8A63"
  disconnected: "#677283"
  disconnected-dark: "#94A0B1"
  supervisor: "#F8FAFC"
  supervisor-dark: "#252B34"
  on-supervisor: "#1A2029"
  on-supervisor-dark: "#E8EDF4"
  you: "#D6E0F7"
  you-dark: "#233457"
  on-you: "#1A2029"
  on-you-dark: "#E8EDF4"
  ask: "#F4B740"
  ask-dark: "#F4B740"
  on-ask: "#2A1A05"
  on-ask-dark: "#2A1A05"
  crit: "#A53024"
  crit-dark: "#F08C80"
  on-crit: "#F8FAFC"
  on-crit-dark: "#0F1217"
  crit-tint: "#F8FAFC"
  crit-tint-dark: "#252B34"
  terminal: "#0F1217"
  terminal-dark: "#0F1217"
typography:
  brand:
    fontFamily: 'Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif'
    fontSize: 21px
    fontWeight: 500
  title-md:
    fontFamily: 'Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif'
    fontSize: 15px
    fontWeight: 600
  body-md:
    fontFamily: 'Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif'
    fontSize: 14px
    fontWeight: 400
    lineHeight: 1.43
  label-md:
    fontFamily: 'Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif'
    fontSize: 13px
    fontWeight: 400
  eyebrow:
    fontFamily: 'Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif'
    fontSize: 12px
    fontWeight: 600
    letterSpacing: 0.08em
  mono-xs:
    fontFamily: '"JetBrains Mono", "IBM Plex Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace'
    fontSize: 12px
    fontWeight: 400
  terminal:
    fontFamily: '"JetBrains Mono", "IBM Plex Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace'
    fontSize: 13px
    fontWeight: 400
    lineHeight: 1.35
rounded:
  container: 16px
  control: 10px
  tag: 6px
  full: 999px
spacing:
  space-1: 4px
  space-2: 8px
  space-3: 12px
  space-4: 16px
  space-6: 24px
  space-8: 32px
  space-12: 48px
  space-16: 64px
components:
  canvas: { backgroundColor: "{colors.bg}", textColor: "{colors.ink}" }
  panel: { backgroundColor: "{colors.surface}", textColor: "{colors.ink}", rounded: "{rounded.container}", padding: 8px }
  dialog: { backgroundColor: "{colors.surface}", textColor: "{colors.ink}", rounded: "{rounded.container}" }
  card: { backgroundColor: "{colors.sunken}", textColor: "{colors.ink}", rounded: "{rounded.container}", padding: 12px }
  list-row: { textColor: "{colors.ink}", rounded: "{rounded.control}", height: 44px }
  button-primary: { backgroundColor: "{colors.primary}", textColor: "{colors.on-primary}", rounded: "{rounded.full}", height: 40px }
  button-action: { backgroundColor: "{colors.sunken}", textColor: "{colors.ink}", rounded: "{rounded.full}", height: 32px }
  pill-status: { backgroundColor: "{colors.surface}", textColor: "{colors.ink-muted}", typography: "{typography.eyebrow}", rounded: "{rounded.tag}", height: 24px }
  machine-chip: { backgroundColor: "{colors.sunken}", textColor: "{colors.ink}", typography: "{typography.label-md}", rounded: "{rounded.full}" }
  provider-avatar: { backgroundColor: "{colors.surface}", textColor: "{colors.ink}", rounded: "{rounded.full}", width: 42px, height: 42px }
  project-badge: { backgroundColor: "{colors.select}", typography: "{typography.title-md}", rounded: "{rounded.control}" }
  bubble-supervisor: { backgroundColor: "{colors.supervisor}", textColor: "{colors.on-supervisor}" }
  bubble-operator: { backgroundColor: "{colors.you}", textColor: "{colors.on-you}" }
  ask-card: { backgroundColor: "{colors.ask}", textColor: "{colors.on-ask}" }
  ask-tray: { backgroundColor: "{colors.ask}", textColor: "{colors.on-ask}" }
  blocker-card: { backgroundColor: "{colors.crit}", textColor: "{colors.on-crit}" }
  blocker-tint: { backgroundColor: "{colors.crit-tint}", textColor: "{colors.ink}" }
  row-hover: { backgroundColor: "{colors.hover}", textColor: "{colors.ink}" }
  meta-text: { textColor: "{colors.ink-muted}", typography: "{typography.label-md}" }
  evidence-note: { textColor: "{colors.evidence}", typography: "{typography.mono-xs}" }
  link: { textColor: "{colors.action}" }
  verdict-rule: { backgroundColor: "{colors.verdict}", height: 3px }
  focus-ring: { backgroundColor: "{colors.focus}", width: 2px }
  hairline: { backgroundColor: "{colors.line}", height: 1px }
  rule-strong: { backgroundColor: "{colors.line-strong}", height: 1px }
  status-ok: { backgroundColor: "{colors.good}", rounded: "{rounded.full}" }
  status-warn: { backgroundColor: "{colors.warning}", rounded: "{rounded.full}" }
  status-crit: { backgroundColor: "{colors.danger}", rounded: "{rounded.full}" }
  status-idle: { backgroundColor: "{colors.idle}", rounded: "{rounded.full}" }
  status-disconnected: { backgroundColor: "{colors.disconnected}", rounded: "{rounded.full}" }
  raw-output: { backgroundColor: "{colors.terminal}", typography: "{typography.terminal}" }
maps:
  primary: "--color-action"
  on-primary: "--color-on-action"
  bg: "--bg-root"
  hover: "--bg-hover"
  surface: "--bg-panel"
  sunken: "--bg-raised"
  line: "--line-subtle"
  line-strong: "--line-strong"
  ink: "--ink"
  ink-muted: "--ink-mid"
  evidence: "--ink-mid"
  verdict: "--color-verdict"
  select: "--bg-active"
  action: "--color-action"
  focus: "--color-focus"
  good: "--state-ok"
  warning: "--state-warn"
  danger: "--state-crit"
  idle: "--state-idle"
  disconnected: "--state-off"
  supervisor: "--sup-bg"
  on-supervisor: "--sup-fg"
  you: "--you-bubble-bg"
  on-you: "--you-bubble-fg"
  ask: "--ask-bg"
  on-ask: "--ask-fg"
  crit: "--crit-bg"
  on-crit: "--crit-fg"
  crit-tint: "--crit-tint"
  terminal: "--bg-terminal"
  typography.brand: "fontFamily --font-ui, fontSize --fs-lg, fontWeight --weight-medium"
  typography.title-md: "fontFamily --font-ui, fontSize --fs-md, fontWeight --weight-semibold"
  typography.body-md: "fontFamily --font-ui, fontSize --fs-base, fontWeight --weight-regular, lineHeight --line-ui"
  typography.label-md: "fontFamily --font-ui, fontSize --fs-meta, fontWeight --weight-regular"
  typography.eyebrow: "fontFamily --font-ui, fontSize --fs-xs, fontWeight --weight-semibold, letterSpacing --tracking-label"
  typography.mono-xs: "fontFamily --font-mono, fontSize --fs-xs, fontWeight --weight-regular"
  typography.terminal: "fontFamily --font-mono, fontSize --fs-terminal, fontWeight --weight-regular, lineHeight --line-terminal"
  rounded.container: "--radius-container"
  rounded.control: "--radius-control"
  rounded.tag: "--radius-tag"
  rounded.full: "--radius-pill"
---
## Overview

Commander (hub-web) is a plain TypeScript client with one surface, Conversations: a list, a thread and a context rail, in the **Strata** look. Strata is the only look; a colourway changes its colours, never its structure.
Depth is tone, never blur. The page is solid `--bg-root`; a panel or card is the lighter `--bg-panel`; a well or field is the deeper `--bg-raised`. Nothing is translucent and one shadow exists, for overlays.
Four rules carry the look: **four radii** (container, control, tag, pill); **round means press** (only something you can press is a pill); **one accent** (action, link, selection and the operator's own bubble share it; it never marks status); **amber means needs you** (an open question, in every colourway).
Light and dark both ship. The scheme follows the OS with light as the fallback; Appearance stores `system`, `light` or `dark` in `commander.scheme`, and `hub-web/src/scheme.ts` sets `html[data-scheme]`. Appearance also offers the colourways (`COLOURWAYS` in `scheme.ts`), stored in `commander.colourway` and set as `html[data-colourway]`; the default sets no attribute.
Token source: `hub-web/design-tokens.json` holds the colourways, the shared status colours, the four radii and the one shadow; `docs/design/design-tokens.json` (the house file) supplies type, space and motion. `hub-web/scripts/generate-tokens.mjs` writes `hub-web/src/tokens.css` from both and refuses a colourway whose text pairs fall under 4.5:1 or whose marks fall under 3:1, naming the pair. The pairs and washes it checks live in the `$contrast` block of `hub-web/design-tokens.json`, which the agent-theme solver in `crates/cas-delivery/src/theme/` reads too. The frontmatter records the default colourway's value in each scheme; `maps` names the variable that carries each role (a `spacing` step `space-N` is `--space-N`), and `hub-web/src/tokens.test.ts` fails when either drifts.
Petrastella roles kept: the type pairing (Inter, JetBrains Mono), the 4px grid and the dark terminal well. Overridden: every colour, radius and shadow. Not used: `--fs-verdict` in the frontmatter (a `clamp()`, which the format's dimension type cannot hold; only the connection title uses it).
Lint (`npx @google/design.md lint hub-web/DESIGN.md`) has no errors. Its remaining warnings are `orphaned-tokens`, one per `-dark` colour: the format has no scheme axis, so a component references the light value and the same component paints the `-dark` value in dark.

## Browser Support

Commander supports Chrome and Edge 122+, Firefox 125+, and Safari 17.4+ on macOS. Safari on iOS and iPadOS needs 18.3+ for outside-tap dismissal of popovers. Commander relies on native popovers for menus, `:has()` for focus and state styling, and custom property inheritance on `::backdrop` for dialog scrims. `src/browser-support.ts` checks browser capabilities, not version strings.

## Colors

- **Roles.** A colourway is two families, each in light and dark. Neutral: `canvas`, `mark` (the hover tone), `surface`, `sunken`, `line`, `edge`, `ink`, `ink2`, `off`. Accent: `action`, `on-action`, `link`, `select`, `you`, `on-you`. Status is shared by every colourway: `needs`, `on-needs`, `needs-ink`, `needs-mark`, `ok`, `danger`, `idle`. tokens.css carries them as `--light-<role>` and `--dark-<role>`; a scheme block points each product token at its scheme's role, so a colourway is 30 values and every surface follows.
- **Colourways.** Slate (cool slate, cobalt) is the default; Petrol (sandstone, teal), Graphite (grey, violet), Midnight (blue-black, orchid) and Moss (sage, pine) are the others. The first in `hub-web/design-tokens.json` is the default. No colourway may use an amber or orange accent.
- **Fields.** `--bg-root` is the page. `--bg-panel` is every panel, card, dialog and bubble; `--bg-raised` is every well and field. `--bg-hover` is the opaque `mark` tone, so hovered text keeps a measured backdrop; `--bg-active` is the accent's `select` wash.
- **Ink.** `--ink`/`--text-hi` and `--ink-mid`/`--text-mid`. There is no tertiary text step; timestamps and meta use `--ink-mid`. Both are measured on all four fields and on `select`.
- **One accent.** `--color-action` and `--color-focus` are `action`; `--color-verdict` is `link`. Send, the compose button and every `.primary` are a flat `--you-bg` fill with `--you-fg` text and keep that fill on hover. The accent never marks status.
- **Status.** `--state-ok`, `--state-warn` (amber ink), `--state-crit`, `--state-idle` and `--state-off`. `--state-idle` and `--state-off` are dots, measured at 3:1, never text: an offline label is `--ink-mid`. A message known **not sent** is critical (`--crit-bg` outline, glyph and label); one only **not confirmed** is caution (`--warn-text`), in the thread and on the dismissed-messages chip; a settled record drops to `--ink-mid`.
- **Amber means needs you.** An open question is a flat `--ask-bg` card in `--ask-fg`, body and tray alike, in both schemes and every colourway; its answer chips are `--bg-panel` with ink. A blocker is a `--crit-tint` panel in ink.
- **Bubbles.** Supervisor bubbles are `--sup-bg` (the panel tone). The operator's bubble is `--you-bubble-bg`, the accent's pale `you` tone, in `--you-bubble-fg`.
- **Every colour is a theme colour.** A theme writes the 30 role values, so every colour Commander paints is a role or derives from one: avatars, count badges and the empty-thread monogram are `--color-action` with `--color-on-action`, syntax and release-firework colours derive from link, action, ink and ink2, and a machine is told apart by its initial, never a hue of its own. A session that reports a harness keeps its provider mark on the neutral `--bg-panel` disc with `--ink` and a hairline, themed tokens all, because the Claude mark's fixed terracotta cannot read on an action fill. The status colours (`--state-ok`, `--state-warn`, `--state-crit`, `--state-idle` and their tints) are fixed by design and only paint status. `stylelint` refuses a hex, named or function colour in any declaration outside `tokens.css`, and `npm run lint:colours` refuses a hex, function or named colour in a TypeScript string, a raw colour in `tokens.css` that is neither a role the theme writes nor a fixed status role, the needs-you rail or a shadow preset, a token that traces back to a fixed colour and is painted outside the files named for it, and the retired `--accent`, `--accent-fg` and `--accent-soft`. The exceptions are named, with their reasons, in `hub-web/scripts/lint-colours.mjs`: the Claude provider mark, terminal colours that arrive with a transcript, the neutral shadow presets, and the status colours where they paint status.
- **Dark wells.** `--bg-terminal` is the colourway's dark `sunken` in both schemes. The generated dark-well scope (Raw output transcript, search and log `pre`, attention payloads) supplies the dark roles so light ink never lands on the terminal colour.
- **Print is the light set.** Backgrounds are not printed, so the generated `@media print` block resets every role and the dark wells to light (`--bg-terminal` becomes `--light-sunken`) and sets `color-scheme: light`, whatever the scheme on screen. Syntax colours derive from the roles, so they print light with the rest, and Raw output transcript cells, which paint the emulator's own dark-well ink inline, take `--text-hi` and no ground in print, so ink and well agree with or without background graphics. HUB-J10 prints from dark and light and compares the ink.
- **Washes.** `--tint-warn` and `--tint-crit` mix the status colour over `--tint-base`, which is transparent and becomes `--bg-panel` under more contrast or reduced transparency.

### Shared tokens

`hub-web/scripts/build-cassy-tokens.mjs` (run by `npm run tokens` and the build) writes `hub-web/public/cassy-tokens.css`: the custom-property blocks of `tokens.css`, with no component rules or dark wells, under a `cassy-tokens-sha256:` header. The hub serves it at `/commander/cassy-tokens.css`. Explorer vendors it with `node hub-web/scripts/sync-cassy-tokens.mjs --to app/cassy-tokens.css` (`--check` in CI: exit 1 when edited or behind, 2 when the source hash is broken). It is also the palette every report and HTML document in this repo pastes (root `DESIGN.md`). `cassy-tokens.test.ts` pins that it is current, token-only and hash-intact. Change a token in `hub-web/design-tokens.json`, then run `npm run tokens`; never edit the artifact.

## Typography

- Two families, no serif. Body `--font-ui` is Inter and sets every title, including the "Cassy Cloud" wordmark (500, 21px) and the connection verdict (`--fs-verdict`, 400, −.015em). Identifiers `--font-mono` is JetBrains Mono.
- Inter and JetBrains Mono ship as latin variable subsets (`hub-web/src/fonts.css`, OFL 1.1, `font-display: swap`), served as `/commander/inter.woff2` and `/commander/jetbrains-mono.woff2`.
- Scale: `--fs-xs` 12px (eyebrows, mono codenames, day labels), `--fs-meta` 13px (meta, the most used step), `--fs-base` 14px body with `--line-ui` 1.43, `--fs-md` 15px (project names, the project badge, app names), `--fs-lg` 21px (wordmark). The list title "Conversations" is a hand-set 22px/1.2 semibold with −.015em.
- Weights 400/500/600 only; headings top out at 600. Eyebrows are 600 uppercase with `--tracking-label` .08em.
- Codenames, IDs, paths, timestamps and JSON are mono even inside prose; session codenames are never uppercased. Raw output keeps `--fs-terminal` 13px with `--line-terminal` 1.35.

## Layout

- 4px grid: 4/8/12/16/24/32/48/64px (`--space-*`). Controls are `--button-height` 40px, card action pills `--pill-action-height` 32px, compact pane controls 28px.
- Desktop: a 382px list open to the page (`--conversation-rail-width`; 374px of content standing 8px in from the window edge), a reading column open to the page, and the context rail, a panel that collapses to its 48px track. In a window too narrow for it the list takes 34vw, never under 20rem.
- Narrow and short desktop windows keep the reading column. Under 60rem wide, or under 74rem and no taller than 40rem, the open context rail folds to its 48px track; the track's "Tasks & progress" button (`context-fold.ts`) opens the rail over the thread as a 20rem panel under `--shadow-overlay`, with its own `--bg-panel` fill so it covers the thread in forced colours too, and the button or Escape folds it again. In a window no taller than 40rem the thread pane keeps at least 7.5rem (36% of a shorter column): the composer goes back to one row first, and only under that does the heading give up height and scroll its own controls. Send never leaves the window. HUB-J9 measures the pane, draft and Send at 849×500 and 849×600 in both schemes.
- The phone query is `(max-width: 53rem), (max-height: 30rem) and (pointer: coarse)` in CSS and in `hub-web/src/viewport.ts`; landscape uses the same short-axis query, so rotation keeps the phone layout.
- Phone: list → full-width thread with an always-addressed composer. The list fills the screen, the heading hangs from the top edge with rounded lower corners, every touch target is at least `--rail-item-min` 44px, every field is at least `--space-12` 48px tall with 16px text, and Tasks & progress, Waiting on you and Raw output open as sheets.
- Installed (standalone) and sideways phones: every top-anchored surface adds `env(safe-area-inset-*)` to its own padding; `e2e/installed-safe-area.spec.ts` and HUB-J9 in `phone.journey.ts` fail when a control sits under a status bar or notch. Interior regions scroll inside the shell's `100dvh`.

## Elevation & Depth

- **Page (level 0).** Solid `--bg-root`. The list and the reading column are open to it. A set theme may carry its own CSS, which can draw a backdrop here (`docs/design/hub-web/agent-themes.md`); the house look draws none.
- **Panel (level 1).** The conversation heading, context rail, composer, project cards and bubbles: opaque `--bg-panel`, no border and no shadow. The tone step is the separation.
- **Well (level 2).** Fields, search, worker cards and Team lanes inside a panel: `--bg-raised`.
- **Overlay (level 3).** Dialogs, menus, popovers, drawers, the emoji picker and the Stage are `--bg-panel` with `--shadow-overlay`, the only shadow, over the `--overlay-backdrop` scrim. Full-screen phone sheets are square and carry no shadow.
- Accessibility: the panel geometry sits inside `@media (forced-colors: none)`. More contrast firms `--ink-mid` and `--line-subtle`, draws card edges in `--line-strong`; more contrast or reduced transparency make the status washes opaque. Strata adds no motion.

## Shapes

Four radii, chosen by what a thing is, never by its size:

| Step | Token | Value | Use |
| --- | --- | --- | --- |
| container | `--radius-container` | 16px | Panels, cards, dialogs, sheets, the composer, code frames; phone bottom sheets round only their top corners. |
| control | `--radius-control` | 10px | Menu items, list rows, wells and rows nested inside a card, the project badge. |
| tag | `--radius-tag` | 6px | Facts that cannot be pressed: status labels, counts, key hints, inline code, the PDF plate, focus rings. Fields, selects and search take it too: both composers, the conversation and project search, the command palette, dialog fields. |
| pill | `--radius-pill` | 999px | Anything you can press: buttons and chips. Avatars and dots are discs. |

- **Round means press.** A pill is a promise that pressing does something. A fact takes `--radius-tag`.
- A nested shape is one step smaller than its parent (container card → control rows), so corners never collide. Ledgers and tables inside a card stay ruled, never boxed.
- Bubbles are asymmetric by step: supervisor `control container container control`, operator `container control control container`, the first bubble of a run takes `container` on its top corner. Reply fields (both composers) are `tag`.
- Lines: `--line-width` 1px hairlines, `--state-rule-width` 2px critical rules, `--rule-verdict` 2.5px and `--rule-hero` 3px (launch progress). The open conversation row takes `--bg-active`; a state is a word with a dot, never a bar or an outline.
- Focus: `--focus-ring-width` 2px in `--color-focus`, following the element's own radius.

## Components

- **Shell.** `render()` in `hub-web/src/main.ts` builds the shell from `hub-web/src/conversation-shell.ts`; rows from `conversation-list.ts`, the thread from `conversation-view.ts` and `conversation-history.ts`.
- **Project navigation** (`project-navigation.ts`). One `--bg-raised` card per canonical project across machines, set off by tone, not an outline. A full-width expanded-state toggle leads the head, above known worker/merge-rate figures. **Machine facts sit on the machine line.** A card on several machines groups its supervisors under one line per machine: the machine chip (connection dot and name, in `--ink`), then that machine's state right-aligned in `--ink-mid`. A card on one machine folds the line into its head; the project name keeps its width, and a folded line that does not fit beside it sits under it. The line states an update and how many of the card's supervisors have loaded it, an outage with when it began and how many rows are last known, and a version only when it is out of step: machines differ, an update is running, or the hub lags the installed binary. A newer stable release alone never brings the version out; a line that already shows its version names the release beside it. A lagging hub gets a Restart hub pill button on its line for a pairing that may manage the machine, never a command to type. An update adds no `--state-warn` or `--state-crit` to a card and clears on its own; the blocked count is `--ink` at medium weight, never a state colour. One `--ink-mid` line above the cards states an update that spans more than one project. Only running sessions form cards; a project with none disappears. During a machine outage, last-known running rows stay while the machine carries the recovery status once. Saved messages to stopped sessions use the existing critical Attention treatment and Details/Copy controls in the list when no conversation is open. Device-local collapse persists; search temporarily reveals matches. Needs you shortcuts lead the register and disappear when empty. All/Needs you/machine filter chips intersect search; the paired-machine footer opens the same filters beside machine management. Phone rows use `--space-1` vertical padding to keep six sessions visible while preserving 44px End controls.
- **Conversation row** (`conversation-list.ts`). Optional harness marks and a state dot identify supervisors inside project cards; absent metadata leaves a generic avatar without a blank line. The logged-in account email is the row's quiet second line under the name, "(email)" in `--ink-mid` at `--fs-xs`, one line ellipsised with the whole address on hover; a row with no account has no line and no empty parentheses. The avatar spans both lines, so the line adds no height, and the spoken name says the email once. Inside a project card the row names the supervisor only, because the machine line names where it runs and what it runs. The row keeps at most one quiet `--ink-mid` word after the name: Standby, a waiting ask in `--warn-text`, or where its build stands in the machine's update; once the update is over, a supervisor still behind names its version. The word is never cut: where the name, a Most recent mark and the word do not fit on one line, the word sits under the name. A row whose machine line says offline drops to `--ink-mid` and adds no status line. Names and preview text stay available to assistive technology. Open: `--bg-active` wash plus the 2px `--color-action` edge (at least 3:1 against the list). Hover is a `--bg-hover` wash with no edge, so hover can never look open.
- **Project crown** (`project-crown.ts`). One 14px crown in `--color-verdict`, its band on the baseline, after the holder's name is the only accent on its row and the only crown on its project card; non-holders carry no mark. A holder silent for four minutes shows "passes in N min" in `--ink-mid` after the crown, wrapping under the name where the line is too short, `--warn-text` only under two minutes. A pairing with `factory:manage` gets a quiet Bestow text button in a trailing column of every other supervisor's row; its one confirmation opens under the row, names both supervisors and focuses Cancel first. In such a card End session is its power glyph in a trailing column at every width, so each row stays one line. The crown settles in over 320ms; no other motion.
- **Dialog** (`styles.css`). A `--bg-panel` sheet with `--shadow-overlay`; its sticky action bar is the sheet itself with a hairline and a 12px gap; plain buttons (Close, Back) are outlined pills; a destructive Remove is a `--crit-bg` outlined pill.
- **Stage** (`stage.ts`, `stage.css`; `src/stage.brief.md`). The one full-size viewer: every image, comparison, page, PDF and clip of a turn opens in it, and ← → or the filmstrip walk them in the order drawn. A `--bg-panel` overlay inset `--space-6` on desktop and a square full-screen sheet on a phone. Commander owns the chrome, which a viewer cannot paint over: the item's name, its position `n / N` in mono, Open original, Close and the filmstrip. The viewing well is `--bg-raised`; the current filmstrip tile is the only accent, `--bg-active` with a 2px inset `--color-action` edge. A new kind of file registers a viewer with `registerStageViewer`; it never opens its own dialog or a tab. Images zoom to 8× with pan, 1:1, Fit width and a loupe (`stage-image.ts`). A Before and After pair compares four ways, in the reply and in the Stage alike: swipe, 2-up (stacked under 30rem), Onion skin and Difference (`image-compare.ts`). Three or more adjacent pictures in a reply form a contact sheet. A diagram, chart, diff or live page in a reply carries **Open in Stage** on its code frame and joins the same walk; its tile names its kind, and it has no Open original because its source is the reply. A **deck** (`rich-deck.ts`) is the Stage told in order: a `--sheet-bg` card in the reply lists the numbered items under a Play deck button, and the Stage then shows each item's caption under the well at `--fs-md` and, where the filmstrip would be, a progress rail of one 4px step per item: `--line-strong` ahead, `--ink` once shown, `--color-action` for the one in the well, still the only accent. A step is a 44px target on a phone, and a sideways touch on the caption and rail walks the deck. **Live HTML** (`html live` fence, `attachment-sheet.ts` `liveHtmlFrame`) runs in the reply as a machine page does, in the frame's opaque origin, as tall as it reports up to 80dvh.
- **Media window** (`media-window.ts`, `media-window.css`). Every piece of media drawn in a conversation (a reply's picture, comparison and contact sheet, a file preview card, an attached preview or page, a live HTML frame) has one Hide button at the end of its top row, after the item's name; a code frame carries it among its actions. Hide takes the media out of view and leaves that row, with a file card's own actions under it; Show brings back the same media without loading it again. The button is an outlined pill in the surrounding ink, `--rail-item-min` 44px at every width, and never takes the expanded tone, because open is its resting state. The thread holds its place when a window folds or opens, and a redrawn turn keeps what was hidden.
- **Ask card and pinned ask** (`attention-view.ts`, `context-rail.ts`). The full stepped question lives once, in the thread; the "Waiting on you" bookmark points to it, and the context rail never repeats the pinned question. Only asks and blockers count as waiting on the operator.
- **Conversation header.** Interrupt (`#conversation-interrupt`, the header's one destructive button, `aria-disabled` with its reason when it cannot act) and Raw output (`dialog#raw-output`, a read-only `transcript-view.ts` on `--bg-terminal`: a 640px right sheet on desktop, a bottom sheet on a phone). A well with no text is never left bare: one `.raw-output-empty` status line at its top (`--bg-panel`, `--text-mid`, regular weight, `--fs-meta`) says why in a sentence: the conversation is not connected, the terminal is being read, it has not answered and is being asked again, or it shows no text right now. The line goes as soon as a row of text is read.
- **Fireworks.** A named icon in the conversation list header opens a themed dialog of playable shows. Each row gives the show name and description. The header button shows the remaining seconds when the hub asks the operator to wait.
- **Conversation composer** (`form.conversation-composer`, `styles.css`). The field with Attach, Voice, Emoji and Send beside it, each control 46px, level with the field. When the thread pane is narrower than 44rem (a container query on `#conversation-composer-slot`) the field takes its own row and the controls take the row under it, wrapping to a further row if need be rather than spilling back over Attach; no two controls or the field ever draw over one another, at any desktop width and in both schemes (HUB-J27 asserts it by ink overlap at 849, 1024 and 1440px). In a desktop window no taller than 40rem a pane between 28rem and 44rem keeps the one row instead, with Send as its glyph and its name still "Send to <supervisor>", so the height goes to the thread.
- **Project badge.** `--bg-active` fill, `--color-action` text, 15px semibold, wraps; named from the catalog `project_dir` with an honest missing state.
- **New session** (`#launch-dialog`, `launch-session.ts`). Three steps (project, supervisor, workers) under a rail that states the plan in a word per step; Start is its only `.primary` and is ready as soon as a project is chosen. Chosen rows and the chosen supervisor carry `.is-on`. The worker count is a stepper. A refusal sits on the step that caused it, or on the machine line, with a button, and marks that step in the rail; it and an unavailable machine are a `--bg-raised` well (one tone step from the `--bg-panel` sheet) with an amber dot and no border outside more-contrast and forced colors; it is never a separate sheet and never a command to copy. The title is in the UI sans face. Progress is the plan as sent with a quiet elapsed count, never a spinner.
- **Broadcast** (`dialog.broadcast-sheet`, `broadcast-panel.ts`). One message field, a summary line, then the targets as plain rows under each machine's name; a machine that is left out says why in `--ink-mid`. The one `.primary` names the count it sends to, and each row then takes a `.status-chip` with its own result.
- **Project directory** (`dialog.guide-sheet`, `guide-panel.ts`; `src/guide-panel.brief.md`). A ledger sheet opened from the list header's book icon or Commands. The list is a search field, All/Internal/Client `.conversation-filter` chips and one `.btn-primary` (Import a project) over plain project rows. An entry is ruled sections of `dt`/`dd` facts, identifiers in mono, each copyable value with a quiet Copy at the row's end; on a phone the label sits above its value. Drift is the sheet's only `--state-warn`: an outlined card above the facts. The edit form uses `fieldMarkup` fields in a two-column grid that folds to one, repeatable rows as `--bg-raised` cards with a quiet destructive Remove, and the dialog's sticky action bar with one `.primary`. Refusals are `--bg-raised` callouts that name the next step.
- **Field** (`field.ts`). The one way to build a labelled control: `field` returns the node, `fieldMarkup` the markup. A `.field` is a grid with a `--space-1` gap holding the `.field-label` (`--fs-meta`, with a `--text-mid` "(required)" or "(optional)" `.field-mark`), the `.field-control`, then the `.field-hint` and the error from `form-submit.ts`. Choices are a `fieldset.field` whose legend is the label. The kind (`prose`, `person`, `identifier`, `count`, `search`, `url`, `email`, `secret`, `select`, `radios`, `checkboxes`) sets the keyboard, autofill and correction hints. At `max-width: 53rem` or on a coarse pointer every `.field-control` is at least 16px and `--space-12` (48px) tall.
- ❌ Never put a format rule in a placeholder, or hide a label without recording the exception in the web-standards audit.
- **Toast** (`#toast`, `main.ts`). Solid `--bg-panel`; slides but never fades through the page.
- **Inbox reply composer** (`form.operator-inbox-composer`, `inbox/inbox-view.ts`; `styles.css`). The offline inbox's reply field reuses the conversation composer's rounded field so a reply looks the same in both places: a column with a `--space-2` gap; the textarea is full width with `--line-width` `--line-strong` edge, `--radius-tag`, `--panel` fill, `--ink` text, inherited font at line-height 1.55 and `resize: none`. Text is inset `12px 22px` so no line touches the rounded edge, including a long reply that scrolls. Unlike the conversation field it keeps `--panel` rather than `--bg-raised`. HUB-J19 (`e2e/journeys/operator-inbox.journey.ts`) compares the field's fill, edge, radius, ink, inset, line height and resize against these tokens.

Work-step disclosures (`work-rows-view.ts`) use operation-first body text at `--fs-meta`, with named read/edit target lists, search-match scope, or command/working-directory/exit metadata. Exact tool input and output stays plain mono text inside the existing `--bg-raised` detail well; unknown wrapper tools keep their original label and raw record. Failures have words plus the critical dot. Routine turn-start/completion notices share a collapsed Turn activity disclosure; failed notices remain visible. Detail loads only on opening, and live metadata updates preserve focus and expansion in both the thread and worker timeline. See `src/work-rows.brief.md`.

### Cards and rows

One card pattern serves the project register, Needs you, Tasks & progress worker cards, Team lanes and Accounts.

- **Card.** `--bg-raised` fill (a project card on the open list is `--bg-panel`), `--radius-container`, no visible edge, `--card-padding` (12px) inside and `--card-gap` (8px) between its lines and between sibling cards. Cards are separated by fill and spacing, never by a heavy outline: a card edge is `--line-strong` only under more contrast or forced colours. Severity is an edge colour on the card (`--state-warn` for Needs you, `--state-crit` for a blocker), never a fill some severities get and others do not (D8); selection is the 2px `--color-action` edge.
- **Card header.** One row: title (15px semibold, or mono for a codename), then status pills, then trailing actions pushed to the end with `margin-inline-start: auto`. The row wraps as a whole; an action never drops below the body text.
- **Card body.** At most three text lines at `--fs-meta`: the work, then evidence (`--ink-mid`), then time. Identifiers stay mono inside prose.
- **Row inside a card.** `--radius-control`, transparent until hover (`--bg-hover`) or open (`--bg-active`), at least `--rail-item-min` 44px tall on a phone.
- ❌ Never box a box: a card inside a card becomes rows; a list of cards inside a dialog has no extra frame around the list.

### Buttons

One system (`.btn`, `styles.css`; `src/button-system.brief.md`), ranked by fill instead of outline. A variant, size or state sets `--btn-bg`, `--btn-fg`, `--btn-edge`, `--btn-h` and `--btn-pad`; `.btn` paints them. It dresses the conversation header, composer, context rail and look control. Dialogs and cards keep `.primary` and their outlined pills until they move to it.

| Variant | Class | Rest | Use |
| --- | --- | --- | --- |
| Primary | `.btn-primary` | `--you-bg` fill, `--you-fg` label | The one main action of a cluster: Send, Add, Review grant |
| Secondary | `.btn-secondary` | One tone step from its ground: `--bg-raised` on a panel, `--bg-panel` (`--btn-tone`) inside a raised card | Raw output, Commands, Show work, attach, mic, emoji, Add worker…, Focus epic…, Write access…, Cancel, Undo |
| Quiet | `.btn-quiet` | No fill, `--ink` label, weight 500 | Row ⋯ triggers, menu rows (`.btn-row`), close and dismiss, the look control |
| Icon | `.btn-icon` | A disc of the button's height; pairs with secondary or quiet | Commands, attach, mic, emoji, ⋯, Revert |
| Destructive | `.btn-destructive` | `--tint-crit` wash, `--state-crit` label; with `.btn-quiet` only the label | Interrupt, Stop / Restart / Revoke confirmations and menu rows |

| Size | Class | Height | Padding |
| --- | --- | --- | --- |
| Small | `.btn-sm` | `--pill-action-height` 32px | `--space-3` + half `--space-1` |
| Default | none | 36px | `--space-3` + half `--space-1` |
| Large | `.btn-lg` | `--rail-item-min` 44px; 46px in the composer, level with its field | 20px, `--fs-base` label |
| Touch | (max-width 53rem or a coarse pointer) | every size is `--rail-item-min` 44px | `--space-4` |

| State | Treatment |
| --- | --- |
| Hover | Secondary and quiet: `--bg-hover` with a `--line-subtle` edge. Primary: its fill mixed 8% toward its label, never brightened. Destructive: `--tint-crit` wash with a danger edge; quiet destructive rows omit the edge |
| Pressed, expanded | Secondary and quiet: `--bg-active` with a `--line-strong` edge; `aria-pressed="true"` takes the `--color-action` edge. Destructive press: `--crit-bg` fill and `--crit-fg` label |
| Focus | `--focus-ring-width` solid `--color-focus`, 2px offset |
| Unavailable | No fill, `--ink-mid` label, dashed `--line-strong` ring, never faded |
| More contrast | Secondary and quiet carry a `--line-strong` edge at rest |

- Label: `--fs-meta` 500, primary and destructive 600, one line at 1.25 line-height with block padding. Shape: `--radius-pill`; a `.btn-row` is `--radius-control` and wraps. Collapsed header actions are square with 16px icons. No press motion; reduced motion removes colour transitions.
- A surface rule places a button (grid area, stretch, fold to icon); it never sets its fill, edge, radius, height or type.
- One exception: on a phone the header's ⋯ menu lays the header buttons out as rows, so its rule gives each the row shape (`--radius-control`, full width, `--fs-meta` 500, 16px icon), whatever the button's header dress.
- ❌ Never an outlined pill at rest for a secondary action; never a second `.btn-primary` in one cluster; never a destructive button drawn by colour alone without its label or icon.
- **Look control** (`theme-chip.ts`). An agent's look in the list header is one `--bg-panel` group: a disc of the look's `--color-action`, its name over "who · why" on two wrapping lines (opens Appearance, spoken as "Theme: …"), and a quiet icon button, Revert, when there is a look to go back to. Nothing in it ellipsises. While a theme's scene is on screen a second quiet icon button, Tank Mode, sits before Revert.
- **Tank Mode** (`tank-mode.ts`; `docs/design/hub-web/agent-themes.md`, Scenes). Ctrl/Cmd+Alt+A, the look control's button or the idle time chosen in Appearance ("Tank Mode when idle": Off, 1, 5 or 15 minutes, per device, Off until chosen) fades the whole app out over `--motion-reveal` so the scene has the page; reduced motion drops the fade. The app is inert meanwhile. The only chrome is the exit button, a small secondary pill on `--bg-panel` with `--shadow-overlay`, centred `--space-6` above the bottom edge: it takes focus, shows itself for 2.5 s when the mode starts and whenever the pointer moves, and is otherwise drawn only under the pointer or keyboard focus. A scene still loading is not on screen, so the mode waits for it. Any key, click or tap brings Commander back with focus where it was, and that input does nothing else: a modifier alone wakes on its release, any other key on its press and is spent until its own release, whatever else is pressed meanwhile, a click over a notice leaves the notice standing, and the second press of a double-click presses, focuses and opens nothing. A request that was not waiting before brings Commander back onto that request, whatever the count: focus lands on its conversation's Needs you shortcut, and a search or machine filter gives way only when it hides the shortcut. A phone with a conversation open has no list on screen: the asking conversation's thread takes focus when it is the one open and in view, and otherwise (another conversation, or Team showing) the phone goes back to the list and the shortcut. A request's wake never puts focus anywhere else, and never opens, answers or sends. A request that was already waiting holds the exit button in sight with its amber count ("1 waiting on you · Exit Tank Mode"), and idle time never starts the mode over one. Forced colours draws no scene: the button is not offered there, and turning forced colours on mid-mode brings Commander back.
- ❌ Never let Tank Mode hide a request that needs the operator, mark a reply read before its conversation is on screen (behind the scene, behind Team or in a hidden tab), or start without a loaded scene on screen.

### Pills

Three kinds, distinguishable without reading them:

- **Status pill** (`.status-chip`). `--pill-status-height` 24px, `--radius-tag`, `--bg-panel` fill, 12px uppercase label in the state's text colour (`--state-ok`, `--state-warn` with `--tint-warn`, `--ink-mid` for idle/open). It states a fact and is never a button: no hover, no border, no pointer.
- **Focus epic.** Offer titled live choices owned by the selected supervisor, with the release train first, then priority. Omit the current focus and terminal or foreign epics. Keep IDs in operation payloads; titles carry the menu and its progress, completion and Undo feedback. The desktop menu has a short scroll region; phone uses the existing searchable picker.
- **Team attention.** Task titles lead each lane; worker name, harness and model are supporting evidence. Reported stalled or budget-stopped workers and blocked tasks move ahead of merge waits, with the state word in critical ink; merge waits in warning ink. Equal-priority lanes keep catalog order. Needs you names the worker and reported reason, and its count includes stalled workers without counting their blocked task twice. A critical underline gives the count weight even in forced colors. Blocked task state takes precedence over worker Waiting in the shared rail/Team projection, with one critical badge. Worker focus is a quiet dotted ink inset, preserving the semantic edge. The task board labels its lifecycle as “Tasks in progress” to distinguish it from worker liveness. No elapsed-time threshold invents trouble.
- **Team Waiting and Offline.** Waiting is live-idle and uses `--state-ok` text; Offline uses gray `--state-off`. In forced colours, Waiting is underlined `CanvasText` and Offline is `GrayText`, so the words and treatment distinguish them even when the system colours coincide.
- **Action pill.** A button from the system below; it is the only pill that takes a press.
- **Chip** (filters, machine chips, badges). `--radius-pill`, 28–32px tall, `--bg-raised` fill with a `--line-subtle` edge; pressed filters take `--bg-active` and the action edge. A **machine chip** is a pill: the connection dot, then the machine name in `--font-ui`; on a project card the machine's state follows it on the machine line. It never uses `--radius-control`.
- Default and Recommended are verdict-coloured text badges (`--color-verdict` on `--bg-active`), never status colours.
- ❌ Never set a 40px button beside a 24px status pill in one header row (the oversized "Activity" pill); never give a status pill a border that makes it read as a button.

### Avatars

An avatar names who is working, and the model's provider is that identity.

- **Provider mark.** Sessions and workers that report a harness show its provider's mark: Claude (Claude Code), OpenAI (Codex, including the Sol and Luna models) and Grok, as clean single-colour SVG on a `--bg-panel` disc. Sizes: `--avatar-size` 42px with a `--avatar-mark` 24px mark in conversation rows and project cards; `--avatar-lane-size` 32px with an 18px mark in Team lanes and worker cards. Marks are `aria-hidden`; the harness is spoken in the row's name.
- **Fallback.** An unknown or unsupported harness shows its name's first two letters in `--font-ui` 600 (OpenCode → "OC"); a session with no harness shows the machine monogram on the action colour. Never a single tiny glyph (✳, `>_`) in a dark circle.
- **Status dot.** `--status-dot` 10px at the avatar's lower right with a 2px ring of the surface behind it. Its colour is the state, per the operator's ruling of 2026-11-01, and its shape repeats it: working and idle are discs, needs you is a square, offline is a dashed ring, and an offline machine's dot is dashed too. Each dot clears 3:1 against `--bg-raised`, has a state name for assistive technology and hover, and is never the only carrier of the state: the row text or a status pill says it too.
  - **Working:** a solid `--state-ok` green circle; solid `CanvasText` in forced colours.
  - **Idle:** a solid muted green `--state-idle` circle (3.76:1 light, 3.73:1 dark); a hollow square with `Canvas` fill and `CanvasText` outline in forced colours, distinct from both circles even if system colours coincide. A live supervisor never gets a gray dot.
  - **Offline:** a solid gray `--state-off` circle (4.48:1 light, 6.00:1 dark), when a machine is unreachable; stopped sessions are absent from navigation. Gray is reserved for offline; in forced colours it has a `Canvas` fill and `CanvasText` outline.
  - **Needs you:** solid `--state-warn`, with the existing worded reason.
  - Neutral non-status marks (a cleared attention dot, the Team trail's unreported connector) use `--state-off`.

### Conversation header

The heading answers, in this order of weight: which project, which model, where, which session, and is it live.

- **Avatar.** The provider-mark avatar (`--avatar-size`, `--avatar-mark`) with its status dot leads the identity row; a session with no harness keeps the machine monogram.
- **Line 1.** The project name (`typography.title-md`, 600; the codename when there is no project), then the live-state status pill ("Live", "Reconnecting", "Ended") on the same baseline. The state is a pill, not a trailing "· Live" word.
- **Line 2.** The model and version in `--ink` at `--fs-meta` 500 ("Claude Opus 5.5", "GPT-5 Sol"), then the machine, then the session codename, all in one typeface (`--font-ui`, `--ink-mid` after the model). When the hub does not report a model, line 2 names the harness ("Claude Code", "Codex") instead; the header never shows "Model not reported".
- Header actions (Raw output, Interrupt, Show work) are action pills in one cluster. On desktop the identity and the actions share one row, identity left and actions right; never between avatar and name. When the thread pane is narrower than 30rem (the context rail open beside the list on a narrow desktop), the actions take their own row under the identity, wrapping if need be, so the identity keeps the full width. They take that row in a wider pane too whenever beside the identity they would show less of the machine and codename, or as much of them in more rows (a model group that wraps beside the actions is rows). The header is fitted to its pane's width, whatever changes it: the window, the rail's resize grip, or a rail opening or closing. On a phone the identity keeps one avatar row (about 56px): the provider mark carries the maker, the model and usage pills are not drawn (Model and Usage, each with its current value, are the first two rows of the ⋯ sheet instead), and line 2 keeps the machine and codename, ellipsising with its full text in `title`. On a desktop the model label is a pill followed by a usage pill once the harness's controls are measured (a plain label otherwise), and the pills, machine, codename and loaded-version tag share one centre line. The identity outranks the words on the actions: Raw output, Interrupt and Show work keep their words only while the whole of line 2 fits beside them and are icons otherwise, so a wider header never costs a row or the codename. When line 2 still does not fit whole, the loaded time steps aside (spoken, not drawn) if that alone lets it fit; otherwise the model's pills, or its plain label, take their own row under the machine and codename, and the time steps aside only if the line is still cut. The model is always drawn on a desktop, and the machine and the version tag never leave line 2. In a window 30rem tall or less the header is one row and line 2 is not drawn: the pills are neither drawn nor tab stops, and Supervisor commands opens Model and Usage, with the card under that button and focus returning to it. A Model or Usage card that is open when the window gets that short moves under that button, and Escape returns focus there.

### Accounts

- Machine, then provider, then one card per account in headroom order (least capacity left sorts last). Each card: provider mark, identity (the profile id lives in the name's `title` and accessible name, not a second line), where it lives ("Lives in `~/.claude-work` on soundwave · used by Claude Code"), the login state pill and one usage bar per window: `--state-ok`, amber `--state-warn` below 25% left, `--state-crit` below 10%, each with its reset in ET.
- One "usage as of" stamp per machine, not per card. Stale logins and duplicates sort into a Needs cleanup group, announced by a top banner whose Clean up action removes every removable copy behind one typed confirmation.
- Set default stays on the card; Rename, Disable or Enable, and Remove sit in a `⋯` menu, and Remove confirms by typing the profile id. A read-only pairing keeps every action visible but disabled beside the exact `cas hub pair … factory:manage` command.

### Header and action spacing

- Panel headers (list, heading, rail, sheets) keep every control at least `--space-3` (12px) from the panel's rounded edge and `--space-2` (8px) apart; icon-only controls are discs (`--radius-pill`: `.btn-icon` at its button's height, the list header's `.icon-button` 40px) with an accessible name, never an empty square.
- **Scrollbars.** The conversation list, thread, context rail, Focus epic menu and emoji grid take one thin thumb on no track: `--line-strong` at rest, `--ink-mid` while the pointer or focus is in the scroller, no arrow buttons. The thumb is always present; forced colours get the system scrollbar.
- An action cluster is one flex row with an `--space-2` gap; the primary action is last. A sheet's sticky action bar keeps its 12px gap and hairline.
- Section labels inside a sheet are eyebrows (`typography.eyebrow`, `--ink-mid`) followed by their count in the same style ("WORKERS · 5"); they are not cards.

### Published reasoning

Show work and worker timelines keep published reasoning subordinate to replies: a quiet label over a plain-text preview, with safe Markdown detail opened in place. Only `codex_summary` and `claude_thinking` v2 sources opt into formatting. Legacy and unknown sources remain literal. Raw summary exposes the exact published text; opening it survives repaints. Without a lifecycle boundary, use Reasoning summary (Reasoning for a work block); use Thinking for a reported start/phase and Thought for a reported end. Detail scroll and keyboard focus stay put across updates.

### Progress notes

A note the supervisor writes between tool calls (`kind: progress`, `.bub.progress`) is `--ink-mid` text at `--fs-meta` on the page, with no bubble fill, inset to the bubbles' text edge. Notes keep their own group and time, apart from the answer's bubble, and a screen reader hears "progress" after the supervisor's name. They are never counted as unread.

Under a theme's own CSS, picture or scene the reading column is see-through and the backdrop keeps its own clock, so nothing may rely on it for contrast. There a progress note, a work summary, each work row, a time, a day or history line and the working line sit on their own opaque `--bg-panel` field, sized to the text with the landscape between them, and their focus ring draws inside the field. The plain page keeps them on the canvas.

### Reply tables

A Markdown table in a reply (`renderBody`, `conversation-view.ts`) is a ruled ledger inside the bubble, never a filled or rounded sheet, so it never reads as a code frame. A `--line-strong` hairline closes the header and a `--line-subtle` hairline closes every row. Headers are `--ink-mid` at `--fs-xs`, medium weight; cells use the bubble's UI font at `--fs-meta`. Numeric and status columns right-align with tabular numerals in that same UI font, never mono. A blank corner header (`| | time |`) is an empty cell, not a nameless column header. Copy Markdown and Copy CSV are quiet `--ink-mid` text buttons right-aligned on the closing rule (28px tall, 44px on phone), with their status beneath. A wide table scrolls inside the bubble, never the page. A one-token identifier in the first column (`cas-239c`) never splits at its hyphen.

A task reference in a reply (`reply-links.ts`) is an inline tag, not a pill: it sits in a sentence or a table cell, so a capsule would break the line. It is `--radius-tag`, a `--line-subtle` edge over a 6% `currentColor` tint, the bubble's own ink at 0.9em and line height 1.3, so it never grows the line box; the title is medium weight and the `· Open` status regular and unbroken. An opening bracket before it and closing punctuation after it wrap with it. It keeps the focus ring. A coarse pointer gets 2px more padding above and below, so the touch target is the tag's own box; a hit area overhanging it would cover a tag stacked above or below and open the wrong task. In a table cell a tag takes a 2px block margin and centres on its line, so wrapped tags stacked in a narrow cell never touch. When Jump to latest takes its row above the composer after a short scroll up from the tail, the thread keeps its bottom edge in view, so a table's Copy row never slides under it.

### Unknown and empty states

- Say what is missing in plain words, at the weight of evidence, not of a verdict: `--ink-mid`, regular weight, `--fs-meta`. "Merge progress not reported", "Usage unknown", "Version unknown" are evidence lines; they are never bold, never headings and never status pills.
- Pair an unknown with the action that would make it known when one exists ("Usage unknown · log in to read it"); otherwise state it once and move on.
- An empty list says what would fill it in one sentence ("No workers in this supervisor's session.") inside the surface it would fill, never as a floating card of its own.
- Times are local 12-hour with the generic zone name (`timeZoneName: "shortGeneric"`: "3:45 PM ET", never "EDT"/"EST"), never 24-hour or UTC.

### Brand

`hub-web/public/favicon.svg` defines the brand geometry: three interlocking ribbons on a 512px tile with radius 114. Commander shows it beside the 21px, 500-weight "Cassy Cloud" wordmark with a `--space-2` gap. The in-page tile runs from action to link, with ribbons in the on-action colour and shades mixed from the same palette. The SVG tab icon uses the active palette too. The raster and installed icons use the original asset. The manifest names the app **Cassy**. On a phone, the lockup appears on the list screen and in the pairing dialogs.

- Keep all three ribbon paths and the tile radius. Render the mark at 16px or larger. Maskable icons keep every ribbon inside the centred 80% circle.

### App switcher

The lockup at the top of the list is `button#app-switcher-toggle` ("Cassy Cloud apps"). Whenever the list header itself is 27rem (432px) wide or narrower, it shows the mark and chevron only, so pairing, Accounts and settings share one row. That includes the desktop rail at its usual width as well as the phone; the wordmark stays in the button's accessible name. It opens `nav#app-switcher`, a native popover: an opaque `--bg-panel` card, `--line-strong` edge, `--shadow-overlay`, 16px radius, 18rem wide, listing **Commander** then **Explorer** (15px semibold names, 13px `--ink-mid` hints, 44px rows). The current app is a `span[aria-current="page"]` with `--bg-active` and an inner 2px `--color-action` outline, never the Send fill. The other app is a link to a named tab (`cassy-explorer` / `cassy-commander`) with `rel="noopener noreferrer"`, opening `<cloud origin>/explorer/tasks?project_id=<id>`. The URL carries only the origin, the path and `project_id`, never a key, code, session name or token (`app-switcher.test.ts`).

## Do's & Don'ts

- ❌ Never reintroduce a look switch (`data-look`, `?look=`).
- ✅ Use the accent only for actions, links, the selection and focus; amber only for what needs the operator.
- ❌ Never use the accent or `--bg-hover` to mean status, never give a colourway an amber or orange accent, and never make a fact a pill.
- ✅ Keep text on one of the measured fields (`--bg-root`, `--bg-hover`, `--bg-panel`, `--bg-raised`, `--bg-active`); give a new dark background the generated dark-well scope.
- ❌ Never wire ANSI colours to application tokens.
- ❌ Never hand-edit or commit `hub-web/dist` on a factory lane; the lane push refuses it (`LANE_COMMANDER_OUTPUT`, restore command printed). Journey tooling builds a scratch production snapshot bound to the committed source tip and records its content hash. The integration owner generates the committed release bundle from merged sources. Run `scripts/journey-eval.sh <task-artifact-dir>`; it builds the scratch snapshot.
- ✅ The integration owner produces and commits canonical `hub-web/dist` during `scripts/release.sh` preparation, after merging sources and setting the release version. The queue builds every selected Commander tree; committed-output equality applies to version changes, dist changes and uncertain comparison inputs. A known unchanged-version, unchanged-dist source lane defers that equality to release preparation. Version-only release changes select the existing Commander check even when no web file changed.

## Behavioural constraints
<!-- keep -->

These are engineering decisions the visual system sits on. They survive redesigns.

**Render model.** `render()` chooses one of three paths via `renderDecision()` in `hub-web/src/render-model.ts`: *regions* (default, the only path a heartbeat may take — `renderRegions()` writes into nodes already on screen), *shell* (full rebuild, only when `shellSignature()` changed), or *defer* (signature changed while a form control has focus; flushed by `DeferredRenderScheduler` in `hub-web/src/deferred-render.ts` after focus leaves and the pointer gesture has delivered its click — a macrotask, because the click is dispatched in the same task as pointerup). If a value appears in shell markup it belongs in `shellSignature()` or `applyLiveRegions()`; per-heartbeat data must never enter the signature; `applyLiveRegions()` writes only into existing nodes; anything a region re-creates (conversation list rows, rail sections, header actions) binds its own handlers; lease identity is deliberately structural.

**Browser installations.** Each Paired machines row opens an installation inventory for that named hub. The current browser leads with “This browser” and its full device ID; a ruled ledger shows generation, first paired, last use, origin, signing-key fingerprint and account enrollment. Origins and fingerprints wrap on phone; the body scrolls and Close remains reachable. Revoke confirms the exact device ID and ends its hub access; Remove from this browser is a separate local action. Other installations require hub-admin permission. Account enrollment currently displays Un-enrolled; display names never imply verified account identity.

Re-pairing proves the retained origin-local signing key and updates the same installation. Prepare, catalog stage, server commit and catalog activation are separate boundaries. Cancel confirms remote abort before restoring prior browser access. Uncertain cleanup stays visible with Retry cleanup and quarantines the affected hub until recovery is confirmed. Key replacement additionally proves the prior key. Tabs share a hub-scoped Web Lock and reload accepted generations from the same-origin catalog; broadcasts carry only invalidation, never secrets. Lost storage enrolls a distinct device and requires explicit revoke consent to replace an old one. The browser never merges devices by their display labels.

**Pairing cancellation.** Cancel discards the invitation: `cancelPendingPairing()` invalidates the in-flight operation, clears the pending store and resets the draft; reopening offers the create-code flow and says pairing needs a fresh URL from `cas hub pair`. A pairing invitation is a one-time capability and Cancel is the operator saying the request must not proceed — including when the link went somewhere it should not have. The dialog closes only once the page can vouch that the cancellation is durable; otherwise it stays on a cleanup step with a retry that never resumes the invitation (`cancellationOutcome()` in `hub-web/src/pairing-cleanup.ts`). A cancellation owns that step through `PairingCancellationTracker` in `hub-web/src/pairing-cancellation.ts`: a rollback that rejects after Cancel still lands on the step, retries run one at a time and report rejection inside the dialog, and any replacement flow supersedes the cancellation so a late result can never close or rewrite it. Browser cancel blocks this browser only; it does not revoke the machine's invitation.

**Raw output text (D15).** Commander never sizes or renders the PTY (cas-f285). Raw output pages the supervisor pane's rows from the daemon, which renders them at the pane's real grid (`ScrollbackRequest` → `ScrollbackPage`, at most 200 rows a page, the newest 600 kept), and re-reads the tail while new output arrives. The transcript (`hub-web/src/transcript.ts` model, `hub-web/src/transcript-view.ts` DOM) turns those rows and their style runs into lines in the browser. It is read-only and never focuses a pane input. An old daemon without paged rows is read from its recent output bytes, control sequences removed.

**Phone layout invariants.** The phone rule keys on the short axis and pointer, not width alone (D5); only the supervisor pane is attached, and its host never paints; the header keeps one row with Interrupt and Raw output reachable, and there is exactly one bottom bar (the composer) — never stacked bars; severity is carried by text colour and the dot, never by a fill only some severities receive (D8).
<!-- /keep -->

- Delivery and evidence copy is part of the surface; tests pin the behaviour. Reply receipts: **Forwarded · not stored on this device** until the reply is committed to this browser's IndexedDB journal, then **Stored on this device**; neither claims the operator read it.
- Kept commands use per-item IndexedDB transactions scoped to hub URL, installation and session; a sending or unconfirmed claim never expires into a second send; held messages keep the two-minute wait and explicit cancel. Local reply payloads expire after 90 days; remove or revocation deletes them.
- The Connection log shows the measured machine cause while that machine is Unsteady; NetworkInformation estimates never count as a changed route. A hub 503 `auth_store_unavailable` is its own cause, **Hub is temporarily unable to check pairings**, saying Commander retries by itself and this device's pairing is intact; it never reads as a refused or expired credential. An Attention notice with unchanged identity and payload keeps its open Details and Copy across outage-copy changes and shell rebuilds.
- While a machine is reconnecting or Unsteady, its catalog stays listed past its freshness instead of emptying the list: each row's status label gains **· last known**, and the footer qualifies only that share (**N conversations · K last known**, or **N conversations, last known** when every listed conversation is). A live machine's catalog still expires, and an empty catalog still empties the list.

**Machine versions.** Paired-machine cards show the reported Cassy runtime in mono, with quiet `--ink-mid` text and a wrapping `--state-warn` “Update available → VERSION” note only for a newer stable release. Missing information says Version unknown. A project card's machine line shows no version while every machine runs the same one; see Project navigation for when it appears. Where a hub is older than the binary installed on its machine, both surfaces offer Restart hub to a pairing that may manage that machine; pressed, it reads Restarting… and is disabled, and the note clears when the hub reconnects on the installed version. The Web footer independently names the client release and content build receipt; it remains visible in the phone list. Release checks run outside rendering, at most hourly, and retain the last known release after a network failure.
