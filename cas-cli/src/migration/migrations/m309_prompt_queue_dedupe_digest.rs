//! Shrink the recent-unacked prompt index without rewriting existing rows.
use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 309,
    name: "prompt_queue_dedupe_digest",
    subsystem: Subsystem::Agents,
    description: "Replace the full prompt body index with a digest index",
    up: &[],
    detect: Some(cas_store::prompt_queue_store::PROMPT_QUEUE_DEDUPE_SCHEMA_DETECT),
};

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn replaces_full_body_index_without_rewriting_queued_prompts() {
        let conn = Connection::open_in_memory().unwrap();
        let detect = MIGRATION.detect.unwrap();
        assert!(
            conn.query_row(detect, [], |row| row.get::<_, bool>(0))
                .unwrap()
        );
        conn.execute_batch(
            "CREATE TABLE prompt_queue (
                id INTEGER PRIMARY KEY, source TEXT, target TEXT, prompt TEXT,
                factory_session TEXT, transport_delivered_at TEXT, acked_at TEXT,
                urgent INTEGER, highest_stage TEXT
             );
             CREATE INDEX idx_prompt_queue_recent_unacked_dedupe
                ON prompt_queue(source, target, prompt, factory_session, transport_delivered_at DESC, id DESC)
                WHERE urgent = 0 AND transport_delivered_at IS NOT NULL
                  AND acked_at IS NULL AND highest_stage IS NOT 'confirmed';
             INSERT INTO prompt_queue VALUES
                (1, 'worker', 'supervisor', 'body', 'session', '2026-01-01T00:00:00Z', NULL, 0, 'delivered');
             CREATE TABLE cas_migrations (id INTEGER PRIMARY KEY, name TEXT, subsystem TEXT, applied_at TEXT);",
        ).unwrap();
        assert!(
            !conn
                .query_row(detect, [], |row| row.get::<_, bool>(0))
                .unwrap()
        );
        crate::migration::apply_migration(&conn, &MIGRATION).unwrap();
        assert!(
            conn.query_row(detect, [], |row| row.get::<_, bool>(0))
                .unwrap()
        );
        let indexed_column: String = conn.query_row(
            "SELECT name FROM pragma_index_info('idx_prompt_queue_recent_unacked_digest') WHERE seqno = 3",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(indexed_column, "prompt_digest");
        let row: (String, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT prompt, prompt_digest FROM prompt_queue WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("body".into(), None));
    }
}
