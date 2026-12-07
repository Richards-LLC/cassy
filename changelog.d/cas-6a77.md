### Fixed — Commander

- **The unread badge and the no-harness monogram follow the theme** — Was: a project card's unread count stayed lilac, and each machine's avatar kept its own fixed hue, while the applied theme's action colour was blue; code-frame syntax and the release firework also painted fixed colours. Now: the badge and the monogram a conversation shows when it has no harness paint with the theme's action colour and its readable on-action text; provider avatars (harness marks) stay on the neutral themed disc so each harness's own brand colour stays legible; machines are told apart by name and initial; and code-frame syntax and the firework take their colours from theme roles. `--accent`, `--accent-fg`, `--accent-soft` and the per-machine hue classes are gone, and `npm run lint:colours` plus stylelint refuse a raw colour or a retired token outside `tokens.css`.

- **Code-frame syntax and the release firework repaint with the theme** — Was: syntax strings and literals and the firework sparks painted the fixed status colours (green, amber, red), so no theme could change them. Now: syntax keywords, strings, literals and comments and every firework spark derive from the link, action, ink and ink2 roles a theme writes, and a lint that traces each colour token back to a role refuses a decorative surface that paints a status colour.

### Changed — Agent themes

- **A theme no longer has to read on five machine hues** — Was: the solver also required on-action text to read on five fixed machine accent colours, which no screen painted any more. Now: the solver, the vocabulary it returns to agents and `design-tokens.json` drop that measurement, so action fills are solved against the field and foreground pairs only.
