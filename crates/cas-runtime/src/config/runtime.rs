use serde::{Deserialize, Serialize};

/// Worktree configuration for automatic git worktree management
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreesConfig {
    /// Whether automatic worktree creation is enabled on task start
    #[serde(default)]
    pub enabled: bool,

    /// Base directory for worktrees (relative to repo root's parent)
    /// Supports {project} placeholder for project name
    #[serde(default = "default_worktree_base_path")]
    pub base_path: String,

    /// Prefix for branch names (e.g., "cas/")
    #[serde(default = "default_worktree_branch_prefix")]
    pub branch_prefix: String,

    /// Auto-merge branch on task close (if no conflicts)
    #[serde(default)]
    pub auto_merge: bool,

    /// Auto-cleanup worktree directory on task close
    #[serde(default = "default_true")]
    pub cleanup_on_close: bool,

    /// Promote entries with positive feedback to global scope on merge
    #[serde(default = "default_true")]
    pub promote_entries_on_merge: bool,

    /// Require worktree merge before epic close (triggers worktree-merger jail)
    /// When true (default), closing an epic with an active worktree requires
    /// spawning the worktree-merger agent first. Set to false to allow closing
    /// epics without merging their worktrees.
    #[serde(default = "default_true")]
    pub require_merge_on_epic_close: bool,

    /// Hours a worktree can sit without heartbeat activity before the daemon
    /// reaper considers it abandoned and eligible for cleanup.
    #[serde(default = "default_abandon_ttl_hours")]
    pub abandon_ttl_hours: u32,

    /// Debounce interval for the opportunistic cross-repo global sweep,
    /// in seconds. The sweep is skipped if the last successful run is newer
    /// than this many seconds.
    #[serde(default = "default_global_sweep_debounce_secs")]
    pub global_sweep_debounce_secs: u64,

    /// Whether the opportunistic sweep reclaims `<repo>/.claude/worktrees/agent-*`
    /// directories in addition to `<repo>/.cas/worktrees/*`. Default: true.
    /// Set to false if Claude Code's worktree semantics change and you need
    /// to opt out without rolling Cassy back.
    #[serde(default = "default_true")]
    pub sweep_claude_agent_dirs: bool,
}

/// Default worktree base path template.
pub const DEFAULT_WORKTREE_BASE_PATH: &str = "{project}/.cas/worktrees";

fn default_worktree_base_path() -> String {
    DEFAULT_WORKTREE_BASE_PATH.to_string()
}

fn default_worktree_branch_prefix() -> String {
    "cas/".to_string()
}

fn default_abandon_ttl_hours() -> u32 {
    24
}

fn default_global_sweep_debounce_secs() -> u64 {
    3600
}

impl Default for WorktreesConfig {
    fn default() -> Self {
        Self {
            enabled: false, // Disabled by default for safety
            base_path: default_worktree_base_path(),
            branch_prefix: default_worktree_branch_prefix(),
            auto_merge: false,
            cleanup_on_close: true,
            promote_entries_on_merge: true,
            require_merge_on_epic_close: true, // Require merge by default
            abandon_ttl_hours: default_abandon_ttl_hours(),
            global_sweep_debounce_secs: default_global_sweep_debounce_secs(),
            sweep_claude_agent_dirs: true,
        }
    }
}

/// Resolve a worktree `base_path` template with `{project}` placeholder
/// substitution. Relative paths resolve against `project_dir`'s parent.
pub fn resolve_worktree_base_path(
    base_path: &str,
    project_dir: &std::path::Path,
) -> std::path::PathBuf {
    let project_name = project_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project");

    let resolved = base_path.replace("{project}", project_name);
    let path = std::path::PathBuf::from(&resolved);

    if path.is_absolute() {
        path
    } else {
        project_dir
            .parent()
            .map(|p| p.join(&path))
            .unwrap_or_else(|| project_dir.join(&path))
    }
}

