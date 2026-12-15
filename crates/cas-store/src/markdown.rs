//! Legacy Markdown storage backend
//!
//! Supports the original file-based storage format with YAML frontmatter.

use chrono::{DateTime, Utc};
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::StoreError;
use crate::{Result, RuleStore, Store};
use cas_types::{Entry, EntryType, Rule, RuleStatus, Scope};

/// Markdown-based entry store (legacy format)
pub struct MarkdownStore {
    cas_dir: PathBuf,
    entries_dir: PathBuf,
    archive_dir: PathBuf,
}

impl MarkdownStore {
    /// Open a markdown store
    pub fn open(cas_dir: &Path) -> Result<Self> {
        Ok(Self {
            cas_dir: cas_dir.to_path_buf(),
            entries_dir: cas_dir.join("entries"),
            archive_dir: cas_dir.join("archive"),
        })
    }

    fn read_entry(&self, path: &Path) -> Result<Entry> {
        let content = fs::read_to_string(path)?;
        Self::parse_entry(&content)
    }

    fn parse_entry(content: &str) -> Result<Entry> {
        // Split frontmatter and content
        let parts: Vec<&str> = content.splitn(3, "---").collect();
        if parts.len() < 3 {
            return Err(StoreError::Parse("Invalid markdown format".to_string()));
        }

        let frontmatter = parts[1].trim();
        let body = parts[2].trim();

        // Parse YAML frontmatter
        #[derive(serde::Deserialize)]
        struct Frontmatter {
            id: String,
            #[serde(rename = "type", default)]
            entry_type: Option<String>,
            #[serde(default)]
            tags: Vec<String>,
            created: DateTime<Utc>,
            #[serde(default)]
            helpful_count: i32,
            #[serde(default)]
            harmful_count: i32,
            #[serde(default)]
            last_accessed: Option<DateTime<Utc>>,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            source_ids: Vec<String>,
            #[serde(default)]
            valid_from: Option<DateTime<Utc>>,
            #[serde(default)]
            valid_until: Option<DateTime<Utc>>,
        }

        let fm: Frontmatter = serde_yaml::from_str(frontmatter)?;

        Ok(Entry {
            origin_project: None,
            id: fm.id,
            scope: Scope::default(),
            entry_type: fm
                .entry_type
                .and_then(|t| t.parse().ok())
                .unwrap_or(EntryType::Learning),
            observation_type: None,
            tags: fm.tags,
            created: fm.created,
            content: body.to_string(),
            raw_content: None,
            compressed: false,
            memory_tier: Default::default(),
            title: fm.title,
            helpful_count: fm.helpful_count,
            harmful_count: fm.harmful_count,
            last_accessed: fm.last_accessed,
            archived: false,
            session_id: None,
            source_tool: None,
            source_ids: fm.source_ids,
            pending_extraction: false,
            pending_embedding: true, // Default true for entries from markdown store
            stability: 0.5,
            access_count: 0,
            importance: 0.5,
            valid_from: fm.valid_from,
            valid_until: fm.valid_until,
            review_after: None,
            last_reviewed: None,
            domain: None,
            belief_type: Default::default(),
            confidence: 1.0,
            branch: None,
            team_id: None,
            share: None,
        })
    }

    fn write_entry(&self, entry: &Entry, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;

        let frontmatter = format!(
            "---\n\
             id: {}\n\
             type: {}\n\
             tags: [{}]\n\
             created: {}\n\
             helpful_count: {}\n\
             harmful_count: {}\n\
             source_ids: {}\n\
             {}{}{}{}\
             ---\n\n\
             {}",
            entry.id,
            entry.entry_type,
            entry.tags.join(", "),
            entry.created.to_rfc3339(),
            entry.helpful_count,
            entry.harmful_count,
            serde_json::to_string(&entry.source_ids).unwrap_or_else(|_| "[]".to_string()),
            entry
                .last_accessed
                .map(|t| format!("last_accessed: {}\n", t.to_rfc3339()))
                .unwrap_or_default(),
            entry
                .title
                .as_ref()
                .map(|t| format!("title: {t}\n"))
                .unwrap_or_default(),
            entry.valid_from.map(|t| format!("valid_from: {}\n", t.to_rfc3339())).unwrap_or_default(),
            entry.valid_until.map(|t| format!("valid_until: {}\n", t.to_rfc3339())).unwrap_or_default(),
            entry.content
        );

        let path = dir.join(format!("{}.md", entry.id));
        fs::write(path, frontmatter)?;
        Ok(())
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<Entry>> {
        if !dir.exists() {
            return Ok(Vec::new());
        }

        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().map(|e| e == "md").unwrap_or(false) {
                if let Ok(e) = self.read_entry(&path) {
                    entries.push(e);
                }
            }
        }

        // Newest first, equal times by id descending: directory order is
        // arbitrary, and `recent` truncates this list.
        entries.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.id.cmp(&a.id)));
        Ok(entries)
    }
}

