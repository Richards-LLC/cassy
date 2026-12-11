### Fixed — Commander HTML file previews

- **The page's own style can't fetch either** — Was: an HTML file card cleaned every element's style except the outermost `<html>` tag's, so a background image address there reached the preview. Now: that tag is cleaned like every other element.