/// Authoritative worktree root for a `.cas` directory (B6).
///
/// Honors a configured `[worktrees] base_path` override; when `base_path` is
/// left at [`DEFAULT_WORKTREE_BASE_PATH`], preserves `<cas_root>/worktrees` so
/// isolated test tempdirs whose leaf is not named `.cas` keep resolving under
/// `cas_root`.
pub fn worktree_root_for_cas_root(cas_root: &std::path::Path) -> std::path::PathBuf {
    let worktrees = crate::config::Config::load(cas_root)
        .unwrap_or_default()
        .worktrees();
    if worktrees.base_path == DEFAULT_WORKTREE_BASE_PATH {
        cas_root.join("worktrees")
    } else {
        let repo_root = cas_root.parent().unwrap_or(cas_root);
        worktrees.resolve_base_path(repo_root)
    }
}

/// Authoritative worktree root for an explicit repository root, loading
/// `[worktrees] base_path` from `cas_root` (B6).
pub fn worktree_root_for_repo(
    cas_root: &std::path::Path,
    repo_root: &std::path::Path,
) -> std::path::PathBuf {
    let worktrees = crate::config::Config::load(cas_root)
        .unwrap_or_default()
        .worktrees();
    if worktrees.base_path == DEFAULT_WORKTREE_BASE_PATH {
        repo_root.join(".cas").join("worktrees")
    } else {
        worktrees.resolve_base_path(repo_root)
    }
}

impl WorktreesConfig {
    /// Resolve base_path with {project} placeholder substitution.
    ///
    /// The {project} placeholder is replaced with the project directory name.
    /// Relative paths are resolved relative to the project's parent directory.
    pub fn resolve_base_path(&self, project_dir: &std::path::Path) -> std::path::PathBuf {
        resolve_worktree_base_path(&self.base_path, project_dir)
    }
}

/// Verification configuration for task quality gates
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationConfig {
    /// Whether verification is enabled on task close
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Report task verification findings without gating delivery.
    #[serde(default = "default_true")]
    pub advisory_only: bool,

    /// Keep an approval when the source only catches up to its merge target.
    #[serde(default = "default_true")]
    pub carry_target_catch_up: bool,

    /// Model to use for verification (light lane by default)
    #[serde(default = "default_verification_model")]
    pub model: String,

    /// Allow force bypass of verification (--force flag)
    #[serde(default)]
    pub force_bypass_allowed: bool,

    /// Maximum time for verification (seconds)
    #[serde(default = "default_verification_timeout")]
    pub timeout_secs: u64,

    /// The pre-merge verifier checks only acceptance criteria, correctness
    /// and safety; quality review moves to the release batch as advice.
    /// `false` restores the full review prompt.
    #[serde(default = "default_true")]
    pub criteria_only: bool,

    /// Pattern detection configuration
    #[serde(default)]
    pub patterns: VerificationPatterns,
}

/// Patterns to detect during verification
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationPatterns {
    /// Detect TODO/FIXME comments
    #[serde(default = "default_true")]
    pub todo_comments: bool,

    /// Detect temporal shortcuts ("for now", "temporarily", etc.)
    #[serde(default = "default_true")]
    pub temporal_shortcuts: bool,

    /// Detect stub implementations
    #[serde(default = "default_true")]
    pub stub_implementations: bool,

    /// Detect empty catch/error blocks
    #[serde(default = "default_true")]
    pub empty_error_handlers: bool,

    /// Custom patterns to detect (regex)
    #[serde(default)]
    pub custom: Vec<String>,
}

fn default_verification_model() -> String {
    crate::light_lane::default_model()
}

fn default_verification_timeout() -> u64 {
    120 // 2 minutes
}

impl Default for VerificationPatterns {
    fn default() -> Self {
        Self {
            todo_comments: true,
            temporal_shortcuts: true,
            stub_implementations: true,
            empty_error_handlers: true,
            custom: vec![],
        }
    }
}

