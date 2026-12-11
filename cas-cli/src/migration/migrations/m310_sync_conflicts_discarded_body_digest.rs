//! Keep replay suppression after maintenance clears a conflict body.
use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 310,
    name: "sync_conflicts_discarded_body_digest",
    subsystem: Subsystem::Tasks,
    description: "Store a digest of settled sync conflict bodies aged out by retention",
    up: &["ALTER TABLE sync_conflicts ADD COLUMN discarded_body_digest BLOB"],
    detect: Some(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('sync_conflicts') WHERE name = 'discarded_body_digest')",
    ),
};