impl Store for MarkdownStore {
    fn init(&self) -> Result<()> {
        fs::create_dir_all(&self.entries_dir)?;
        fs::create_dir_all(&self.archive_dir)?;
        Ok(())
    }

    fn generate_id(&self) -> Result<String> {
        Ok(Entry::generate_id())
    }

    fn add(&self, entry: &Entry) -> Result<()> {
        self.write_entry(entry, &self.entries_dir)
    }

    fn get(&self, id: &str) -> Result<Entry> {
        let path = self.entries_dir.join(format!("{id}.md"));
        if !path.exists() {
            return Err(StoreError::EntryNotFound(id.to_string()));
        }
        let mut entry = self.read_entry(&path)?;
        entry.archived = false;
        Ok(entry)
    }

    fn get_archived(&self, id: &str) -> Result<Entry> {
        let path = self.archive_dir.join(format!("{id}.md"));
        if !path.exists() {
            return Err(StoreError::EntryNotFound(id.to_string()));
        }
        let mut entry = self.read_entry(&path)?;
        entry.archived = true;
        Ok(entry)
    }

    fn update(&self, entry: &Entry) -> Result<()> {
        let dir = if entry.archived {
            &self.archive_dir
        } else {
            &self.entries_dir
        };
        let path = dir.join(format!("{}.md", entry.id));
        if !path.exists() {
            return Err(StoreError::EntryNotFound(entry.id.clone()));
        }
        self.write_entry(entry, dir)
    }

    fn delete(&self, id: &str) -> Result<()> {
        let path = self.entries_dir.join(format!("{id}.md"));
        if path.exists() {
            fs::remove_file(path)?;
            return Ok(());
        }

        let archive_path = self.archive_dir.join(format!("{id}.md"));
        if archive_path.exists() {
            fs::remove_file(archive_path)?;
            return Ok(());
        }

        Err(StoreError::EntryNotFound(id.to_string()))
    }

    fn list(&self) -> Result<Vec<Entry>> {
        self.list_dir(&self.entries_dir)
    }

    fn recent_ranked(&self, n: usize) -> Result<Vec<(DateTime<Utc>, Entry)>> {
        let mut entries = self.list()?;
        entries.truncate(n);
        Ok(entries.into_iter().map(|entry| (entry.created, entry)).collect())
    }

    fn archive(&self, id: &str) -> Result<()> {
        let src = self.entries_dir.join(format!("{id}.md"));
        if !src.exists() {
            return Err(StoreError::EntryNotFound(id.to_string()));
        }

        fs::create_dir_all(&self.archive_dir)?;
        let dst = self.archive_dir.join(format!("{id}.md"));
        fs::rename(src, dst)?;
        Ok(())
    }

    fn unarchive(&self, id: &str) -> Result<()> {
        let src = self.archive_dir.join(format!("{id}.md"));
        if !src.exists() {
            return Err(StoreError::EntryNotFound(id.to_string()));
        }

        let dst = self.entries_dir.join(format!("{id}.md"));
        fs::rename(src, dst)?;
        Ok(())
    }

    fn list_archived(&self) -> Result<Vec<Entry>> {
        let mut entries = self.list_dir(&self.archive_dir)?;
        for entry in &mut entries {
            entry.archived = true;
        }
        Ok(entries)
    }

    fn list_by_branch(&self, branch: &str) -> Result<Vec<Entry>> {
        let entries = self.list()?;
        Ok(entries
            .into_iter()
            .filter(|e| e.branch.as_deref() == Some(branch))
            .collect())
    }

    fn list_pending(&self, _limit: usize) -> Result<Vec<Entry>> {
        // Markdown store doesn't support pending extraction tracking
        Ok(vec![])
    }

    fn mark_extracted(&self, _id: &str) -> Result<()> {
        // No-op for markdown store
        Ok(())
    }

    fn list_pinned(&self) -> Result<Vec<Entry>> {
        // Markdown store doesn't support memory tier filtering
        // Return empty list for compatibility
        Ok(vec![])
    }

