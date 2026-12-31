### Fixed — Commander

- **Reply images and report cards load reliably** — Was: images named by a
  `file:///` link, angle brackets or a path with spaces showed as raw Markdown,
  and so did a failed image in a group. A reply restored before its machine
  connected never loaded its images or file cards. An image scrolled to after
  its access ticket expired showed as unavailable. Now: those images load, a
  failed one names its path, and images and cards load when the machine
  connects (#2996, #3011).
