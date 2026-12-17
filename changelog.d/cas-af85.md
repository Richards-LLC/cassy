### Fixed — Landing policy compatibility

- **Keep installed gates compatible** — Landing-policy readers accept additional fields within supported schema versions while still refusing missing or malformed required fields. A newer schema version now names the required upgrade and directs the supervisor to `cas update`. CI pins the checked-in policy's version 1 contract.