    fn list_helpful(&self, limit: usize) -> Result<Vec<Entry>> {
        // Filter entries by positive feedback score
        let mut entries: Vec<Entry> = self
            .list()?
            .into_iter()
            .filter(|e| e.feedback_score() > 0)
            .collect();

        // Sort by score descending, then by created descending
        entries.sort_by(|a, b| {
            b.feedback_score()
                .cmp(&a.feedback_score())
                .then_with(|| b.created.cmp(&a.created))
        });

        entries.truncate(limit);
        Ok(entries)
    }

    fn list_by_session(&self, session_id: &str) -> Result<Vec<Entry>> {
        // Filter list() by session_id - markdown store doesn't have indexed queries
        Ok(self
            .list()?
            .into_iter()
            .filter(|e| e.session_id.as_deref() == Some(session_id))
            .collect())
    }

    fn list_unreviewed_learnings(&self, limit: usize) -> Result<Vec<Entry>> {
        // Filter list() for unreviewed learnings
        Ok(self
            .list()?
            .into_iter()
            .filter(|e| e.entry_type == cas_types::EntryType::Learning && e.last_reviewed.is_none())
            .take(limit)
            .collect())
    }

    fn mark_reviewed(&self, id: &str) -> Result<()> {
        let mut entry = self.get(id)?;
        entry.last_reviewed = Some(chrono::Utc::now());
        self.update(&entry)
    }

    fn list_pending_index(&self, limit: usize) -> Result<Vec<Entry>> {
        // MarkdownStore doesn't track updated_at/indexed_at, return all entries
        Ok(self.list()?.into_iter().take(limit).collect())
    }

    fn mark_indexed(&self, _id: &str) -> Result<()> {
        // MarkdownStore doesn't persist indexed_at
        Ok(())
    }

    fn mark_indexed_batch(&self, _ids: &[&str]) -> Result<()> {
        // MarkdownStore doesn't persist indexed_at
        Ok(())
    }

    fn mark_index_pending_batch(&self, _ids: &[&str]) -> Result<()> {
        // MarkdownStore doesn't persist indexed_at
        Ok(())
    }

    fn cas_dir(&self) -> &Path {
        &self.cas_dir
    }

    fn close(&self) -> Result<()> {
        Ok(())
    }
}

/// Markdown-based rule store (legacy format)
pub struct MarkdownRuleStore {
    rules_dir: PathBuf,
}

impl MarkdownRuleStore {
    /// Open a markdown rule store
    pub fn open(cas_dir: &Path) -> Result<Self> {
        Ok(Self {
            rules_dir: cas_dir.join("rules"),
        })
    }

    fn read_rule(&self, path: &Path) -> Result<Rule> {
        let content = fs::read_to_string(path)?;
        Self::parse_rule(&content)
    }

    fn parse_rule(content: &str) -> Result<Rule> {
        let parts: Vec<&str> = content.splitn(3, "---").collect();
        if parts.len() < 3 {
            return Err(StoreError::Parse("Invalid rule format".to_string()));
        }

        let frontmatter = parts[1].trim();
        let body = parts[2].trim();

        #[derive(serde::Deserialize)]
        struct Frontmatter {
            id: String,
            created: DateTime<Utc>,
            #[serde(default)]
            source_ids: Vec<String>,
            #[serde(default)]
            helpful_count: i32,
            #[serde(default)]
            harmful_count: i32,
            #[serde(default)]
            tags: Vec<String>,
            #[serde(default)]
            paths: String,
            #[serde(default)]
            status: Option<String>,
            #[serde(default)]
            last_accessed: Option<DateTime<Utc>>,
            #[serde(default)]
            review_after: Option<DateTime<Utc>>,
            #[serde(default)]
            category: Option<String>,
            #[serde(default)]
            priority: Option<u8>,
            #[serde(default)]
            surface_count: Option<i32>,
            #[serde(default)]
            auto_approve_tools: Option<String>,
            #[serde(default)]
            auto_approve_paths: Option<String>,
            #[serde(default)]
            stakeholder: Option<cas_types::StakeholderAttribution>,
        }

        let fm: Frontmatter = serde_yaml::from_str(frontmatter)?;

        Ok(Rule {
            origin_project: None,
            id: fm.id,
            scope: Scope::default(),
            created: fm.created,
            source_ids: fm.source_ids,
            content: body.to_string(),
            status: fm
                .status
                .and_then(|s| s.parse().ok())
                .unwrap_or(RuleStatus::Draft),
            helpful_count: fm.helpful_count,
            harmful_count: fm.harmful_count,
            tags: fm.tags,
            paths: fm.paths,
            last_accessed: fm.last_accessed,
            review_after: fm.review_after,
            category: fm.category.and_then(|s| s.parse().ok()).unwrap_or_default(),
            priority: fm.priority.unwrap_or(2),
            surface_count: fm.surface_count.unwrap_or(0),
            auto_approve_tools: fm.auto_approve_tools,
            auto_approve_paths: fm.auto_approve_paths,
            team_id: None,
            share: None,
            operator_authority: None,
            stakeholder: fm.stakeholder,
        })
    }

