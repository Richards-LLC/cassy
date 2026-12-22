use cas_factory::AutoPromptConfig;
use cas_mux::SupervisorCli;
use serde::{Deserialize, Serialize};

use super::QaRegistryConfig;

/// Lifetime of unpromoted project rules.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct RulesConfig {
    pub draft_ttl_days: u32,
}

impl Default for RulesConfig {
    fn default() -> Self { Self { draft_ttl_days: 30 } }
}

/// Slack writes use Violet unless the operator explicitly opts out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlackTransport {
    #[default]
    Violet,
    Any,
}

/// cas-d58d: which same-repo peer supervisors a project lists and messages.
/// `team` (the default) keeps teammates' supervisors on a shared team project,
/// each labelled with its owner; `own` admits only the caller's own account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SameRepoScope {
    #[default]
    Team,
    Own,
}

impl SameRepoScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Team => "team",
            Self::Own => "own",
        }
    }
}

/// `[peers]` — same-repo peer supervisor policy (cas-d58d).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeersConfig {
    #[serde(default)]
    pub same_repo_scope: SameRepoScope,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SlackConfig {
    /// Desired project channel IDs, including channels not yet mapped in Violet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
    #[serde(default)]
    pub transport: SlackTransport,
    /// cas-e753: whether the factory daemon claims this project's Violet
    /// Slack activity from Cloud and wakes the supervisor. Unset means on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_enabled: Option<bool>,
    /// Slack user ids of the Violet bot, which channel sweeps never count as
    /// human activity. The daemon also learns the id from threads Violet
    /// started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub violet_bot_user_ids: Option<Vec<String>>,
    /// Desired Cloud policies. Until capability negotiation succeeds these
    /// produce local warnings, never a claim of shared exclusion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stakeholder_contacts: Vec<StakeholderContactPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StakeholderContactPolicy {
    pub workspace_id: String,
    pub user_id: String,
    pub minimum_interval_secs: u64,
    #[serde(default)]
    pub mode: StakeholderContactMode,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StakeholderContactMode {
    #[default]
    Refuse,
    Warn,
}

impl StakeholderContactPolicy {
    pub fn validate(&self) -> Result<(), String> {
        let slack_id = |id: &str, prefix: char| {
            id.starts_with(prefix) && id.len() > 1 && id.bytes().all(|b| b.is_ascii_alphanumeric())
        };
        if !slack_id(&self.workspace_id, 'T') || !(slack_id(&self.user_id, 'U') || slack_id(&self.user_id, 'W'))
            || self.minimum_interval_secs == 0 || self.minimum_interval_secs > i64::MAX as u64
        {
            return Err("stakeholder_contacts requires Slack workspace T…, user U…/W…, and a positive minimum_interval_secs".into());
        }
        Ok(())
    }
}

impl SlackConfig {
    pub fn validate_channels(&self) -> Result<(), String> {
        if self.channels.iter().any(|id| {
            !(id.starts_with('C') || id.starts_with('G'))
                || !(3..=31).contains(&id.len())
                || !id.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        }) {
            return Err("slack.channels requires a JSON/TOML list of C... or G... Slack channel IDs".into());
        }
        Ok(())
    }

    /// cas-e753: Violet push-wake is on unless explicitly disabled.
    pub fn wake_enabled(&self) -> bool {
        self.wake_enabled.unwrap_or(true)
    }

    pub fn violet_bot_user_ids(&self) -> Vec<String> {
        self.violet_bot_user_ids.clone().unwrap_or_default()
    }
}

/// Persistent host policy for Commander publication.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HubTransportMode {
    /// Try Tailscale Serve; every failure keeps loopback while publication retries in background.
    #[default]
    Auto,
    /// Refuse startup unless Tailscale Serve publishes successfully.
    Required,
    /// Never request Tailscale Serve.
    Loopback,
}

impl HubTransportMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Required => "required",
            Self::Loopback => "loopback",
        }
    }

    pub fn publishes(self) -> bool {
        self != Self::Loopback
    }

    pub fn require_publication(self, published: bool) -> anyhow::Result<()> {
        anyhow::ensure!(self != Self::Required || published,
            "Hub transport required: Tailscale Serve is unavailable.\nRun `tailscale status`, then `cas hub restart`.");
        Ok(())
    }
}

/// Where Commander saves a secret the operator pastes for an agent
/// (cas-1996). Lives at `[secrets]` in a project's `.cas/config.toml`, with a
/// user default in `~/.cas/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecretsConfig {
    /// Folder for saved secrets. `~` expands to the home directory and
    /// `<project>` to the project folder's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// When a saved secret is deleted unless the card chooses otherwise:
    /// `off` (default), `after_use`, or a time such as `1h` (cas-2f55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_delete: Option<String>,
}

/// The built-in `secrets.destination`.
pub const DEFAULT_SECRETS_DESTINATION: &str = "~/.cas/private/creds/<project>";

/// Hub origin configuration. Lives at `[hub]` in `.cas/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HubConfig {
    /// Host transport intent, preserved across restart, service launch and update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_mode: Option<HubTransportMode>,
    /// Legacy setting, used only when transport_mode is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_serve: Option<bool>,
    /// Public origin used when authorizing a Commander page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// Account names used by Commander launches when the service has no shell selectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_profiles: Option<HubLaunchProfiles>,
    /// Host folders Commander may browse for launchable main checkouts.
    /// An explicit empty list disables browsing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_roots: Option<Vec<String>>,
}

impl HubConfig {
    pub fn transport_mode(&self) -> HubTransportMode {
        self.transport_mode.unwrap_or_else(|| {
            if self.tailscale_serve == Some(false) {
                HubTransportMode::Loopback
            } else {
                HubTransportMode::Auto
            }
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HubLaunchProfiles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<String>,
}

/// Project-scoped GitHub issue intake configuration. Lives at `[issues]` in
/// `.cas/config.toml`.
///
/// `repo` is deliberately optional: Cassy installations do not share one
/// upstream repository, and inferring the current git origin would route Cassy
/// bugs into a downstream consumer's issue tracker.
pub const DEFAULT_CASSY_ISSUES_REPO: &str = "Richards-LLC/cassy";
/// Violet's renamed issue repository (GH #1055).
pub const DEFAULT_VIOLET_ISSUES_REPO: &str = "Richards-LLC/violet_ps";
pub const DEFAULT_CLOUD_ISSUES_REPO: &str = "Richards-LLC/petra-stella-cloud";

/// Optional overrides for the issue repositories of Cassy's component
/// projects. The compiled defaults remain authoritative when a field is
/// absent, so fresh projects can route reports without gaining generated
/// configuration keys.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IssueComponentsConfig {
    /// Repository for Cassy runtime, hooks, MCP, factory, and skills bugs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cassy: Option<String>,
    /// Repository for Violet Slack hub bugs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub violet: Option<String>,
    /// Repository for Cassy Cloud sync, hub relay, and pairing bugs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<String>,
}

/// Resolved issue destinations exposed to user-facing diagnostics and
/// directives. `project` is intentionally optional because it has no safe
/// compiled default; the three Cassy component repositories always resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRepoRegistry {
    pub project: Option<String>,
    pub cassy: String,
    /// Violet.
    pub violet: String,
    pub cloud: String,
}

/// GitHub source configuration for the code-history document index. Lives at
/// `[history]` in `.cas/config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistoryConfig {
    /// GitHub repository in `owner/repo` form. When unset, the indexer uses
    /// the checkout's GitHub `origin`; this is deliberately separate from
    /// [`IssuesConfig::repo`], which configures project issue intake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
}

/// Fixy task-assignment mapping (cas-bab2). Lives at `[fixy]`. The API key is
/// a saved secret (`FIXY_API_KEY`), never config. Unset workspace and project
/// are inferred from the project name at sync time, never written back.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FixyConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl IssueComponentsConfig {
    fn resolved_value(value: Option<&String>, default: &'static str) -> String {
        value
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(default)
            .to_string()
    }

    fn resolved_registry(&self, project: Option<&String>) -> IssueRepoRegistry {
        IssueRepoRegistry {
            project: project
                .map(String::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned),
            cassy: Self::resolved_value(self.cassy.as_ref(), DEFAULT_CASSY_ISSUES_REPO),
            violet: Self::resolved_value(self.violet.as_ref(), DEFAULT_VIOLET_ISSUES_REPO),
            cloud: Self::resolved_value(self.cloud.as_ref(), DEFAULT_CLOUD_ISSUES_REPO),
        }
    }
}

