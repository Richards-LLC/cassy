//! Task type definitions
//!
//! Tasks are work items tracked by CAS

// Dead code check enabled - all items used

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::str::FromStr;

use crate::error::TypeError;
use crate::scope::Scope;

/// Label marking an epic as tracking-only: no epic branch is created and
/// child tasks deliver directly to the epic's target branch (typically `main`).
pub const TRACKING_ONLY_EPIC_LABEL: &str = "tracking-only";

/// Parse JSON-array or comma-separated proof declarations, including the
/// JSON prefix plus CSV tail produced by legacy proof-scope repairs.
pub fn parse_proof_targets(value: Option<&str>) -> Vec<String> {
    normalize_proof_targets(&proof_target_entries(value.unwrap_or_default()))
}

fn proof_target_entries(value: &str) -> Vec<String> {
    let value = value.trim();
    if value.starts_with('[') {
        let mut stream = serde_json::Deserializer::from_str(value).into_iter::<Vec<String>>();
        if let Some(Ok(mut entries)) = stream.next() {
            let rest = value[stream.byte_offset()..].trim();
            if rest.is_empty() {
                return entries;
            }
            if let Some(tail) = rest.strip_prefix(',') {
                entries.extend(tail.split(',').map(ToOwned::to_owned));
                return entries;
            }
        }
    }
    value.split(',').map(ToOwned::to_owned).collect()
}

/// Repair old vectors containing comma-split JSON fragments. Plain vector
/// entries stay intact, including embedded commas in an individual target.
pub fn normalize_proof_targets(targets: &[String]) -> Vec<String> {
    let repaired;
    let entries = if targets
        .first()
        .is_some_and(|target| target.trim().starts_with('['))
    {
        repaired = proof_target_entries(&targets.join(","));
        &repaired
    } else {
        targets
    };
    let mut normalized = Vec::new();
    for entry in entries {
        let target = entry.trim();
        let unquoted = serde_json::from_str::<String>(target).ok();
        let target = unquoted.as_deref().unwrap_or(target).trim();
        if !target.is_empty() && !normalized.iter().any(|known| known == target) {
            normalized.push(target.to_string());
        }
    }
    normalized
}

/// Canonical storage preserves commas and escaped quotes in target names.
pub fn proof_targets_to_string(targets: &[String]) -> Option<String> {
    let targets = normalize_proof_targets(targets);
    (!targets.is_empty())
        .then(|| serde_json::to_string(&targets).expect("strings serialize to JSON"))
}

/// Status of a task in its lifecycle
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Not yet started
    #[default]
    Open,
    /// Currently being worked on
    InProgress,
    /// Waiting on something
    Blocked,
    /// Completed
    Closed,
    /// Ended without a delivered result. The task record and audit history are
    /// preserved; `terminal_outcome` records whether this was a cancellation
    /// or a supersession and carries the optional superseding pointer.
    Cancelled,
    /// Worker close reached the merge-state guard and the worker's factory
    /// branch is not on the target branch yet. The worker has no further
    /// action until the supervisor merges the branch, but the task is still
    /// open and closeable once the merge guard passes.
    #[serde(alias = "pending_supervisor_review")]
    AwaitingMerge,
}

impl TaskStatus {
    /// States in which the task is parked behind a SUPERVISOR action: the
    /// worker is done or stopped and cannot proceed on its own (cas-f02b).
    ///
    /// Unlike a transient transition, a task can sit in one of these for a long
    /// time and keep accruing writes while it waits, so "is the task still
    /// here?" — not "is this the same write?" — is the right currency test for
    /// a notification about it.
    pub fn is_parked_awaiting_supervisor(self) -> bool {
        matches!(self, TaskStatus::AwaitingMerge | TaskStatus::Blocked)
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskStatus::Open => write!(f, "open"),
            TaskStatus::InProgress => write!(f, "in_progress"),
            TaskStatus::Blocked => write!(f, "blocked"),
            TaskStatus::Closed => write!(f, "closed"),
            TaskStatus::Cancelled => write!(f, "cancelled"),
            TaskStatus::AwaitingMerge => write!(f, "awaiting_merge"),
        }
    }
}

impl FromStr for TaskStatus {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("open") {
            Ok(TaskStatus::Open)
        } else if s.eq_ignore_ascii_case("in_progress")
            || s.eq_ignore_ascii_case("in-progress")
            || s.eq_ignore_ascii_case("inprogress")
        {
            Ok(TaskStatus::InProgress)
        } else if s.eq_ignore_ascii_case("blocked") {
            Ok(TaskStatus::Blocked)
        } else if s.eq_ignore_ascii_case("closed") {
            Ok(TaskStatus::Closed)
        } else if s.eq_ignore_ascii_case("cancelled") || s.eq_ignore_ascii_case("canceled") {
            Ok(TaskStatus::Cancelled)
        } else if s.eq_ignore_ascii_case("pending_supervisor_review")
            || s.eq_ignore_ascii_case("pending-supervisor-review")
        {
            // Legacy cloud/database rows are retained for compatibility but
            // are materialized into the surviving merge-waiting state.
            Ok(TaskStatus::AwaitingMerge)
        } else if s.eq_ignore_ascii_case("awaiting_merge")
            || s.eq_ignore_ascii_case("awaiting-merge")
        {
            Ok(TaskStatus::AwaitingMerge)
        } else {
            Err(TypeError::InvalidTaskStatus(s.to_string()))
        }
    }
}

/// Why a task reached a terminal state.
///
/// This is deliberately separate from [`TaskStatus`]: `Closed` answers
/// whether the lifecycle completed, while this value answers whether there is
/// a delivery to count or integrate. The nullable database column preserves
/// legacy rows; [`Task::effective_terminal_outcome`] derives their meaning at
/// read time without backfilling them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskTerminalOutcome {
    /// Ordinary work delivered through the commit/review/merge close gates.
    Delivered,
    /// A measured experiment completed negatively and was intentionally not
    /// merged under the structured supervisor receipt.
    NegativeResult,
    /// Successful report/artifact delivery intentionally excluded from code integration.
    EvidenceOnly,
    /// A human/supervisor decision completed the task without code delivery.
    Decision,
    /// Planned work ended without delivery. `superseded_by` may identify the
    /// PR, commit, or task that made this work unnecessary.
    Cancelled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        superseded_by: Option<String>,
    },
}

/// Type of task
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TaskType {
    /// Standard work item
    #[default]
    Task,
    /// Defect or problem
    Bug,
    /// New functionality
    Feature,
    /// Large work with subtasks
    Epic,
    /// Maintenance or cleanup
    Chore,
    /// Investigation or research (produces understanding, not code)
    Spike,
    /// Supervisor-owned promotion, rollout, or sign-off decision
    Gate,
}

impl fmt::Display for TaskType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskType::Task => write!(f, "task"),
            TaskType::Bug => write!(f, "bug"),
            TaskType::Feature => write!(f, "feature"),
            TaskType::Epic => write!(f, "epic"),
            TaskType::Chore => write!(f, "chore"),
            TaskType::Spike => write!(f, "spike"),
            TaskType::Gate => write!(f, "gate"),
        }
    }
}

impl FromStr for TaskType {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("task") {
            Ok(TaskType::Task)
        } else if s.eq_ignore_ascii_case("bug") {
            Ok(TaskType::Bug)
        } else if s.eq_ignore_ascii_case("feature") {
            Ok(TaskType::Feature)
        } else if s.eq_ignore_ascii_case("epic") {
            Ok(TaskType::Epic)
        } else if s.eq_ignore_ascii_case("chore") {
            Ok(TaskType::Chore)
        } else if s.eq_ignore_ascii_case("spike") {
            Ok(TaskType::Spike)
        } else if s.eq_ignore_ascii_case("gate") {
            Ok(TaskType::Gate)
        } else {
            Err(TypeError::Parse(format!("invalid task type: {s}")))
        }
    }
}

/// Recorded reversibility declaration. This is metadata, never a merge gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskDoor {
    OneWay,
    TwoWay,
}

impl fmt::Display for TaskDoor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OneWay => "one-way",
            Self::TwoWay => "two-way",
        })
    }
}

impl FromStr for TaskDoor {
    type Err = TypeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "one-way" => Ok(Self::OneWay),
            "two-way" => Ok(Self::TwoWay),
            other => Err(TypeError::Parse(format!(
                "invalid task door: {other}; expected one-way or two-way"
            ))),
        }
    }
}

/// Declared delivery risk for a task. The declaration is intentionally a
/// small, closed vocabulary so close gates can require the matching proof
/// without parsing free-form task prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskRisk {
    /// The task can affect multiple source ownership/modules and needs a
    /// proof target for each touched module.
    #[serde(rename = "blast-radius")]
    BlastRadius,
    /// The task needs a platform-specific proof.
    Platform,
    /// The task needs a repeated whole-target parallel-load proof.
    Concurrency,
    /// No additional risk-specific proof is required.
    None,
}

impl fmt::Display for TaskRisk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BlastRadius => "blast-radius",
            Self::Platform => "platform",
            Self::Concurrency => "concurrency",
            Self::None => "none",
        })
    }
}

impl FromStr for TaskRisk {
    type Err = TypeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "blast-radius" | "blast_radius" => Ok(Self::BlastRadius),
            "platform" => Ok(Self::Platform),
            "concurrency" => Ok(Self::Concurrency),
            "none" => Ok(Self::None),
            other => Err(TypeError::Parse(format!(
                "invalid task risk: {other}; expected blast-radius, platform, concurrency, or none"
            ))),
        }
    }
}

impl TaskRisk {
    /// Parse the comma-separated public task declaration and reject empty,
    /// duplicate, and mutually-exclusive values.
    pub fn parse_csv(value: &str) -> Result<Vec<Self>, String> {
        let mut risks = Vec::new();
        for raw in value.split(',') {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let risk = raw.parse::<Self>().map_err(|error| error.to_string())?;
            if risks.contains(&risk) {
                return Err(format!("duplicate task risk `{risk}`"));
            }
            risks.push(risk);
        }
        if risks.is_empty() {
            return Err("task risk must name at least one value".to_string());
        }
        if risks.len() > 1 && risks.contains(&Self::None) {
            return Err("task risk `none` cannot be combined with another risk".to_string());
        }
        Ok(risks)
    }
}

/// Execution depth of a task (EPIC cas-1255 — per-task speed mode).
///
/// Controls the speed-vs-rigor tradeoff for feel-driven iteration. `Deep`
/// is the default and preserves full execution rigor; `Light` signals a
/// fast, feel-driven pass. Rows created before this field existed read back
/// as `Deep` (NULL maps to the default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TaskDepth {
    /// Full execution rigor (default)
    #[default]
    Deep,
    /// Fast, feel-driven pass
    Light,
}

/// How a factory worker delivers its committed branch.
///
/// `PushBranch` preserves the normal remote-branch/PR flow. `LocalMerge` is
/// an operator-selected session mode: workers commit locally and the
/// supervisor merges their factory branch from the shared local repository.
/// The default keeps legacy task rows and non-factory work unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    /// Publish the worker branch to the configured origin as usual.
    #[default]
    PushBranch,
    /// Keep the worker branch local; the supervisor performs the merge.
    LocalMerge,
}

impl fmt::Display for DeliveryMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PushBranch => write!(f, "push_branch"),
            Self::LocalMerge => write!(f, "local_merge"),
        }
    }
}

impl FromStr for DeliveryMode {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("push_branch") || s.eq_ignore_ascii_case("push-branch") {
            Ok(Self::PushBranch)
        } else if s.eq_ignore_ascii_case("local_merge") || s.eq_ignore_ascii_case("local-merge") {
            Ok(Self::LocalMerge)
        } else {
            Err(TypeError::Parse(format!("invalid delivery mode: {s}")))
        }
    }
}

