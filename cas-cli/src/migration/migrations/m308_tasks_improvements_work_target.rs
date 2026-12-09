//! Review-improvement tasks (`<task>-improvements`) were created without a
//! WorkTarget, so the supervisor's merge refused them as G-140. Give each open
//! one the target of the task it was filed from. The marker table is the
//! detection predicate: unlike "nothing left to fill", it stays true when an
//! older binary files another untargeted row later.
use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 308,
    name: "tasks_improvements_work_target",
    subsystem: Subsystem::Tasks,
    description: "Give open review-improvement tasks the WorkTarget of the task they were filed from",
    up: &[
        "UPDATE tasks
         SET deliverables = json_set(deliverables, '$.work_target',
                 json((SELECT json_extract(source.deliverables, '$.work_target') FROM tasks source
                       WHERE source.id = substr(tasks.id, 1, length(tasks.id) - 13)))),
             updated_at = CURRENT_TIMESTAMP
         WHERE id LIKE '%-improvements' AND status <> 'closed'
           AND json_valid(deliverables) AND json_extract(deliverables, '$.work_target') IS NULL
           AND EXISTS (SELECT 1 FROM tasks source
                       WHERE source.id = substr(tasks.id, 1, length(tasks.id) - 13)
                         AND json_valid(source.deliverables)
                         AND COALESCE(json_extract(source.deliverables, '$.work_target.target_branch'), '') <> '')",
        "CREATE TABLE IF NOT EXISTS tasks_improvements_work_target_m308 (done INTEGER)",
    ],
    detect: Some(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'tasks_improvements_work_target_m308')",
    ),
};

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    #[test]
    fn open_improvements_take_their_source_target_and_nothing_else_changes() {
        let conn = Connection::open_in_memory().unwrap();
        let target = r#"{"work_target":{"repo_selector":"project:cas-src","target_branch":"main"}}"#;
        conn.execute_batch(&format!(
            "CREATE TABLE tasks (id TEXT PRIMARY KEY, status TEXT NOT NULL, deliverables TEXT NOT NULL, updated_at TEXT NOT NULL);
             INSERT INTO tasks VALUES ('cas-a', 'closed', '{target}', 'then');
             INSERT INTO tasks VALUES ('cas-a-improvements', 'open', '{{}}', 'then');
             INSERT INTO tasks VALUES ('cas-b', 'closed', '{target}', 'then');
             INSERT INTO tasks VALUES ('cas-b-improvements', 'closed', '{{}}', 'then');
             INSERT INTO tasks VALUES ('cas-c', 'closed', '{{}}', 'then');
             INSERT INTO tasks VALUES ('cas-c-improvements', 'open', '{{}}', 'then');
             INSERT INTO tasks VALUES ('cas-d', 'closed', '{target}', 'then');
             INSERT INTO tasks VALUES ('cas-d-improvements', 'open',
                 '{{\"work_target\":{{\"repo_selector\":\"project:other\",\"target_branch\":\"dev\"}}}}', 'then');"
        ))
        .unwrap();
        for sql in super::MIGRATION.up {
            conn.execute(sql, []).unwrap();
        }
        let state = |id: &str| -> (String, String) {
            conn.query_row("SELECT deliverables, updated_at FROM tasks WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
        };
        let (filled, touched) = state("cas-a-improvements");
        assert_eq!(filled, target);
        assert_ne!(touched, "then");
        assert_eq!(state("cas-b-improvements"), ("{}".to_string(), "then".to_string()), "closed rows stay");
        assert_eq!(state("cas-c-improvements"), ("{}".to_string(), "then".to_string()), "no source target, nothing to inherit");
        assert!(state("cas-d-improvements").0.contains("project:other"), "an own target is never replaced");
        let detected: i64 = conn.query_row(super::MIGRATION.detect.unwrap(), [], |row| row.get(0)).unwrap();
        assert_eq!(detected, 1);
    }
}
