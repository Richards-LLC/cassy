### Added — Scene themes in the team library

- **Scene payloads checked before upload** — Scene themes carry their HTML and inline assets through the team library. Saving checks a measured 32 KiB scene cap and Cloud's 64 KiB JSON spec budget before uploading, and reports both the size and cap when either is exceeded. Library loads check the same limits; themes without a scene retain their existing behavior.