impl fmt::Display for TaskDepth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskDepth::Deep => write!(f, "deep"),
            TaskDepth::Light => write!(f, "light"),
        }
    }
}

impl FromStr for TaskDepth {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("deep") {
            Ok(TaskDepth::Deep)
        } else if s.eq_ignore_ascii_case("light") {
            Ok(TaskDepth::Light)
        } else {
            Err(TypeError::Parse(format!("invalid task depth: {s}")))
        }
    }
}

/// Priority level (0 = highest, 4 = lowest)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub struct Priority(pub i32);

impl Priority {
    pub const CRITICAL: Priority = Priority(0);
    pub const HIGH: Priority = Priority(1);
    pub const MEDIUM: Priority = Priority(2);
    pub const LOW: Priority = Priority(3);
    pub const BACKLOG: Priority = Priority(4);

    pub fn label(&self) -> &'static str {
        match self.0 {
            0 => "P0 (critical)",
            1 => "P1 (high)",
            2 => "P2 (medium)",
            3 => "P3 (low)",
            _ => "P4 (backlog)",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "P{}", self.0)
    }
}

impl From<i32> for Priority {
    fn from(v: i32) -> Self {
        Priority(v.clamp(0, 4))
    }
}

/// Portable repository binding for lifecycle mutations.
///
/// Canonical checkout/common-dir paths are deliberately absent: those are
/// host-local runtime evidence, not sync-safe task identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkTarget {
    pub repo_selector: String,
    pub target_branch: String,
}

/// Portable evidence identifying the repository/ref scope selected for a
/// close-time executable gate. Host-local paths are intentionally excluded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreCloseHookEvidence {
    pub repo_selector: String,
    pub target_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_tip: Option<String>,
}

/// Durable receipt for a supervisor-authorized measured negative result.
///
/// The referenced experimental delivery was deliberately not merged. This
/// receipt therefore tells parent-epic merge accounting that the child has no
/// delivery to integrate while preserving the evidence needed to audit that
/// exceptional decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NegativeResultEvidence {
    pub artifact_path: String,
    pub reference: String,
    pub rationale: String,
    pub supervisor_id: String,
    pub supervisor_name: String,
}

/// Audited successful evidence delivery that does not enter code integration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EvidenceOnlyEvidence {
    pub artifact_path: String,
    pub reference: String,
    pub rationale: String,
    pub supervisor_id: String,
    pub supervisor_name: String,
    pub commit_sha: String,
    pub base_sha: String,
    pub paths: Vec<String>,
}

/// Supervisor-pinned integration batch carrying one parked delivery. The batch
/// remains awaiting merge until its aggregate delta lands on the task target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationBatchEvidence {
    pub branch: String,
    pub tip: String,
    pub base: String,
    pub delivered_head: String,
    pub supervisor_id: String,
    pub recorded_at: DateTime<Utc>,
}

/// One supervisor decision authorizing one registered worker to start a peer's child.
/// Removed by the successful start, or invalidated by a new assignment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SplitTakeoverAuthorization {
    pub split_id: String,
    pub worker_id: String,
    pub supervisor_id: String,
    pub reason: String,
}

/// Server-captured graph boundary for a worker starting a task on a reused
/// lane. The base belongs to the preceding work, never to this task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FactoryBranchStart {
    pub work_target: WorkTarget,
    pub assignee: String,
    pub branch: String,
    pub base_sha: String,
}

/// Immutable upstream import approved by an authenticated request_changes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthorizedMergeSource {
    pub commit: String,
    pub supervisor_id: String,
    pub work_target: WorkTarget,
}

/// Host where a recorded epic lane was bound to its task. Diagnostic provenance
/// only: current publication is always observed from Git, never from this row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpicBranchOrigin {
    pub branch: String,
    pub host: String,
    /// Stable source identity; legacy records fall back to their host label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// Live origin observation for one delivery; branch identity alone is not a push receipt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublishedDelivery {
    pub branch: String,
    pub commit: String,
    pub work_target: Option<WorkTarget>,
    pub delivery_cycle: u32,
    pub observed_at: DateTime<Utc>,
}

/// The fork point of one delivery from its target, measured before it landed.
/// Landing moves the target over `tip`, so Git alone cannot recover it later.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliveryBoundary {
    pub target_branch: String,
    pub base: String,
    pub tip: String,
}

/// CI evidence under which a published factory merge was admitted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeCiAdmission {
    #[default]
    Green,
    Advisory,
    Override,
}

impl MergeCiAdmission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Advisory => "advisory",
            Self::Override => "override",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Advisory => "advisory (unconfirmed)",
            Self::Override => "override",
        }
    }
}

/// Deliverables and durable lifecycle evidence for a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceClaimOverride {
    pub source_key: String,
    pub supervisor_id: String,
    pub reason: String,
}

/// Operator-selected timing for an epic's discretionary QA walks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QaWalkCadence {
    #[default]
    PerRelease,
    FinalOnly,
}

impl fmt::Display for QaWalkCadence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::PerRelease => "per_release",
            Self::FinalOnly => "final_only",
        })
    }
}

impl FromStr for QaWalkCadence {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "per_release" => Ok(Self::PerRelease),
            "final_only" => Ok(Self::FinalOnly),
            _ => Err("expected per_release or final_only"),
        }
    }
}

/// Deliverables and durable lifecycle data for a task.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct TaskDeliverables {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qa_walk_cadence: Option<QaWalkCadence>,

    /// Dataset, model-eval thresholds, measurements and bound run-log receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_eval: Option<Value>,

    /// Measured Epic/Gate target and receipt. Validated by the outcome service;
    /// kept in existing JSON deliverables so legacy rows need no migration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_outcome: Option<Value>,

    /// Sync-safe origin for an unpublished lane; no host-local checkout path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_branch_origin: Option<EpicBranchOrigin>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_takeover: Option<SplitTakeoverAuthorization>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_claim_override: Option<SourceClaimOverride>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_batch: Option<IntegrationBatchEvidence>,

    /// Portable repository/branch binding used by close, verification, and
    /// worktree mutations. Legacy JSON defaults to no explicit binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_target: Option<WorkTarget>,

    /// A supervisor explicitly corrected this target. Matching an epic's
    /// default branch no longer makes this binding implicitly inherited.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub work_target_pinned: bool,

    /// Targets this task was bound to before its current one, oldest first.
    /// The task store appends on every retarget, so no caller can skip it.
    /// History reachable from a prior release-train or epic target is gated
    /// upstream, not another task's foreign work (GH #1442, cas-faa9).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_work_targets: Vec<WorkTarget>,

    /// cas-3b42: a live supervisor cleared this no-code task's code target
    /// (`proof_scope_fix target_repo=""`). Only then is the task's work
    /// target absent by review rather than by default, so only commits that
    /// name the task count as its own (GH #1167). A task that never had a
    /// work target keeps the cas-2387 rule: unnamed lane work may be its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub work_target_cleared: bool,

    /// Last successfully selected close-hook scope. This is sync-safe audit
    /// evidence, not an authoritative host-local path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_close_hook: Option<PreCloseHookEvidence>,

    /// Supervisor-authorized measured negative result. Legacy task JSON
    /// defaults to no negative-result receipt; the field is cleared whenever
    /// a closed task is reopened into a fresh work cycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative_result: Option<NegativeResultEvidence>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_only: Option<EvidenceOnlyEvidence>,

    /// Files changed (excluding deletions)
    #[serde(default)]
    pub files_changed: Vec<String>,

    /// Where `files_changed` was measured from when Cassy parked the delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_boundary: Option<DeliveryBoundary>,

    /// Commit hash created during auto-commit (if any)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_hash: Option<String>,
    /// Merge commit hash for associated worktree (if any)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    /// Pull request number discovered for a parked factory delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_pr_number: Option<u64>,
    /// Merge commit reported by GitHub for the parked delivery pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_pr_merge_commit: Option<String>,
    /// Time the daemon first observed the delivery pull request as merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_pr_merged_at: Option<DateTime<Utc>>,
    /// Persisted review envelope captured on verification-jail close so a later
    /// supervisor close can forward the prior code-review outcome without
    /// re-running the gate. Serialized as a JSON string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_envelope: Option<String>,
    /// cas-4b3f/cas-3d37: the worker's `factory/<assignee>` branch commit SHA,
    /// captured after successful commits and, as a fallback, the first time
    /// the close-time merge-state guard rejects with "MERGE REQUIRED". Anchors
    /// later merge-state checks to THIS task's own work instead of live HEAD.
    ///
    /// Without this anchor, a worker who starts a second task on the same
    /// `factory/<assignee>` branch before the first task's commits are merged
    /// re-strands the first task on every retry: branch HEAD now includes the
    /// second task's unmerged commits, so the gate can't tell "this task's own
    /// work is still unmerged" from "a *later* task's work is unmerged" and
    /// rejects the first task's close even after its commits landed on the
    /// parent branch. See BUG-close-guard-branch-head-not-task-commits.md.
    ///
    /// The worker PostToolUse hook refreshes this to the full SHA after each
    /// successful commit. The merge-required close path also records it as a
    /// fallback for commits made before commit-time capture existed.
    ///
    /// Stored as JSON inside the existing `deliverables` column (no migration
    /// needed — serde `default` keeps old rows deserializing as `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factory_branch_anchor: Option<String>,

    /// Recorded after start reconciles the lane, preserved across resumes.
    /// Descendants establish task identity without commit-message conventions;
    /// close still rejects explicit foreign work after this boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factory_branch_start: Option<FactoryBranchStart>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorized_merge_sources: Vec<AuthorizedMergeSource>,

    /// Commit anchors from prior delivery cycles. `request_changes` clears
    /// `factory_branch_anchor` so a new cycle cannot reuse it as an active
    /// merge proof, but the declined commits remain this task's work and must
    /// stay attributable when a later lease starts after their commit time.
    ///
    /// This is task identity only; close never treats these historical tips as
    /// an active anchor. They are checked for current target ancestry through
    /// the live factory branch and the normal merge-state gate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub historical_factory_branch_anchors: Vec<String>,

    /// Tips explicitly declined by request_changes, separate from ordinary
    /// reopen/history retention. None preserves legacy rows' conservative
    /// history-as-declined interpretation; Some (including empty) records
    /// that subsequent history has an explicit review disposition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declined_factory_branch_anchors: Option<Vec<String>>,

    /// cas-50b2: the delivery cycle request-changes or a reopen last
    /// started (0 until one does). It travels with the row, so every machine
    /// numbers the task's `DeliveryCycle` rows the same way.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub delivery_cycle: u32,

    /// One automatic repair after a blocking rejection, carried across its corrective
    /// delivery cycle and Cloud sync. Manual request-changes starts a new budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premerge_repair: Option<PremergeRepair>,

    /// cas-a844: the `factory/<assignee>` branch name recorded alongside
    /// `factory_branch_anchor` at commit time, with MERGE REQUIRED parking as
    /// a fallback. `factory_branch_anchor` is only useful if you already know
    /// which branch to resolve it against; when the original assignee is
    /// lost (fleet restart, reassignment), the branch name itself is the
    /// only thing that still points at the orphaned commits. Commit-time
    /// capture records the first branch but never overwrites a different
    /// existing value; the anchor itself continues to refresh for new work.
    /// Merge parking follows the same preservation rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_branch: Option<String>,

    /// Successful live origin read at park. Missing or mismatched evidence is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_delivery: Option<PublishedDelivery>,

    /// cas-e33f (GH #1004): `factory/<assignee>` branches of the agents that
    /// held this task before a transfer or reassignment, oldest first. The
    /// close gate measures the current assignee's own branch; after a
    /// handoff to a supervisor that branch usually does not exist, and the
    /// task's commits live on one of these instead. Identity evidence only —
    /// never delivery authority on its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoff_branches: Vec<String>,

    /// cas-a844: set when a supervisor `worktree_merge` attempt against this
    /// task's parked branch fails with an actual git merge conflict (as
    /// opposed to simply "not merged yet"). Distinguishes a clean
    /// `awaiting_merge` (mergeable, just queued for the supervisor) from a
    /// conflicted one (NOT complete, needs a worker to resolve it) — the two
    /// used to be indistinguishable in task status output.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge_conflicted: bool,

    /// cas-eda0: the worker's close reason as written when this delivery
    /// parked for merge. Cassy reuses it verbatim when it closes the task
    /// itself after the merge, so no worker turn is needed to restate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_close_reason: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_delivery_close_intent: Option<NoDeliveryCloseIntent>,

    /// cas-eda0: target tip of the `worktree_merge` that landed this parked
    /// delivery. Admission is recorded separately; old records read as green.
    /// Its presence hands the close
    /// retry to Cassy: an approved verdict closes the task without waking
    /// the worker. Cleared with the park on reopen or conflict rework.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub green_merge_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_ci_admission: Option<MergeCiAdmission>,
    /// cas-c8ae: the approved pre-merge verdict for this delivery. It travels
    /// with the task row, so a release cut on another machine of the project
    /// can admit a member reviewed elsewhere. Bound to its delivery cycle and
    /// reviewed anchor; a reopen starts a new cycle and voids it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub premerge_approval: Option<PortablePremergeApproval>,
    /// cas-289b: the worker's passing capped test receipts at the parked tip.
    /// Receipt files stay on the machine that ran them; these travel with the
    /// task row, so a close on another machine can count them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_receipts: Vec<PortableTestReceipt>,
    /// The receipt of each `platform_proof` note, recorded as the note is written.
    /// Close reads these, never the rendered timeline text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platform_proofs: Vec<String>,
}

