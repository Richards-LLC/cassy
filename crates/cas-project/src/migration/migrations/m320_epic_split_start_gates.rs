//! Persist the start gates a received split proposal names.
use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 320,
    name: "epic_split_start_gates",
    subsystem: Subsystem::Agents,
    description: "Remember the start gates an epic split proposal names",
    up: cas_store::EPIC_SPLIT_START_GATE_SCHEMA_STATEMENTS,
    detect: Some(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='epic_split_start_gates'",
    ),
};