impl IssueRepoRegistry {
    /// Resolve a registry from an optional issues config. Component defaults
    /// intentionally live here rather than in serde defaults so serialization
    /// does not materialize them in a project's config.toml.
    pub fn from_config(config: Option<&IssuesConfig>) -> Self {
        let Some(config) = config else {
            return IssueComponentsConfig::default().resolved_registry(None);
        };
        config
            .components
            .as_ref()
            .cloned()
            .unwrap_or_default()
            .resolved_registry(config.repo.as_ref())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IssuesConfig {
    /// Explicit project GitHub issue repository in `owner/repo` form. CLI
    /// reads may infer origin. Cassy-system bug filing uses the effective Cassy
    /// component (including its compiled default); only a raw explicitly blank
    /// component opts into this stored legacy override. An absent component
    /// never does. Filing never infers the checkout origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,

    /// Optional per-component issue repository overrides. Omitted fields use
    /// the compiled defaults in [`IssueRepoRegistry::from_config`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<IssueComponentsConfig>,
}

impl IssuesConfig {
    /// Resolve this project's issue destinations, retaining the optional
    /// project repository semantics of the legacy `issues.repo` setting.
    pub fn resolved_registry(&self) -> IssueRepoRegistry {
        IssueRepoRegistry::from_config(Some(self))
    }
}

/// Release-routing configuration. Lives at `[release]` in `.cas/config.toml`.
///
/// The one-shot `claude -p` route used for release-note posting is gated on the
/// account that would make the call (`claude auth status --json`). Which
/// accounts are approved is operator policy, not a property of Cassy, so it is
/// configured here instead of being written into the shipped `cli-routing`
/// skill (cas-37f6). The list is empty by default and the gate fails closed:
/// an unconfigured project approves no Claude account at all.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseConfig {
    /// E-mail addresses approved for the one-shot Claude route. Compared
    /// case-insensitively against the probed `email` field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claude_account_allowlist: Vec<String>,

}

impl Default for ReleaseConfig {
    fn default() -> Self {
        Self {
            claude_account_allowlist: Vec::new(),
        }
    }
}

impl ReleaseConfig {
    /// Whether a probed account e-mail is on the configured allowlist.
    ///
    /// Fails closed: an empty allowlist approves nobody, so a project that has
    /// not opted in cannot spend a Claude account by accident.
    pub fn claude_account_allowed(&self, email: &str) -> bool {
        let probed = email.trim().to_ascii_lowercase();
        if probed.is_empty() {
            return false;
        }
        self.claude_account_allowlist
            .iter()
            .any(|allowed| allowed.trim().to_ascii_lowercase() == probed)
    }
}

/// Project-scoped configuration. Lives at `[project]` in `.cas/config.toml`.
///
/// `canonical_id` is the project's canonical slug used to scope cloud-sync
/// pushes/pulls. When set, it takes precedence over the working-directory
/// folder-name fallback baked into `resolve_canonical_id()`. Set eagerly
/// by `cas cloud team set` (auto-derived from git remote when possible)
/// or manually via `cas cloud project set <canonical-id>`. Closes the
/// onboarding gap (cas-1ced / EPIC cas-ffc4 hypothesis #3) where a clone
/// directory named differently from the canonical slug routed
/// pushes/pulls to a phantom project.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectConfig {
    /// Canonical project slug (e.g. `github.com/owner/repo`). When absent,
    /// the resolver falls back to the parent-directory folder name, then
    /// to a path-hash slug for the fs-root edge case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_id: Option<String>,

    /// Human project name for Commander (e.g. `Cassy`). When absent,
    /// Commander shows the project's folder name, never `canonical_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,

    /// Cloud-provided aliases mirrored by the project identity cache. Keeping
    /// this field in the typed config prevents a normal config save from
    /// dropping aliases written by the cloud sync path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// Sync configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfig {
    /// Whether auto-sync is enabled
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Target directory for synced rules (relative to project root)
    #[serde(default = "default_target")]
    pub target: String,

    /// Minimum helpful votes before syncing
    #[serde(default = "default_min_helpful")]
    pub min_helpful: i32,

    /// Minimum evidence events before a Draft or Stale rule can become Proven.
    /// Existing Proven rules keep their status when this setting changes.
    #[serde(default = "default_promotion_threshold")]
    pub promotion_threshold: i32,

    /// Minimum negative evidence events before a Proven rule becomes Stale.
    /// Existing Proven rules are not evaluated until new negative evidence is
    /// observed or an explicit sync reads retrieval outcomes.
    #[serde(default = "default_demotion_threshold")]
    pub demotion_threshold: i32,

    /// Evidence sources eligible to satisfy `promotion_threshold`. Supported
    /// values are `helpful` (explicit rule feedback) and `retrieval`
    /// (privacy-safe retrieval outcome aggregates).
    #[serde(default = "default_promotion_evidence")]
    pub promotion_evidence: Vec<String>,
}

/// Optional builtin skills enabled explicitly when stack detection does not
/// select them (project `.cas/config.toml`) or for user-level installs
/// (`~/.cas/config.toml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SkillsConfig {
    /// Optional builtin skill ids, such as `fallow`, `cas-playwright-debug`,
    /// `cas-frontend-engineering`, or `cas-technical-drawing`.
    #[serde(default)]
    pub optional: Vec<String>,
}

/// Skill validation sandbox policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillValidationConfig {
    /// Require bubblewrap on platforms where it is supported instead of
    /// allowing the env-scrubbed plain-shell fallback.
    #[serde(default)]
    pub require_sandbox: bool,
}

impl Default for SkillValidationConfig {
    fn default() -> Self {
        Self {
            require_sandbox: false,
        }
    }
}

/// Task configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TasksConfig {
    /// Nudge to commit changes when closing a task
    #[serde(default)]
    pub commit_nudge_on_close: bool,

    /// Block agent exit while open tasks remain (claimed tasks, epic subtasks, session-created)
    #[serde(default = "default_true")]
    pub block_exit_on_open: bool,
}

impl Default for TasksConfig {
    fn default() -> Self {
        Self {
            commit_nudge_on_close: false,
            block_exit_on_open: true,
        }
    }
}

/// User-facing QA gate configuration. Lives at `[qa]` in `.cas/config.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QaMode {
    PerTask,
    #[default]
    Batch,
}

impl std::fmt::Display for QaMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::PerTask => "per_task", Self::Batch => "batch" })
    }
}

/// Where a rendered delivery's visual check runs. `release` (default): once, in the
/// release batch walk; a delivery is held only when its own sweep fails. `delivery`:
/// at park, verify and merge, as before.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QaVisualGate {
    #[default]
    Release,
    Delivery,
}

impl std::fmt::Display for QaVisualGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::Release => "release", Self::Delivery => "delivery" })
    }
}

/// Opt-in project-owned read-only probe. Environment values never enter receipts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PostReleaseConfig {
    pub command: String,
    pub window_mins: u32,
    pub interval_mins: u32,
    pub timeout_secs: u32,
    pub release_branches: Vec<String>,
    pub env: Vec<String>,
}
impl Default for PostReleaseConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            window_mins: 30,
            interval_mins: 15,
            timeout_secs: 120,
            release_branches: Vec::new(),
            env: Vec::new(),
        }
    }
}

/// User-facing QA gate configuration. Lives at `[qa]` in `.cas/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaConfig {
    /// Optional project before/after capture settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<crate::config::QaCaptureConfig>,
    /// Journey registry location and staged upkeep enforcement.
    #[serde(default)]
    pub registry: QaRegistryConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_release: Option<PostReleaseConfig>,

    /// Batch mode defers evidence until one staging ledger covers the deliveries.
    #[serde(default)]
    pub mode: QaMode,
    /// Where a rendered delivery's visual check runs; see [`QaVisualGate`].
    #[serde(default)]
    pub visual_gate: QaVisualGate,
    /// Labels that opt a task into the non-empty `demo_statement` creation gate.
    #[serde(default = "default_user_facing_labels")]
    pub user_facing_labels: Vec<String>,

    /// Optional project-relative, read-only telemetry sweep command used by
    /// the `cas-qa-craft` skill before it exercises a task's demo statement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_sweep: Option<String>,

    /// cas-0cd5: refuse the implementer's close of a user-facing delivery
    /// until its cas-qa-craft evidence bundle (or, for demo-only non-web
    /// deliveries, its evidence ledger) is valid for the delivered head.
    #[serde(default = "default_evidence_gate")]
    pub evidence_gate: bool,

    /// cas-0cd5: repo-relative globs whose change means a delivery alters
    /// terminal output. A demo-only (non-web) delivery touching one needs a
    /// cas-cli-craft terminal-qa PASS receipt as well as its evidence ledger,
    /// unless it is an interactive surface in `terminal_interaction_paths`.
    #[serde(default = "default_terminal_render_paths")]
    pub terminal_render_paths: Vec<String>,

    /// Interactive terminal surfaces exercised through the real-build ledger,
    /// rather than a command's stdout capture. Other output paths in the same
    /// delivery still require terminal-qa; CLI commands and mux pane rendering
    /// always do when output checks are enabled (terminal_render_paths is non-empty).
    #[serde(default = "default_terminal_interaction_paths")]
    pub terminal_interaction_paths: Vec<String>,

    /// cas-619f: repo-relative globs whose change makes a delivery
    /// user-facing even without a label or demo_statement.
    #[serde(default = "default_user_facing_paths")]
    pub user_facing_paths: Vec<String>,

    /// Non-rendered API/server paths; HTTP transcript and contract diff QA.
    #[serde(default)]
    pub api_paths: Vec<String>,

    /// Project-relative directory of committed built assets (`apps/web/dist`). Its tree hash
    /// binds a production browser walk to the bundle it served. Empty reads Cassy's own
    /// `hub-web/dist`, which binds a candidate only where one commits it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asset_root: String,

    /// cas-619f: minutes one independent QA round may take before it times
    /// out and the supervisor must redispatch or waive.
    #[serde(default = "default_pass_timeout_mins")]
    pub pass_timeout_mins: u32,

    /// cas-619f: rejected QA rounds before Cassy escalates to the supervisor
    /// instead of opening another round.
    #[serde(default = "default_max_rounds")]
    pub max_rounds: u32,

    /// cas-2ee2: publish the `cassy/independent-qa` commit status on each
    /// delivered head (pending while a round is open, success once it passes
    /// or is waived, failure on rejection). Require that context in the
    /// repository's branch protection so a GitHub-side merge is held to the
    /// same verdict. Needs `gh` with commit-status write access.
    #[serde(default)]
    pub github_status: bool,

    /// cas-d5c1: before an independent QA reviewer claims a round, require a
    /// GitHub read token (`GH_TOKEN`/`GITHUB_TOKEN` or an authenticated `gh`).
    #[serde(default)]
    pub preflight_gh_token: bool,

    /// cas-d5c1: environment variable names that must point at a readable
    /// file in the reviewer's environment (the path only; never read).
    #[serde(default)]
    pub preflight_env_files: Vec<String>,

    /// cas-d5c1: project-relative command that checks, and may replenish,
    /// test-account capacity before a reviewer claims a round. Exit 0 is
    /// ready; any other exit is a blocker whose first output line is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight_hook: Option<String>,

    /// cas-a6ab: remote deployments (`https://staging.example.com`) whose
    /// authenticated runs may stand in for a local build in a QA evidence
    /// bundle when local auth is impossible. The bundle must still record
    /// the reason and prove the deployment served the delivered commit.
    #[serde(default)]
    pub deployed_origins: Vec<String>,

    /// cas-d5c1: seconds the preflight hook may run.
    #[serde(default = "default_preflight_hook_timeout_secs")]
    pub preflight_hook_timeout_secs: u32,
}