/// Dispatch-bound automatic repair authority, never inferred from note text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PremergeRepair {
    pub dispatch_id: String,
    pub rejected_anchor: String,
    pub repair_cycle: u32,
    /// [`acceptance_digest`] of the criteria the rejected review judged. A
    /// supervisor decision attesting a different digest is the amendment that
    /// reopens the same tip; receipts minted without one cannot be amended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
}

/// Identity of a task's acceptance criteria, for telling an amendment from a restatement.
pub fn acceptance_digest(criteria: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(criteria.trim().as_bytes()))
}

/// An approved pre-merge verdict carried on its task (cas-c8ae).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortablePremergeApproval {
    pub verdict_id: String,
    pub dispatch_id: String,
    /// The exact delivery commit the approved review covered.
    pub approved_anchor: String,
    /// `TaskDeliverables::delivery_cycle` when the verdict was recorded.
    pub delivery_cycle: u32,
}

/// A passing capped targeted-test receipt carried on its task (cas-289b).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortableTestReceipt {
    /// The delivered tip the receipt proves.
    pub head: String,
    /// The commit the run tested: `head`, or an ancestor whose later commits
    /// changed no proof inputs (checked on the minting machine).
    pub tested_head: String,
    pub package: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<std::path::PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    pub filter: String,
    pub count: u64,
    /// SHA-256 of the minting `filter`, a newline, `passing_run`, and a NUL-delimited workspace when present.
    pub log_sha256: String,
    /// The run's nextest PASS and Summary lines from its selected-test log,
    /// so the receiving machine can check the run passed this filter.
    #[serde(default)]
    pub passing_run: String,
    /// Worker claims decoded and validated by the receiving capped-proof consumer.
    /// Empty `package` denotes adapter-only evidence, never Rust crate coverage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stability: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widened: Option<serde_json::Value>,
    /// Present when a batch candidate ran the tests, or a failed batch was split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<serde_json::Value>,
}

/// A no-delivery or portable no-code close waiting on one exact verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoDeliveryCloseIntent {
    pub dispatch_id: String,
    pub reason: String,
    pub assignee: Option<String>,
    /// Present for an ordinary no-code close; absent retains the explicit
    /// no_delivery declaration used by older intents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_code_proof: Option<String>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// The object-shaped representation used by current task payloads.
///
/// This stays separate from [`TaskDeliverables`] so its custom deserializer
/// can decode the legacy JSON-string representation without recursively
/// invoking itself.
#[derive(Debug, Deserialize)]
struct TaskDeliverablesObject {
    #[serde(default)]
    qa_walk_cadence: Option<QaWalkCadence>,
    #[serde(default)]
    model_eval: Option<Value>,
    #[serde(default)]
    phase_outcome: Option<Value>,
    #[serde(default)]
    epic_branch_origin: Option<EpicBranchOrigin>,
    #[serde(default)]
    split_takeover: Option<SplitTakeoverAuthorization>,
    #[serde(default)]
    source_claim_override: Option<SourceClaimOverride>,
    #[serde(default)]
    integration_batch: Option<IntegrationBatchEvidence>,
    #[serde(default)]
    work_target: Option<WorkTarget>,
    #[serde(default)]
    work_target_pinned: bool,
    #[serde(default)]
    prior_work_targets: Vec<WorkTarget>,
    #[serde(default)]
    work_target_cleared: bool,
    #[serde(default)]
    pre_close_hook: Option<PreCloseHookEvidence>,
    #[serde(default)]
    negative_result: Option<NegativeResultEvidence>,
    #[serde(default)]
    evidence_only: Option<EvidenceOnlyEvidence>,
    #[serde(default)]
    files_changed: Vec<String>,
    #[serde(default)]
    delivery_boundary: Option<DeliveryBoundary>,
    #[serde(default)]
    commit_hash: Option<String>,
    #[serde(default)]
    merge_commit: Option<String>,
    #[serde(default)]
    delivery_pr_number: Option<u64>,
    #[serde(default)]
    delivery_pr_merge_commit: Option<String>,
    #[serde(default)]
    delivery_pr_merged_at: Option<DateTime<Utc>>,
    #[serde(default)]
    review_envelope: Option<String>,
    #[serde(default)]
    factory_branch_anchor: Option<String>,
    #[serde(default)]
    factory_branch_start: Option<FactoryBranchStart>,
    #[serde(default)]
    authorized_merge_sources: Vec<AuthorizedMergeSource>,
    #[serde(default)]
    historical_factory_branch_anchors: Vec<String>,
    #[serde(default)]
    declined_factory_branch_anchors: Option<Vec<String>>,
    #[serde(default)]
    delivery_cycle: u32,
    #[serde(default)]
    premerge_repair: Option<PremergeRepair>,
    #[serde(default)]
    parked_branch: Option<String>,
    #[serde(default)]
    published_delivery: Option<PublishedDelivery>,
    #[serde(default)]
    handoff_branches: Vec<String>,
    #[serde(default)]
    merge_conflicted: bool,
    #[serde(default)]
    parked_close_reason: Option<String>,
    #[serde(default)]
    no_delivery_close_intent: Option<NoDeliveryCloseIntent>,
    #[serde(default)]
    green_merge_commit: Option<String>,
    #[serde(default)]
    merge_ci_admission: Option<MergeCiAdmission>,
    #[serde(default)]
    premerge_approval: Option<PortablePremergeApproval>,
    #[serde(default)]
    test_receipts: Vec<PortableTestReceipt>,
    #[serde(default)]
    platform_proofs: Vec<String>,
}

impl From<TaskDeliverablesObject> for TaskDeliverables {
    fn from(value: TaskDeliverablesObject) -> Self {
        Self {
            qa_walk_cadence: value.qa_walk_cadence,
            model_eval: value.model_eval,
            phase_outcome: value.phase_outcome,
            epic_branch_origin: value.epic_branch_origin,
            split_takeover: value.split_takeover,
            source_claim_override: value.source_claim_override,
            integration_batch: value.integration_batch,
            work_target: value.work_target,
            work_target_pinned: value.work_target_pinned,
            prior_work_targets: value.prior_work_targets,
            work_target_cleared: value.work_target_cleared,
            pre_close_hook: value.pre_close_hook,
            negative_result: value.negative_result,
            evidence_only: value.evidence_only,
            files_changed: value.files_changed,
            delivery_boundary: value.delivery_boundary,
            commit_hash: value.commit_hash,
            merge_commit: value.merge_commit,
            delivery_pr_number: value.delivery_pr_number,
            delivery_pr_merge_commit: value.delivery_pr_merge_commit,
            delivery_pr_merged_at: value.delivery_pr_merged_at,
            review_envelope: value.review_envelope,
            factory_branch_anchor: value.factory_branch_anchor,
            factory_branch_start: value.factory_branch_start,
            authorized_merge_sources: value.authorized_merge_sources,
            historical_factory_branch_anchors: value.historical_factory_branch_anchors,
            declined_factory_branch_anchors: value.declined_factory_branch_anchors,
            delivery_cycle: value.delivery_cycle,
            premerge_repair: value.premerge_repair,
            parked_branch: value.parked_branch,
            published_delivery: value.published_delivery,
            handoff_branches: value.handoff_branches,
            merge_conflicted: value.merge_conflicted,
            parked_close_reason: value.parked_close_reason,
            no_delivery_close_intent: value.no_delivery_close_intent,
            green_merge_commit: value.green_merge_commit,
            merge_ci_admission: value.merge_ci_admission,
            premerge_approval: value.premerge_approval,
            test_receipts: value.test_receipts,
            platform_proofs: value.platform_proofs,
        }
    }
}

impl<'de> Deserialize<'de> for TaskDeliverables {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let value = match value {
            // cas-6980: Phase-2 row copies encoded the SQLite JSON text as a
            // JSON string. Decode that one legacy layer, then continue
            // through the same strict object parser as current payloads.
            Value::String(encoded) => serde_json::from_str(&encoded).map_err(|error| {
                serde::de::Error::custom(format!("invalid stringified deliverables: {error}"))
            })?,
            value => value,
        };
        serde_json::from_value::<TaskDeliverablesObject>(value)
            .map(Into::into)
            .map_err(serde::de::Error::custom)
    }
}

/// Maximum serialized size of hand-written task resume fields. Automatic
/// qa_impact has a separate bounded allowance; neither is a transcript.
pub const TASK_EXECUTION_STATE_MAX_BYTES: usize = 16 * 1024;
// Full diff impact can exceed the hand-written resume-state budget. Keep a
// separate finite allowance so large owned diffs retain all journey matches.
const TASK_QA_IMPACT_MAX_BYTES: usize = 1024 * 1024;
const TASK_EXECUTION_STATE_MAX_STRING_BYTES: usize = 2 * 1024;
const TASK_EXECUTION_STATE_MAX_ARRAY_ITEMS: usize = 256;

/// Explicit non-dependency reason a blocked task must remain held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBlockedHold {
    pub reason: String,
    pub who: String,
    pub when: DateTime<Utc>,
}

/// GH #2278: a supervisor's hold on one parked delivery for an external
/// review. It names who owes the next step and lapses at `until` or when the
/// delivery is re-parked at another `anchor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskMergeHold {
    pub owner: String,
    pub reason: String,
    pub until: DateTime<Utc>,
    /// The supervisor that recorded the hold.
    pub supervisor: String,
    /// The parked delivery anchor the hold covers.
    pub anchor: String,
}