impl Default for VerificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            advisory_only: true,
            carry_target_catch_up: true,
            model: default_verification_model(),
            force_bypass_allowed: false,
            timeout_secs: default_verification_timeout(),
            criteria_only: true,
            patterns: VerificationPatterns::default(),
        }
    }
}

/// Agent configuration for multi-agent coordination
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    /// Human-readable name for this agent
    #[serde(default = "default_agent_name")]
    pub name: String,

    /// Capabilities this agent advertises
    #[serde(default)]
    pub capabilities: Vec<String>,
}

fn default_agent_name() -> String {
    std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "Claude".to_string())
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            name: default_agent_name(),
            capabilities: vec!["coding".to_string()],
        }
    }
}

/// Coordination mode for multi-agent setup
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CoordinationMode {
    /// Local SQLite-based coordination (single machine)
    Local,
    /// Cloud PostgreSQL-based coordination (distributed)
    Cloud,
}

impl Default for CoordinationMode {
    fn default() -> Self {
        match std::env::var("CAS_COORDINATION_MODE").as_deref() {
            Ok("cloud") => Self::Cloud,
            _ => Self::Local,
        }
    }
}

/// Coordination configuration for multi-agent mode
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoordinationConfig {
    /// Coordination mode: local (SQLite) or cloud (PostgreSQL)
    #[serde(default)]
    pub mode: CoordinationMode,

    /// Cloud coordination URL (only used when mode is Cloud)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_url: Option<String>,
}

impl Default for CoordinationConfig {
    fn default() -> Self {
        Self {
            mode: CoordinationMode::default(),
            cloud_url: std::env::var("CAS_CLOUD_URL").ok(),
        }
    }
}

/// Lease configuration for task claiming
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseConfig {
    /// Default lease duration in minutes
    #[serde(default = "default_lease_duration")]
    pub default_duration_mins: u32,

    /// Maximum lease duration in minutes
    #[serde(default = "default_max_lease_duration")]
    pub max_duration_mins: u32,

    /// Heartbeat interval in seconds
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval_secs: u32,

    /// Grace period after expiry before reclaiming (seconds)
    #[serde(default = "default_expiry_grace")]
    pub expiry_grace_secs: u32,
}

fn default_lease_duration() -> u32 {
    std::env::var("CAS_LEASE_DURATION")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or((cas_types::DEFAULT_LEASE_DURATION_SECS / 60) as u32)
}

fn default_max_lease_duration() -> u32 {
    240 // 4 hours
}

impl LeaseConfig {
    /// Authoritative maximum task lease duration in seconds (at least 60s).
    pub fn max_duration_secs(&self) -> i64 {
        i64::from(self.max_duration_mins.max(1)) * 60
    }

    /// Authoritative default task lease duration in seconds, capped by [`Self::max_duration_secs`].
    pub fn default_duration_secs(&self) -> i64 {
        (i64::from(self.default_duration_mins.max(1)) * 60).min(self.max_duration_secs())
    }

    /// Clamp a requested lease duration in seconds to `1..=max_duration_secs`.
    pub fn clamp_duration_secs(&self, duration_secs: i64) -> i64 {
        duration_secs.clamp(1, self.max_duration_secs())
    }

    /// Lease renewal window in seconds applied on agent heartbeats.
    pub fn renewal_duration_secs(&self) -> i64 {
        self.default_duration_secs()
    }
}

fn default_heartbeat_interval() -> u32 {
    300 // 5 minutes
}

fn default_expiry_grace() -> u32 {
    120 // 2 minutes
}

impl Default for LeaseConfig {
    fn default() -> Self {
        Self {
            default_duration_mins: default_lease_duration(),
            max_duration_mins: default_max_lease_duration(),
            heartbeat_interval_secs: default_heartbeat_interval(),
            expiry_grace_secs: default_expiry_grace(),
        }
    }
}

fn default_true() -> bool {
    true
}
