### Changed — Commander

- **Reports run in the conversation at their own height** — Was: an HTML page
  in a reply was a still picture of itself in a fixed 440px box. Now: published
  and local pages share one frame where their scripts, buttons and charts work,
  and it is as tall as the page, up to 80% of the screen.
- **Pictures keep their shape** — Was: every image and before/after pair sat in
  a 16:9 box, so phone screenshots were letterboxed, and an `https` image
  stayed text. Now: each shows at its own shape, `https` images load, and local
  video, sound, SVG and AVIF files named by path become cards.

### Added — Commander

- **Fuller Markdown in replies** — Was: quotes, rules, struck text, task lists
  and lists past two levels showed their raw markers, and images in a Markdown
  file preview showed as source. Now: all of them render, and a file preview
  loads the images it names, relative to the file.