impl TaskMergeHold {
    /// The hold recorded in a task's execution `state`, if it is readable.
    pub fn recorded(state: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(state.get("merge_hold")?.clone()).ok()
    }

    /// Whether this hold still covers `task`'s parked delivery at `now`. A
    /// lapse, or a re-park at another anchor, makes it actionable again.
    pub fn covers(&self, task: &Task, now: DateTime<Utc>) -> bool {
        self.until > now
            && task.deliverables.factory_branch_anchor.as_deref() == Some(self.anchor.as_str())
    }
}

/// Supervisor ownership of an unchanged worker blocker. The ask is a bounded
/// fingerprint, not a second copy of the conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskAnsweredBlocker {
    pub worker: String,
    pub supervisor: String,
    pub reason: String,
    pub ask: Option<String>,
    #[serde(default)]
    pub message_id: i64,
    /// A supervisor task decision can own the wait without a queued message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_event_id: Option<i64>,
}

/// Latest close gate, with a specific identity or the close_gate fallback,
/// bound to the task inputs it refused.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCloseRefusal {
    pub code: String,
    pub next_action: String,
    pub operator_action_required: bool,
    pub input_digest: String,
}

const TASK_EXECUTION_STATE_FIELDS: &[&str] = &[
    "phase",
    "receipts",
    "files_touched",
    "decisions",
    "next_step",
    "blocked_hold",
    "merge_hold",
    "answered_blocker",
    "blocker_ask",
    "qa_impact",
    "close_refusal",
    "class_audit",
    "failing_tests",
];

/// Apply and validate one structured task execution-state merge patch.
///
/// The state is deliberately sparse: omitted fields stay omitted and a null
/// patch value deletes that field. Arrays are replaced as a unit, which keeps
/// patch semantics deterministic and bounded while allowing workers to report
/// their complete current receipt/file/decision set at a milestone.
pub fn merge_task_execution_state_patch(current: &Value, patch: &Value) -> Result<Value, String> {
    validate_task_execution_state(current)?;
    let patch_object = patch
        .as_object()
        .ok_or_else(|| "execution state patch must be a JSON object".to_string())?;
    let mut merged = current
        .as_object()
        .cloned()
        .ok_or_else(|| "stored execution state must be a JSON object".to_string())?;

    for (field, value) in patch_object {
        if !TASK_EXECUTION_STATE_FIELDS.contains(&field.as_str()) {
            return Err(format!(
                "unknown execution state field '{field}'; allowed fields: {}",
                TASK_EXECUTION_STATE_FIELDS.join(", ")
            ));
        }
        if value.is_null() {
            merged.remove(field);
        } else {
            validate_task_execution_state_field(field, value)?;
            merged.insert(field.clone(), value.clone());
        }
    }

    let result = Value::Object(merged);
    validate_task_execution_state(&result)?;
    Ok(result)
}

/// Validate known stored execution-state fields without changing the object.
/// Additive fields from newer runtimes remain readable and are preserved by
/// merge patches. Patch authors still use the explicit allowlist above, and
/// unknown stored data remains subject to the total resume-state size limit.
pub fn validate_task_execution_state(state: &Value) -> Result<(), String> {
    let object = state
        .as_object()
        .ok_or_else(|| "execution state must be a JSON object".to_string())?;
    for (field, value) in object {
        if !TASK_EXECUTION_STATE_FIELDS.contains(&field.as_str()) {
            continue;
        }
        if value.is_null() {
            return Err(format!(
                "execution state field '{field}' must be deleted, not stored as null"
            ));
        }
        validate_task_execution_state_field(field, value)?;
    }
    let mut resume = object.clone();
    resume.remove("qa_impact");
    let encoded = serde_json::to_vec(&resume)
        .map_err(|error| format!("failed to encode execution state: {error}"))?;
    if encoded.len() > TASK_EXECUTION_STATE_MAX_BYTES {
        return Err(format!(
            "execution state exceeds the {}-byte limit",
            TASK_EXECUTION_STATE_MAX_BYTES
        ));
    }
    Ok(())
}

fn validate_task_execution_state_field(field: &str, value: &Value) -> Result<(), String> {
    match field {
        "phase" | "next_step" | "blocker_ask" | "class_audit" => validate_state_string(field, value),
        "files_touched" | "decisions" | "failing_tests" => validate_state_string_array(field, value),
        "receipts" => {
            let receipts = value
                .as_array()
                .ok_or_else(|| format!("execution state field '{field}' must be an array"))?;
            if receipts.len() > TASK_EXECUTION_STATE_MAX_ARRAY_ITEMS {
                return Err(format!(
                    "execution state field '{field}' has too many items (maximum {})",
                    TASK_EXECUTION_STATE_MAX_ARRAY_ITEMS
                ));
            }
            for (index, receipt) in receipts.iter().enumerate() {
                let object = receipt
                    .as_object()
                    .ok_or_else(|| format!("execution state receipt {index} must be an object"))?;
                let command = object
                    .get("command")
                    .ok_or_else(|| format!("execution state receipt {index} requires command"))?;
                validate_state_string(&format!("receipt {index} command"), command)?;
                let exit_status = object.get("exit_status").ok_or_else(|| {
                    format!("execution state receipt {index} requires exit_status")
                })?;
                if !exit_status.is_i64() && !exit_status.is_u64() {
                    return Err(format!(
                        "execution state receipt {index} exit_status must be an integer"
                    ));
                }
                if object.len() != 2 {
                    return Err(format!(
                        "execution state receipt {index} only allows command and exit_status"
                    ));
                }
            }
            Ok(())
        }
        "qa_impact" => {
            let impact = value
                .as_object()
                .ok_or_else(|| "qa_impact must be an object".to_string())?;
            if impact.get("version").and_then(Value::as_u64) != Some(1)
                || !impact
                    .get("head_sha")
                    .and_then(Value::as_str)
                    .is_some_and(|head| {
                        head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                || !impact.get("registry").is_some_and(Value::is_object)
            {
                return Err(
                    "qa_impact requires version=1, a full head_sha and registry metadata".into(),
                );
            }
            let journeys = impact
                .get("journeys")
                .and_then(Value::as_array)
                .ok_or_else(|| "qa_impact requires a journeys array".to_string())?;
            for journey in journeys {
                if !journey
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.trim().is_empty())
                    || !matches!(
                        journey.get("status").and_then(Value::as_str),
                        Some("live" | "dark" | "dead")
                    )
                {
                    return Err("qa_impact journeys require an id and live/dark/dead status".into());
                }
            }
            if serde_json::to_vec(value)
                .map_err(|error| error.to_string())?
                .len()
                > TASK_QA_IMPACT_MAX_BYTES
            {
                return Err(format!(
                    "qa_impact exceeds the {TASK_QA_IMPACT_MAX_BYTES}-byte limit"
                ));
            }
            Ok(())
        }
        "close_refusal" => {
            let refusal: TaskCloseRefusal = serde_json::from_value(value.clone())
                .map_err(|error| format!("invalid close_refusal: {error}"))?;
            if refusal.input_digest.len() != 64
                || !refusal.input_digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err("close_refusal requires a full input_digest".into());
            }
            for (field, text) in [("code", refusal.code), ("next_action", refusal.next_action)] {
                if text.trim().is_empty() {
                    return Err(format!("close_refusal requires {field}"));
                }
                validate_state_string(field, &Value::String(text))?;
            }
            Ok(())
        }
        "answered_blocker" => {
            let receipt: TaskAnsweredBlocker = serde_json::from_value(value.clone())
                .map_err(|e| format!("invalid answered_blocker: {e}"))?;
            let message = receipt.message_id > 0 && receipt.decision_event_id.is_none();
            let decision = receipt.message_id == 0 && receipt.decision_event_id.is_some_and(|id| id > 0);
            if !(message || decision) || receipt.worker.is_empty() || receipt.supervisor.is_empty() || receipt.reason.is_empty() {
                return Err("answered_blocker requires worker, supervisor, reason and exactly one positive message_id or decision_event_id".into());
            }
            for (field, text) in [("worker", receipt.worker), ("supervisor", receipt.supervisor),
                ("reason", receipt.reason), ("ask", receipt.ask.unwrap_or_default())] {
                validate_state_string(field, &Value::String(text))?;
            }
            Ok(())
        }
        "blocked_hold" => {
            let hold: TaskBlockedHold = serde_json::from_value(value.clone()).map_err(|error| {
                format!("execution state field 'blocked_hold' is invalid: {error}")
            })?;
            if hold.reason.trim().is_empty() {
                return Err("execution state field 'blocked_hold.reason' must not be empty".into());
            }
            if hold.who.trim().is_empty() {
                return Err("execution state field 'blocked_hold.who' must not be empty".into());
            }
            validate_state_string("blocked_hold.reason", &Value::String(hold.reason))?;
            validate_state_string("blocked_hold.who", &Value::String(hold.who))
        }
        "merge_hold" => {
            let hold: TaskMergeHold = serde_json::from_value(value.clone())
                .map_err(|error| format!("invalid merge_hold: {error}"))?;
            if !(hold.anchor.len() == 40 && hold.anchor.bytes().all(|byte| byte.is_ascii_hexdigit())) {
                return Err("merge_hold requires a full anchor".into());
            }
            for (field, text) in [("owner", hold.owner), ("reason", hold.reason), ("supervisor", hold.supervisor)] {
                if text.trim().is_empty() {
                    return Err(format!("merge_hold requires {field}"));
                }
                validate_state_string(field, &Value::String(text))?;
            }
            Ok(())
        }
        _ => unreachable!("field checked against TASK_EXECUTION_STATE_FIELDS"),
    }
}

fn validate_state_string(field: &str, value: &Value) -> Result<(), String> {
    let string = value
        .as_str()
        .ok_or_else(|| format!("execution state field '{field}' must be a string"))?;
    if string.len() > TASK_EXECUTION_STATE_MAX_STRING_BYTES {
        return Err(format!(
            "execution state field '{field}' exceeds the {}-byte limit",
            TASK_EXECUTION_STATE_MAX_STRING_BYTES
        ));
    }
    Ok(())
}

fn validate_state_string_array(field: &str, value: &Value) -> Result<(), String> {
    let values = value
        .as_array()
        .ok_or_else(|| format!("execution state field '{field}' must be an array"))?;
    if values.len() > TASK_EXECUTION_STATE_MAX_ARRAY_ITEMS {
        return Err(format!(
            "execution state field '{field}' has too many items (maximum {})",
            TASK_EXECUTION_STATE_MAX_ARRAY_ITEMS
        ));
    }
    for (index, value) in values.iter().enumerate() {
        validate_state_string(&format!("{field}[{index}]"), value)?;
    }
    Ok(())
}

impl TaskDeliverables {
    /// Record `previous` as a prior target when this task now targets
    /// something else. Keeps order, never duplicates, ignores no-ops.
    pub fn record_prior_work_target(&mut self, previous: Option<&WorkTarget>) {
        let Some(previous) = previous else { return };
        if self.work_target.as_ref() != Some(previous)
            && !self.prior_work_targets.contains(previous)
        {
            self.prior_work_targets.push(previous.clone());
        }
    }

    /// cas-e33f: remember the branch of an agent handing this task off.
    /// Blank names and repeats are ignored so repeated transfers between the
    /// same agents do not grow the list.
    pub fn record_handoff_branch(&mut self, branch: &str) {
        let branch = branch.trim();
        if !branch.is_empty() && !self.handoff_branches.iter().any(|known| known == branch) {
            self.handoff_branches.push(branch.to_string());
        }
    }

