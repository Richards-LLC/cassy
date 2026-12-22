### Fixed — Cloud sync

- **`cas cloud sync` now names the knowledge pages it could not save** — Was: when a pulled knowledge page or deletion could not be saved, only the log said so. Now: the `cas cloud sync` summary names it. For a skipped page it gives `cas cloud sync --full`, which asks for the page again, and warns that the command can replace local edits Cloud does not have, and replace or delete any knowledge page that is not locked. Cassy does not retry a skipped page.
