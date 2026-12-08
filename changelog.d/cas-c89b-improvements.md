### Fixed — Themes

- **`theme preview` now measures a sprite behind the text of parts the specimen does not show** — Was: a skin's sprite on the toast, a sheet, an empty state or another part outside the default specimen was never photographed where its text appears, so a cover sprite that hid the toast's message passed preview and was applied. Now: preview also measures the view that shows each such part, and refuses `render_unreadable` naming that view (`the toast view (desktop, dark)`), with the themed shot kept beside the captures.
