### Fixed — Factory

- **cas-state reflects the latest review dispatch and branch tip** — Was:
  `merge:` kept showing `changes requested` after an amended or re-parked
  delivery moved to a new review dispatch or armed an approved CI merge retry,
  and `ci:` kept listing superseded red runs from older commits on the same
  branch. Now: `merge:` follows the latest dispatch, approval, amendment and
  armed CI retry, and `ci:` drops red runs superseded by a newer tip or run
  while keeping active red runs visible.