    fn write_rule(&self, rule: &Rule) -> Result<()> {
        fs::create_dir_all(&self.rules_dir)?;

        let frontmatter = format!(
            "---\n\
             id: {}\n\
             created: {}\n\
             source_ids: [{}]\n\
             status: {}\n\
             category: {}\n\
             priority: {}\n\
             helpful_count: {}\n\
             harmful_count: {}\n\
             surface_count: {}\n\
             tags: [{}]\n\
             paths: \"{}\"\n\
             {}{}{}{}{}\
             ---\n\n\
             {}",
            rule.id,
            rule.created.to_rfc3339(),
            rule.source_ids.join(", "),
            rule.status,
            rule.category,
            rule.priority,
            rule.helpful_count,
            rule.harmful_count,
            rule.surface_count,
            rule.tags.join(", "),
            rule.paths,
            rule.last_accessed
                .map(|t| format!("last_accessed: {}\n", t.to_rfc3339()))
                .unwrap_or_default(),
            rule.review_after
                .map(|t| format!("review_after: {}\n", t.to_rfc3339()))
                .unwrap_or_default(),
            rule.auto_approve_tools
                .as_ref()
                .map(|t| format!("auto_approve_tools: \"{t}\"\n"))
                .unwrap_or_default(),
            rule.auto_approve_paths
                .as_ref()
                .map(|p| format!("auto_approve_paths: \"{p}\"\n"))
                .unwrap_or_default(),
            rule.stakeholder.as_ref().map(|attribution| serde_json::to_string(attribution)
                .map(|json| format!("stakeholder: {json}\n"))).transpose()
                .map_err(|e| StoreError::Parse(e.to_string()))?.unwrap_or_default(),
            rule.content
        );

        let path = self.rules_dir.join(format!("{}.md", rule.id));
        fs::write(path, frontmatter)?;
        Ok(())
    }
}

impl RuleStore for MarkdownRuleStore {
    fn init(&self) -> Result<()> {
        fs::create_dir_all(&self.rules_dir)?;
        Ok(())
    }

