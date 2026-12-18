### Fixed — Commander

- **Before/after compare slider direction and corner badges** — Was: dragging
  the inline screenshot compare slider left-to-right (0% to 100%) revealed
  Before over After instead of After over Before, and the stage had no corner
  labels. Now: 0% shows the full Before screenshot, sliding right reveals After
  over Before to 100% After with matching `aria-valuetext`, and high-contrast
  `Before` and `After` corner badges label each pane in both swipe and
  side-by-side layouts across light and dark themes.
