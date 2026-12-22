### Fixed — Commander

- **A zoomed image can be dragged to every edge** — Was: an SVG chart without a
  pixel size stopped short of its edges, and any image taller than the viewer was
  cut off at the bottom, even at Fit. Now: Fit shows the whole image, and after
  zooming every edge can be dragged into view.
- **New session moves off a supervisor the machine doesn't have** — Was: picking
  Antigravity, Claude, Codex or Grok and switching to a machine without it kept
  the choice, and Start was refused. Now: the form selects a supervisor that
  machine has, says so under the machine's name, and stops offering the missing
  one. Switching back restores your choice.
