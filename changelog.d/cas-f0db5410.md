### Changed — Commander

- **Agent pages run script on the machine's page route** — Was: an HTML page
  was served scriptless with no network, and a page named by path could load
  nothing beside itself. Now: a page runs script, canvas, WebGL and CDN
  libraries in a sandbox with no access to Commander or the top window, and a
  local `report.html` loads the `./assets/app.js`, `./data.json` and other
  pages in its own folder without an upload.
- **Local clips, sound, SVG and AVIF open from a path** — Was: only PNG, JPEG,
  GIF, WebP, PDF, HTML and Markdown files up to 10 MiB became a card. Now: MP4,
  WebM, MP3, WAV, M4A, Ogg, Opus, SVG and AVIF do too, at any size, and seek by
  byte range.
- **Media stays loaded for a working session** — Was: media tickets lasted 5
  minutes, page tickets 10, and every byte was refetched. Now: both last 8
  hours, published files are cached privately on the device, and a reply may
  show a remote `https` image.
