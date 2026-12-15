//! Authorization, page cursors and offline drafts for protected memory sync.

use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 312,
    name: "memory_sync",
    subsystem: Subsystem::Entries,
    description: "Store protected memory sync authorization, cursors and drafts",
    up: cas_store::MEMORY_SYNC_SCHEMA,
    detect: Some(
        "SELECT COUNT(*) = 3 FROM sqlite_schema WHERE type = 'table'
          AND name IN ('memory_sync_scopes', 'memory_sync_drafts', 'memory_unnumbered_deletions')",
    ),
};
