use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 307,
    name: "artifact_preview_sources",
    subsystem: Subsystem::Tasks,
    description: "Retain task-relative source paths for Commander image previews",
    up: cas_store::ARTIFACT_PREVIEW_SOURCE_SCHEMA,
    detect: Some("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='artifact_preview_sources')"),
};
