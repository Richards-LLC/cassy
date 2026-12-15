use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 305,
    name: "spawn_completed_workers",
    subsystem: Subsystem::Agents,
    description: "Track per-worker lifecycle outcomes for bulk spawn reservations",
    up: &["ALTER TABLE spawn_queue ADD COLUMN spawn_completed_workers TEXT"],
    detect: Some(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('spawn_queue') WHERE name = 'spawn_completed_workers')",
    ),
};