    /// Record the delivery a fresh park (InProgress -> AwaitingMerge) is
    /// about: the branch the merge gate measured and its tip.
    ///
    /// cas-4b3f/cas-3d37: a commit-time anchor already recorded for this
    /// cycle is kept; otherwise the measured tip becomes the anchor.
    ///
    /// cas-a44a: a reopened, reassigned task still names the previous
    /// worker's `parked_branch`. When the gate measured a tip on a different
    /// branch, this park is a new delivery there: the parked branch and the
    /// anchor move to it, and the previous branch and anchor stay as handoff
    /// and historical records (cas-a844 ownership, cas-e33f handoffs). A park
    /// on the recorded branch, or one whose branch did not resolve, keeps the
    /// existing records.
    pub fn record_park(
        &mut self,
        measured_branch: Option<&str>,
        measured_tip: Option<&str>,
        assignee: Option<&str>,
    ) {
        let branch = measured_branch
            .map(|branch| branch.strip_prefix("origin/").unwrap_or(branch).to_string())
            .or_else(|| assignee.map(|assignee| format!("factory/{assignee}")));
        if let (Some(branch), Some(tip), Some(previous)) =
            (branch.as_deref(), measured_tip, self.parked_branch.clone())
            && previous != branch
        {
            self.record_handoff_branch(&previous);
            self.retain_factory_branch_anchor_as_history();
            self.mint_or_append(tip);
            self.parked_branch = Some(branch.to_string());
            return;
        }
        if self.factory_branch_anchor.is_none()
            && let Some(tip) = measured_tip
        {
            self.mint_or_append(tip);
        }
        if self.parked_branch.is_none() {
            self.parked_branch = branch;
        }
    }

    pub fn clear_target_proof(&mut self) {
        self.published_delivery = None;
        self.merge_conflicted = false;
        self.premerge_approval = None;
        self.merge_ci_admission = None;
        self.green_merge_commit = None;
        self.review_envelope = None;
        self.pre_close_hook = None;
    }

    /// cas-50b2: the only production setter of `factory_branch_anchor`.
    /// Persisting the task mints its `DeliveryCycle` row, or appends this tip
    /// to the current cycle (`SqliteTaskStore`). A new cycle starts only after
    /// request-changes or a reopen; every other anchor move appends.
    pub fn mint_or_append(&mut self, tip: &str) {
        self.factory_branch_anchor = Some(tip.to_string());
    }

    /// Move the active factory anchor out of close authority while retaining
    /// it as task-owned commit identity for later merge-gate attribution.
    ///
    /// Lifecycle recovery paths call this before reopening a delivery cycle.
    /// The anchor is never retained as active authority, and blank values are
    /// ignored so an empty recovery record cannot create identity.
    pub fn retain_factory_branch_anchor_as_history(&mut self) {
        self.integration_batch = None;
        let Some(anchor) = self.factory_branch_anchor.take() else {
            return;
        };
        let anchor = anchor.trim().to_string();
        if !anchor.is_empty() {
            self.declined_factory_branch_anchors
                .get_or_insert_with(|| self.historical_factory_branch_anchors.clone());
        }
        if !anchor.is_empty()
            && !self
                .historical_factory_branch_anchors
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&anchor))
        {
            self.historical_factory_branch_anchors.push(anchor);
        }
    }

    /// Explicit review rejection, unlike administrative recovery by reopen.
    pub fn decline_factory_branch_anchor(&mut self) {
        let anchor = self.factory_branch_anchor.clone();
        self.retain_factory_branch_anchor_as_history();
        if let Some(anchor) = anchor
            .map(|anchor| anchor.trim().to_string())
            .filter(|anchor| !anchor.is_empty())
        {
            let declined = self
                .declined_factory_branch_anchors
                .get_or_insert_with(Vec::new);
            if !declined
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&anchor))
            {
                declined.push(anchor);
            }
        }
    }

    pub fn declined_factory_anchors(&self) -> &[String] {
        self.declined_factory_branch_anchors
            .as_deref()
            .unwrap_or(&self.historical_factory_branch_anchors)
    }

    /// Whether a delivery is recorded: changed files, a commit, a merge, an
    /// anchor or an integration batch. It survives a deleted lane. A
    /// `parked_branch` alone only names a lane; it records no delivery.
    pub fn has_recorded_delivery(&self) -> bool {
        !self.files_changed.is_empty()
            || self.commit_hash.is_some()
            || self.merge_commit.is_some()
            || self.delivery_pr_merge_commit.is_some()
            || self.factory_branch_anchor.is_some()
            || !self.historical_factory_branch_anchors.is_empty()
            || self.integration_batch.is_some()
    }

    /// Missing admission predates the distinction and retains green semantics.
    pub fn effective_merge_ci_admission(&self) -> MergeCiAdmission {
        self.merge_ci_admission.unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A task (work item) tracked by CAS
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    /// Unique identifier (e.g., cas-a1b2)
    pub id: String,

    /// Storage scope (global or project)
    /// Project scope is the default for tasks
    #[serde(default)]
    pub scope: Scope,

    /// Canonical project identity that owns this task. Legacy rows may be
    /// `None` until the origin-project migration has been run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_project: Option<String>,

    /// Task title
    pub title: String,

    /// Problem statement, context (immutable after creation)
    #[serde(default)]
    pub description: String,

    /// Technical approach, architecture decisions
    #[serde(default)]
    pub design: String,

    /// Concrete deliverables checklist
    #[serde(default)]
    pub acceptance_criteria: String,

    /// Session handoff notes (COMPLETED/IN_PROGRESS/NEXT)
    #[serde(default)]
    pub notes: String,

    /// Current status
    #[serde(default)]
    pub status: TaskStatus,

    /// Priority level (0-4)
    #[serde(default)]
    pub priority: Priority,

    /// Type of task
    #[serde(default)]
    pub task_type: TaskType,

    /// Explicit delivery-risk declaration. Legacy rows deserialize as an
    /// empty list and are rejected only when a new task requires a declaration.
    #[serde(default)]
    pub risk: Vec<TaskRisk>,

    /// Optional reversibility declaration; recorded and displayed only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<TaskDoor>,

    /// Test modules/targets that must be covered by close-time proof for a
    /// blast-radius task.
    #[serde(default)]
    pub proof_targets: Vec<String>,

    /// Who is working on this
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,

    /// Exact verification dispatch this task reviews. This names evidence,
    /// never grants verdict authority. Ordinary workers cannot accept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_dispatch_id: Option<String>,

    /// Optional labels for categorization
    #[serde(default)]
    pub labels: Vec<String>,

    /// When the task was created
    pub created_at: DateTime<Utc>,

    /// When the task was last updated
    pub updated_at: DateTime<Utc>,

    /// When the task was closed (if closed)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<DateTime<Utc>>,

    /// Why the task was closed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,

    /// Typed terminal disposition. Legacy rows remain NULL and are interpreted
    /// read-side by `effective_terminal_outcome`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_outcome: Option<TaskTerminalOutcome>,

    /// Link to external tracker (GitHub, JIRA, etc.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,

    /// Content hash for deduplication
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,

    /// Git branch this task is scoped to (None = visible from all branches)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,

    /// Worktree this task was created in (for auto-cleanup)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<String>,

    /// Whether this task is awaiting verification before close
    /// When true, the agent is "jailed" - only task-verifier can run
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_verification: bool,

    /// Whether this task (epic) is awaiting worktree merge before close
    /// When true, the agent is "jailed" - only worktree-merger can run
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_worktree_merge: bool,

    /// Agent ID responsible for epic verification (supervisor in factory mode)
    /// When set, this agent (not the task closer) gets jailed for epic verification
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_verification_owner: Option<String>,

    /// Task deliverables captured on close
    #[serde(default, skip_serializing_if = "TaskDeliverables::is_empty")]
    pub deliverables: TaskDeliverables,

    /// Team ID this task belongs to (None = personal/not shared with team)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,

    /// Per-task team-promotion override (T5). See `Rule.share` for
    /// semantics. Dormant — no CLI currently writes this field for
    /// tasks — but present to match Entry's shape end-to-end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<crate::scope::ShareScope>,

    /// What can be demonstrated when this task is complete
    /// e.g., "Type a query, results filter live"
    #[serde(default)]
    pub demo_statement: String,

    /// Execution methodology for this task. One of `test-first`,
    /// `characterization-first`, `additive-only`, `value-only`, or `no-code`.
    /// Validated at the MCP tool layer rather than the database. None = no
    /// methodology declared.
    /// See cas-7fc1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_note: Option<String>,

    /// Execution depth (EPIC cas-1255). `Deep` (default) preserves full
    /// rigor; `Light` signals a fast, feel-driven pass. Defaults to `Deep`
    /// when absent so existing tasks read as deep.
    #[serde(default)]
    pub depth: TaskDepth,

    /// Factory branch delivery route. Legacy rows and non-factory tasks use
    /// `push_branch`; factory epics may opt into supervisor-local merging.
    #[serde(default)]
    pub delivery_mode: DeliveryMode,

    /// The row this copy was read from; the store saves only what differs.
    #[serde(skip)]
    pub baseline: crate::TaskBaseline,
}

impl Task {
    /// Whether this epic is a tracking-only container whose children deliver
    /// directly to its target branch (typically `main`) without an epic branch.
    pub fn is_tracking_only_epic(&self) -> bool {
        self.task_type == TaskType::Epic
            && self
                .labels
                .iter()
                .any(|label| label.eq_ignore_ascii_case(TRACKING_ONLY_EPIC_LABEL))
    }

    /// Effective discretionary QA cadence when this task is an epic.
    pub fn epic_qa_walk_cadence(&self) -> Option<QaWalkCadence> {
        (self.task_type == TaskType::Epic)
            .then(|| self.deliverables.qa_walk_cadence.unwrap_or_default())
    }

