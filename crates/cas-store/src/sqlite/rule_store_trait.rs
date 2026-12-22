use crate::error::StoreError;
use crate::sqlite::{ENTRIES_RULES_SCHEMA, SqliteRuleStore};
use crate::tracing::{DevTracer, TraceTimer};
use crate::version_store::{
    RULE_VERSIONS_SCHEMA_STATEMENTS, RuleVersion, default_changed_by, parse_datetime,
};
use crate::{Result, RuleStore};
use cas_types::{Rule, RuleStatus, Scope};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

impl SqliteRuleStore {
    /// Read one rule on an already-locked connection or open transaction.
    pub fn get_on(conn: &Connection, id: &str) -> Result<Rule> {
        let rule = conn
            .query_row(
                "SELECT id, created, source_ids, helpful_count, harmful_count,
                 tags, paths, content, status, last_accessed, review_after,
                 category, priority, surface_count, scope, auto_approve_tools, auto_approve_paths, team_id, share, operator_authority, origin_project, stakeholder
                 FROM rules WHERE id = ?",
                params![id],
                |row| {
                    Ok(Rule {
                        id: row.get(0)?,
                        scope: Self::parse_scope(row.get(14)?),
                        created: Self::parse_datetime(&row.get::<_, String>(1)?)
                            .unwrap_or_else(Utc::now),
                        source_ids: Self::parse_source_ids(row.get(2)?),
                        helpful_count: row.get(3)?,
                        harmful_count: row.get(4)?,
                        tags: Self::parse_tags(row.get(5)?),
                        paths: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                        content: row.get(7)?,
                        status: row
                            .get::<_, String>(8)?
                            .parse()
                            .unwrap_or(RuleStatus::Draft),
                        last_accessed: row
                            .get::<_, Option<String>>(9)?
                            .and_then(|s| Self::parse_datetime(&s)),
                        review_after: row
                            .get::<_, Option<String>>(10)?
                            .and_then(|s| Self::parse_datetime(&s)),
                        category: row
                            .get::<_, Option<String>>(11)?
                            .and_then(|s| s.parse().ok())
                            .unwrap_or_default(),
                        priority: row.get::<_, Option<u8>>(12)?.unwrap_or(2),
                        surface_count: row.get::<_, Option<i32>>(13)?.unwrap_or(0),
                        auto_approve_tools: row.get(15)?,
                        auto_approve_paths: row.get(16)?,
                        team_id: row.get(17)?,
                        share: row
                            .get::<_, Option<String>>(18)?
                            .as_deref()
                            .and_then(|s| s.parse().ok()),
                        origin_project: row.get(20)?,
                        stakeholder: Self::parse_stakeholder(row.get(21)?)?,
                    operator_authority: row
                            .get::<_, Option<String>>(19)?
                            .as_deref()
                            .and_then(cas_types::OperatorRuleAuthority::from_stored),
                    })
                },
            )
            .optional()?
            .ok_or_else(|| StoreError::RuleNotFound(id.to_string()))?;
        Ok(rule)
    }

