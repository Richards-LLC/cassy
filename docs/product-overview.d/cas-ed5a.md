## Core Concepts

- **Manual protected memory sync** — `cas cloud sync` refreshes protected
  decisions for the active scope. When Cloud revokes access, sync reports the
  failure and clears the affected scope's cached revisions and cursor.
