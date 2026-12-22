//! Claude Code syncing
//!
//! Syncs proven rules and enabled skills to Claude Code directories for integration.
//!
//! # Two-Tier Architecture
//!
//! Cassy uses a two-tier storage architecture:
//! - **Global rules** (`~/.config/cas/`) sync to a user-wide Claude Code rules directory
//! - **Project rules** (`./.cas/`) sync to project's `.claude/rules/cas/`
//!
//! # Sync Targets
//!
//! - **Rules**: `.claude/rules/cas/` - Proven rules become Claude Code rules
//! - **Skills**: `.claude/skills/cas-<name>/` - Enabled skills become Agent Skills
//!
//! # Usage
//!
//! ```rust,ignore
//! use cas::sync::Syncer;
//!
//! // Project-level syncing
//! let syncer = Syncer::with_defaults(project_root);
//! let report = syncer.sync_all(&rules)?;
//! ```
//!
//! # Sync Behavior
//!
//! - Rules must be "proven" (status = proven and helpful_count >= min_helpful)
//! - Stale files are automatically removed when rules become unproven
//! - Skills are synced when enabled, removed when disabled

// #![allow(dead_code)] // Check unused // API for sync functionality

pub mod rule_projection;
pub mod skill_suggest;
pub mod skills;

pub use skills::{SkillSyncer, create_planning_skill, generate_planning_skill};

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CasError;
use crate::types::{Rule, RuleStatus};

fn write_rule_if_changed(path: &Path, content: &str) -> Result<(), CasError> {
    if !fs::read(path).is_ok_and(|existing| existing == content.as_bytes()) {
        fs::write(path, content)?;
    }
    Ok(())
}

/// Syncs rules to Claude Code
pub struct Syncer {
    /// Target directory for project rules
    target_dir: PathBuf,
    /// Minimum helpful count for a rule to be synced
    min_helpful: i32,
    project_root: Option<PathBuf>,
}

/// Report of sync operation
#[derive(Debug, Default)]
pub struct SyncReport {
    /// Number of rules synced
    pub synced: usize,
    /// Number of stale files removed
    pub removed: usize,
    /// Rules that were synced
    pub synced_ids: Vec<String>,
    /// Files that were removed
    pub removed_ids: Vec<String>,
    pub pending_deletions: Vec<(String, rule_projection::RuleFileDeletion)>,
}

impl Syncer {
    /// Create a new syncer
    pub fn new(target_dir: PathBuf, min_helpful: i32) -> Self {
        Self {
            target_dir,
            min_helpful,
            project_root: None,
        }
    }

    /// Create a syncer with default settings
    pub fn with_defaults(project_root: &Path) -> Self {
        Self {
            target_dir: project_root.join(".claude/rules/cas"),
            min_helpful: 1,
            project_root: Some(project_root.to_path_buf()),
        }
    }

    pub fn with_project_root(mut self, root: &Path) -> Self {
        self.project_root = Some(root.to_path_buf());
        self
    }

    /// Check if a rule should be synced to Claude Code
    pub fn is_proven(&self, rule: &Rule) -> bool {
        rule.status == RuleStatus::Proven && rule.helpful_count >= self.min_helpful
    }

    /// Whether a rule is written to Claude Code: a proven rule, or any live
    /// operator hard rule, which does not wait for promotion (cas-5372).
    pub fn should_sync(&self, rule: &Rule) -> bool {
        self.is_proven(rule) || rule.is_active_operator_hard_rule()
    }

    /// Sync a single rule to target directory
    ///
    /// Returns true if the rule was synced.
    pub fn sync_rule(&self, rule: &Rule) -> Result<bool, CasError> {
        if self.pending_deletion(rule)?.is_some() {
            return Ok(false);
        }
        self.sync_rule_file(rule)
    }

    pub fn pending_deletion(
        &self,
        rule: &Rule,
    ) -> Result<Option<rule_projection::RuleFileDeletion>, CasError> {
        match self
            .project_root
            .as_deref()
            .filter(|_| self.should_sync(rule))
        {
            Some(root) => Ok(rule_projection::pending_deletion(
                root,
                &self.rule_path(rule),
                &rule.id,
            )?),
            None => Ok(None),
        }
    }

    fn rule_path(&self, rule: &Rule) -> PathBuf {
        self.target_dir.join(format!("{}.md", rule.id))
    }

    pub fn keep_rule_projection(
        &self,
        rule: &Rule,
        decision: &serde_json::Value,
    ) -> Result<(), CasError> {
        if let Some(root) = &self.project_root {
            rule_projection::record_keep(root, &rule.id, decision)?;
        }
        self.sync_rule_file(rule)?;
        Ok(())
    }

    fn sync_rule_file(&self, rule: &Rule) -> Result<bool, CasError> {
        let filepath = self.rule_path(rule);
        if !self.should_sync(rule) {
            // If rule exists but is no longer proven, remove it
            if filepath.exists() {
                fs::remove_file(&filepath)?;
            }
            return Ok(false);
        }

        fs::create_dir_all(&self.target_dir)?;

        let content = Self::render_rule(rule);

        write_rule_if_changed(&filepath, &content)?;
        Ok(true)
    }