pub fn default_preflight_hook_timeout_secs() -> u32 {
    120
}

pub fn default_evidence_gate() -> bool {
    true
}

pub fn default_terminal_render_paths() -> Vec<String> {
    [
        "**/cli/**",
        "**/ui/**",
        "**/tui/**",
        "**/terminal/**",
        "**/doctor.rs",
        "**/doctor/**",
        "**/cas-mux/**",
        "**/ghostty_vt/**",
        "**/ghostty_vt_sys/**",
        "**/cas-diffs/**",
        "**/cas-factory-runtime/**",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

pub fn default_terminal_interaction_paths() -> Vec<String> {
    [
        "**/ui/factory/**",
        "**/cas-factory-runtime/src/factory/**",
        "**/cas-pty/**",
        "**/cas-mux/**",
    ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect()
}

pub fn default_user_facing_paths() -> Vec<String> {
    [
        "**/*.html",
        "**/*.css",
        "**/*.scss",
        "**/*.vue",
        "**/*.svelte",
        "**/*.tsx",
        "**/*.jsx",
        "**/locales/**",
        "**/locale/**",
        "**/localizations/**",
        "**/i18n/**",
        "**/*.ftl",
        "**/*.po",
        "**/*.mjml",
        "**/*.hbs",
        "**/*.handlebars",
        "**/*.liquid",
        "**/*.mustache",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

pub fn default_pass_timeout_mins() -> u32 {
    45
}

pub fn default_max_rounds() -> u32 {
    3
}

pub fn default_user_facing_labels() -> Vec<String> {
    // cas-74284: `hub-web` is the label QA follow-ups for the Commander web
    // client carry; without it they were created with no demo_statement.
    ["ui", "hub", "hub-web", "cli-ux", "commander", "frontend"]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect()
}

impl Default for QaConfig {
    fn default() -> Self {
        Self {
            capture: None,
            post_release: None,
            mode: QaMode::default(),
            visual_gate: QaVisualGate::default(),
            registry: QaRegistryConfig::default(),
            user_facing_labels: default_user_facing_labels(),
            telemetry_sweep: None,
            evidence_gate: default_evidence_gate(),
            terminal_render_paths: default_terminal_render_paths(),
            terminal_interaction_paths: default_terminal_interaction_paths(),
            user_facing_paths: default_user_facing_paths(),
            api_paths: Vec::new(),
            asset_root: String::new(),
            pass_timeout_mins: default_pass_timeout_mins(),
            max_rounds: default_max_rounds(),
            github_status: false,
            preflight_gh_token: false,
            preflight_env_files: Vec::new(),
            preflight_hook: None,
            deployed_origins: Vec::new(),
            preflight_hook_timeout_secs: default_preflight_hook_timeout_secs(),
        }
    }
}

/// Factory configuration for multi-agent sessions (native TUI)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationConfig {
    /// Default number of worker agents (default: 0 for supervisor-only startup)
    #[serde(default = "default_orchestration_pane_count")]
    pub default_workers: u8,

    /// Auto-prompting configuration for factory events
    #[serde(default)]
    pub auto_prompt: AutoPromptConfig,
}

fn default_orchestration_pane_count() -> u8 {
    0 // Supervisor-only by default for EPIC planning
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            default_workers: default_orchestration_pane_count(),
            auto_prompt: AutoPromptConfig::default(),
        }
    }
}

/// Resource thresholds for the spawn and capped-build admission guard.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BuildGuardConfig {
    /// Fallback load / CPU ceiling when neither PSI nor measured CPU busy is available.
    pub max_load_ratio: f64,
    /// Maximum Linux CPU PSI `some avg10` or macOS measured CPU busy percentage.
    pub max_cpu_pressure_percent: f64,
    /// Maximum Linux memory PSI some avg60 stall percentage, with an avg10 fallback.
    pub max_memory_pressure_percent: f64,
    /// Minimum MemAvailable; zero disables only this memory floor.
    pub min_available_memory_gib: u32,
}

impl Default for BuildGuardConfig {
    fn default() -> Self {
        Self {
            max_load_ratio: 1.0,
            max_cpu_pressure_percent: 90.0,
            max_memory_pressure_percent: 10.0,
            min_available_memory_gib: 2,
        }
    }
}

impl BuildGuardConfig {
    /// Hand-edited TOML can bypass the setter; invalid limits use defaults.
    pub fn effective(&self) -> Self {
        let mut limits = self.clone();
        let defaults = Self::default();
        if !limits.max_load_ratio.is_finite() || limits.max_load_ratio <= 0.0 {
            limits.max_load_ratio = defaults.max_load_ratio;
        }
        for (limit, default) in [
            (
                &mut limits.max_cpu_pressure_percent,
                defaults.max_cpu_pressure_percent,
            ),
            (
                &mut limits.max_memory_pressure_percent,
                defaults.max_memory_pressure_percent,
            ),
        ] {
            if !limit.is_finite() || !(0.0..=100.0).contains(limit) {
                *limit = default;
            }
        }
        if limits.min_available_memory_gib > 65536 {
            limits.min_available_memory_gib = defaults.min_available_memory_gib;
        }
        limits
    }
}

/// Operator-approved staffing policy the factory daemon carries out itself
/// while the operator is away (cas-0098b). Disabled by default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AutostaffConfig {
    pub enabled: bool,
    /// Live plus booting workers this session keeps busy.
    pub max_workers: usize,
    /// Highest priority number staffed (0 = P0 only, 1 = P0 and P1).
    pub max_priority: u8,
    /// Only tasks whose brief cites a GitHub issue.
    pub require_github_issue: bool,
    /// Only Bug tasks; features, epics and spikes wait for the operator.
    pub bugs_only: bool,
    /// The work-target branch a task must name.
    pub target: String,
    /// Worker recipe; empty uses the session default.
    pub cli: String,
    pub model: String,
    pub effort: String,
}

impl Default for AutostaffConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_workers: 6,
            max_priority: 1,
            require_github_issue: true,
            bugs_only: true,
            target: "main".into(),
            cli: String::new(),
            model: String::new(),
            effort: String::new(),
        }
    }
}

/// Release policy for automatic task-boundary restarts. Serde, defaults and
/// registry metadata derive from this one value.
pub const DEFAULT_RESTART_WORKER_BETWEEN_TASKS: bool = false;

fn default_restart_worker_between_tasks() -> bool {
    DEFAULT_RESTART_WORKER_BETWEEN_TASKS
}