    /// Resolve the current factory lane while preserving an explicit integration base.
    /// A target replaces a recorded lane only when both retain this epic's id.
    /// Tracking-only epics intentionally carry no epic branch (cas-0d51).
    pub fn effective_epic_branch(&self) -> Option<&str> {
        if self.is_tracking_only_epic() {
            return None;
        }
        let names_lane =
            |branch: &str| branch.starts_with("epic/") && branch.ends_with(&format!("-{}", self.id));
        let branch = self
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty());
        let target = self
            .deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.trim())
            .filter(|b| !b.is_empty());
        match (branch, target) {
            (Some(branch), Some(target)) if names_lane(branch) && names_lane(target) => Some(target),
            _ => branch.or(target.filter(|target| target.starts_with("epic/"))),
        }
    }

    /// Create a new task with the given ID and title
    pub fn new(id: String, title: String) -> Self {
        let now = Utc::now();
        Self {
            id,
            scope: Scope::default(), // Project scope by default
            origin_project: None,
            title,
            description: String::new(),
            design: String::new(),
            acceptance_criteria: String::new(),
            notes: String::new(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            task_type: TaskType::Task,
            risk: Vec::new(),
            door: None,
            review_dispatch_id: None,
            proof_targets: Vec::new(),
            assignee: None,
            labels: Vec::new(),
            created_at: now,
            updated_at: now,
            closed_at: None,
            close_reason: None,
            terminal_outcome: None,
            external_ref: None,
            content_hash: None,
            branch: None,
            worktree_id: None,
            pending_verification: false,
            pending_worktree_merge: false,
            epic_verification_owner: None,
            deliverables: TaskDeliverables::default(),
            team_id: None,
            share: None,
            demo_statement: String::new(),
            execution_note: None,
            depth: TaskDepth::Deep,
            delivery_mode: DeliveryMode::PushBranch,
            baseline: crate::TaskBaseline::default(),
        }
    }

    /// Create a new task with a specific scope
    pub fn new_with_scope(id: String, title: String, scope: Scope) -> Self {
        let mut task = Self::new(id, title);
        task.scope = scope;
        task
    }

    /// Check if the task is open (not terminal)
    pub fn is_open(&self) -> bool {
        !self.is_terminal()
    }

    pub fn same_parked_source(&self, other: &Self) -> bool {
        let source = &self.deliverables;
        let peer = &other.deliverables;
        self.assignee == other.assignee
            && self.delivery_mode == other.delivery_mode
            && source.delivery_cycle == peer.delivery_cycle
            && source.factory_branch_start == peer.factory_branch_start
            && source.parked_branch == peer.parked_branch
            && source.parked_branch.as_ref().is_some_and(|branch| !branch.is_empty())
            && source.factory_branch_anchor == peer.factory_branch_anchor
            && source.factory_branch_anchor.as_ref().is_some_and(|sha| {
                sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
    }

    /// Whether a replicated row preserves the lifecycle and delivery evidence.
    /// Body/notes can use a configurable conflict strategy, but these fields
    /// require an independently fresh lifecycle write (cas-86eb).
    pub fn lifecycle_matches(&self, other: &Self) -> bool {
        self.status == other.status
            && self.closed_at == other.closed_at
            && self.close_reason == other.close_reason
            && self.assignee == other.assignee
            && self.review_dispatch_id == other.review_dispatch_id
            && self.branch == other.branch
            && self.worktree_id == other.worktree_id
            && self.pending_verification == other.pending_verification
            && self.pending_worktree_merge == other.pending_worktree_merge
            && self.terminal_outcome == other.terminal_outcome
            && match (
                serde_json::to_value(&self.deliverables),
                serde_json::to_value(&other.deliverables),
            ) {
                (Ok(local), Ok(remote)) => local == remote,
                _ => false,
            }
    }

    /// Whether no further work is expected for this lifecycle record.
    pub fn is_terminal(&self) -> bool {
        matches!(self.status, TaskStatus::Closed | TaskStatus::Cancelled)
    }

    /// Effective terminal outcome, including read-side interpretation of
    /// legacy NULL rows. This never mutates or backfills persistence.
    // gate-audit[evidence_only]: selector Reads already-recorded disposition metadata; cannot authorize or change a close.
    // gate-audit[negative_result]: selector Reads already-recorded negative-result metadata; cannot authorize or change a close.
    pub fn effective_terminal_outcome(&self) -> Option<TaskTerminalOutcome> {
        self.terminal_outcome.clone().or_else(|| match self.status {
            TaskStatus::Closed if self.deliverables.evidence_only.is_some() => {
                Some(TaskTerminalOutcome::EvidenceOnly)
            }
            TaskStatus::Closed if self.deliverables.negative_result.is_some() => {
                Some(TaskTerminalOutcome::NegativeResult)
            }
            TaskStatus::Closed => Some(TaskTerminalOutcome::Delivered),
            TaskStatus::Cancelled => Some(TaskTerminalOutcome::Cancelled {
                superseded_by: None,
            }),
            _ => None,
        })
    }

    /// Whether this terminal row represents delivered work.
    pub fn counts_as_delivered(&self) -> bool {
        self.is_terminal()
            && matches!(
                self.effective_terminal_outcome(),
                Some(TaskTerminalOutcome::Delivered | TaskTerminalOutcome::EvidenceOnly)
            )
    }

    /// Whether parent-epic branch accounting must find integrated delivery for
    /// this task. Active work and Delivered terminal work both retain branch
    /// reachability obligations; only an explicit terminal non-delivery
    /// outcome removes the child from integration accounting.
    pub fn has_delivery_to_integrate(&self) -> bool {
        !matches!(
            self.effective_terminal_outcome(),
            Some(
                TaskTerminalOutcome::EvidenceOnly
                    | TaskTerminalOutcome::NegativeResult
                    | TaskTerminalOutcome::Decision
                    | TaskTerminalOutcome::Cancelled { .. }
            )
        )
    }

    /// Check if the task is ready to work on. Waiting states like
    /// AwaitingMerge are intentionally excluded:
    /// the task cannot be picked up again by a worker until the supervisor
    /// resolves the waiting condition.
    pub fn is_ready(&self) -> bool {
        self.status == TaskStatus::Open
    }

    /// Get a short preview of the title
    pub fn preview(&self, max_len: usize) -> String {
        let char_count = self.title.chars().count();
        if char_count <= max_len {
            self.title.clone()
        } else {
            let truncated: String = self.title.chars().take(max_len.saturating_sub(3)).collect();
            format!("{truncated}...")
        }
    }
}

impl Default for Task {
    fn default() -> Self {
        Self {
            id: String::new(),
            scope: Scope::default(),
            origin_project: None,
            title: String::new(),
            description: String::new(),
            design: String::new(),
            acceptance_criteria: String::new(),
            notes: String::new(),
            status: TaskStatus::Open,
            priority: Priority::MEDIUM,
            task_type: TaskType::Task,
            risk: Vec::new(),
            door: None,
            review_dispatch_id: None,
            proof_targets: Vec::new(),
            assignee: None,
            labels: Vec::new(),
            created_at: DateTime::<Utc>::default(),
            updated_at: DateTime::<Utc>::default(),
            closed_at: None,
            close_reason: None,
            terminal_outcome: None,
            external_ref: None,
            content_hash: None,
            branch: None,
            worktree_id: None,
            pending_verification: false,
            pending_worktree_merge: false,
            epic_verification_owner: None,
            deliverables: TaskDeliverables::default(),
            team_id: None,
            share: None,
            demo_statement: String::new(),
            execution_note: None,
            depth: TaskDepth::Deep,
            delivery_mode: DeliveryMode::PushBranch,
            baseline: crate::TaskBaseline::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::task::*;

    #[test]
    fn proof_targets_accept_json_csv_and_legacy_repairs() {
        for (input, expected) in [
            (
                r#"["cas --lib rules", "cas --lib maintenance_jobs"]"#,
                vec!["cas --lib rules", "cas --lib maintenance_jobs"],
            ),
            (" rules, core, rules, , ", vec!["rules", "core"]),
            (r#""rules", "core",rules"#, vec!["rules", "core"]),
            (
                r#"["rules", "core"], rules, updates"#,
                vec!["rules", "core", "updates"],
            ),
            (
                r#"[" target,with,commas ", "quoted\"target", "", "target,with,commas"]"#,
                vec!["target,with,commas", "quoted\"target"],
            ),
            ("[]", vec![]),
        ] {
            assert_eq!(parse_proof_targets(Some(input)), expected, "{input}");
        }
        assert!(parse_proof_targets(None).is_empty());
        // Malformed/non-string JSON cannot silently clear required coverage.
        assert!(!parse_proof_targets(Some("[null]")).is_empty());
        assert!(!parse_proof_targets(Some(r#"["rules""#)).is_empty());
    }

    #[test]
    fn proof_targets_repair_fragmented_vectors_and_preserve_plain_entries() {
        let fragmented = vec![r#"["rules""#.into(), r#""core"]"#.into(), "updates".into()];
        assert_eq!(
            normalize_proof_targets(&fragmented),
            ["rules", "core", "updates"]
        );
        let canonical = vec!["with,commas".into(), "rules".into(), "rules".into()];
        let encoded = proof_targets_to_string(&canonical).unwrap();
        assert_eq!(
            parse_proof_targets(Some(&encoded)),
            ["with,commas", "rules"]
        );
        assert!(proof_targets_to_string(&[" ".into()]).is_none());
    }

    #[test]
    fn task_execution_state_validates_and_clears_structured_blocked_holds() {
        let hold = serde_json::json!({
            "reason": "Wait for operator decision",
            "who": "agent-123",
            "when": "2026-10-16T15:00:00Z"
        });
        let state = merge_task_execution_state_patch(
            &serde_json::json!({}),
            &serde_json::json!({"blocked_hold": hold}),
        )
        .expect("valid structured hold should be accepted");
        assert_eq!(
            state["blocked_hold"]["reason"],
            "Wait for operator decision"
        );
        assert!(validate_task_execution_state(&state).is_ok());
        // cas-bc25: a recorded repair class is a string and a null patch clears it.
        let audited = merge_task_execution_state_patch(
            &state, &serde_json::json!({"class_audit": "test(ui::)"}),
        ).unwrap();
        assert_eq!(audited["class_audit"], "test(ui::)");
        assert!(merge_task_execution_state_patch(&state, &serde_json::json!({"class_audit": 7})).is_err());
        assert!(merge_task_execution_state_patch(&audited, &serde_json::json!({"class_audit": null}))
            .unwrap().get("class_audit").is_none());
        let answered = merge_task_execution_state_patch(&state, &serde_json::json!({
            "blocker_ask": "a".repeat(64), "answered_blocker": {
                "worker": "worker", "supervisor": "lead", "reason": "Wait for operator decision",
                "ask": "a".repeat(64), "message_id": 42
            }
        })).unwrap();
        assert!(validate_task_execution_state(&answered).is_ok());
        assert!(merge_task_execution_state_patch(&answered, &serde_json::json!({
            "answered_blocker": {"message_id": 0}
        })).is_err());
        for (message_id, decision_event_id, valid) in [
            (0, 73, true), (42, 73, false), (0, 0, false), (0, -1, false), (-1, 73, false),
        ] {
            let mut receipt = answered["answered_blocker"].clone();
            receipt["message_id"] = serde_json::json!(message_id);
            receipt["decision_event_id"] = serde_json::json!(decision_event_id);
            assert_eq!(merge_task_execution_state_patch(&state, &serde_json::json!({
                "answered_blocker": receipt
            })).is_ok(), valid);
        }

        let refusal = serde_json::json!({
            "code": "phase_outcome_gate", "next_action": "provide_outcome_receipt",
            "operator_action_required": false, "input_digest": "a".repeat(64),
        });
        let refused = merge_task_execution_state_patch(&state,
            &serde_json::json!({"close_refusal": refusal})).unwrap();
        assert_eq!(refused["close_refusal"]["code"], "phase_outcome_gate");
        // GH #2278: a stored merge hold carries its stamped supervisor and full anchor.
        let merge_hold = serde_json::json!({"owner": "Ben", "reason": "GitHub review",
            "until": "2026-11-22T14:00:00Z", "supervisor": "lead", "anchor": "a".repeat(40)});
        assert!(merge_task_execution_state_patch(&state, &serde_json::json!({"merge_hold": merge_hold})).is_ok());
        for (field, value) in [("anchor", serde_json::json!("abc")), ("supervisor", serde_json::json!(" ")),
            ("owner", serde_json::json!("")), ("extra", serde_json::json!(1))] {
            let mut hold = merge_hold.clone();
            hold[field] = value;
            assert!(merge_task_execution_state_patch(&state, &serde_json::json!({"merge_hold": hold})).is_err(), "{field}");
        }
        assert_eq!(merge_task_execution_state_patch(&refused,
            &serde_json::json!({"close_refusal": null})).unwrap(), state);
        for (field, invalid) in [
            ("code", serde_json::json!(" ")),
            ("next_action", serde_json::json!(" ")),
            ("operator_action_required", serde_json::json!("false")),
            ("input_digest", serde_json::json!("invalid")),
        ] {
            let mut invalid_refusal = refusal.clone();
            invalid_refusal[field] = invalid;
            assert!(merge_task_execution_state_patch(&state,
                &serde_json::json!({"close_refusal": invalid_refusal})).is_err());
        }

        let mut future = answered.clone();
        future["future_resume"] = serde_json::json!({"checkpoint": "newer-runtime"});
        future["future_optional"] = Value::Null;
        assert!(validate_task_execution_state(&future).is_ok());
        let updated = merge_task_execution_state_patch(&future,
            &serde_json::json!({"next_step": "continue"})).unwrap();
        assert_eq!(updated["future_resume"], future["future_resume"]);
        assert!(updated.get("future_optional").unwrap().is_null());
        assert!(merge_task_execution_state_patch(&future,
            &serde_json::json!({"future_resume": {}})).is_err(),
            "a reader preserves future state; its writer still rejects unknown patches");
        future["blocker_ask"] = serde_json::json!({"invalid": "not a fingerprint string"});
        assert!(validate_task_execution_state(&future).is_err());

        let impact = serde_json::json!({"version": 1, "head_sha": "a".repeat(40),
            "registry": {"present": true}, "journeys": [{"id": "SEND", "status": "live"}],
            "matches": "x".repeat(TASK_EXECUTION_STATE_MAX_BYTES)});
        let with_impact =
            merge_task_execution_state_patch(&state, &serde_json::json!({"qa_impact": impact}))
                .unwrap();
        assert_eq!(with_impact["qa_impact"]["journeys"][0]["id"], "SEND");
        assert_eq!(with_impact["blocked_hold"], state["blocked_hold"]);
        for invalid in [
            serde_json::json!(false),
            serde_json::json!({}),
            serde_json::json!({"version":1, "head_sha":"a".repeat(40), "registry":{}, "journeys":[{"id":"SEND", "status":"unknown"}]}),
            serde_json::json!({"version":1, "head_sha":"a".repeat(40), "registry":{}, "journeys":[], "oversize":"x".repeat(TASK_QA_IMPACT_MAX_BYTES)}),
        ] {
            assert!(
                merge_task_execution_state_patch(&state, &serde_json::json!({"qa_impact":invalid}))
                    .is_err()
            );
        }
        let cleared_impact =
            merge_task_execution_state_patch(&with_impact, &serde_json::json!({"qa_impact":null}))
                .unwrap();
        assert_eq!(cleared_impact, state);

        let cleared =
            merge_task_execution_state_patch(&state, &serde_json::json!({"blocked_hold": null}))
                .expect("null patch should clear the hold");
        assert!(cleared.get("blocked_hold").is_none());

        for invalid in [
            serde_json::json!({"reason": " ", "who": "agent-123", "when": "2026-10-16T15:00:00Z"}),
            serde_json::json!({"reason": "hold", "who": " ", "when": "2026-10-16T15:00:00Z"}),
            serde_json::json!({"reason": "hold", "who": "agent-123", "when": "yesterday"}),
            serde_json::json!({"reason": "hold", "who": "agent-123", "when": "2026-10-16T15:00:00Z", "extra": true}),
        ] {
            assert!(
                merge_task_execution_state_patch(
                    &serde_json::json!({}),
                    &serde_json::json!({"blocked_hold": invalid}),
                )
                .is_err(),
                "invalid hold should be rejected"
            );
        }
    }

    #[test]
    fn legacy_deliverables_json_defaults_to_no_work_target() {
        let deliverables: TaskDeliverables = serde_json::from_str("{}").unwrap();
        assert!(deliverables.epic_branch_origin.is_none());
        assert!(deliverables.work_target.is_none());
        assert!(deliverables.phase_outcome.is_none());
        assert!(deliverables.model_eval.is_none());
        assert!(deliverables.pre_close_hook.is_none());
        assert!(deliverables.no_delivery_close_intent.is_none());
        let intent = serde_json::json!({"dispatch_id":"dispatch-1", "reason":"Measured no delivery", "assignee":"worker"});
        for payload in [serde_json::json!({"no_delivery_close_intent":intent}),
                        serde_json::Value::String(serde_json::json!({"no_delivery_close_intent":intent}).to_string())] {
            let parsed: TaskDeliverables = serde_json::from_value(payload).unwrap();
            assert_eq!(parsed.no_delivery_close_intent.as_ref().unwrap().dispatch_id, "dispatch-1");
            assert!(parsed.no_delivery_close_intent.as_ref().unwrap().no_code_proof.is_none());
            assert_eq!(serde_json::to_value(parsed).unwrap()["no_delivery_close_intent"], intent);
        }
        let mut no_code = serde_json::from_value::<NoDeliveryCloseIntent>(intent).unwrap();
        no_code.no_code_proof = Some("artifact:portable-report".into());
        let encoded = serde_json::to_value(&no_code).unwrap();
        assert_eq!(serde_json::from_value::<NoDeliveryCloseIntent>(encoded).unwrap(), no_code);
        assert_eq!(deliverables.effective_merge_ci_admission(), MergeCiAdmission::Green);
        let eval = serde_json::json!({"target":{"dataset":"reader-v1","thresholds":{"accuracy":{"min":95}}},"receipt":null,"artifact":null});
        let parsed: TaskDeliverables = serde_json::from_value(serde_json::json!({"model_eval":eval})).unwrap();
        assert_eq!(parsed.model_eval.as_ref(), Some(&eval));
        assert_eq!(serde_json::to_value(parsed).unwrap()["model_eval"], eval);
        let outcome = serde_json::json!({"target":{"stability":{"min":95}},"evidence":null});
        for payload in [serde_json::json!({"phase_outcome":outcome}),
                        serde_json::Value::String(serde_json::json!({"phase_outcome":outcome}).to_string())] {
            let parsed: TaskDeliverables = serde_json::from_value(payload).unwrap();
            assert_eq!(parsed.phase_outcome.as_ref(), Some(&outcome));
            assert_eq!(serde_json::to_value(parsed).unwrap()["phase_outcome"], outcome);
        }
        for (state, expected) in [("green", MergeCiAdmission::Green), ("advisory", MergeCiAdmission::Advisory), ("override", MergeCiAdmission::Override)] {
            let parsed: TaskDeliverables = serde_json::from_value(serde_json::json!({"green_merge_commit":"sha", "merge_ci_admission":state})).unwrap();
            assert_eq!(parsed.effective_merge_ci_admission(), expected);
            assert_eq!(serde_json::to_value(parsed).unwrap()["merge_ci_admission"], state);
        }
    }

    #[test]
    fn stringified_deliverables_json_migrates_to_structured_task_data() {
        let mut encoded = serde_json::to_value(Task::new(
            "cas-legacy-deliverables".to_string(),
            "Moved task".to_string(),
        ))
        .unwrap();
        encoded["deliverables"] = serde_json::json!(
            "{\"files_changed\":[\"src/lib.rs\"],\"factory_branch_anchor\":\"deadbeef\"}"
        );
        let task: Task = serde_json::from_value(encoded)
            .expect("stringified deliverables should remain readable");

        assert_eq!(task.deliverables.files_changed, ["src/lib.rs"]);
        assert_eq!(
            task.deliverables.factory_branch_anchor.as_deref(),
            Some("deadbeef")
        );
        assert!(serde_json::to_value(task).unwrap()["deliverables"].is_object());

        // A takeover may be the only deliverable. It must survive the same
        // persistence boundary without relying on human task notes for authority.
        let authorization = serde_json::json!({"split_id": "split-test", "worker_id": "worker-1",
            "supervisor_id": "supervisor-1", "reason": "peer handed back the child"});
        let mut encoded = serde_json::to_value(Task::new("cas-takeover".into(), "takeover".into())).unwrap();
        encoded["deliverables"] = serde_json::json!({"split_takeover": authorization});
        let task: Task = serde_json::from_value(encoded).unwrap();
        assert_eq!(serde_json::to_value(task).unwrap()["deliverables"]["split_takeover"], authorization);

        // Origin may be the only deliverable and must survive object and
        // legacy string transport without a machine-local checkout path.
        for origin in [
            serde_json::json!({"branch": "epic/peer", "host": "soundwave"}),
            serde_json::json!({"branch": "epic/peer", "host": "soundwave", "device_id": "source-device"}),
        ] {
        for value in [serde_json::json!({"epic_branch_origin": origin}),
            serde_json::json!(serde_json::json!({"epic_branch_origin": origin}).to_string())] {
            let mut encoded = serde_json::to_value(Task::new("cas-peer".into(), "peer".into())).unwrap();
            encoded["deliverables"] = value;
            let task: Task = serde_json::from_value(encoded).unwrap();
            assert_eq!(serde_json::to_value(task).unwrap()["deliverables"]["epic_branch_origin"], origin);
        }
        }
    }

    #[test]
    fn a_close_intent_alone_survives_serialization() {
        let mut task = Task::new("cas-intent".to_string(), "Close intent only".to_string());
        assert!(serde_json::to_value(&task).unwrap().get("deliverables").is_none());
        let intent = NoDeliveryCloseIntent {
            dispatch_id: "close-1".into(),
            reason: "answered in notes".into(),
            assignee: None,
            no_code_proof: None,
        };
        task.deliverables.no_delivery_close_intent = Some(intent.clone());
        let decoded: Task = serde_json::from_value(serde_json::to_value(&task).unwrap()).unwrap();
        assert_eq!(decoded.deliverables.no_delivery_close_intent, Some(intent));
    }

    #[test]
    fn historical_factory_anchors_round_trip_without_affecting_legacy_rows() {
        let mut task = Task::new(
            "cas-historical-anchor".to_string(),
            "Retain declined delivery identity".to_string(),
        );
        task.deliverables.factory_branch_start = Some(FactoryBranchStart {
            work_target: WorkTarget {
                repo_selector: "project:test".into(),
                target_branch: "main".into(),
            },
            assignee: "worker".into(),
            branch: "factory/worker".into(),
            base_sha: "b".repeat(40),
        });
        task.deliverables.work_target_pinned = true;
        assert!(
            !task.deliverables.is_empty(),
            "start evidence alone must persist"
        );
        task.deliverables
            .historical_factory_branch_anchors
            .push("a".repeat(40));
        task.deliverables.authorized_merge_sources.push(AuthorizedMergeSource {
            commit: "c".repeat(40),
            supervisor_id: "supervisor".into(),
            work_target: task.deliverables.factory_branch_start.as_ref().unwrap().work_target.clone(),
        });
        let encoded = serde_json::to_value(&task).unwrap();
        assert_eq!(
            encoded["deliverables"]["historical_factory_branch_anchors"][0],
            "a".repeat(40)
        );
        let decoded: Task = serde_json::from_value(encoded).unwrap();
        assert!(decoded.deliverables.work_target_pinned);
        assert_eq!(
            decoded.deliverables.historical_factory_branch_anchors,
            vec!["a".repeat(40)]
        );

        assert_eq!(
            decoded.deliverables.factory_branch_start,
            task.deliverables.factory_branch_start
        );
        assert_eq!(decoded.deliverables.authorized_merge_sources, task.deliverables.authorized_merge_sources);
        let legacy: TaskDeliverables = serde_json::from_str("{}").unwrap();
        assert!(!legacy.work_target_pinned);
        assert!(legacy.historical_factory_branch_anchors.is_empty());
        assert!(legacy.factory_branch_start.is_none());
        assert!(legacy.authorized_merge_sources.is_empty());
    }

    #[test]
    fn reopen_history_is_distinct_from_declined_delivery_cas_1cc7() {
        let mut deliverables: TaskDeliverables = serde_json::from_value(serde_json::json!({
            "historical_factory_branch_anchors": ["old-declined-tip"],
            "factory_branch_anchor": "unreviewed-tip"
        }))
        .unwrap();
        assert_eq!(
            deliverables.declined_factory_anchors(),
            ["old-declined-tip"]
        );
        deliverables.retain_factory_branch_anchor_as_history();
        let mut decoded: TaskDeliverables =
            serde_json::from_value(serde_json::to_value(&deliverables).unwrap()).unwrap();
        assert_eq!(
            decoded.historical_factory_branch_anchors,
            ["old-declined-tip", "unreviewed-tip"]
        );
        assert_eq!(decoded.declined_factory_anchors(), ["old-declined-tip"]);
        decoded.factory_branch_anchor = Some("unreviewed-tip".into());
        decoded.decline_factory_branch_anchor();
        assert_eq!(
            decoded.declined_factory_anchors(),
            ["old-declined-tip", "unreviewed-tip"]
        );
        let mut first = TaskDeliverables {
            factory_branch_anchor: Some("first-unreviewed-tip".into()),
            ..Default::default()
        };
        first.retain_factory_branch_anchor_as_history();
        let first: TaskDeliverables =
            serde_json::from_value(serde_json::to_value(&first).unwrap()).unwrap();
        assert_eq!(first.declined_factory_branch_anchors, Some(vec![]));
    }

    #[test]
    fn factory_anchor_history_clears_authority_and_deduplicates() {
        let anchor = "A".repeat(40);
        let mut deliverables = TaskDeliverables {
            factory_branch_anchor: Some(format!("  {anchor}  ")),
            historical_factory_branch_anchors: vec![anchor.to_ascii_lowercase()],
            ..Default::default()
        };

        deliverables.retain_factory_branch_anchor_as_history();

        assert!(deliverables.factory_branch_anchor.is_none());
        assert_eq!(deliverables.historical_factory_branch_anchors.len(), 1);

        deliverables.factory_branch_anchor = Some("  ".to_string());
        deliverables.retain_factory_branch_anchor_as_history();
        assert_eq!(deliverables.historical_factory_branch_anchors.len(), 1);
    }

    #[test]
    fn premerge_repair_survives_task_wire_round_trip_cas_ed08() {
        let mut task = Task::new("repair".into(), "Repair".into());
        task.deliverables.premerge_repair = Some(PremergeRepair {
            dispatch_id: "vd-rejected".into(), rejected_anchor: "a".repeat(40), repair_cycle: 2,
            acceptance: Some(acceptance_digest("AC1")),
        });
        let decoded: Task = serde_json::from_value(serde_json::to_value(&task).unwrap()).unwrap();
        assert_eq!(decoded.deliverables.premerge_repair, task.deliverables.premerge_repair);
        assert!(serde_json::from_str::<TaskDeliverables>("{}").unwrap().premerge_repair.is_none());
    }

    #[test]
    fn handoff_branches_record_once_and_round_trip_cas_e33f() {
        let mut deliverables = TaskDeliverables::default();
        deliverables.record_handoff_branch(" factory/worker ");
        deliverables.record_handoff_branch("factory/worker");
        deliverables.record_handoff_branch("  ");
        assert_eq!(deliverables.handoff_branches, vec!["factory/worker"]);
        // cas-faa9: prior targets follow the same record-once rule and skip
        // the current target.
        let train = WorkTarget { repo_selector: "project:p".into(), target_branch: "epic/a".into() };
        deliverables.work_target = Some(WorkTarget { target_branch: "epic/b".into(), ..train.clone() });
        for previous in [Some(&train), Some(&train), deliverables.work_target.clone().as_ref(), None] {
            deliverables.record_prior_work_target(previous);
        }
        assert_eq!(deliverables.prior_work_targets, vec![train.clone()]);

        let encoded = serde_json::to_value(&deliverables).unwrap();
        let decoded: TaskDeliverables = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.handoff_branches, vec!["factory/worker"]);
        assert_eq!(decoded.prior_work_targets, vec![train]);
        let legacy: TaskDeliverables = serde_json::from_str("{}").unwrap();
        assert!(legacy.handoff_branches.is_empty());
        assert!(
            !serde_json::to_string(&legacy)
                .unwrap()
                .contains("handoff_branches"),
            "empty list stays out of stored JSON"
        );
    }

    #[test]
    fn task_origin_project_is_optional_for_legacy_json() {
        let task = Task::new("cas-origin".to_string(), "Origin test".to_string());
        assert_eq!(task.origin_project, None);

        let encoded = serde_json::to_value(&task).unwrap();
        assert!(encoded.get("origin_project").is_none());
        assert!(encoded.get("review_dispatch_id").is_none());

        let decoded: Task = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.origin_project, None);
        assert_eq!(decoded.review_dispatch_id, None);
        let mut review = decoded;
        review.review_dispatch_id = Some("vdispatch-e17ce9129b337ebcc86c8a0383080009".into());
        assert!(!task.lifecycle_matches(&review));
        let decoded: Task = serde_json::from_value(serde_json::to_value(&review).unwrap()).unwrap();
        assert_eq!(decoded.review_dispatch_id, review.review_dispatch_id);
    }

    #[test]
    fn test_task_status_from_str() {
        assert_eq!(TaskStatus::from_str("open").unwrap(), TaskStatus::Open);
        assert_eq!(
            TaskStatus::from_str("in_progress").unwrap(),
            TaskStatus::InProgress
        );
        assert_eq!(
            TaskStatus::from_str("in-progress").unwrap(),
            TaskStatus::InProgress
        );
        assert_eq!(
            TaskStatus::from_str("blocked").unwrap(),
            TaskStatus::Blocked
        );
        assert_eq!(TaskStatus::from_str("closed").unwrap(), TaskStatus::Closed);
        assert_eq!(
            TaskStatus::from_str("pending_supervisor_review").unwrap(),
            TaskStatus::AwaitingMerge
        );
        assert_eq!(
            TaskStatus::from_str("pending-supervisor-review").unwrap(),
            TaskStatus::AwaitingMerge
        );
        assert_eq!(
            TaskStatus::from_str("awaiting_merge").unwrap(),
            TaskStatus::AwaitingMerge
        );
        assert_eq!(
            TaskStatus::from_str("awaiting-merge").unwrap(),
            TaskStatus::AwaitingMerge
        );
        assert!(TaskStatus::from_str("invalid").is_err());
    }

    #[test]
    fn test_pending_supervisor_review_legacy_deserializes_to_awaiting_merge() {
        let s = "pending_supervisor_review";
        assert_eq!(
            serde_json::from_str::<TaskStatus>(&format!("\"{s}\"")).unwrap(),
            TaskStatus::AwaitingMerge
        );
    }

    #[test]
    fn test_awaiting_merge_display_roundtrip() {
        let s = TaskStatus::AwaitingMerge.to_string();
        assert_eq!(s, "awaiting_merge");
        assert_eq!(TaskStatus::from_str(&s).unwrap(), TaskStatus::AwaitingMerge);
    }

    #[test]
    fn test_awaiting_merge_is_open_not_ready() {
        let mut task = Task::new("cas-test".to_string(), "Test".to_string());
        task.status = TaskStatus::AwaitingMerge;
        assert!(task.is_open());
        assert!(!task.is_ready());
    }

    #[test]
    fn test_task_type_from_str() {
        assert_eq!(TaskType::from_str("task").unwrap(), TaskType::Task);
        assert_eq!(TaskType::from_str("bug").unwrap(), TaskType::Bug);
        assert_eq!(TaskType::from_str("feature").unwrap(), TaskType::Feature);
        assert_eq!(TaskType::from_str("epic").unwrap(), TaskType::Epic);
        assert_eq!(TaskType::from_str("chore").unwrap(), TaskType::Chore);
        assert_eq!(TaskType::from_str("spike").unwrap(), TaskType::Spike);
        assert_eq!(TaskType::from_str("gate").unwrap(), TaskType::Gate);
    }

    #[test]
    fn test_spike_task_type() {
        let spike = TaskType::Spike;
        assert_eq!(spike.to_string(), "spike");
        assert_eq!(TaskType::from_str("spike").unwrap(), TaskType::Spike);

        // Verify round-trip
        let s = spike.to_string();
        assert_eq!(TaskType::from_str(&s).unwrap(), TaskType::Spike);
    }

    #[test]
    fn test_gate_task_type() {
        let gate = TaskType::Gate;
        assert_eq!(gate.to_string(), "gate");
        assert_eq!(TaskType::from_str(&gate.to_string()).unwrap(), gate);
    }

    #[test]
    fn test_priority() {
        assert!(Priority::CRITICAL < Priority::HIGH);
        assert!(Priority::HIGH < Priority::MEDIUM);
        assert_eq!(Priority::from(5), Priority(4)); // Clamped to max
        assert_eq!(Priority::from(-1), Priority(0)); // Clamped to min
    }

    #[test]
    fn test_task_new() {
        let task = Task::new("cas-a1b2".to_string(), "Test task".to_string());
        assert_eq!(task.id, "cas-a1b2");
        assert_eq!(task.title, "Test task");
        assert_eq!(task.status, TaskStatus::Open);
        assert_eq!(task.priority, Priority::MEDIUM);
        assert!(task.is_open());
        assert!(task.is_ready());
    }

    #[test]
    fn test_task_depth_default_is_deep() {
        assert_eq!(TaskDepth::default(), TaskDepth::Deep);
        let task = Task::new("cas-d3p1".to_string(), "Test".to_string());
        assert_eq!(task.depth, TaskDepth::Deep);
        assert_eq!(Task::default().depth, TaskDepth::Deep);
    }

    #[test]
    fn test_task_depth_from_str() {
        assert_eq!(TaskDepth::from_str("deep").unwrap(), TaskDepth::Deep);
        assert_eq!(TaskDepth::from_str("light").unwrap(), TaskDepth::Light);
        assert_eq!(TaskDepth::from_str("LIGHT").unwrap(), TaskDepth::Light);
        assert!(TaskDepth::from_str("medium").is_err());
        assert!(TaskDepth::from_str("").is_err());
    }

    #[test]
    fn test_task_depth_display_roundtrip() {
        for d in [TaskDepth::Deep, TaskDepth::Light] {
            assert_eq!(TaskDepth::from_str(&d.to_string()).unwrap(), d);
        }
        assert_eq!(TaskDepth::Light.to_string(), "light");
        assert_eq!(TaskDepth::Deep.to_string(), "deep");
    }

    #[test]
    fn test_delivery_mode_parse_display_and_legacy_json_default() {
        assert_eq!(DeliveryMode::default(), DeliveryMode::PushBranch);
        assert_eq!(
            DeliveryMode::from_str("push_branch").unwrap(),
            DeliveryMode::PushBranch
        );
        assert_eq!(
            DeliveryMode::from_str("local-merge").unwrap(),
            DeliveryMode::LocalMerge
        );
        assert_eq!(DeliveryMode::LocalMerge.to_string(), "local_merge");
        assert!(DeliveryMode::from_str("remote").is_err());

        let mut legacy = serde_json::to_value(Task::new(
            "cas-delivery-legacy".to_string(),
            "Legacy task".to_string(),
        ))
        .unwrap();
        legacy.as_object_mut().unwrap().remove("delivery_mode");
        let decoded: Task = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.delivery_mode, DeliveryMode::PushBranch);
    }

    #[test]
    fn task_risk_declaration_requires_known_values_and_normalizes_csv() {
        assert_eq!(
            TaskRisk::parse_csv("blast-radius, platform, concurrency").unwrap(),
            vec![
                TaskRisk::BlastRadius,
                TaskRisk::Platform,
                TaskRisk::Concurrency,
            ]
        );
        assert_eq!(TaskRisk::parse_csv("none").unwrap(), vec![TaskRisk::None]);
        assert!(TaskRisk::parse_csv("platform,none").is_err());
        assert!(TaskRisk::parse_csv("").is_err());
    }
}
