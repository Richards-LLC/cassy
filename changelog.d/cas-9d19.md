### Fixed — Commander

- **Reload Cassy follows the verified supervisor build** — A stale reload
  flag could leave Reload Cassy visible on a current supervisor card. The card
  now hides the shortcut and dismisses any open restart confirmation when the
  build is verified current.