    fn generate_id(&self) -> Result<String> {
        let mut max = 0;
        if self.rules_dir.exists() {
            for entry in fs::read_dir(&self.rules_dir)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(num_str) = name
                    .strip_prefix("rule-")
                    .and_then(|s| s.strip_suffix(".md"))
                {
                    if let Ok(num) = num_str.parse::<i32>() {
                        max = max.max(num);
                    }
                }
            }
        }
        Ok(format!("rule-{:03}", max + 1))
    }

    fn add(&self, rule: &Rule) -> Result<()> {
        self.write_rule(rule)
    }

    fn get(&self, id: &str) -> Result<Rule> {
        let path = self.rules_dir.join(format!("{id}.md"));
        if !path.exists() {
            return Err(StoreError::RuleNotFound(id.to_string()));
        }
        self.read_rule(&path)
    }

    fn update(&self, rule: &Rule) -> Result<()> {
        let path = self.rules_dir.join(format!("{}.md", rule.id));
        if !path.exists() {
            return Err(StoreError::RuleNotFound(rule.id.clone()));
        }
        let mut updated = rule.clone();
        if updated.stakeholder.is_none() {
            updated.stakeholder = self.get(&rule.id)?.stakeholder;
        }
        self.write_rule(&updated)
    }

    fn update_clearing_stakeholder(
        &self,
        rule: &Rule,
        _changed_by: Option<&str>,
        _change_note: Option<&str>,
    ) -> Result<()> {
        self.get(&rule.id)?;
        let mut cleared = rule.clone();
        cleared.stakeholder = None;
        self.write_rule(&cleared)
    }

    fn delete(&self, id: &str) -> Result<()> {
        let path = self.rules_dir.join(format!("{id}.md"));
        if !path.exists() {
            return Err(StoreError::RuleNotFound(id.to_string()));
        }
        fs::remove_file(path)?;
        Ok(())
    }

    fn list(&self) -> Result<Vec<Rule>> {
        if !self.rules_dir.exists() {
            return Ok(Vec::new());
        }

        let mut rules = Vec::new();
        for entry in fs::read_dir(&self.rules_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().map(|e| e == "md").unwrap_or(false) {
                if let Ok(r) = self.read_rule(&path) {
                    rules.push(r);
                }
            }
        }

        rules.sort_by(|a, b| b.created.cmp(&a.created));
        Ok(rules)
    }

    fn list_proven(&self) -> Result<Vec<Rule>> {
        let rules = self.list()?;
        Ok(rules
            .into_iter()
            .filter(|r| r.status == RuleStatus::Proven)
            .collect())
    }

    fn list_critical(&self) -> Result<Vec<Rule>> {
        let rules = self.list()?;
        Ok(rules
            .into_iter()
            .filter(|r| {
                r.priority == 0 && (r.status == RuleStatus::Proven || r.status == RuleStatus::Draft)
            })
            .collect())
    }

    fn close(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn memory_validity_survives_markdown_round_trip() {
        let temp = TempDir::new().unwrap();
        let store = MarkdownStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let mut entry = Entry::new("policy".into(), "Old policy".into());
        entry.valid_from = Some(Utc::now() - chrono::Duration::days(1));
        entry.valid_until = Some(Utc::now());
        store.add(&entry).unwrap();
        let saved = store.get(&entry.id).unwrap();
        assert_eq!(saved.valid_from, entry.valid_from);
        assert_eq!(saved.valid_until, entry.valid_until);
    }

    #[test]
    fn recent_breaks_equal_times_by_descending_id_before_truncating() {
        let temp = TempDir::new().unwrap();
        let store = MarkdownStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let created = Utc::now();
        // Written out of id order, so directory order cannot pass for id order.
        for id in ["mem-b", "mem-d", "mem-a", "mem-e", "mem-c"] {
            let mut entry = Entry::new(id.into(), format!("{id} body"));
            entry.created = created;
            store.add(&entry).unwrap();
        }
        let ranked = store.recent_ranked(3).unwrap();
        let ids: Vec<_> = ranked.iter().map(|(_, entry)| entry.id.as_str()).collect();
        assert_eq!(ids, ["mem-e", "mem-d", "mem-c"]);
        assert!(ranked.iter().all(|(at, entry)| *at == created && entry.created == created));
    }

    #[test]
    fn stakeholder_attribution_survives_rule_store_reads_and_updates() {
        let temp = TempDir::new().unwrap();
        let sqlite_dir = temp.path().join("sqlite");
        fs::create_dir(&sqlite_dir).unwrap();
        let stores: Vec<Box<dyn RuleStore>> = vec![
            Box::new(crate::SqliteRuleStore::open(&sqlite_dir).unwrap()),
            Box::new(MarkdownRuleStore::open(&temp.path().join("markdown")).unwrap()),
        ];
        for store in stores {
            store.init().unwrap();
            let mut rule = Rule::new("rule-evidence".into(), "Prompt changes via PR".into());
            store.add(&rule).unwrap();
            assert!(store.get(&rule.id).unwrap().stakeholder.is_none());
            rule.stakeholder = Some(cas_types::StakeholderAttribution {
                approval: None,
                name: "Ben".into(), quote: "  Review PROMPT changes via PR.\nKeep shipping.  ".into(), scope: "Prompt changes only".into(),
            });
            store.update(&rule).unwrap();
            assert_eq!(store.get(&rule.id).unwrap().stakeholder, rule.stakeholder);
            assert_eq!(store.list().unwrap()[0].stakeholder, rule.stakeholder);
            let mut absent = rule.clone();
            absent.stakeholder = None;
            store.update(&absent).unwrap();
            assert_eq!(store.get(&rule.id).unwrap().stakeholder, rule.stakeholder);
            store.update_clearing_stakeholder(&absent, None, Some("explicit clear")).unwrap();
            assert!(store.get(&rule.id).unwrap().stakeholder.is_none());
        }
    }

    #[test]
    fn rule_surface_count_round_trips_through_markdown_store() {
        let temp = TempDir::new().unwrap();
        let store = MarkdownRuleStore::open(temp.path()).unwrap();
        store.init().unwrap();

        let rule = Rule::new("rule-surface".to_string(), "Surface me".to_string());
        store.add(&rule).unwrap();
        store.increment_surface_count(&rule.id).unwrap();

        assert_eq!(store.get(&rule.id).unwrap().surface_count, 1);
    }
}
