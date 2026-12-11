### Changed — Storage

- **Smaller SQLite storage footprint** — Maintenance clears discarded bodies from settled sync conflicts after 30 days while retaining their audit records and any bodies still used by sync. The prompt queue uses a compact digest index and compares prompt text exactly before suppressing a duplicate.
