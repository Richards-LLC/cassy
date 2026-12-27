### Fixed — Commander

- **Theme previews can show WebGL2 shaders** — Headless Chromium now uses
  sandboxed SwiftShader for scenes. Each desktop and phone capture reports
  the observed canvas backend when available and flags a sandbox startup
  failure that forced the 2D fallback.
