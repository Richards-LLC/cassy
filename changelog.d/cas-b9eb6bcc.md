### Fixed — Commander

- **Scene assets leave the page alone** — Was: attaching files to a scene
  dropped its `<head>` attributes, so a shader chosen there fell back to 2D.
  Now: Commander and all four previews read the scene exactly as written.
