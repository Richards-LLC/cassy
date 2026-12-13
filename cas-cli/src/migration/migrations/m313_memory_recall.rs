use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 313,
    name: "memory_recall",
    subsystem: Subsystem::Entries,
    description: "Index text of retained memory revisions for scoped recall",
    up: cas_store::MEMORY_RECALL_SCHEMA,
    detect: Some(
        "SELECT (SELECT COUNT(*) FROM sqlite_schema WHERE name IN
          ('memory_recall_docs', 'memory_recall_fts', 'memory_recall_insert', 'memory_recall_delete')) = 4",
    ),
};