/// Factory mode configuration for supervisor task assignment
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactoryConfig {
    /// Stable Cloud reader slot override. Unset derives a supervisor slot
    /// from machine + canonical project + factory session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    /// Claude launch options shared by initial, dynamic and recycled agents.
    #[serde(default)]
    pub claude: cas_types::factory_claude::FactoryClaudeConfig,
    /// Resource denials applied to every factory worker, across harnesses.
    #[serde(flatten)]
    pub worker_policy: cas_types::factory_worker_policy::FactoryWorkerPolicy,
    /// cas-d757 (GH #1219): operator-authenticated CLIs a factory worker's
    /// shell may not run. Without credentials they start a login that pops
    /// up on the operator's screen. Matched on the executable's basename.
    #[serde(
        default = "default_worker_denied_clis",
        deserialize_with = "deserialize_worker_denied_clis",
        skip_serializing_if = "is_default_worker_denied_clis"
    )]
    pub worker_denied_clis: Vec<String>,
    /// cas-d757 (GH #1219): MCP/connector tool-name patterns a factory worker
    /// may not call. Case-insensitive; `*` matches any run of characters.
    #[serde(
        default = "default_worker_denied_mcp_tools",
        deserialize_with = "deserialize_worker_denied_mcp_tools",
        skip_serializing_if = "is_default_worker_denied_mcp_tools"
    )]
    pub worker_denied_mcp_tools: Vec<String>,
    /// Durable, per-task proof/artifact directory. Factory workers may write
    /// under this root/project-key in addition to their worktree. If unset, the hook
    /// resolves a real-disk fallback under `~/.cas/artifacts`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_root: Option<String>,

    /// Default Codex account directory for this project's workers on this machine.
    /// Explicit spawn config_dir overrides this preference; empty uses recommendation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_home: Option<String>,

    /// Opt-in home-gateway transport for Claude and Codex workers. The
    /// user-level config names the hub; only a project's `enabled` routes.
    #[serde(default, skip_serializing_if = "cas_types::factory_gateway::FactoryGatewayConfig::is_default")]
    pub gateway: cas_types::factory_gateway::FactoryGatewayConfig,

    /// cas-3f93: absolute base for regenerable worker build output. When set,
    /// each managed worker's Cargo target lives at
    /// `<scratch_root>/<project-key>/targets/<worktree>` and target baselines
    /// at `<scratch_root>/<project-key>/build-cache`, so they can sit on a
    /// dedicated scratch drive. Unset keeps `<worktree>/target` and
    /// `.cas/build-cache`. Running workers migrate on respawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_root: Option<String>,

    /// cas-fee3: the project's cheap local gate (lint plus touched tests, for
    /// example `pnpm ci:local`) that a worker's push runs before any CI run.
    /// Unset runs nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_local_gate: Option<String>,

    /// cas-d9d3c: the command that cuts or promotes a release from the
    /// release train, named in the "train ready to cut" notice; never run by
    /// Cassy. Unset names `scripts/release.sh` when the repository has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_command: Option<String>,

    /// Operator-only automatic supervisor replies in local history. Terminal
    /// questions and explicit operator messages are recorded separately. This
    /// does not enroll a cloud audience. Set false to opt out; re-enabling
    /// starts a new window without replaying replies from the disabled period.
    #[serde(default = "default_true")]
    pub commander_mirror_enabled: bool,

    /// Directories outside the worktree where this project's factory agents
    /// (supervisor and workers) may create, edit and delete files (GH #1182).
    /// Operator-only: set with `cas config set factory.write_roots`, which
    /// stores canonical absolute paths. `Config::set` refuses the key, so MCP,
    /// the config editor and imports cannot widen it, and the PreToolUse hook
    /// refuses agent writes to `.cas/config.toml`. In the user-level
    /// `~/.cas/config.toml` the list applies to every project (cas-f0ea0);
    /// the Downloads folder is always a root and needs no entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_roots: Vec<String>,

    /// Stakeholder P0/P1 reports on one epic that latch a design-review staffing pause.
    #[serde(default = "default_design_review_bug_threshold")]
    pub design_review_bug_threshold: u32,
    /// Rolling report window for the epic design-review trigger.
    #[serde(default = "default_design_review_window_hours")]
    pub design_review_window_hours: u32,
    /// cas-dcc9: hours after a release train's first child merge before the
    /// supervisor gets one "train ready to cut" notice regardless of work in flight.

    /// Seconds to collect directed supervisor messages into one submitted turn.
    #[serde(default = "default_supervisor_message_debounce_secs")]
    pub supervisor_message_debounce_secs: u64,

    /// Maximum wakes per sender and recipient in a rolling hour; further messages wait for another turn.
    #[serde(default = "default_supervisor_message_wakes_per_hour")]
    pub supervisor_message_wakes_per_hour: u64,

    /// Optional latest-call input ceiling for idle-boundary supervisor
    /// clearing (GH #2922). When set it caps the percentage budget, and it is
    /// the budget when the model window is unknown. Unset, a known window uses
    /// the percentage alone and an unknown one uses
    /// [`DEFAULT_SUPERVISOR_WAKE_INPUT_BUDGET`]. 0 disables the automatic clear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_wake_input_budget: Option<u64>,

    /// Share of the model's context window a supervisor turn may fill before
    /// the idle-boundary clear (GH #2922). Inherits `~/.cas/config.toml` when
    /// the project leaves it unset; read through the accessor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_context_budget_percent: Option<u8>,

    /// Maximum number of characters accepted in an ordinary agent message.
    #[serde(default = "default_message_max_chars")]
    pub message_max_chars: usize,

    /// Maximum number of characters accepted for blocker and merge-request
    /// escalations. These messages need room for their structured envelope.
    #[serde(default = "default_message_max_chars_escalation")]
    pub message_max_chars_escalation: usize,

    /// Maximum number of characters accepted in an appended task note.
    #[serde(default = "default_note_max_chars")]
    pub note_max_chars: usize,

    /// Warn when assigning tasks to workers with stale worktrees
    #[serde(default = "default_true")]
    pub warn_stale_assignment: bool,

    /// Block task assignment to workers with stale worktrees (if commits behind >= threshold)
    #[serde(default)]
    pub block_stale_assignment: bool,

    /// Number of commits behind the sync target before considering a worktree stale
    #[serde(default = "default_stale_threshold")]
    pub stale_threshold_commits: u32,

    /// Cap on `CARGO_BUILD_JOBS` exported into each factory worker's env.
    ///
    /// Purpose: prevent the multi-worker cargo thundering-herd that
    /// saturates the host and wedges Claude Code workers in the JS
    /// crash-screen state (cas-4513 + cas-0bf4). Each worker runs its
    /// own `target/` dir and its own rustc jobs; without this cap,
    /// peak concurrency is `workers × num_cpus` rustc threads.
    ///
    /// - `"auto"` (default): cas-pty computes
    ///   `max(2, available_parallelism() / 4)`. The "÷4" assumes up to
    ///   4 concurrent workers — the common factory-mode topology on a
    ///   16-thread dev box. Override via `CAS_FACTORY_CARGO_BUILD_JOBS`
    ///   if the supervisor's scale differs.
    /// - Any numeric string (e.g. `"4"`): exported verbatim.
    #[serde(default = "default_auto", alias = "worker_build_jobs")]
    pub cargo_build_jobs: String,

    /// When true, prefix each worker's spawn command with `nice -n 10`
    /// so cargo-driven rustc jobs run at a lower scheduling priority
    /// than the supervisor's Claude Code event loop. Workers still
    /// contend equally among themselves, but the supervisor pane
    /// stays responsive under load — which is what keeps the factory
    /// steerable when a worker storm starts.
    ///
    /// Default `true`. Flip to `false` for single-worker sessions or
    /// when benchmarking, since the priority drop does slow individual
    /// cargo builds under contention.
    #[serde(default = "default_true")]
    pub nice_cargo: bool,

    /// Maximum number of workers allowed to build concurrently on this host.
    /// Worker compile checks and targeted tests hold OS slot locks under this hard cap.
    /// `spawn_workers` additionally applies a soft resource/concurrency guard;
    /// `force=true` overrides only that spawn-time check.
    #[serde(default = "default_max_concurrent_builders")]
    pub max_concurrent_builders: usize,

    /// In project config, caps this project's live workers. The same user-level
    /// key in `~/.cas/config.toml` caps all workers on the machine (default 8).
    /// Admission reads both layers from Config; `max_workers()` is the config view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_workers: Option<usize>,

    /// Route spawned build tasks to a fresh same-account, same-repository
    /// peer when local admission is saturated. Disable to release routes.
    #[serde(default = "default_true")]
    pub auto_route_builds: bool,

    /// Host pressure and load fallback thresholds for build admission.
    #[serde(default)]
    pub build_guard: BuildGuardConfig,

    /// Daemon-run staffing policy (cas-0098b).
    #[serde(default)]
    pub autostaff: AutostaffConfig,

    /// Per-build systemd MemoryHigh in GiB. 0 reserves half of host RAM
    /// across max_concurrent_builders (bounded to 256 MiB..16 GiB per build).
    /// Non-Linux hosts or unavailable user sessions log and run unscoped.
    #[serde(default)]
    pub worker_memory_high_gib: u32,

    /// Factory tool budget. Codex gets `tool_output_token_limit`. Successful
    /// Claude Bash and MCP proxy previews allow four UTF-8 bytes per token.
    /// Read at daemon startup. Zero disables factory previews.
    #[serde(default = "default_tool_output_tokens")]
    pub tool_output_tokens: u32,

    /// Most frames per second the factory TUI draws for output from the
    /// focused pane (GH #1210). Input echo and layout changes are not capped.
    /// Read when the daemon starts.
    #[serde(default = "default_render_max_fps")]
    pub render_max_fps: u32,

    /// Most frames per second the factory TUI draws for output from visible
    /// panes other than the focused one. Panes not on screen never draw.
    /// The caps add up: at most `render_max_fps + render_unfocused_fps`
    /// output frames/s. Read when the daemon starts; a hand-edited 0 reads
    /// as 1.
    #[serde(default = "default_render_unfocused_fps")]
    pub render_unfocused_fps: u32,

    /// Minimum GiB available before starting a worker on its filesystem.
    /// Checked before creating or reusing a worktree, even with target seeding off. 0 disables it.
    #[serde(default = "default_spawn_min_free_gib")]
    pub spawn_min_free_gib: u32,

    /// Days a terminal prompt-queue row (delivered, acked, suppressed or
    /// abandoned) is kept before the maintenance sweep and the canonical
    /// daemon's retention tick delete it in bounded batches (cas-9d8a,
    /// cas-f207). Pending rows and rows carrying a relay episode key are never
    /// deleted by retention, except a supervisor-queue outbox key whose
    /// notification is already delivered or gone. 0 disables the sweep.
    #[serde(default = "default_prompt_retention_days")]
    pub prompt_retention_days: u32,

    /// Days high-volume telemetry events (`supervisor_injected`,
    /// `supervisor_notified`, `agent_heartbeat`, `worker_file_edited`,
    /// `worker_subagent_*`) stay in the events table before the canonical
    /// daemon deletes them in bounded batches (cas-e193). Lifecycle events
    /// (tasks, commits, verification) are never touched by this window:
    /// provenance and task-ownership readers scan them unbounded. 0 disables
    /// the sweep.
    #[serde(default = "default_event_telemetry_retention_days")]
    pub event_telemetry_retention_days: u32,

    /// Days a captured prompt keeps its session transcript (`messages_json`)
    /// before the canonical daemon nulls it in bounded batches (cas-f207).
    /// The prompt row, its text and its provenance keys are kept; no reader
    /// consumes the transcript. 0 disables the trim.
    #[serde(default = "default_prompt_transcript_retention_days")]
    pub prompt_transcript_retention_days: u32,

    /// Days a finished supervisor-queue notification (outbox row delivered,
    /// or pull row processed) is kept before the canonical daemon deletes it
    /// in bounded batches (cas-f207). Pending, undelivered and recurring-key
    /// (`worker-attention:`, `integration:`) rows are never deleted. 0
    /// disables the sweep.
    #[serde(default = "default_supervisor_queue_retention_days")]
    pub supervisor_queue_retention_days: u32,

    /// Seconds a worker may hold an in-progress task with a fresh heartbeat
    /// but zero observable activity (no file edits, commits, or subagent
    /// events) before the director flags it `WorkerStalled` and notifies
    /// the supervisor (cas-9829). Distinct from heartbeat liveness — a
    /// worker can heartbeat every tick while having produced nothing for
    /// the current task; this is the "alive but stuck" signal that gap
    /// left silent.
    ///
    /// Default [`cas_factory::DEFAULT_STALL_THRESHOLD_SECS`] (5 minutes,
    /// "a few minutes" per the bug report).
    #[serde(default = "default_stall_threshold_secs")]
    pub stall_threshold_secs: u64,

    /// Whether to recycle between queued tasks. Independent of context notices.
    #[serde(default = "default_restart_worker_between_tasks")]
    pub restart_worker_between_tasks: bool,

    /// Context occupancy threshold for worker MCP notices and idle status
    /// recycle recommendations. Only harness-reported windows yield a percent;
    /// unavailable accounting is explicitly unknown.
    #[serde(default = "default_context_recycle_threshold_percent")]
    pub context_recycle_threshold_percent: u8,

    /// Supervisor MCP silence required before actionable focused-epic state
    /// produces a forward-motion wake. Default: 600 seconds.
    #[serde(default = "default_supervisor_stall_after_secs")]
    pub stall_after_secs: u64,

    /// Seconds between supervisor checks while factory work is active; the
    /// progress watchdog arms the check and retires it with the last open
    /// work. `0` (default) arms none; values under 60 run as 60.
    #[serde(default)]
    pub active_check_secs: u64,

    /// Seconds before an unread critical/high-priority coordination message
    /// bounces a delivery-stalled notice back to its sender.
    #[serde(default = "default_delivery_stalled_priority_secs")]
    pub delivery_stalled_priority_secs: u64,

    /// Seconds before an unread normal-priority coordination message bounces a
    /// delivery-stalled notice back to its sender.
    #[serde(default = "default_delivery_stalled_normal_secs")]
    pub delivery_stalled_normal_secs: u64,

    /// Base branch for epic auto-branch creation, and the default
    /// `sync_all_workers` / worker-spawn base when no epic is pinned.
    ///
    /// `None` (default) falls back to the repo's detected default branch
    /// (`detect_default_branch()` — origin/HEAD, then `init.defaultBranch`,
    /// then common names). Staging-first shops set
    /// `epic_base_branch = "staging"` so epic/worker branches are cut from
    /// staging without a manual `git branch -f epic/... origin/staging`
    /// correction after the fact (BUG/FEATURE 2026-07-08, cas-b082).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_base_branch: Option<String>,

    #[serde(default)]
    #[serde(skip_deserializing)]
    pub release_train: bool,

    /// Operator intent inherited by worker and reviewer briefs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_mode: Option<String>,

    /// Refuse to silently fall back when a resolved worker/supervisor spec
    /// requests Codex but Codex is unavailable — bail with an actionable
    /// error instead of rewriting to Claude (cas-7199 / cas-a487). OR'd
    /// with the `--strict-cli` CLI flag; either being true enables strict
    /// mode. Default `false`: fall back to Claude with a loud warning.
    #[serde(default)]
    pub strict_cli: bool,

    /// Filesystem usage percentage that surfaces factory Cargo cache pressure.
    /// This is intentionally below ENOSPC so operators have time to inspect a
    /// dry-run and reclaim stale, regenerable `target/` trees.
    #[serde(default = "default_target_cache_high_watermark_percent")]
    pub target_cache_high_watermark_percent: u8,

    /// Cleanup stops once projected filesystem usage reaches this percentage.
    #[serde(default = "default_target_cache_low_watermark_percent")]
    pub target_cache_low_watermark_percent: u8,

    /// Explicit GC preserves caches/previews with newer writes. Park-time
    /// check-output pruning separately preserves durable logs and live handles.
    #[serde(default = "default_target_cache_min_idle_secs")]
    pub target_cache_min_idle_secs: u64,

    /// Number of the newest otherwise-stale worker caches retained as warm
    /// build caches even while the filesystem is above the high watermark.
    /// Also bounds warm `target/debug` caches across parked worker deliveries.
    #[serde(default = "default_target_cache_retention_count")]
    pub target_cache_retention_count: usize,

    /// AI enrichment for Commander summaries and events. DEFAULT OFF: enabling this sends
    /// redacted terminal transcript excerpts to a third-party API from a
    /// machine that may hold secrets. Configure an OpenAI-compatible local
    /// endpoint when transcripts must not leave the machine or tailnet.
    #[serde(default)]
    pub ai_enrichment: cas_factory::AiEnrichmentConfig,

    /// cas-fd0a: the daemon's post-merge workspace sweep, rolling
    /// integration and background gate are retired; the merge queue is the
    /// only integration proof. Their keys are still accepted so older config
    /// files load: they are ignored, noted once by `Config::load`, and dropped
    /// on the next save.
    #[serde(default, rename = "merge_sweep", skip_serializing)]
    pub retired_merge_sweep: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "merge_sweep_timeout_secs", skip_serializing)]
    pub retired_merge_sweep_timeout_secs: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "merge_sweep_quiet_secs", skip_serializing)]
    pub retired_merge_sweep_quiet_secs: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "release_gate_home_dir", skip_serializing)]
    pub retired_release_gate_home_dir: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "merge_sweep_command", skip_serializing)]
    pub retired_merge_sweep_command: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "merge_sweep_cwd", skip_serializing)]
    pub retired_merge_sweep_cwd: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "merge_sweep_env", skip_serializing)]
    pub retired_merge_sweep_env: Option<serde::de::IgnoredAny>,
}

