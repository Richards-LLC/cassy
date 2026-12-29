### Fixed — Factory

- **Faster worker checks for small edits** — Was: editing one function could
  make every check parse the whole workspace because another function in the
  file could deny a request. Now: checks resolve permissions across files only
  when a changed function contains a refusal that needs that lookup.
