use rusqlite::{OptionalExtension, params};

use crate::cloud::sync_queue::SyncQueue;
use crate::error::CasError;

impl SyncQueue {
    /// List all sync metadata entries in stable key order.
    pub fn list_metadata(&self) -> Result<Vec<(String, String)>, CasError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT key, value FROM sync_metadata ORDER BY key")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Get sync metadata value.
    pub fn get_metadata(&self, key: &str) -> Result<Option<String>, CasError> {
        let conn = self.conn.lock().unwrap();
        let value: Option<String> = conn
            .query_row(
                "SELECT value FROM sync_metadata WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value)
    }

    /// Set sync metadata value.
    pub fn set_metadata(&self, key: &str, value: &str) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO sync_metadata (key, value) VALUES (?1, ?2)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
            params![key, value],
        )?;
        Ok(())
    }

    /// Save the position a finished pull reached. A pull that `started_from` a
    /// saved position replaces it only while it is still there: `--full` and
    /// purge clear it to ask for everything again, and a pull already running
    /// must not put it back (cas-0b93).
    pub fn save_pull_position(
        &self,
        key: &str,
        started_from: Option<&str>,
        pulled_at: &str,
    ) -> Result<(), CasError> {
        if started_from.is_none() {
            return self.set_metadata(key, pulled_at);
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sync_metadata SET value = ?2 WHERE key = ?1",
            params![key, pulled_at],
        )?;
        Ok(())
    }

    /// The newest pull watermark of this store: the personal pull or the
    /// team pull for `project_id`, whichever is later.
    pub fn newest_pull_at(
        &self,
        team_id: Option<&str>,
        project_id: Option<&str>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        let mut keys = vec!["last_pull_at".to_string()];
        if let (Some(team_id), Some(project_id)) = (team_id, project_id) {
            keys.push(format!("last_team_pull_at_{team_id}_{project_id}"));
        }
        keys.iter()
            .filter_map(|key| self.get_metadata(key).ok().flatten())
            .filter_map(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
            .map(|at| at.with_timezone(&chrono::Utc))
            .max()
    }

    /// Delete sync metadata value.
    pub fn delete_metadata(&self, key: &str) -> Result<(), CasError> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM sync_metadata WHERE key = ?1", params![key])?;
        Ok(())
    }

    /// Delete all metadata keys sharing a prefix and return the number removed.
    ///
    /// Prefix deletion is used when a destructive content cleanup invalidates
    /// every team-pull watermark. `substr` keeps the prefix literal (unlike a
    /// `LIKE` expression, where `_` and `%` are wildcards).
    pub fn delete_metadata_with_prefix(&self, prefix: &str) -> Result<usize, CasError> {
        let conn = self.conn.lock().unwrap();
        let deleted = conn.execute(
            "DELETE FROM sync_metadata WHERE substr(key, 1, length(?1)) = ?1",
            params![prefix],
        )?;
        Ok(deleted)
    }
}