impl FactoryConfig {
    /// Effective value for config reads, inheriting user defaults when unset.
    pub fn max_workers(&self) -> usize {
        self.max_workers.unwrap_or_else(default_max_workers)
    }

    /// cas-f030: effective worker checkpoint percentage. 0 would checkpoint a
    /// restarted worker on its first measurement, so an out-of-range stored
    /// value reads as the default.
    pub fn worker_context_checkpoint_percent(&self) -> u8 {
        Some(self.context_recycle_threshold_percent)
            .filter(|percent| (1..=100).contains(percent))
            .unwrap_or_else(default_context_recycle_threshold_percent)
    }

    /// Effective clear percentage; an out-of-range stored value reads as the default.
    pub fn supervisor_context_budget_percent(&self) -> u8 {
        self.supervisor_context_budget_percent
            .filter(|percent| (1..=100).contains(percent))
            .unwrap_or(DEFAULT_SUPERVISOR_CONTEXT_BUDGET_PERCENT)
    }

    /// Retired `[factory]` keys this config file still carries.
    pub fn retired_keys(&self) -> Vec<&'static str> {
        [
            ("merge_sweep", self.retired_merge_sweep.is_some()),
            ("merge_sweep_timeout_secs", self.retired_merge_sweep_timeout_secs.is_some()),
            ("merge_sweep_quiet_secs", self.retired_merge_sweep_quiet_secs.is_some()),
            ("release_gate_home_dir", self.retired_release_gate_home_dir.is_some()),
            ("merge_sweep_command", self.retired_merge_sweep_command.is_some()),
            ("merge_sweep_cwd", self.retired_merge_sweep_cwd.is_some()),
            ("merge_sweep_env", self.retired_merge_sweep_env.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, present)| present.then_some(key))
        .collect()
    }
}

/// Durable staging configuration for large generated artifacts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagingConfig {
    /// Preferred durable directory for large temporary artifacts. When set,
    /// tmpfs guardrail warnings tell agents to restate this approved location
    /// before continuing large writes.
    #[serde(
        default,
        alias = "large_artifact_dir",
        skip_serializing_if = "Option::is_none"
    )]
    pub staging_dir: Option<String>,

    /// Root for ephemeral agent-created files such as logs, generated fixtures,
    /// and scratch checkouts. When configured, the PreToolUse workspace guard
    /// permits writes below this root in addition to the worktree and durable
    /// factory artifacts root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_root: Option<String>,

    /// Warn when cumulative session writes or tmpfs usage growth crosses this
    /// many bytes on a tmpfs/ramfs-backed mount. Default: 1 GiB.
    #[serde(default = "default_tmpfs_warning_threshold_bytes")]
    pub tmpfs_warning_threshold_bytes: u64,
}

pub const DEFAULT_TMPFS_WARNING_THRESHOLD_BYTES: u64 = 1024 * 1024 * 1024;

fn default_tmpfs_warning_threshold_bytes() -> u64 {
    DEFAULT_TMPFS_WARNING_THRESHOLD_BYTES
}

impl Default for StagingConfig {
    fn default() -> Self {
        Self {
            staging_dir: None,
            scratch_root: None,
            tmpfs_warning_threshold_bytes: default_tmpfs_warning_threshold_bytes(),
        }
    }
}

fn default_stale_threshold() -> u32 {
    1
}

fn default_auto() -> String {
    "auto".to_string()
}

fn default_max_concurrent_builders() -> usize {
    4
}

fn default_max_workers() -> usize {
    8
}

fn default_spawn_min_free_gib() -> u32 {
    25
}

pub fn default_prompt_retention_days() -> u32 {
    7
}

pub fn default_event_telemetry_retention_days() -> u32 {
    14
}

pub fn default_prompt_transcript_retention_days() -> u32 {
    7
}

pub fn default_supervisor_queue_retention_days() -> u32 {
    14
}

fn default_design_review_bug_threshold() -> u32 { 5 }
fn default_design_review_window_hours() -> u32 { 48 }

fn default_supervisor_message_debounce_secs() -> u64 { 20 }

fn default_supervisor_message_wakes_per_hour() -> u64 { 6 }

/// Supervisor clear budget when the model window is unknown and no explicit
/// `factory.supervisor_wake_input_budget` is set.
pub const DEFAULT_SUPERVISOR_WAKE_INPUT_BUDGET: u64 = 300_000;
pub const DEFAULT_SUPERVISOR_CONTEXT_BUDGET_PERCENT: u8 = 80;

/// Default agent message body cap; the coordination schema publishes it.
pub const DEFAULT_MESSAGE_MAX_CHARS: usize = 1200;
/// Default cap for blocker and merge-request message bodies.
pub const DEFAULT_MESSAGE_MAX_CHARS_ESCALATION: usize = 2500;
/// Default cap for one appended task note; the task schema publishes it.
pub const DEFAULT_NOTE_MAX_CHARS: usize = 1500;

fn default_message_max_chars() -> usize {
    DEFAULT_MESSAGE_MAX_CHARS
}

fn default_message_max_chars_escalation() -> usize {
    DEFAULT_MESSAGE_MAX_CHARS_ESCALATION
}

fn default_note_max_chars() -> usize {
    DEFAULT_NOTE_MAX_CHARS
}

fn default_stall_threshold_secs() -> u64 {
    cas_factory::DEFAULT_STALL_THRESHOLD_SECS
}

fn default_context_recycle_threshold_percent() -> u8 {
    80
}

fn default_supervisor_stall_after_secs() -> u64 {
    cas_factory::DEFAULT_SUPERVISOR_STALL_AFTER_SECS
}