    fn insert_version(
        tx: &Connection,
        rule_id: &str,
        snapshot_json: &str,
        content: &str,
        status: RuleStatus,
        changed_by: &Option<String>,
        changed_at: &str,
        change_note: &str,
        operation: &str,
    ) -> Result<()> {
        let next_version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM rule_versions WHERE rule_id = ?1",
            params![rule_id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO rule_versions
             (rule_id, version, snapshot_json, content, status, changed_by, changed_at, change_note, operation)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                rule_id,
                next_version,
                snapshot_json,
                content,
                status.to_string(),
                changed_by,
                changed_at,
                change_note,
                operation,
            ],
        )?;
        Ok(())
    }

    fn preserve_live_version(
        tx: &Connection, current: &Rule, changed_by: &Option<String>, changed_at: &str,
    ) -> Result<()> {
        let latest: Option<(String, String)> = tx
            .query_row(
                "SELECT content, status FROM rule_versions WHERE rule_id = ?1 ORDER BY version DESC LIMIT 1",
                params![current.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if latest.as_ref().is_none_or(|(content, status)| {
            content != &current.content || status != &current.status.to_string()
        }) {
            let snapshot_json = serde_json::to_string(&current).map_err(|error| {
                StoreError::Parse(format!("failed to serialize rule history: {error}"))
            })?;
            Self::insert_version(
                tx,
                &current.id,
                &snapshot_json,
                &current.content,
                current.status,
                changed_by,
                changed_at,
                "pre-upgrade live state",
                "baseline",
            )?;
        }
        Ok(())
    }

    fn update_recorded(
        &self,
        rule: &Rule,
        changed_by: Option<&str>,
        change_note: Option<&str>,
        operation: &str,
        clear_stakeholder: bool,
    ) -> Result<()> {
        let timer = TraceTimer::new();
        let changed_by = changed_by
            .map(ToOwned::to_owned)
            .or_else(default_changed_by);
        let change_note = change_note.unwrap_or("update");
        let changed_at = Utc::now().to_rfc3339();

        // cas-1502: allocating the next history version reads before it writes.
        // In a DEFERRED transaction that read takes a snapshot that must later
        // be upgraded to a writer, and SQLite answers
        // an upgrade over a foreign commit with SQLITE_BUSY without consulting
        // the busy handler: rule update/promote/delete failed "database is
        // locked" in milliseconds. BEGIN IMMEDIATE takes the write lock first,
        // with bounded retry (as cas-d5c8 did for task writes). The mutation and
        // its resulting snapshot must stay inside that same transaction.
        let result = (|| -> Result<()> {
            let tx = crate::shared_db::begin_immediate_pooled(&self.conn)?;
            // Legacy updates recorded their pre-state, leaving the current live
            // state absent from history. Preserve it before the first new write
            // without rewriting any existing versions.
            let current = Self::get_on(&tx, &rule.id)?;
            Self::preserve_live_version(&tx, &current, &changed_by, &changed_at)?;
            let rows = tx.execute(
                "UPDATE rules SET source_ids = ?1, helpful_count = ?2, harmful_count = ?3,
                 tags = ?4, paths = ?5, content = ?6, status = ?7, last_accessed = ?8,
                 review_after = ?9, category = ?10, priority = ?11,
                 surface_count = ?12, scope = ?13, auto_approve_tools = ?14, auto_approve_paths = ?15, team_id = ?16, share = ?17, operator_authority = ?19,
                 origin_project = COALESCE(?20, origin_project),
                 stakeholder = CASE WHEN ?22 THEN NULL ELSE COALESCE(?21, stakeholder) END
                 WHERE id = ?18",
                params![
                    Self::source_ids_to_string(&rule.source_ids),
                    rule.helpful_count,
                    rule.harmful_count,
                    Self::tags_to_string(&rule.tags),
                    rule.paths,
                    rule.content,
                    rule.status.to_string(),
                    rule.last_accessed.map(|t| t.to_rfc3339()),
                    rule.review_after.map(|t| t.to_rfc3339()),
                    rule.category.to_string(),
                    rule.priority,
                    rule.surface_count,
                    rule.scope.to_string(),
                    rule.auto_approve_tools.as_ref(),
                    rule.auto_approve_paths.as_ref(),
                    rule.team_id.as_ref(),
                    rule.share.as_ref().map(|s| s.to_string()),
                    rule.id,
                    rule.operator_authority.as_ref().map(|a| a.to_stored()),
                    rule.origin_project.as_ref(),
                    Self::stakeholder_json(rule)?,
                    clear_stakeholder,
                ],
            )?;
            if rows == 0 {
                return Err(StoreError::RuleNotFound(rule.id.clone()).into());
            }
            // cas-c487: a version describes the state produced by this mutation.
            // Read it back so immutable and COALESCE-preserved fields also match
            // the persisted row rather than the caller's proposed Rule.
            let persisted = Self::get_on(&tx, &rule.id)?;
            let snapshot_json = serde_json::to_string(&persisted).map_err(|error| {
                StoreError::Parse(format!("failed to serialize rule history: {error}"))
            })?;
            Self::insert_version(
                &tx,
                &rule.id,
                &snapshot_json,
                &persisted.content,
                persisted.status,
                &changed_by,
                &changed_at,
                change_note,
                operation,
            )?;
            crate::shared_db::before_commit(&self.commit_step, &tx, &rule.id)?;
            tx.commit()?;
            Ok(())
        })();

        if let Some(tracer) = DevTracer::get() {
            let (success, error) = match &result {
                Ok(_) => (true, None),
                Err(error) => (false, Some(error.to_string())),
            };
            let _ = tracer.record_store_op(
                "update_rule",
                "sqlite",
                &[rule.id.as_str()],
                if success { 1 } else { 0 },
                timer.elapsed_ms(),
                success,
                error.as_deref(),
            );
        }
        result
    }

    fn delete_recorded(
        &self,
        id: &str,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let previous = self.get(id)?;
        if previous.status == RuleStatus::Retired {
            return Ok(());
        }
        let mut retired = previous;
        retired.status = RuleStatus::Retired;
        self.update_recorded(
            &retired,
            changed_by,
            Some(change_note.unwrap_or("tombstone delete")),
            "delete",
            false,
        )
    }

    pub fn list_versions(&self, id: &str) -> Result<Vec<RuleVersion>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, rule_id, version, snapshot_json, content, status,
                    changed_by, changed_at, change_note, operation
             FROM rule_versions WHERE rule_id = ?1 ORDER BY version DESC",
        )?;
        let versions = stmt
            .query_map(params![id], |row| {
                Ok(RuleVersion {
                    id: row.get(0)?,
                    rule_id: row.get(1)?,
                    version: row.get(2)?,
                    snapshot_json: row.get(3)?,
                    content: row.get(4)?,
                    status: row
                        .get::<_, String>(5)?
                        .parse()
                        .unwrap_or(RuleStatus::Draft),
                    changed_by: row.get(6)?,
                    changed_at: parse_datetime(&row.get::<_, String>(7)?),
                    change_note: row.get(8)?,
                    operation: row.get(9)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(versions)
    }

    pub fn restore_version(
        &self,
        id: &str,
        version: Option<i64>,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let snapshot_json: String = match version {
            Some(version) => conn
                .query_row(
                    "SELECT snapshot_json FROM rule_versions WHERE rule_id = ?1 AND version = ?2",
                    params![id, version],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| StoreError::Parse(format!("rule version not found: {id} v{version}")))?,
            None => conn
                .query_row(
                    "SELECT snapshot_json FROM rule_versions WHERE rule_id = ?1 ORDER BY version DESC LIMIT 1 OFFSET 1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| StoreError::Parse(format!("no prior rule history for: {id}")))?,
        };
        drop(conn);

        let restored: Rule = serde_json::from_str(&snapshot_json).map_err(|error| {
            StoreError::Parse(format!("invalid rule history for {id}: {error}"))
        })?;
        if restored.id != id {
            return Err(StoreError::Parse(format!(
                "rule history ID mismatch for: {id}"
            )));
        }
        let default_note;
        let note = match (change_note, version) {
            (Some(note), _) => Some(note),
            (None, Some(version)) => {
                default_note = format!("restore version {version}");
                Some(default_note.as_str())
            }
            (None, None) => Some("restore previous version"),
        };
        self.update_recorded(&restored, changed_by, note, "restore", false)
    }
}

impl RuleStore for SqliteRuleStore {
    fn init(&self) -> Result<()> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        conn.execute_batch(ENTRIES_RULES_SCHEMA)?;
        for statement in RULE_VERSIONS_SCHEMA_STATEMENTS {
            conn.execute(statement, [])?;
        }
        // NOTE: Column migrations are handled by `cas update --schema-only`
        // See cas-cli/src/migration/migrations.rs for migration definitions (IDs 51-56)
        Ok(())
    }

    fn generate_id(&self) -> Result<String> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        loop {
            let next = crate::shared_db::next_sequence_val(&conn, "rule")?;
            let id = format!("rule-{next:03}");
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM rules WHERE id = ?1)",
                params![&id],
                |row| row.get(0),
            )?;

            if !exists {
                return Ok(id);
            }

            let max_existing: i64 = conn.query_row(
                "SELECT COALESCE(
                    MAX(CASE
                        WHEN id GLOB 'rule-[0-9]*' THEN CAST(SUBSTR(id, 6) AS INTEGER)
                    END),
                    ?1
                 ) FROM rules",
                params![next],
                |row| row.get(0),
            )?;

            conn.execute(
                "INSERT INTO id_sequences (name, next_val) VALUES ('rule', ?1)
                 ON CONFLICT(name) DO UPDATE SET next_val =
                    CASE
                        WHEN next_val < excluded.next_val THEN excluded.next_val
                        ELSE next_val
                    END",
                params![max_existing],
            )?;
        }
    }

    fn add(&self, rule: &Rule) -> Result<()> {
        let timer = TraceTimer::new();
        let snapshot_json = serde_json::to_string(rule).map_err(|error| {
            StoreError::Parse(format!("failed to serialize rule history: {error}"))
        });
        let result = snapshot_json.and_then(|snapshot_json| {
            let changed_by = default_changed_by();
            let changed_at = Utc::now().to_rfc3339();
            // cas-1502: same write-lock-first discipline as update_recorded.
            let tx = crate::shared_db::begin_immediate_pooled(&self.conn)?;
            tx.execute(
                "INSERT INTO rules (id, created, source_ids, helpful_count, harmful_count,
                 tags, paths, content, status, last_accessed, review_after,
                 category, priority, surface_count, scope, auto_approve_tools, auto_approve_paths, team_id, share, operator_authority, origin_project, stakeholder)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
                params![
                    rule.id,
                    rule.created.to_rfc3339(),
                    Self::source_ids_to_string(&rule.source_ids),
                    rule.helpful_count,
                    rule.harmful_count,
                    Self::tags_to_string(&rule.tags),
                    rule.paths,
                    rule.content,
                    rule.status.to_string(),
                    rule.last_accessed.map(|t| t.to_rfc3339()),
                    rule.review_after.map(|t| t.to_rfc3339()),
                    rule.category.to_string(),
                    rule.priority,
                    rule.surface_count,
                    rule.scope.to_string(),
                    rule.auto_approve_tools.as_ref(),
                    rule.auto_approve_paths.as_ref(),
                    rule.team_id.as_ref(),
                    rule.share.as_ref().map(|s| s.to_string()),
                    rule.operator_authority.as_ref().map(|a| a.to_stored()),
                    rule.origin_project.as_ref().or_else(|| {
                        (rule.scope == Scope::Project).then(|| self.origin_project.as_ref()).flatten()
                    }),
                    Self::stakeholder_json(rule)?,
                ],
            )?;
            Self::insert_version(
                &tx,
                &rule.id,
                &snapshot_json,
                &rule.content,
                rule.status,
                &changed_by,
                &changed_at,
                "create",
                "create",
            )?;
            crate::shared_db::before_commit(&self.commit_step, &tx, &rule.id)?;
            tx.commit()?;
            Ok(())
        });

        // Record trace
        if let Some(tracer) = DevTracer::get() {
            let (success, error) = match &result {
                Ok(_) => (true, None),
                Err(e) => (false, Some(e.to_string())),
            };
            let _ = tracer.record_store_op(
                "add_rule",
                "sqlite",
                &[rule.id.as_str()],
                if success { 1 } else { 0 },
                timer.elapsed_ms(),
                success,
                error.as_deref(),
            );
        }

        result?;
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Rule> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        Self::get_on(&conn, id)
    }

    fn update(&self, rule: &Rule) -> Result<()> {
        self.update_recorded(rule, None, None, "update", false)
    }

    fn update_with_metadata(
        &self,
        rule: &Rule,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        self.update_recorded(rule, changed_by, change_note, "update", false)
    }

    fn update_clearing_stakeholder(
        &self,
        rule: &Rule,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        let mut cleared = rule.clone();
        cleared.stakeholder = None;
        self.update_recorded(&cleared, changed_by, change_note, "update", true)
    }

    fn retire_expired_drafts(
        &self, cutoff: chrono::DateTime<Utc>, change_note: &str,
    ) -> Result<Vec<Rule>> {
        // The eligibility read, status write and version append share one write
        // lock, so a promotion committed first is never overwritten by expiry.
        let tx = crate::shared_db::begin_immediate_pooled(&self.conn)?;
        let mut statement = tx.prepare_cached(
            "SELECT id FROM rules WHERE status = 'draft' AND julianday(created) <= julianday(?1)",
        )?;
        let ids = statement.query_map([cutoff.to_rfc3339()], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        let changed_at = Utc::now().to_rfc3339();
        let changed_by = Some("maintenance".to_string());
        let mut retired = Vec::new();
        for id in ids {
            let mut rule = Self::get_on(&tx, &id)?;
            Self::preserve_live_version(&tx, &rule, &changed_by, &changed_at)?;
            tx.execute("UPDATE rules SET status = 'retired' WHERE id = ?1", [&id])?;
            rule.status = RuleStatus::Retired;
            let snapshot = serde_json::to_string(&rule)
                .map_err(|error| StoreError::Parse(error.to_string()))?;
            Self::insert_version(&tx, &id, &snapshot, &rule.content, rule.status,
                &changed_by, &changed_at, change_note, "retire")?;
            crate::shared_db::before_commit(&self.commit_step, &tx, &id)?;
            retired.push(rule);
        }
        tx.commit()?;
        Ok(retired)
    }

    fn with_commit_step(
        &self,
        db: &std::path::Path,
        step: crate::CommitStep,
    ) -> Option<Box<dyn RuleStore>> {
        crate::shared_db::is_open_on(&self.conn, db).then(|| {
            Box::new(Self {
                conn: std::sync::Arc::clone(&self.conn),
                origin_project: self.origin_project.clone(),
                commit_step: Some(step),
            }) as Box<dyn RuleStore>
        })
    }

    fn increment_surface_count(&self, id: &str) -> Result<()> {
        let timer = TraceTimer::new();
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let result = conn.execute(
            "UPDATE rules
             SET surface_count = CASE
                 WHEN surface_count < 2147483647 THEN surface_count + 1
                 ELSE surface_count
             END
             WHERE id = ?1",
            params![id],
        );

        if let Some(tracer) = DevTracer::get() {
            let (success, error) = match &result {
                Ok(rows) => (*rows > 0, None),
                Err(e) => (false, Some(e.to_string())),
            };
            let _ = tracer.record_store_op(
                "increment_rule_surface_count",
                "sqlite",
                &[id],
                result.as_ref().copied().unwrap_or(0),
                timer.elapsed_ms(),
                success,
                error.as_deref(),
            );
        }

        let rows = result?;
        if rows == 0 {
            return Err(StoreError::RuleNotFound(id.to_string()));
        }
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<()> {
        let timer = TraceTimer::new();
        let result = self.delete_recorded(id, None, None);

        // Record trace
        if let Some(tracer) = DevTracer::get() {
            let (success, error) = match &result {
                Ok(_) => (true, None),
                Err(e) => (false, Some(e.to_string())),
            };
            let _ = tracer.record_store_op(
                "delete_rule",
                "sqlite",
                &[id],
                if result.is_ok() { 1 } else { 0 },
                timer.elapsed_ms(),
                success,
                error.as_deref(),
            );
        }

        result
    }

    fn delete_with_metadata(
        &self,
        id: &str,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        self.delete_recorded(id, changed_by, change_note)
    }

    fn list_versions(&self, id: &str) -> Result<Vec<RuleVersion>> {
        SqliteRuleStore::list_versions(self, id)
    }

    fn restore_version(
        &self,
        id: &str,
        version: Option<i64>,
        changed_by: Option<&str>,
        change_note: Option<&str>,
    ) -> Result<()> {
        SqliteRuleStore::restore_version(self, id, version, changed_by, change_note)
    }

    fn list(&self) -> Result<Vec<Rule>> {
        let conn = crate::shared_db::lock_connection(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, created, source_ids, helpful_count, harmful_count,
             tags, paths, content, status, last_accessed, review_after,
             category, priority, surface_count, scope, auto_approve_tools, auto_approve_paths, team_id, share, operator_authority, origin_project, stakeholder
             FROM rules ORDER BY priority ASC, created DESC",
        )?;

        let rules = stmt
            .query_map([], |row| {
                Ok(Rule {
                    id: row.get(0)?,
                    scope: Self::parse_scope(row.get(14)?),
                    created: Self::parse_datetime(&row.get::<_, String>(1)?)
                        .unwrap_or_else(Utc::now),
                    source_ids: Self::parse_source_ids(row.get(2)?),
                    helpful_count: row.get(3)?,
                    harmful_count: row.get(4)?,
                    tags: Self::parse_tags(row.get(5)?),
                    paths: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    content: row.get(7)?,
                    status: row
                        .get::<_, String>(8)?
                        .parse()
                        .unwrap_or(RuleStatus::Draft),
                    last_accessed: row
                        .get::<_, Option<String>>(9)?
                        .and_then(|s| Self::parse_datetime(&s)),
                    review_after: row
                        .get::<_, Option<String>>(10)?
                        .and_then(|s| Self::parse_datetime(&s)),
                    category: row
                        .get::<_, Option<String>>(11)?
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_default(),
                    priority: row.get::<_, Option<u8>>(12)?.unwrap_or(2),
                    surface_count: row.get::<_, Option<i32>>(13)?.unwrap_or(0),
                    auto_approve_tools: row.get(15)?,
                    auto_approve_paths: row.get(16)?,
                    team_id: row.get(17)?,
                    share: row
                        .get::<_, Option<String>>(18)?
                        .as_deref()
                        .and_then(|s| s.parse().ok()),
                    origin_project: row.get(20)?,
                    stakeholder: Self::parse_stakeholder(row.get(21)?)?,
                    operator_authority: row
                        .get::<_, Option<String>>(19)?
                        .as_deref()
                        .and_then(cas_types::OperatorRuleAuthority::from_stored),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(rules)
    }

    fn list_proven(&self) -> Result<Vec<Rule>> {
        // Call the inherent method
        SqliteRuleStore::list_proven(self)
    }

    fn list_critical(&self) -> Result<Vec<Rule>> {
        // Call the inherent method
        SqliteRuleStore::list_critical(self)
    }

    fn close(&self) -> Result<()> {
        Ok(())
    }
}
