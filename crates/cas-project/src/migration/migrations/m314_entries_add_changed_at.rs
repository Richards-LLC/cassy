use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 314,
    name: "entries_add_changed_at",
    subsystem: Subsystem::Entries,
    description: "Add nullable changed_at, the cloud conflict clock, to entries",
    up: &["ALTER TABLE entries ADD COLUMN changed_at TEXT"],
    detect: Some("SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name = 'changed_at'"),
};