fn default_delivery_stalled_priority_secs() -> u64 {
    // cas-badb (GH #1302): an unread message escalates within five minutes.
    5 * 60
}

fn default_delivery_stalled_normal_secs() -> u64 {
    5 * 60
}

fn default_target_cache_high_watermark_percent() -> u8 {
    85
}

fn default_target_cache_low_watermark_percent() -> u8 {
    75
}

fn default_target_cache_min_idle_secs() -> u64 {
    2 * 60 * 60
}

fn default_target_cache_retention_count() -> usize {
    1
}

fn default_worker_denied_clis() -> Vec<String> {
    vec!["vercel".to_string(), "neonctl".to_string()]
}

fn default_worker_denied_mcp_tools() -> Vec<String> {
    vec!["*vercel*".to_string(), "*neon*".to_string()]
}

/// cas-b538: before cas-9d01 the defaults were `["vercel"]` and `["*vercel*"]`,
/// and every config save wrote the lists out, so configs saved earlier froze
/// the pre-Neon default in both the user and project layers. A stored list
/// equal to that old default reads as the current default; lists equal to the
/// default are no longer written, so the default applies until an operator
/// sets a different list.
fn upgrade_pre_neon_default(stored: Vec<String>, legacy: &str, current: fn() -> Vec<String>) -> Vec<String> {
    if stored.len() == 1 && stored[0].trim().eq_ignore_ascii_case(legacy) { current() } else { stored }
}

fn deserialize_worker_denied_clis<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    Ok(upgrade_pre_neon_default(Vec::deserialize(deserializer)?, "vercel", default_worker_denied_clis))
}

fn deserialize_worker_denied_mcp_tools<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    Ok(upgrade_pre_neon_default(Vec::deserialize(deserializer)?, "*vercel*", default_worker_denied_mcp_tools))
}

fn is_default_worker_denied_clis(list: &Vec<String>) -> bool {
    *list == default_worker_denied_clis()
}

fn is_default_worker_denied_mcp_tools(list: &Vec<String>) -> bool {
    *list == default_worker_denied_mcp_tools()
}

fn default_render_max_fps() -> u32 {
    15
}

fn default_tool_output_tokens() -> u32 {
    4000
}

fn default_render_unfocused_fps() -> u32 {
    5
}

impl Default for FactoryConfig {
    fn default() -> Self {
        Self {
            slot_id: None,
            worker_policy: Default::default(),
            claude: Default::default(),
            worker_denied_clis: default_worker_denied_clis(),
            worker_denied_mcp_tools: default_worker_denied_mcp_tools(),
            artifacts_root: None,
            codex_home: None,
            gateway: Default::default(),
            scratch_root: None,
            worker_local_gate: None,
            release_command: None,
            commander_mirror_enabled: true,
            design_review_bug_threshold: default_design_review_bug_threshold(),
            design_review_window_hours: default_design_review_window_hours(),
            write_roots: Vec::new(),
            supervisor_message_debounce_secs: default_supervisor_message_debounce_secs(),
            supervisor_message_wakes_per_hour: default_supervisor_message_wakes_per_hour(),
            supervisor_wake_input_budget: None,
            supervisor_context_budget_percent: None,
            message_max_chars: default_message_max_chars(),
            message_max_chars_escalation: default_message_max_chars_escalation(),
            note_max_chars: default_note_max_chars(),
            warn_stale_assignment: true,
            block_stale_assignment: true,
            stale_threshold_commits: default_stale_threshold(),
            cargo_build_jobs: default_auto(),
            nice_cargo: true,
            max_concurrent_builders: default_max_concurrent_builders(),
            max_workers: None,
            auto_route_builds: true,
            build_guard: BuildGuardConfig::default(),
            autostaff: AutostaffConfig::default(),
            worker_memory_high_gib: 0,
            tool_output_tokens: default_tool_output_tokens(),
            render_max_fps: default_render_max_fps(),
            render_unfocused_fps: default_render_unfocused_fps(),
            spawn_min_free_gib: default_spawn_min_free_gib(),
            prompt_retention_days: default_prompt_retention_days(),
            event_telemetry_retention_days: default_event_telemetry_retention_days(),
            prompt_transcript_retention_days: default_prompt_transcript_retention_days(),
            supervisor_queue_retention_days: default_supervisor_queue_retention_days(),
            stall_threshold_secs: default_stall_threshold_secs(),
            restart_worker_between_tasks: default_restart_worker_between_tasks(),
            context_recycle_threshold_percent: default_context_recycle_threshold_percent(),
            stall_after_secs: default_supervisor_stall_after_secs(),
            active_check_secs: 0,
            delivery_stalled_priority_secs: default_delivery_stalled_priority_secs(),
            delivery_stalled_normal_secs: default_delivery_stalled_normal_secs(),
            epic_base_branch: None,
            release_train: false,
            focus_mode: None,
            strict_cli: false,
            target_cache_high_watermark_percent: default_target_cache_high_watermark_percent(),
            target_cache_low_watermark_percent: default_target_cache_low_watermark_percent(),
            target_cache_min_idle_secs: default_target_cache_min_idle_secs(),
            target_cache_retention_count: default_target_cache_retention_count(),
            ai_enrichment: cas_factory::AiEnrichmentConfig::default(),
            retired_merge_sweep: None,
            retired_merge_sweep_timeout_secs: None,
            retired_merge_sweep_quiet_secs: None,
            retired_release_gate_home_dir: None,
            retired_merge_sweep_command: None,
            retired_merge_sweep_cwd: None,
            retired_merge_sweep_env: None,
        }
    }
}

/// Resolve the durable artifact parent shared by the factory workspace
/// contract and completion-receipt boundary. `~/.cas/artifacts` is a
/// real-disk fallback, never `/tmp`.
/// What `[factory] artifacts_root` means when unset, as `cas config get`
/// shows it and the registry documents it (cas-1a05).
pub const FACTORY_ARTIFACTS_ROOT_DEFAULT: &str = "~/.cas/artifacts";

pub fn resolved_factory_artifacts_root(configured: Option<&str>) -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    match configured.map(str::trim).filter(|value| !value.is_empty()) {
        Some("~") => home.unwrap_or_else(|| std::path::PathBuf::from(".cas/artifacts")),
        Some(value) if value.starts_with("~/") => home
            .map(|base| base.join(&value[2..]))
            .unwrap_or_else(|| std::path::PathBuf::from(value)),
        Some(value) => std::path::PathBuf::from(value),
        None => home
            .map(|base| base.join(".cas/artifacts"))
            .unwrap_or_else(|| std::path::PathBuf::from(".cas/artifacts")),
    }
}

/// Project-local namespace under the configured artifact base. The store path
/// identifies a local project even when unrelated projects share a folder name.
/// Workers must pass their shared Cassy store, never their clone or ambient cwd.
pub fn project_factory_artifacts_root(
    cas_root: &std::path::Path,
    artifacts_base: &std::path::Path,
) -> std::path::PathBuf {
    // cas-3f93: the scratch root namespaces projects with the same key.
    artifacts_base.join(cas_types::factory_scratch::project_key(cas_root))
}

/// Resolve the artifact base and its writable project namespace together.
/// The workspace hook and close gate use this same configuration boundary.
pub struct FactoryArtifactPaths {
    pub base: std::path::PathBuf,
    pub project_root: std::path::PathBuf,
}

impl FactoryArtifactPaths {
    fn from_base(cas_root: &std::path::Path, base: std::path::PathBuf) -> Self {
        let project_root = project_factory_artifacts_root(cas_root, &base);
        Self { base, project_root }
    }

    /// Writable scoped directory first, historical read-only directory second.
    pub fn task_dirs(&self, task_id: &str) -> [std::path::PathBuf; 2] {
        [self.project_root.join(task_id), self.base.join(task_id)]
    }
}

pub fn resolved_factory_artifact_paths(
    cas_root: &std::path::Path,
    configured: Option<&str>,
) -> FactoryArtifactPaths {
    FactoryArtifactPaths::from_base(cas_root, resolved_factory_artifacts_root(configured))
}

/// Scoped directory first, historical flat directory second. Legacy evidence
/// remains readable; new writers and cleanup use only the scoped directory.
pub fn factory_task_artifact_dirs(
    cas_root: &std::path::Path,
    artifacts_base: &std::path::Path,
    task_id: &str,
) -> [std::path::PathBuf; 2] {
    FactoryArtifactPaths::from_base(cas_root, artifacts_base.to_path_buf()).task_dirs(task_id)
}

/// A task directory must resolve to exactly its expected location beneath the
/// base. Symlinks within evidence are allowed, but aliases of another project's
/// namespace or task directory must not widen read/close/publish boundaries.
pub fn canonical_factory_task_artifact_dir(
    artifacts_base: &std::path::Path,
    task_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let relative = task_dir.strip_prefix(artifacts_base).ok()?;
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let expected = artifacts_base.canonicalize().ok()?.join(relative);
    let actual = task_dir.canonicalize().ok()?;
    (actual == expected && actual.is_dir()).then_some(actual)
}

/// Code indexing configuration for background code indexing
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeConfig {
    /// Whether background code indexing is enabled.
    ///
    /// cas-499c (operator ruling): default **true**, no opt-in. The symbol index had never run
    /// on any install because this defaulted to false, so `code_search` was permanently a stub.
    /// Cost is bounded by the daemon's idleness gate, which is deliberately retained.
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Paths to watch for code changes (relative to project root)
    #[serde(default = "default_code_watch_paths")]
    pub watch_paths: Vec<String>,

    /// Glob patterns for directories/files to exclude from indexing
    #[serde(default = "default_code_exclude_patterns")]
    pub exclude_patterns: Vec<String>,

    /// File extensions to index (without leading dot)
    #[serde(default = "default_code_extensions")]
    pub extensions: Vec<String>,

    /// How often to run full code indexing (seconds)
    #[serde(default = "default_code_index_interval")]
    pub index_interval_secs: u64,

    /// Debounce time for file watcher events (milliseconds)
    #[serde(default = "default_code_debounce")]
    pub debounce_ms: u64,
}

