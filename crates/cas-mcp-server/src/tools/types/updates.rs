use rmcp::schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EntryUpdateRequest {
    /// Expiry timestamp, including when correcting an older stakeholder constraint.
    #[serde(default)]
    pub valid_until: Option<String>,
    /// Entry ID to update
    #[schemars(description = "ID of the entry to update")]
    pub id: String,

    /// New title (optional)
    #[schemars(description = "New title for the entry")]
    #[serde(default)]
    pub title: Option<String>,

    /// New content (optional)
    #[schemars(description = "New content for the entry")]
    #[serde(default)]
    pub content: Option<String>,

    /// New tags (optional)
    #[schemars(description = "Comma-separated tags (replaces existing)")]
    #[serde(default)]
    pub tags: Option<String>,

    /// New importance (optional)
    #[schemars(description = "New importance score (0.0-1.0)")]
    #[serde(default)]
    pub importance: Option<f32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RuleUpdateRequest {
    #[serde(default)]
    pub approval_notification_id: Option<i64>,
    /// Name of the stakeholder whose instruction this rule represents.
    #[serde(default)]
    pub stakeholder: Option<String>,
    /// Stakeholder's words, preserved verbatim (required with attribution).
    #[serde(default)]
    pub stakeholder_quote: Option<String>,
    /// Scope of that instruction, separate from the interpreted rule.
    #[serde(default)]
    pub stakeholder_scope: Option<String>,
    /// Review deadline (RFC3339); required for attributed hard rules.
    #[serde(default)]
    pub review_after: Option<String>,
    /// Rule ID
    #[schemars(description = "ID of the rule to update")]
    pub id: String,

    /// New content (optional)
    #[schemars(description = "New content for the rule")]
    #[serde(default)]
    pub content: Option<String>,

    /// New paths (optional)
    #[schemars(description = "New glob pattern for file matching")]
    #[serde(default)]
    pub paths: Option<String>,

    /// New tags (optional)
    #[schemars(description = "Comma-separated tags (replaces existing)")]
    #[serde(default)]
    pub tags: Option<String>,

    /// Evidence source IDs; replaces existing IDs when supplied.
    #[serde(default)]
    pub source_ids: Option<String>,

    /// Auto-approve tools
    #[schemars(
        description = "Tools to auto-approve (comma-separated, e.g., 'Read,Glob,Grep'). Only safe tools allowed."
    )]
    #[serde(default)]
    pub auto_approve_tools: Option<String>,

    /// Auto-approve paths
    #[schemars(description = "Path patterns for auto-approval (comma-separated globs)")]
    #[serde(default)]
    pub auto_approve_paths: Option<String>,

    /// Actor recorded in rule history.
    #[serde(default)]
    pub changed_by: Option<String>,

    /// Reason recorded in rule history.
    #[serde(default)]
    pub change_note: Option<String>,
}

// ============================================================================
// Skill Update Request
// ============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SkillUpdateRequest {
    /// Skill ID
    #[schemars(description = "ID of the skill to update")]
    pub id: String,

    /// New name (optional)
    #[schemars(description = "New name for the skill")]
    #[serde(default)]
    pub name: Option<String>,

    /// New description (optional) - full body content
    #[schemars(description = "Full skill instructions/content (goes in SKILL.md body)")]
    #[serde(default)]
    pub description: Option<String>,

    /// New invocation (optional)
    #[schemars(description = "New invocation command")]
    #[serde(default)]
    pub invocation: Option<String>,

    /// New tags (optional)
    #[schemars(description = "Comma-separated tags (replaces existing)")]
    #[serde(default)]
    pub tags: Option<String>,

    /// Preconditions (comma-separated; replaces existing)
    #[schemars(description = "Preconditions required before using the skill")]
    #[serde(default)]
    pub preconditions: Option<String>,

    /// Postconditions (comma-separated; replaces existing)
    #[schemars(description = "Expected postconditions after using the skill")]
    #[serde(default)]
    pub postconditions: Option<String>,

    /// Validation script (empty string clears the gate)
    #[schemars(description = "Local availability-check script run before persistence")]
    #[serde(default)]
    pub validation_script: Option<String>,

    /// New summary (optional) - short trigger description for frontmatter
    #[schemars(
        description = "Short trigger description (1-2 lines) for SKILL.md frontmatter. Describes WHEN to use the skill."
    )]
    #[serde(default)]
    pub summary: Option<String>,

    /// Disable model invocation (Claude Code 2.1.3+)
    #[schemars(description = "Prevent skill from invoking the model (for command-only skills)")]
    #[serde(default)]
    pub disable_model_invocation: Option<bool>,

    /// Actor recorded in skill history.
    #[serde(default)]
    pub changed_by: Option<String>,

    /// Reason recorded in skill history.
    #[serde(default)]
    pub change_note: Option<String>,
}
