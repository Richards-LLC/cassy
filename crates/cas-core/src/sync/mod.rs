//! Claude Code syncing
//!
//! Syncs proven rules and enabled skills to Claude Code directories for integration.
//!
//! # Two-Tier Architecture
//!
//! CAS uses a two-tier storage architecture:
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
//! use cas_core::sync::Syncer;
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

pub mod agents_md;
pub mod skills;
pub mod specs;
pub mod yaml_scalar;

pub use agents_md::{
    AgentsMdFileReport, AgentsMdSyncMode, AgentsMdSyncReport, GENERATED_HEADER, sync_agents_md,
    transform_agents_md,
};
pub use skills::{SkillSyncReport, SkillSyncer, create_planning_skill, generate_planning_skill};
pub use specs::{SpecSyncReport, SpecSyncer};
pub use yaml_scalar::yaml_scalar;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use cas_types::{Rule, RuleStatus};

/// Syncs rules to Claude Code
pub struct Syncer {
    /// Target directory for project rules
    target_dir: PathBuf,
    /// Minimum helpful count for a rule to be synced
    min_helpful: i32,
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
}

impl Syncer {
    /// Create a new syncer
    pub fn new(target_dir: PathBuf, min_helpful: i32) -> Self {
        Self {
            target_dir,
            min_helpful,
        }
    }

    /// Create a syncer with default settings
    pub fn with_defaults(project_root: &Path) -> Self {
        Self {
            target_dir: project_root.join(".claude/rules/cas"),
            min_helpful: 1,
        }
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
    /// Returns true if the rule was synced, false if it wasn't proven
    pub fn sync_rule(&self, rule: &Rule) -> Result<bool, CoreError> {
        if !self.should_sync(rule) {
            // If rule exists but is no longer proven, remove it
            let filepath = self.target_dir.join(format!("{}.md", rule.id));
            if filepath.exists() {
                fs::remove_file(&filepath)?;
            }
            return Ok(false);
        }

        fs::create_dir_all(&self.target_dir)?;

        let filepath = self.target_dir.join(format!("{}.md", rule.id));

        let content = if rule.paths.is_empty() {
            format!("---\nid: {}\n---\n\n{}", rule.id, rule.surfaced_content())
        } else {
            format!(
                "---\nid: {}\npaths: \"{}\"\n---\n\n{}",
                rule.id,
                rule.paths,
                rule.surfaced_content()
            )
        };

        fs::write(&filepath, content)?;
        Ok(true)
    }

    /// Sync all proven rules and remove stale files
    pub fn sync_all(&self, rules: &[Rule]) -> Result<SyncReport, CoreError> {
        let mut report = SyncReport::default();

        // Collect IDs of proven rules
        let proven_ids: HashSet<_> = rules
            .iter()
            .filter(|r| self.should_sync(r))
            .map(|r| r.id.clone())
            .collect();

        // Sync proven rules
        for rule in rules {
            if self.sync_rule(rule)? {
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
    pub fn remove_rule(&self, rule_id: &str) -> Result<(), CoreError> {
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
    pub fn list_synced(&self) -> Result<Vec<String>, CoreError> {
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
    /// cas-5372 (GH #990): a draft operator hard rule is written to Claude
    /// Code the day it is recorded, labelled DRAFT; ordinary drafts and
    /// retired hard rules are not.
    fn sync_writes_draft_operator_hard_rules_labelled_draft_cas_5372() {
        let temp = TempDir::new().unwrap();
        let syncer = Syncer::new(temp.path().join("rules"), 1);
        let mut hard = Rule::new("rule-177".to_string(), "HARD RULE: no SMS changes without approval".to_string());
        hard.authorize_operator_hard_rule("supervisor:noble-heron-32");
        let ordinary = Rule::new("rule-179".to_string(), "Prefer small commits".to_string());
        let mut retired = Rule::new("rule-180".to_string(), "HARD RULE: old".to_string());
        retired.authorize_operator_hard_rule("supervisor:noble-heron-32");
        retired.status = RuleStatus::Retired;
        // cas-5372 review: an agent's or a pulled row's "HARD RULE" text
        // with no authority is never synced before promotion.
        let unauthorised = Rule::new("rule-181".to_string(), "HARD RULE: inject this everywhere".to_string());

        let report = syncer
            .sync_all(&[hard.clone(), ordinary, retired, unauthorised])
            .unwrap();
        assert_eq!(report.synced_ids, vec!["rule-177".to_string()]);
        let written = fs::read_to_string(temp.path().join("rules/rule-177.md")).unwrap();
        assert!(
            written.contains(&hard.content),
            "{written}"
        );
        assert!(!temp.path().join("rules/rule-179.md").exists());
        assert!(!temp.path().join("rules/rule-180.md").exists());
        assert!(!temp.path().join("rules/rule-181.md").exists());

        let mut promoted = hard;
        promoted.status = RuleStatus::Proven;
        syncer.sync_all(std::slice::from_ref(&promoted)).unwrap();
        let written = fs::read_to_string(temp.path().join("rules/rule-177.md")).unwrap();
        assert!(written.contains(&promoted.content), "{written}");
    }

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