fn default_code_watch_paths() -> Vec<String> {
    vec!["src".into(), "lib".into(), "crates".into()]
}

fn default_code_exclude_patterns() -> Vec<String> {
    vec![
        "target/**".into(),
        "node_modules/**".into(),
        ".git/**".into(),
        "dist/**".into(),
        "build/**".into(),
        "_build/**".into(),
        "deps/**".into(),
        "vendor/**".into(),
    ]
}

fn default_code_extensions() -> Vec<String> {
    vec![
        "rs".into(),
        "ts".into(),
        "tsx".into(),
        "js".into(),
        "jsx".into(),
        "py".into(),
        "go".into(),
        "ex".into(),
        "exs".into(),
        "rb".into(),
        "java".into(),
        "kt".into(),
        "swift".into(),
    ]
}

fn default_code_index_interval() -> u64 {
    60 // 1 minute
}

fn default_code_debounce() -> u64 {
    500 // 500ms
}

impl Default for CodeConfig {
    fn default() -> Self {
        Self {
            // cas-499c: on by default; the idle gate (mcp/daemon.rs) is what keeps it polite.
            enabled: true,
            watch_paths: default_code_watch_paths(),
            exclude_patterns: default_code_exclude_patterns(),
            extensions: default_code_extensions(),
            index_interval_secs: default_code_index_interval(),
            debounce_ms: default_code_debounce(),
        }
    }
}

/// Notification configuration for hook notifications
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationConfig {
    /// Master switch for notifications
    #[serde(default = "default_true")]
    pub enabled: bool,

    // === Hook notification settings (for Notification hook) ===
    /// Notify on permission prompts (Claude needs user approval)
    #[serde(default)]
    pub on_permission_prompt: bool,

    /// Notify when Claude is idle and waiting for input
    #[serde(default)]
    pub on_idle_prompt: bool,

    /// Notify on successful authentication
    #[serde(default)]
    pub on_auth_success: bool,

    /// Optional webhook URL for Slack/Discord integration
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,

    /// Retired TUI pop-up keys. The pop-up pipeline that read them never ran
    /// (no notifier was ever installed), so they were removed. They are still
    /// accepted so older config files load: they are ignored, noted once by
    /// `Config::load`, and dropped on the next save.
    #[serde(default, rename = "sound_enabled", skip_serializing)]
    pub retired_sound_enabled: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "display_duration_secs", skip_serializing)]
    pub retired_display_duration_secs: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "max_visible", skip_serializing)]
    pub retired_max_visible: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "tasks", skip_serializing)]
    pub retired_tasks: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "entries", skip_serializing)]
    pub retired_entries: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "rules", skip_serializing)]
    pub retired_rules: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "skills", skip_serializing)]
    pub retired_skills: Option<serde::de::IgnoredAny>,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            // Hook notification settings (disabled by default)
            on_permission_prompt: false,
            on_idle_prompt: false,
            on_auth_success: false,
            webhook_url: None,
            retired_sound_enabled: None,
            retired_display_duration_secs: None,
            retired_max_visible: None,
            retired_tasks: None,
            retired_entries: None,
            retired_rules: None,
            retired_skills: None,
        }
    }
}

impl NotificationConfig {
    /// Retired `[notifications]` keys this config file still carries.
    pub fn retired_keys(&self) -> Vec<&'static str> {
        [
            ("sound_enabled", self.retired_sound_enabled.is_some()),
            ("display_duration_secs", self.retired_display_duration_secs.is_some()),
            ("max_visible", self.retired_max_visible.is_some()),
            ("tasks", self.retired_tasks.is_some()),
            ("entries", self.retired_entries.is_some()),
            ("rules", self.retired_rules.is_some()),
            ("skills", self.retired_skills.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, present)| present.then_some(key))
        .collect()
    }
}

/// Cloud sync configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSyncConfig {
    /// Project-local opt-in: team-visible project rows have no personal copy.
    #[serde(default)]
    pub team_only: bool,
    /// Whether auto-sync is enabled (when logged in)
    #[serde(default = "default_true")]
    pub auto_sync: bool,

    /// How often to sync (seconds)
    #[serde(default = "default_cloud_sync_interval")]
    pub interval_secs: u64,

    /// Pull from cloud on MCP server startup
    #[serde(default = "default_true")]
    pub pull_on_start: bool,

    /// Maximum retry attempts for failed syncs
    #[serde(default = "default_max_retries")]
    pub max_retries: i32,

    /// Warn when the number of retryable local changes reaches this count.
    #[serde(default = "default_cloud_queue_pending_warning")]
    pub queue_pending_warning: usize,

    /// Warn when the oldest retryable local change is this old (seconds).
    #[serde(default = "default_cloud_queue_oldest_warning_secs")]
    pub queue_oldest_warning_secs: u64,

    /// The label people see and type for this machine (`name@machine`,
    /// claim refusals, peer listings). Unset means the hostname (cas-c7c7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_label: Option<String>,
}

fn default_cloud_sync_interval() -> u64 {
    60 // 1 minute
}

fn default_max_retries() -> i32 {
    5
}

fn default_cloud_queue_pending_warning() -> usize {
    200
}

fn default_cloud_queue_oldest_warning_secs() -> u64 {
    6 * 60 * 60
}

impl Default for CloudSyncConfig {
    fn default() -> Self {
        Self {
            team_only: false,
            auto_sync: true,
            interval_secs: default_cloud_sync_interval(),
            pull_on_start: true,
            max_retries: default_max_retries(),
            queue_pending_warning: default_cloud_queue_pending_warning(),
            queue_oldest_warning_secs: default_cloud_queue_oldest_warning_secs(),
            machine_label: None,
        }
    }
}

/// Development mode configuration for tracing
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevConfig {
    /// Enable dev mode tracing
    #[serde(default)]
    pub dev_mode: bool,

    /// Trace CLI command executions
    #[serde(default = "default_true")]
    pub trace_commands: bool,

    /// Trace store operations (add, update, delete, get)
    #[serde(default = "default_true")]
    pub trace_store_ops: bool,

    /// Trace Claude API calls with full prompts/responses
    #[serde(default = "default_true")]
    pub trace_claude_api: bool,

    /// Trace hook events
    #[serde(default = "default_true")]
    pub trace_hooks: bool,

    /// Days to retain traces before auto-cleanup
    #[serde(default = "default_trace_retention")]
    pub trace_retention_days: i64,
}

fn default_trace_retention() -> i64 {
    7
}

impl Default for DevConfig {
    fn default() -> Self {
        Self {
            dev_mode: false,
            trace_commands: true,
            trace_store_ops: true,
            trace_claude_api: true,
            trace_hooks: true,
            trace_retention_days: 7,
        }
    }
}

/// Daemon maintenance configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonSettings {
    /// Maximum total bytes for compressed event/recording archives. Oldest
    /// archive files are evicted first when this cap is exceeded.
    #[serde(default = "default_archive_max_bytes")]
    pub archive_max_bytes: u64,

    /// Days to retain compressed event/recording archives. Zero keeps them
    /// forever (legacy compatibility; maintenance now uses archive_max_bytes).
    #[serde(default)]
    pub archive_retention_days: u64,

    /// Enable the bounded injected-relevance sampling pass.
    #[serde(default = "default_relevance_sampling_enabled")]
    pub relevance_sampling_enabled: bool,

    /// Minimum cadence between injected-relevance sampling passes, in seconds.
    #[serde(default = "default_relevance_sampling_interval_secs")]
    pub relevance_sampling_interval_secs: u64,

    /// Maximum number of injected result rows offered to the judge per pass.
    #[serde(default = "default_relevance_sampling_sample_size")]
    pub relevance_sampling_sample_size: usize,
}

fn default_archive_max_bytes() -> u64 {
    cas_store::DEFAULT_TRACE_ARCHIVE_MAX_BYTES
}

fn default_relevance_sampling_enabled() -> bool {
    true
}

fn default_relevance_sampling_interval_secs() -> u64 {
    7 * 24 * 60 * 60
}

fn default_relevance_sampling_sample_size() -> usize {
    20
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            archive_max_bytes: default_archive_max_bytes(),
            archive_retention_days: 0,
            relevance_sampling_enabled: default_relevance_sampling_enabled(),
            relevance_sampling_interval_secs: default_relevance_sampling_interval_secs(),
            relevance_sampling_sample_size: default_relevance_sampling_sample_size(),
        }
    }
}

/// Telemetry configuration for anonymous usage tracking
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// Whether telemetry is enabled (default: false, opt-in via CAS_TELEMETRY=1)
    #[serde(default)]
    pub enabled: bool,

    /// Anonymous user ID (generated on first run)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anonymous_id: Option<String>,

    /// Whether user has given consent for telemetry (None = not asked yet)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consent_given: Option<bool>,
}

/// Unconfigured workers use the same recipe under every supervisor.
pub const STOCK_WORKER_HARNESS: &str = "claude";

/// LLM configuration for harness and model selection
///
/// Controls which CLI harness (Claude or Codex) is used and which model
/// each harness runs. Per-role overrides allow different configurations
/// for supervisor vs worker agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    /// Which CLI harness to use: "claude" or "codex".
    ///
    /// `None` = use the backend's own default via [`LlmConfig::harness_for_role`]:
    /// the literal `"claude"` for supervisor/unknown roles, or
    /// [`STOCK_WORKER_HARNESS`] for the worker role. Mirrors [`model`]'s
    /// `Option<String>` shape (added in cas-fbac) so "unset" is
    /// distinguishable from an explicit `harness = "claude"`.
    ///
    /// [`model`]: LlmConfig::model
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,

    /// Model to use within the harness (e.g., "claude-sonnet-4-5-20250929", "gpt-5.3-codex")
    /// If not set, the harness uses its default model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Reasoning effort level: "minimal", "low", "medium", "high", "xhigh",
    /// or "max" ("xhigh"/"max" only where the model's registry recipe allows)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,

    /// Override configuration for supervisor agents
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor: Option<LlmRoleConfig>,

    /// Override configuration for worker agents
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<LlmRoleConfig>,

    /// The automatic pre-merge reviewer. Never inherits the top-level fields:
    /// unset, each harness runs its registry reviewer recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<LlmRoleConfig>,
}

