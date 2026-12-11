### Fixed — Commander HTML file previews

- **No stray requests from HTML previews** — An HTML file card now drops every image, video poster, background and stylesheet address from the page before it is shown, so a hostile or careless report can no longer even ask the browser for an outside file. Inline `data:` images and plain styling still show.