    /// Canonical project projection, also used to recognize legitimate sync drift.
    pub fn render_rule(rule: &Rule) -> String {
        if rule.paths.is_empty() {
            format!("---\nid: {}\n---\n\n{}", rule.id, rule.surfaced_content())
        } else {
            format!(
                "---\nid: {}\npaths: \"{}\"\n---\n\n{}",
                rule.id,
                rule.paths,
                rule.surfaced_content()
            )
        }
    }

    /// Sync all proven rules and remove stale files
    pub fn sync_all(&self, rules: &[Rule]) -> Result<SyncReport, CasError> {
        self.sync_all_excluding(rules, &HashSet::new())
    }

    pub fn sync_all_excluding(&self, rules: &[Rule], excluded: &HashSet<String>) -> Result<SyncReport, CasError> {
        let mut report = SyncReport::default();

        // Collect IDs of proven rules
        let mut proven_ids: HashSet<_> = rules
            .iter()
            .filter(|r| self.should_sync(r))
            .map(|r| r.id.clone())
            .collect();

        proven_ids.extend(excluded.iter().cloned());
        // Sync proven rules
        for rule in rules {
            if excluded.contains(&rule.id) {
                continue;
            }
            if let Some(deletion) = self.pending_deletion(rule)? {
                report.pending_deletions.push((rule.id.clone(), deletion));
            } else if self.sync_rule_file(rule)? {
                report.synced += 1;
                report.synced_ids.push(rule.id.clone());
            }
        }

        // Remove stale files
        if self.target_dir.exists() {
            for entry in fs::read_dir(&self.target_dir)? {
                let entry = entry?;
                let path = entry.path();

                if path.extension().map(|e| e == "md").unwrap_or(false) {
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();

                    if !proven_ids.contains(stem) {
                        fs::remove_file(&path)?;
                        report.removed += 1;
                        report.removed_ids.push(stem.to_string());
                    }
                }
            }
        }

        Ok(report)
    }

    /// Remove a specific rule file
    pub fn remove_rule(&self, rule_id: &str) -> Result<(), CasError> {
        let filepath = self.target_dir.join(format!("{rule_id}.md"));
        if filepath.exists() {
            fs::remove_file(filepath)?;
        }
        Ok(())
    }

    /// Get the target directory path
    pub fn target_dir(&self) -> &Path {
        &self.target_dir
    }

    /// List all synced rule files
    pub fn list_synced(&self) -> Result<Vec<String>, CasError> {
        let mut ids = Vec::new();

        if self.target_dir.exists() {
            for entry in fs::read_dir(&self.target_dir)? {
                let entry = entry?;
                let path = entry.path();

                if path.extension().map(|e| e == "md").unwrap_or(false) {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        ids.push(stem.to_string());
                    }
                }
            }
        }

        ids.sort();
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use crate::sync::*;
    use tempfile::TempDir;

    #[test]
    fn test_is_proven() {
        let temp = TempDir::new().unwrap();
        let syncer = Syncer::new(temp.path().to_path_buf(), 2);

        let mut rule = Rule::new("rule-001".to_string(), "Test rule".to_string());

        // Not proven yet (helpful_count = 0)
        assert!(!syncer.is_proven(&rule));

        // Still not proven (helpful_count = 1)
        rule.helpful_count = 1;
        assert!(!syncer.is_proven(&rule));

        // Now proven (helpful_count = 2)
        rule.helpful_count = 2;
        rule.status = RuleStatus::Proven;
        assert!(syncer.is_proven(&rule));

        // Retired rules are never proven
        rule.status = RuleStatus::Retired;
        assert!(!syncer.is_proven(&rule));

        // Stale rules are no longer injected after a harmful/corrected outcome
        rule.status = RuleStatus::Stale;
        assert!(!syncer.is_proven(&rule));
    }

    #[test]
    fn test_sync_rule() {
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("claude/rules/cas");
        let syncer = Syncer::new(target.clone(), 1);

        let mut rule = Rule::new("rule-001".to_string(), "Test rule content".to_string());
        rule.helpful_count = 1;
        rule.status = RuleStatus::Proven;

        // Sync the rule
        assert!(syncer.sync_rule(&rule).unwrap());

        // Check file was created
        let filepath = target.join("rule-001.md");
        assert!(filepath.exists());

        let content = fs::read_to_string(&filepath).unwrap();
        assert!(content.contains("id: rule-001"));
        assert!(content.contains("Test rule content"));
    }

    #[test]
    fn test_sync_all() {
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("claude/rules/cas");
        let syncer = Syncer::new(target.clone(), 1);

        let mut rule1 = Rule::new("rule-001".to_string(), "Rule 1".to_string());
        rule1.helpful_count = 2;
        rule1.status = RuleStatus::Proven;

        let mut rule2 = Rule::new("rule-002".to_string(), "Rule 2".to_string());
        rule2.helpful_count = 0; // Not proven

        let rules = vec![rule1, rule2];
        let report = syncer.sync_all(&rules).unwrap();

        assert_eq!(report.synced, 1);
        assert!(target.join("rule-001.md").exists());
        assert!(!target.join("rule-002.md").exists());
    }
}