/// Per-role LLM overrides (supervisor, worker or reviewer)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlmRoleConfig {
    /// Override harness for this role
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,

    /// Override model for this role
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Override reasoning effort for this role
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            harness: None,
            model: None,
            reasoning_effort: None,
            supervisor: None,
            worker: None,
            reviewer: None,
        }
    }
}

impl LlmConfig {
    /// Every per-role key, for get, set and list alike.
    pub(crate) const ROLE_KEYS: [&str; 9] = [
        "llm.supervisor.harness",
        "llm.supervisor.model",
        "llm.supervisor.reasoning_effort",
        "llm.worker.harness",
        "llm.worker.model",
        "llm.worker.reasoning_effort",
        "llm.reviewer.harness",
        "llm.reviewer.model",
        "llm.reviewer.reasoning_effort",
    ];

    /// How an unset per-role key reads.
    pub(crate) const INHERIT: &str = "(inherit)";

    /// The value stored under a per-role config key such as `llm.worker.model`.
    pub(crate) fn role_field(&self, key: &str) -> Option<String> {
        let (role, field) = key.strip_prefix("llm.")?.split_once('.')?;
        let role = match role {
            "supervisor" => self.supervisor.as_ref(),
            "worker" => self.worker.as_ref(),
            "reviewer" => self.reviewer.as_ref(),
            _ => None,
        }?;
        match field {
            "harness" => role.harness.clone(),
            "model" => role.model.clone(),
            "reasoning_effort" => role.reasoning_effort.clone(),
            _ => None,
        }
    }

    /// Store a per-role config key; an empty or [`Self::INHERIT`] value clears it.
    pub(crate) fn set_role_field(&mut self, key: &str, value: &str) {
        let Some((role, field)) = key.strip_prefix("llm.").and_then(|key| key.split_once('.')) else { return };
        let role = match role {
            "supervisor" => &mut self.supervisor,
            "worker" => &mut self.worker,
            "reviewer" => &mut self.reviewer,
            _ => return,
        }
        .get_or_insert_default();
        let slot = match field {
            "harness" => &mut role.harness,
            "model" => &mut role.model,
            "reasoning_effort" => &mut role.reasoning_effort,
            _ => return,
        };
        *slot = (!value.is_empty() && value != Self::INHERIT).then(|| value.to_string());
    }

    /// Resolve the harness for a given role.
    ///
    /// Role and top-level harness pins win. An unambiguous worker model
    /// also selects its harness when neither harness is set.
    pub fn harness_for_role(&self, role: &str) -> &str {
        let role_override = match role {
            "supervisor" => self.supervisor.as_ref().and_then(|r| r.harness.as_deref()),
            "worker" => self.worker.as_ref().and_then(|r| r.harness.as_deref()),
            _ => None,
        };
        let resolved = role_override.or(self.harness.as_deref());
        match (resolved, role) {
            (Some(h), _) => h,
            (None, "worker") => self.worker.as_ref()
                .and_then(|worker| worker.model.as_deref())
                .or(self.model.as_deref())
                .and_then(cas_factory::model_harness)
                .map_or(STOCK_WORKER_HARNESS, |cli| cli.backend().name()),
            (None, _) => "claude",
        }
    }

    /// Resolve the model for a given role.
    ///
    /// Three-step fallback chain (cas-05e3):
    /// 1. `[llm.<role>.model]` — role-specific override (highest priority).
    /// 2. `[llm.model]` — top-level fallback (preserves the existing-user
    ///    case where a single top-level model is meant to apply to all roles).
    /// 3. Workers use their harness default. Other roles return `None`.
    pub fn model_for_role(&self, role: &str) -> Option<&str> {
        let role_override = match role {
            "supervisor" => self.supervisor.as_ref().and_then(|r| r.model.as_deref()),
            "worker" => self.worker.as_ref().and_then(|r| r.model.as_deref()),
            _ => None,
        };
        let resolved = role_override.or(self.model.as_deref());
        match (resolved, role) {
            (Some(_), _) => resolved,
            (None, "worker") => Some(cas_factory::default_worker_model_for_cli(
                self.harness_for_role(role).parse().unwrap_or(SupervisorCli::Claude),
            )),
            (None, _) => None,
        }
    }

    /// Resolve the reasoning effort for a given role.
    ///
    /// Three-step fallback chain (cas-05e3):
    /// 1. `[llm.<role>.reasoning_effort]` — role-specific override.
    /// 2. `[llm.reasoning_effort]` — top-level fallback.
    /// 3. Workers use the selected recipe's effort. Other roles return `None`.
    pub fn reasoning_effort_for_role(&self, role: &str) -> Option<&str> {
        let role_override = match role {
            "supervisor" => self
                .supervisor
                .as_ref()
                .and_then(|r| r.reasoning_effort.as_deref()),
            "worker" => self
                .worker
                .as_ref()
                .and_then(|r| r.reasoning_effort.as_deref()),
            _ => None,
        };
        let resolved = role_override.or(self.reasoning_effort.as_deref());
        match (resolved, role) {
            (Some(_), _) => resolved,
            (None, "worker") => {
                let cli = self.harness_for_role(role).parse().unwrap_or(SupervisorCli::Claude);
                let effort = self.model_for_role(role)
                    .and_then(|model| cas_factory::default_effort_for_model(cli, model))
                    .unwrap_or_else(|| cas_factory::default_worker_effort_for_cli(cli));
                Some(effort.as_str())
            }
            (None, _) => None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_target() -> String {
    ".claude/rules/cas".to_string()
}

fn default_min_helpful() -> i32 {
    1
}

fn default_promotion_threshold() -> i32 {
    2
}

fn default_demotion_threshold() -> i32 {
    2
}

fn default_promotion_evidence() -> Vec<String> {
    vec!["helpful".to_string()]
}

/// Normalize and validate the configurable rule-promotion evidence sources.
pub fn parse_promotion_evidence(value: &str) -> Result<Vec<String>, String> {
    let sources: Vec<String> = value
        .split(',')
        .map(|source| source.trim().to_ascii_lowercase())
        .filter(|source| !source.is_empty())
        .collect();

    if sources.is_empty() {
        return Err("promotion_evidence must name at least one source".to_string());
    }

    if let Some(unknown) = sources
        .iter()
        .find(|source| !matches!(source.as_str(), "helpful" | "retrieval"))
    {
        return Err(format!(
            "unknown promotion evidence source '{unknown}'; expected helpful or retrieval"
        ));
    }

    Ok(sources)
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            target: ".claude/rules/cas".to_string(),
            min_helpful: 1,
            promotion_threshold: default_promotion_threshold(),
            demotion_threshold: default_demotion_threshold(),
            promotion_evidence: default_promotion_evidence(),
        }
    }
}

/// `[memory]` — gates auto-extraction behavior for the session-learn skill
/// (cas-39f5, EPIC cas-ebea). Default-off so the v1 rollout opts in per-user
/// rather than spending a Haiku call (~$0.001, ~1–3 s) on every `Stop` hook
/// invocation without explicit consent.
///
/// ```toml
/// [memory]
/// session_learn_auto = true   # opt in to auto-extraction on Stop
/// ```
///
/// Manual invocation of the `session-learn` skill works regardless of this
/// flag — the flag only gates the auto-trigger from the `Stop` hook
/// handler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    /// When `true`, the `Stop` hook runs the `session-learn` classifier
    /// against the session transcript and writes draft memories through
    /// the existing `mcp__cas__memory remember` overlap-detection gate.
    /// Defaults to `false` — v1 ships as opt-in until the false-positive
    /// rate is measured against real session traffic.
    #[serde(default)]
    pub session_learn_auto: bool,

    /// Completed, non-loop turns required since the last classifier run.
    #[serde(default = "default_session_learn_min_turns")]
    pub session_learn_min_turns: usize,

    /// Minimum elapsed minutes between classifier runs in this project.
    #[serde(default = "default_session_learn_min_minutes")]
    pub session_learn_min_minutes: u64,

    /// Curated-memory decay and access-promotion policy.
    #[serde(default)]
    pub decay: MemoryDecayConfig,
}

fn default_session_learn_min_turns() -> usize {
    10
}
fn default_session_learn_min_minutes() -> u64 {
    120
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            session_learn_auto: false,
            session_learn_min_turns: default_session_learn_min_turns(),
            session_learn_min_minutes: default_session_learn_min_minutes(),
            decay: MemoryDecayConfig::default(),
        }
    }
}

/// Memory lifecycle policy used by background decay and access paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryDecayConfig {
    /// Importance at or above which stability decay cannot demote an entry
    /// below the working tier. Defaults to the measured retrieval knee, 0.9.
    #[serde(default = "default_curated_importance_floor")]
    pub curated_importance_floor: f32,

    /// Promote cold/archive tier entries to working when accessed.
    #[serde(default = "default_promote_on_access")]
    pub promote_on_access: bool,
}

fn default_curated_importance_floor() -> f32 {
    0.9
}

fn default_promote_on_access() -> bool {
    true
}

impl Default for MemoryDecayConfig {
    fn default() -> Self {
        Self {
            curated_importance_floor: default_curated_importance_floor(),
            promote_on_access: default_promote_on_access(),
        }
    }
}

/// `[integrations]` — gates Phase-3 doctor-and-banner behavior for the
/// vercel/neon/github auto-integration family (EPIC cas-b65f). Default-off
/// across the board so an absent or empty section preserves the prior UX.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IntegrationsConfig {
    /// When true, the SessionStart hook surfaces a low-severity banner if
    /// any platform reports stale IDs. Default `false` — the codemap
    /// freshness banner already occupies the SessionStart slot, and
    /// stacking another banner there erodes its signal. Opt-in only.
    #[serde(default)]
    pub session_start_warn: bool,
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
