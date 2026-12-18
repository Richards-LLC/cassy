### Fixed — Factory

- **Approved merges wait for pending checks** — A pending check on a documentation tip or a failed lookup for code could let an approved merge through. Direct and queued merges now wait for pending checks and block code when CI cannot be read. A green landing receipt still proves the combined change on branches that require one.
