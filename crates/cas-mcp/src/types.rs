//! MCP Request Types for CAS
//!
//! These types define the schema for the 7 consolidated MCP tools:
//! - cas_memory: Memory/entry operations
//! - cas_task: Task and dependency operations
//! - cas_rule: Rule operations
//! - cas_skill: Skill operations
//! - cas_agent: Agent and loop operations
//! - cas_search: Search, context, and entity operations
//! - cas_system: Diagnostics, stats, and maintenance

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Accepted proof-target wire forms. Internal requests retain their existing
/// string field; arrays are serialized losslessly before domain parsing.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ProofTargetsParameter {
    Text(String),
    Targets(Vec<String>),
}

pub fn deserialize_proof_targets<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<ProofTargetsParameter>::deserialize(deserializer)?
        .map(|value| match value {
            ProofTargetsParameter::Text(text) => Ok(text),
            ProofTargetsParameter::Targets(targets) => {
                serde_json::to_string(&targets).map_err(serde::de::Error::custom)
            }
        })
        .transpose()
}

/// Unified memory operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct MemoryRequest {
    #[schemars(
        schema_with = "crate::actions::memory_action_schema",
        description = "replace requires expected_revision and client_mutation_id."
    )]
    pub action: String,

    // Entry ID (for get, update, delete, archive, unarchive, helpful, harmful, set_tier, opinion_*)
    #[serde(default)]
    pub id: Option<String>,

    #[serde(default)]
    pub content: Option<String>,

    // Entry type (for remember): learning, preference, context, observation, handoff
    #[schemars(schema_with = "crate::actions::memory_entry_type_schema")]
    #[serde(default)]
    pub entry_type: Option<String>,

    // Comma-separated tags. List matches every requested tag, ignoring case.
    #[serde(default)]
    pub tags: Option<String>,

    // Title (for remember)
    #[serde(default)]
    pub title: Option<String>,

    /// Importance score (0.0-1.0)
    #[schemars(description = "0..1")]
    #[serde(default)]
    pub importance: Option<f32>,

    /// Memory tier (for set_tier/list): working, cold, archive
    #[schemars(description = "working|cold|archive")]
    #[serde(default)]
    pub tier: Option<String>,

    // Limit for list/recent
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Scope filter
    #[schemars(description = "global|project|all")]
    #[serde(default)]
    pub scope: Option<String>,

    // Team ID filter (for list/recent - filters to team-shared entries)
    #[serde(default)]
    pub team_id: Option<String>,

    // Skip pre-insert overlap detection (bulk imports / tests only).
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub bypass_overlap: Option<bool>,

    /// Overlap handling mode for `remember`. `interactive` is the default;
    /// `autofix` explicitly opts in to atomically merging a high-overlap save.
    #[schemars(description = "interactive|autofix")]
    #[serde(default)]
    pub mode: Option<String>,

    /// Optimistic-concurrency timestamp for an `autofix` merge. When set,
    /// the existing overlapping memory must still have this RFC3339 update
    /// timestamp or the merge returns a conflict without changing it.
    #[schemars(description = "Autofix RFC3339 revision")]
    #[serde(default)]
    pub expected_updated_at: Option<String>,

    // Sort field (for list): created, updated, importance, title
    #[serde(default)]
    pub sort: Option<String>,

    // Sort order (for list)
    #[serde(default)]
    pub sort_order: Option<String>,

    // Valid from (RFC3339 timestamp for temporal validity)
    #[serde(default)]
    pub valid_from: Option<String>,

    // Valid until (RFC3339 timestamp for temporal validity)
    #[serde(default)]
    pub valid_until: Option<String>,

    // Skip team auto-promotion on remember, unless team_id is set.
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub personal: Option<bool>,

    // Decimal revision, required for replace. "0" creates.
    #[serde(default)]
    pub expected_revision: Option<String>,

    // Stable per-intent ID, required for replace and reused on retry.
    #[serde(default)]
    pub client_mutation_id: Option<String>,

    #[serde(default)]
    pub change_reason: Option<String>,

    // Optional scoped evidence references for replace.
    #[serde(default)]
    pub source_ids: Option<Vec<String>>,

    // RFC3339 instant, required by as_of.
    #[serde(default)]
    pub as_of: Option<String>,

    // Defaults to the signed-in Cloud account for scoped reads.
    #[serde(default)]
    pub author_id: Option<String>,
}

/// Unified task operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::task_action_schema",
        description = "get=show. start work, claim manual lease (1800s, max 14400s), reset reopens and clears dead lease/assignee."
    )]
    pub action: String,

    // Task ID (for most operations except create, list, ready, blocked, available, mine)
    #[serde(default)]
    pub id: Option<String>,

    /// Update: replace the assignee's pending task queue in this order.
    #[serde(default)]
    #[schemars(description = "Ordered queue update at expected_generation.")]
    pub task_ids: Option<Vec<String>>,

    // Worker queue revision precondition for update with task_ids.
    #[serde(default, deserialize_with = "deser::option_u64")]
    pub expected_generation: Option<u64>,

    /// Brief start is the default; false explicitly includes sibling/epic context.
    #[schemars(description = "start false/full adds epic/siblings.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub brief: Option<bool>,

    // Explicit complete read; start accepts this as brief=false.
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub full: Option<bool>,

    /// Raw QA with full=true.
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_qa_impact: Option<bool>,

    // Byte cursor into the complete show/notes text.
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub offset: Option<usize>,

    // Newest page of the complete show/notes text.
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub tail: Option<bool>,

    // Title (for create)
    #[serde(default)]
    pub title: Option<String>,

    /// Explicit target canonical project ID for cross-project proposal actions.
    #[schemars(description = "create Cloud proposal for project ID.")]
    #[serde(default)]
    pub project: Option<String>,

    /// Canonical owning project identity for a local task update. Unlike
    /// `project`, this does not select a cross-project proposal; it is an
    /// explicit supervisor-authorized origin reassignment.
    #[schemars(description = "Canonical owner ID; live supervisor update.")]
    #[serde(default)]
    pub origin_project: Option<String>,

    // Cloud proposal ID for accept/reject.
    #[serde(default)]
    pub proposal_id: Option<String>,

    /// Optional local origin task blocked by the proposed target task.
    #[schemars(description = "Local task blocked by proposal.")]
    #[serde(default)]
    pub blocks_origin_task_id: Option<String>,

    /// Explicit identity for one cross-project create attempt.
    #[schemars(description = "Create proposal key. Reuse only for ambiguous retry.")]
    #[serde(default)]
    pub proposal_attempt_id: Option<String>,

    /// Where this follow-up came from, when it came from a review finding.
    #[schemars(
        description = "verification:<id>|qa:<id>|review:<who> needs repro and affected; none otherwise."
    )]
    #[serde(default)]
    pub finding_origin: Option<String>,

    // Reproduction of a finding-derived follow-up.
    #[serde(default)]
    pub repro: Option<String>,

    // Who a finding-derived follow-up affects.
    #[serde(default)]
    pub affected: Option<String>,

    // Description (for create)
    #[serde(default)]
    pub description: Option<String>,

    /// Priority 0-4 (for create, update). Accepts numeric (0-4), numeric
    /// string ("0"-"4"), or named alias (critical, high, medium, low, backlog).
    #[schemars(description = "0 critical|1 high|2 medium (default)|3 low|4 backlog.")]
    #[serde(default, deserialize_with = "deser::option_priority")]
    pub priority: Option<u8>,

    /// Task type (for create): task, bug, feature, epic, chore, spike, gate
    #[schemars(description = "task|bug|feature|epic|chore|spike|gate")]
    #[serde(default)]
    pub task_type: Option<String>,

    /// Optional, advisory delivery risk declaration (for create/update).
    #[schemars(
        description = "Advisory CSV blast-radius|platform|concurrency|none. Host pin: macOS: or Linux: title."
    )]
    #[serde(default)]
    pub risk: Option<String>,

    /// Optional recorded-only reversibility declaration; no merge policy reads it.
    #[serde(default)]
    #[schemars(description = "Recorded one-way|two-way; empty clears.")]
    pub door: Option<String>,

    // Exact dispatch under review; ordinary workers cannot accept this task.
    // Omit to preserve on update; an empty string clears the target.
    #[serde(default)]
    pub review_dispatch_id: Option<String>,

    /// Test modules/targets required by blast-radius close proof.
    #[schemars(description = "Diff test targets: array, JSON-array string or CSV.")]
    #[serde(default, deserialize_with = "deserialize_proof_targets")]
    #[schemars(with = "Option<ProofTargetsParameter>")]
    pub proof_targets: Option<String>,

    // Labels (comma-separated)
    #[serde(default)]
    pub labels: Option<String>,

    /// Notes (for create, update, notes, and close). For `action=notes`,
    /// omission reads only the task's notes; presence appends the supplied
    /// value. `summary` is accepted as a compatibility alias for close notes.
    #[schemars(description = "notes omitted=read, set=append; close alias summary.")]
    #[serde(default, alias = "summary")]
    pub notes: Option<String>,

    /// Merge patch for the compact structured task resume state. The patch is
    /// validated and applied atomically by the task store; null removes a
    /// field. Prose notes remain the human/audit surface.
    #[schemars(
        description = "update merge patch: phase/receipts/files_touched/decisions/next_step; null deletes. blocked_hold null only."
    )]
    #[serde(default)]
    pub state_patch: Option<serde_json::Value>,

    /// For update: supervisor-only pinned batch receipt; empty clears staging.
    #[schemars(description = "Supervisor batch ref@SHA for parked delivery; empty clears.")]
    #[serde(default)]
    pub merged_into: Option<String>,

    /// Note type (for notes action): progress, blocker, decision, discovery, question
    #[schemars(
        description = "progress|blocker|decision|discovery|question|platform_proof|loaded_proof."
    )]
    #[serde(default)]
    pub note_type: Option<String>,

    /// Reason for close, cancel, request_changes, or a split takeover assignment. Close succeeds only once
    /// verification passes; the close response says what to do otherwise.
    #[schemars(description = "Required for supervisor recovery, cancel and rebind.")]
    #[serde(default)]
    pub reason: Option<String>,

    // request_changes: nextest filter for the whole test class to run before re-park.
    #[serde(default)]
    pub class_audit: Option<String>,

    /// Explicit per-attempt declaration for a helper with no Git delivery.
    #[schemars(
        description = "close: registered caller + reason; no receipts, delivery, commits or unmerged work. Verification applies."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub no_delivery: Option<bool>,

    // Portable task/commit/PR pointer for `action=cancel` when another result
    // superseded this task.
    #[serde(default)]
    pub superseded_by: Option<String>,

    /// Supervisor override for close gates or a split takeover assignment.
    ///
    /// When `true`, the close path honors only the explicitly documented
    /// supervisor exceptions. The caller must be a registered supervisor and
    /// provide a non-empty close reason; the accepted decision is logged on
    /// the task.
    #[schemars(
        description = "Live supervisor + reason: close or split reassignment (one start). Supersession: reviewed-drop reason per refusal."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub supervisor_override: Option<bool>,

    /// Supervisor override for the epic close stranded-branch gate (cas-b192).
    ///
    /// A narrative string, not a boolean: the value IS the audit record of what
    /// was inspected before waiving the gate, and it is stored next to the
    /// gate's own measurements. Only honored for a live registered supervisor.
    #[schemars(description = "Live supervisor epic close: evidence all lanes stale.")]
    #[serde(default)]
    pub stranded_branch_override: Option<String>,

    /// Successful docs/artifact delivery deliberately retained outside integration.
    #[schemars(
        description = "Supervisor docs/artifact close. Both unmerged close modes need reason, file under task artifacts root and PR URL or branch:factory/name. Excludes negative_result and completion/external receipts."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub evidence_only: Option<bool>,
    #[serde(default)]
    pub evidence_only_artifact_path: Option<String>,
    #[serde(default)]
    pub evidence_only_reference: Option<String>,

    /// Supervisor-authorized close for a measured negative result whose
    /// experimental branch is deliberately not merged.
    ///
    /// This is distinct from `supervisor_override`: it is accepted only from
    /// a registered supervisor and requires both structured evidence fields
    /// below plus a non-empty close `reason`. Ordinary closes that omit this
    /// flag retain the merge-state gate unchanged.
    #[schemars(
        description = "Supervisor measured-result close; absolute evidence path."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub negative_result: Option<bool>,

    // Existing durable evidence beneath the task's configured artifacts
    // directory, required when `negative_result=true`.
    #[serde(default)]
    pub negative_result_artifact_path: Option<String>,

    // Audit reference to the closed-unmerged PR or experimental branch,
    // required when `negative_result=true`.
    #[serde(default)]
    pub negative_result_reference: Option<String>,

    /// Search manifest for investigation-task (`Spike`) closes (cas-49f1).
    ///
    /// Optional JSON array of `{command, hits}` entries: every search
    /// command the worker actually ran and the hit count each returned.
    /// The close gate only consults this for `Spike`-type tasks; if any
    /// entry reports `hits == 0`, a warning note is appended rather than
    /// letting the close proceed silently. Ordinary code tasks and tasks
    /// that omit this field are entirely unaffected.
    #[schemars(description = "Spike close JSON array of {command,hits}; hits=0 warns.")]
    #[serde(default)]
    pub search_manifest: Option<String>,

    /// Task-attributed commit receipt for a merged-before-close recovery.
    ///
    /// The close gate accepts a full commit SHA or unambiguous hexadecimal
    /// abbreviation, persists its full immutable ID, and verifies a non-empty
    /// diff, reachability from the task's parent branch, and either continued
    /// presence or explicit post-integration evolution of that commit's tree
    /// effect on the current target. It is only needed
    /// when no commit-time factory anchor was captured.
    #[schemars(
        description = "SHA or unique prefix for merged work without anchor. recover_delivery: live supervisor + reason before QA."
    )]
    #[serde(default)]
    pub commit_receipt: Option<String>,

    /// Serialized immutable worker-delivery receipt. This is an additive,
    /// opt-in transactional handoff; omitting it preserves legacy close.
    #[schemars(
        description = "WorkerCompletionReceiptInput JSON; artifact_path under task artifacts root."
    )]
    #[serde(default)]
    pub completion_receipt: Option<String>,

    /// Completed external-production verification receipt to use as delivery
    /// evidence for an intentionally zero-CAS-commit close.
    ///
    /// This is distinct from `completion_receipt`, which remains the
    /// worker-owned transactional delivery handoff. Only a live registered
    /// supervisor may present this receipt, and close revalidates its exact
    /// task, epic, factory session, gate, terminal verdict, and evidence.
    #[schemars(
        description = "Live supervisor zero-commit close: passing external_verify ID for exact task/epic/session."
    )]
    #[serde(default)]
    pub external_verification_receipt: Option<String>,

    // Operator recovery decision ID for a contained historical delivery.
    #[serde(default)]
    pub operator_decision: Option<String>,

    // Include dependencies (for show)
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub with_deps: Option<bool>,

    /// Blocked by task IDs (for create)
    #[schemars(description = "CSV task IDs; labels are also CSV.")]
    #[serde(default)]
    pub blocked_by: Option<String>,

    /// Target task ID (for dep_add, dep_remove). `blocked_by` is accepted as
    /// a compatibility alias on those actions.
    #[schemars(description = "dep_add/dep_remove target; alias blocked_by.")]
    #[serde(default)]
    pub to_id: Option<String>,

    /// Dependency type: blocks, requires_start, related, parent, discovered, extracted
    #[schemars(
        description = "blocks (default: gates close, warns at start)|requires_start (gates start)|related|parent|discovered|extracted"
    )]
    #[serde(default)]
    pub dep_type: Option<String>,

    // Lease duration in seconds (for claim)
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub duration_secs: Option<i64>,

    // Target agent ID (for transfer)
    #[serde(default)]
    pub to_agent: Option<String>,

    /// Copy inherited task work to the receiver's own per-task branch.
    #[schemars(description = "transfer clean registered receiver, fast-forward and rebind anchor.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub adopt_branch: Option<bool>,

    /// Existing replacement delivery branch approved by the task's supervisor.
    #[schemars(description = "rebind_branch: assignee checkout; live supervisor.")]
    #[serde(default)]
    pub branch: Option<String>,

    /// Item limit for lists, byte budget for show/notes pages.
    #[schemars(
        description = "List count; show/notes: 4..1600 UTF-8 bytes (default 1600), offset=next, tail=last page, full=all."
    )]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Include rows whose origin belongs to another project. Task list
    /// surfaces hide foreign replicas by default.
    #[schemars(description = "list/ready/blocked/available; default false.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_foreign: Option<bool>,

    /// Scope filter
    #[schemars(description = "global|project|all.")]
    #[serde(default)]
    pub scope: Option<String>,

    // Design notes (for create, update)
    #[serde(default)]
    pub design: Option<String>,

    // Acceptance criteria (for create, update)
    #[serde(default)]
    pub acceptance_criteria: Option<String>,

    // Demo statement (for create, update) - what can be demonstrated when task is complete
    #[serde(default)]
    pub demo_statement: Option<String>,

    /// Execution note (for create, update, and no-code close) - methodology used to execute this task
    #[schemars(
        description = "test-first|characterization-first|additive-only|value-only|no-code. value-only bars add/delete/copy/rename. no-code close needs portable external_ref and stored no-code or unset. Empty clears."
    )]
    #[serde(default)]
    pub execution_note: Option<String>,

    /// Supervisor-only proof-scope correction for `action=update`.
    #[schemars(
        description = "Supervisor update + reason; one correction in AwaitingMerge/InProgress/Blocked: retarget, widen proofs, fix merged/close-ready risk or execution_note. Empty target_repo clears no-code anchor. Resets proof; reopens."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub proof_scope_fix: Option<bool>,

    // External reference (for create, update)
    #[serde(default)]
    pub external_ref: Option<String>,

    // Assignee (for create, update)
    #[serde(default)]
    pub assignee: Option<String>,

    /// Status (for list: filter; for update: set new status)
    #[schemars(description = "list/update: open|in_progress|closed|blocked.")]
    #[serde(default)]
    pub status: Option<String>,

    /// Epic ID (for create, update) - adds ParentChild dependency to link task to an epic
    #[schemars(description = "ParentChild task ID.")]
    #[serde(default)]
    pub epic: Option<String>,

    /// Sort field (for list, ready, blocked, available)
    #[schemars(
        description = "created|updated|priority|title; ready/blocked/available default priority; asc priority, desc dates."
    )]
    #[serde(default)]
    pub sort: Option<String>,

    // Sort order (for list, ready, blocked, available)
    #[serde(default)]
    pub sort_order: Option<String>,

    // Epic verification owner (for update on epics)
    #[serde(default)]
    pub epic_verification_owner: Option<String>,

    /// Execution depth (for create, update). EPIC cas-1255 speed mode.
    #[schemars(description = "deep (create default)|light; omit to preserve.")]
    #[serde(default)]
    pub depth: Option<String>,

    /// Factory branch delivery route (for create/update). `push_branch` is
    /// the normal remote-branch flow; `local_merge` keeps worker branches
    /// local for supervisor integration.
    #[schemars(description = "push_branch (default)|local_merge by supervisor.")]
    #[serde(default)]
    pub delivery_mode: Option<String>,

    /// Explicit acknowledgement of a planning-race or duplicate-task warning on create.
    #[schemars(description = "create after competing plan or duplicate warning.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub confirm_warning: Option<bool>,

    // Explicit repository containing this task's code changes.
    #[serde(default)]
    pub target_repo: Option<String>,

    /// Expected integration branch in the target repository.
    #[schemars(
        description = "Integration branch; omitted target_repo keeps binding or current repo."
    )]
    #[serde(default)]
    pub target_branch: Option<String>,

    /// Override the alive-worker safety guard on `action=reset` (cas-86c5).
    ///
    /// By default, `reset` refuses to drop the lease of a task whose
    /// assignee has a fresh heartbeat — the worker is alive and actively
    /// working the task. Pass `force=true` to override this guard and
    /// reset anyway. The audit note will record that the reset was forced.
    ///
    /// On `action=start`, `force=true` starts a task whose Cassy Cloud claim
    /// a peer session of this repository holds on another machine. The start
    /// refusal names that override, so the schema text stays short.
    #[schemars(description = "reset despite fresh heartbeat; audited.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub force: Option<bool>,
}

/// Unified rule operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct RuleRequest {
    /// Verified Commander message ID for relayed hard-rule approval or a deletion decision.
    #[serde(default)]
    pub approval_notification_id: Option<i64>,
    /// For reconcile, keep or retire the active store rule whose tracked file was deleted.
    #[serde(default)]
    pub decision: Option<String>,
    /// Person; quote/scope required. Update "" clears.
    #[serde(default)]
    pub stakeholder: Option<String>,
    /// Verbatim stakeholder words.
    #[serde(default)]
    pub stakeholder_quote: Option<String>,
    /// Instruction scope.
    #[serde(default)]
    pub stakeholder_scope: Option<String>,
    /// RFC3339 review date; required for attributed hard rules.
    #[serde(default)]
    pub review_after: Option<String>,
    /// Peer drift snapshot JSON.
    #[serde(default)]
    pub peer_snapshot: Option<String>,
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::rule_action_schema",
        description = "list=proven; helpful=vote; promote needs change_note; delete=tombstone; drift=read-only comparison; reconcile=choose keep or retire after a tracked deletion."
    )]
    pub action: String,

    /// Rule ID (for get, update, delete, helpful, harmful)
    #[schemars(description = "Rule ID")]
    #[serde(default)]
    pub id: Option<String>,

    /// Content (for create, update)
    #[schemars(description = "Instruction")]
    #[serde(default)]
    pub content: Option<String>,

    /// Paths pattern (for create, update)
    #[schemars(description = "File globs")]
    #[serde(default)]
    pub paths: Option<String>,

    /// Tags (comma-separated)
    #[schemars(description = "CSV tags")]
    #[serde(default)]
    pub tags: Option<String>,

    /// Source entry IDs (comma-separated, for create)
    #[schemars(description = "CSV source memory IDs")]
    #[serde(default)]
    pub source_ids: Option<String>,

    /// Limit for list operations
    #[schemars(description = "Max rows")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Scope filter
    #[schemars(description = "global or project")]
    #[serde(default)]
    pub scope: Option<String>,

    /// Auto-approve tools (for create, update)
    #[schemars(description = "CSV safe tools to approve")]
    #[serde(default)]
    pub auto_approve_tools: Option<String>,

    /// Auto-approve paths (for create, update)
    #[schemars(description = "CSV auto-approval globs")]
    #[serde(default)]
    pub auto_approve_paths: Option<String>,

    /// Similarity threshold (for check_similar)
    #[schemars(description = "Similarity 0..1; default .75")]
    #[serde(default)]
    pub threshold: Option<f32>,

    /// Restore version; omit for previous.
    #[serde(default)]
    pub version: Option<i64>,

    /// Alias of version.
    #[serde(default)]
    pub version_id: Option<i64>,

    /// History actor.
    #[serde(default)]
    pub changed_by: Option<String>,

    /// History reason; required for promote.
    #[serde(default)]
    pub change_note: Option<String>,
}

/// Unified skill operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SkillRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::skill_action_schema",
        description = "Operation. `list` returns enabled skills only; `delete` tombstones; `sync` writes .claude/skills/; `use` records usage."
    )]
    pub action: String,

    /// Skill ID (for get, update, delete, enable, disable, use)
    #[schemars(description = "Skill ID for operations targeting a specific skill")]
    #[serde(default)]
    pub id: Option<String>,

    /// Name (required for create)
    #[schemars(description = "Human-readable name for the skill (required for create)")]
    #[serde(default)]
    pub name: Option<String>,

    /// Description (required for create, optional for update) - full body content
    #[schemars(
        description = "Full skill instructions/content (goes in SKILL.md body). Include commands, code examples, guidelines. Required for create."
    )]
    #[serde(default)]
    pub description: Option<String>,

    /// Invocation (required for create, optional for update)
    #[schemars(
        description = "How to invoke the skill (required for create). Examples: '/my-skill', 'cargo fmt', 'npm test'"
    )]
    #[serde(default)]
    pub invocation: Option<String>,

    /// Skill type: command, mcp, plugin, internal
    #[schemars(description = "Skill type: 'command', 'mcp', 'plugin', 'internal'")]
    #[serde(default)]
    pub skill_type: Option<String>,

    /// Tags (comma-separated)
    #[schemars(description = "Comma-separated tags")]
    #[serde(default)]
    pub tags: Option<String>,

    /// Source entry IDs (comma-separated, for create)
    #[schemars(description = "Source entry IDs this skill was derived from (comma-separated)")]
    #[serde(default)]
    pub source_ids: Option<String>,

    /// Limit for list operations
    #[schemars(description = "Maximum items to return")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Scope filter
    #[schemars(description = "Scope: 'global' or 'project'")]
    #[serde(default)]
    pub scope: Option<String>,

    /// Short summary - trigger description for frontmatter
    #[schemars(
        description = "Short trigger description (1-2 lines) for SKILL.md frontmatter. Describes WHEN to use the skill. Example: 'Run E2E tests. Use when running tests or debugging failures.'"
    )]
    #[serde(default)]
    pub summary: Option<String>,

    /// Example usage
    #[schemars(description = "Example usage of the skill")]
    #[serde(default)]
    pub example: Option<String>,

    /// Pre-conditions (comma-separated)
    #[schemars(description = "Pre-conditions required (comma-separated)")]
    #[serde(default)]
    pub preconditions: Option<String>,

    /// Post-conditions (comma-separated)
    #[schemars(description = "Expected post-conditions (comma-separated)")]
    #[serde(default)]
    pub postconditions: Option<String>,

    /// Validation script
    #[schemars(description = "Script to check if skill is available")]
    #[serde(default)]
    pub validation_script: Option<String>,

    /// Make skill invokable via slash command
    #[schemars(description = "Enable /skill-name invocation")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub invokable: Option<bool>,

    /// Argument hint for invokable skills
    #[schemars(description = "Argument hint (e.g., '[query]', '[file] [line]')")]
    #[serde(default)]
    pub argument_hint: Option<String>,

    /// Context mode for execution
    #[schemars(description = "Context mode: 'fork' for forked sub-agent")]
    #[serde(default)]
    pub context_mode: Option<String>,

    /// Agent type for execution
    #[schemars(description = "Agent type: 'Explore', 'code-reviewer', etc.")]
    #[serde(default)]
    pub agent_type: Option<String>,

    /// Allowed tools (comma-separated)
    #[schemars(description = "Allowed tools (comma-separated, e.g., 'Read,Grep,Glob')")]
    #[serde(default)]
    pub allowed_tools: Option<String>,

    /// Disallowed tools (comma-separated) — harness-enforced bans (Claude Code 2.1.152+)
    #[schemars(
        description = "Disallowed tools (comma-separated). Claude Code only; removed while the skill is active and cleared at the next user message, so not a guard."
    )]
    #[serde(default)]
    pub disallowed_tools: Option<String>,

    /// Start as draft
    #[schemars(description = "Create skill as draft (not enabled)")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub draft: Option<bool>,

    /// Disable model invocation (Claude Code 2.1.3+)
    #[schemars(description = "Prevent skill from invoking the model (for command-only skills)")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub disable_model_invocation: Option<bool>,

    /// Version number to restore; omitted restores the newest prior state.
    #[serde(default)]
    pub version: Option<i64>,

    /// Compatibility field for clients that call this version_id.
    #[serde(default)]
    pub version_id: Option<i64>,

    /// Actor recorded in skill history.
    #[serde(default)]
    pub changed_by: Option<String>,

    /// Reason recorded in skill history.
    #[serde(default)]
    pub change_note: Option<String>,
}

/// Unified spec operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SpecRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::spec_action_schema",
        description = "Operation. `get_for_task` returns the spec linked to a task."
    )]
    pub action: String,

    /// Spec ID (for show, update, delete, approve, reject, supersede, link, unlink)
    #[schemars(description = "Spec ID for operations targeting a specific spec")]
    #[serde(default)]
    pub id: Option<String>,

    /// Title (for create, update)
    #[schemars(description = "Spec title")]
    #[serde(default)]
    pub title: Option<String>,

    /// Summary (for create, update)
    #[schemars(description = "Brief summary of what this spec covers")]
    #[serde(default)]
    pub summary: Option<String>,

    /// Goals (comma-separated, for create, update)
    #[schemars(description = "Goals and objectives (comma-separated)")]
    #[serde(default)]
    pub goals: Option<String>,

    /// In scope items (comma-separated, for create, update)
    #[schemars(description = "What is in scope for this spec (comma-separated)")]
    #[serde(default)]
    pub in_scope: Option<String>,

    /// Out of scope items (comma-separated, for create, update)
    #[schemars(description = "What is explicitly out of scope (comma-separated)")]
    #[serde(default)]
    pub out_of_scope: Option<String>,

    /// Target users (comma-separated, for create, update)
    #[schemars(description = "Target users or personas (comma-separated)")]
    #[serde(default)]
    pub users: Option<String>,

    /// Technical requirements (comma-separated, for create, update)
    #[schemars(description = "Technical requirements and constraints (comma-separated)")]
    #[serde(default)]
    pub technical_requirements: Option<String>,

    /// Acceptance criteria (comma-separated, for create, update)
    #[schemars(description = "Acceptance criteria for completion (comma-separated)")]
    #[serde(default)]
    pub acceptance_criteria: Option<String>,

    /// Design notes (for create, update)
    #[schemars(description = "Design notes and decisions")]
    #[serde(default)]
    pub design_notes: Option<String>,

    /// Additional notes (for create, update)
    #[schemars(description = "Additional notes or context")]
    #[serde(default)]
    pub additional_notes: Option<String>,

    /// Spec type (for create, update, list)
    #[schemars(description = "Spec type: 'epic', 'feature', 'api', 'component', 'migration'")]
    #[serde(default)]
    pub spec_type: Option<String>,

    /// Status (for list filter)
    #[schemars(
        description = "Filter by status: 'draft', 'under_review', 'approved', 'superseded', 'rejected'"
    )]
    #[serde(default)]
    pub status: Option<String>,

    /// Associated task ID (for create, update, link, unlink)
    #[schemars(description = "Associated task ID (e.g., epic task)")]
    #[serde(default)]
    pub task_id: Option<String>,

    /// Source entry IDs (comma-separated, for create, update)
    #[schemars(description = "Source entry IDs this spec was derived from (comma-separated)")]
    #[serde(default)]
    pub source_ids: Option<String>,

    /// ID of spec being superseded (for supersede action)
    #[schemars(description = "ID of the spec being superseded")]
    #[serde(default)]
    pub supersedes_id: Option<String>,

    /// Create new version instead of modifying (for update)
    #[schemars(description = "Create a new version instead of modifying in place")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub new_version: Option<bool>,

    /// Tags (comma-separated)
    #[schemars(description = "Comma-separated tags")]
    #[serde(default)]
    pub tags: Option<String>,

    /// Scope filter
    #[schemars(description = "Scope: 'global' or 'project'")]
    #[serde(default)]
    pub scope: Option<String>,

    /// Limit for list operations
    #[schemars(description = "Maximum items to return")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,
}

/// Unified agent and loop operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct AgentRequest {
    /// Action to perform
    #[schemars(
        description = "Action: 'register', 'unregister', 'whoami', 'heartbeat', 'list', 'cleanup', 'session_start', 'session_end', 'loop_start', 'loop_cancel', 'loop_status', 'lease_history', 'queue_notify', 'queue_poll', 'queue_peek', 'queue_ack', 'inbox_poll', 'message'"
    )]
    pub action: String,

    /// Agent ID (for unregister, whoami)
    #[schemars(description = "Agent ID")]
    #[serde(default)]
    pub id: Option<String>,

    /// Name (for register)
    #[schemars(description = "Human-readable name for the agent")]
    #[serde(default)]
    pub name: Option<String>,

    /// Agent type: primary, sub_agent, worker, ci
    #[schemars(description = "Agent type: 'primary', 'sub_agent', 'worker', 'ci'")]
    #[serde(default)]
    pub agent_type: Option<String>,

    /// Parent agent ID (for sub-agents spawned by Task tool)
    #[schemars(description = "Parent agent ID if this is a sub-agent")]
    #[serde(default)]
    pub parent_id: Option<String>,

    /// Session ID (from Claude Code) - this becomes the agent ID
    #[schemars(description = "Session ID from Claude Code (used as agent ID)")]
    #[serde(default)]
    pub session_id: Option<String>,

    /// Task ID (for loop_start)
    #[schemars(description = "Task ID")]
    #[serde(default)]
    pub task_id: Option<String>,

    /// Marks a worker-to-supervisor message as a merge request.
    ///
    /// CAS derives and attaches the immutable merge-request envelope only for
    /// this explicit message type. Ordinary worker escalations that happen to
    /// mention a task (including after that task's branch merged) must remain
    /// free-form messages and reach the supervisor unchanged.
    #[schemars(
        description = "message action only: mark this worker-to-supervisor message as a merge request. CAS then attaches its immutable cas-merge-request envelope and may suppress it only when the requested branch tip has already landed. Omit or false for blockers, questions, close failures, and every other ordinary message."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub merge_request: Option<bool>,

    /// Marks a message as a blocker escalation (cas-8725).
    ///
    /// CAS attaches the `<cas-blocker …>` envelope, which is what lets the row
    /// wake an idle supervisor instead of waiting for the recipient's next
    /// turn. The sender's own words are never inspected: a message that merely
    /// says "BLOCKER" stays inbox-only.
    #[schemars(
        description = "message action only: mark this message as a blocker escalation. CAS attaches its cas-blocker envelope so an idle supervisor is woken instead of finding the row at its next turn. Omit or false for status updates, questions and ordinary traffic."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub blocker: Option<bool>,

    /// Suppress an idle supervisor wake while retaining ordinary inbox delivery.
    #[schemars(
        description = "message: false keeps this directed message inbox-only; acknowledgements and broadcasts never wake"
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub wake: Option<bool>,

    /// Explicit notification this message acknowledges or answers.
    ///
    /// The recipient can use this durable queue ID to distinguish a real reply
    /// from delayed spawn boilerplate; CAS confirms the referenced message
    /// only after validating that this sender is its intended recipient.
    #[schemars(
        description = "message action only: notification_id of the prior direct message this response explicitly acknowledges. CAS validates the two endpoints, marks that exact prior message confirmed, and renders the reply with the durable reference."
    )]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub in_reply_to: Option<i64>,

    /// Typed Commander turn kind for supervisor messages to `target=operator`.
    #[schemars(
        description = "Commander turn kind: answer, status, receipt, ask, blocker, or secret (summary=NAME; reply names its file)"
    )]
    #[serde(default)]
    pub kind: Option<String>,

    /// Quick-reply choices for a Commander ask.
    #[schemars(
        description = "message target=operator kind=ask: non-empty quick-reply labels; the selected label returns with in_reply_to"
    )]
    #[serde(default)]
    pub options: Option<Vec<String>>,

    /// Published artifact id to attach to a Commander turn.
    #[schemars(description = "Published artifact id to attach to a Commander turn")]
    #[serde(default)]
    pub attachment: Option<String>,

    /// cas-6853: a newer `all_workers` broadcast with the same key replaces
    /// this one for every worker that has not read it yet.
    #[schemars(
        description = "message target=all_workers only: supersede key. A later broadcast with the same key replaces this one for every worker that has not read it yet (e.g. 'epic-tip')."
    )]
    #[serde(default)]
    pub supersede_key: Option<String>,

    /// cas-6853: standing policy that also reaches workers registered after
    /// the broadcast. Other broadcasts reach only workers already registered.
    #[schemars(
        description = "message target=all_workers only: standing policy that workers spawned later still receive. Omit for ordinary broadcasts, which reach only workers registered when sent."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub sticky: Option<bool>,

    /// cas-207e: a Commander ask's deadline in seconds (from `remind_delay_secs`).
    #[schemars(description = "message kind=ask: deadline in seconds; needs remind_message")]
    #[serde(default)]
    pub remind_delay_secs: Option<i64>,

    /// cas-207e: the default action a Commander ask proceeds with at its deadline.
    #[schemars(description = "message kind=ask: default action at the deadline")]
    #[serde(default)]
    pub remind_message: Option<String>,

    /// Loop prompt (for loop_start)
    #[schemars(description = "The prompt to repeat each iteration")]
    #[serde(default)]
    pub prompt: Option<String>,

    /// Max iterations (for loop_start, 0 = unlimited)
    #[schemars(description = "Maximum iterations (0 = unlimited)")]
    #[serde(default, deserialize_with = "deser::option_u32")]
    pub max_iterations: Option<u32>,

    /// Completion promise (for loop_start)
    #[schemars(description = "Text that signals completion")]
    #[serde(default)]
    pub completion_promise: Option<String>,

    /// Cancel reason (for loop_cancel)
    #[schemars(description = "Reason for cancelling")]
    #[serde(default)]
    pub reason: Option<String>,

    /// Stale threshold seconds (for cleanup)
    #[schemars(description = "Seconds since last heartbeat to consider stale")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub stale_threshold_secs: Option<i64>,

    /// Limit for list operations
    #[schemars(description = "Maximum items to return")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    // ========== Queue Operations Fields (Factory Mode) ==========
    /// Supervisor ID (for queue_notify, queue_poll, queue_peek)
    #[schemars(description = "Supervisor agent ID for queue operations")]
    #[serde(default)]
    pub supervisor_id: Option<String>,

    /// Event type (for queue_notify)
    #[schemars(
        description = "Event type for notification: 'task_completed', 'task_blocked', 'worker_died', 'worker_idle'"
    )]
    #[serde(default)]
    pub event_type: Option<String>,

    /// Payload (for queue_notify)
    #[schemars(description = "JSON payload containing event details")]
    #[serde(default)]
    pub payload: Option<String>,

    /// Priority (for queue_notify)
    #[schemars(
        description = "Notification priority: 'critical' (0), 'high' (1), 'normal' (2, default)"
    )]
    #[serde(default)]
    pub priority: Option<String>,

    /// Notification ID (for queue_ack)
    #[schemars(description = "Notification ID to acknowledge")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub notification_id: Option<i64>,

    // ========== Message Queue Fields (Agent → Agent) ==========
    /// Target agent for message action (agent name, "supervisor", or "all_workers")
    #[schemars(
        description = "Target agent name, 'supervisor', or 'all_workers' for message action"
    )]
    #[serde(default)]
    pub target: Option<String>,

    /// Message content for message action (preferred over prompt for this action)
    #[schemars(
        description = "Message content to send (preferred over 'prompt' for message action)"
    )]
    #[serde(default)]
    pub message: Option<String>,

    /// Short summary of the message (shown in UI notifications)
    #[schemars(
        description = "Required for action=message (rejected without it): a short one-line summary of the message, shown as a preview in the UI"
    )]
    #[serde(default)]
    pub summary: Option<String>,

    /// Urgent (interrupt-and-redirect) delivery for the message action.
    #[schemars(
        description = "When true, deliver the message URGENTLY: interrupt the target worker's in-flight turn (Esc) and inject the correction as its next prompt, bypassing the Claude Code inbox. Discards the worker's in-flight reasoning/partial work — use only when the worker is demonstrably off the rails. Default false = normal inbox/queue delivery."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub urgent: Option<bool>,
}

/// Unified personal pattern operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct PatternRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::pattern_action_schema",
        description = "Operation. team_* actions require team_id: `team_share` shares a personal pattern, `team_adopt` adopts a team suggestion. `adopt` creates a pattern from a rule."
    )]
    pub action: String,

    /// Pattern ID (for show, update, archive, helpful, harmful, team_share)
    #[schemars(description = "Pattern ID for operations targeting a specific pattern")]
    #[serde(default)]
    pub id: Option<String>,

    /// Content (for create, team_create_suggestion)
    #[schemars(description = "Pattern content/instruction text")]
    #[serde(default)]
    pub content: Option<String>,

    /// Category (for create, update, list filter, team_create_suggestion)
    #[schemars(
        description = "Category: 'convention', 'security', 'performance', 'architecture', 'error_handling', 'general'"
    )]
    #[serde(default)]
    pub category: Option<String>,

    /// Priority 0-3 (for create, update, team_create_suggestion). Accepts
    /// numeric, numeric string, or named alias.
    #[schemars(
        description = "Priority: 0=Critical, 1=High, 2=Medium (default), 3=Low. \
                       Accepts numeric (0-3) or named alias (critical/high/medium/low)."
    )]
    #[serde(default, deserialize_with = "deser::option_priority")]
    pub priority: Option<u8>,

    /// Propagation mode (for create, update)
    #[schemars(description = "Propagation: 'all_projects' (default), 'tagged_projects'")]
    #[serde(default)]
    pub propagation: Option<String>,

    /// Propagation tags (comma-separated, for create, update when propagation=tagged_projects)
    #[schemars(
        description = "Comma-separated tags for tagged_projects propagation (e.g., 'elixir,phoenix')"
    )]
    #[serde(default)]
    pub tags: Option<String>,

    /// Status filter (for list): active, archived, all
    #[schemars(description = "Filter by status: 'active' (default), 'archived', 'all'")]
    #[serde(default)]
    pub status: Option<String>,

    /// Rule ID (for adopt action)
    #[schemars(description = "CAS rule ID to adopt as a personal pattern (for adopt action)")]
    #[serde(default)]
    pub rule_id: Option<String>,

    /// Limit for list operations
    #[schemars(description = "Maximum items to return")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Team ID (for team_* actions)
    #[schemars(description = "Team ID for team suggestion operations")]
    #[serde(default)]
    pub team_id: Option<String>,

    /// Suggestion ID (for team_adopt, team_dismiss, team_recommend, team_archive_suggestion, team_suggestion_analytics)
    #[schemars(description = "Suggestion ID for team suggestion operations")]
    #[serde(default)]
    pub suggestion_id: Option<String>,

    /// Pattern ID to share (for team_share)
    #[schemars(description = "Personal pattern ID to share as team suggestion")]
    #[serde(default)]
    pub pattern_id: Option<String>,

    /// Recommended flag (for team_recommend)
    #[schemars(description = "Whether to mark suggestion as recommended (default: true)")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub recommended: Option<bool>,

    /// Include dismissed suggestions (for team_suggestions)
    #[schemars(description = "Include dismissed suggestions in listing (default: false)")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_dismissed: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct VerificationAddRequest {
    /// Task ID that was verified
    #[schemars(description = "ID of the task that was verified")]
    pub task_id: String,

    /// Verification status
    #[schemars(
        description = "Status: 'approved', 'rejected', 'supervisor_call' (question in summary; supervisor answers with add on the same dispatch), 'error', 'skipped'"
    )]
    pub status: String,

    /// Summary of the verification decision
    #[schemars(description = "Summary explaining the verification decision")]
    pub summary: String,

    /// Confidence score (0.0-1.0)
    #[schemars(description = "Confidence score from 0.0 to 1.0")]
    #[serde(default)]
    pub confidence: Option<f32>,

    /// Issues found during verification (JSON array of issue objects)
    #[schemars(
        description = "JSON-encoded array (maximum 512 KiB) of issue objects. Required string fields: `category` and `problem`. Optional `file`: omit it (or send null) for a finding about the whole delivery. Each finding also carries `triage`: {severity: money|data_loss|broken|awkward|cosmetic, reach: main|secondary|theoretical, journey: id, repro: observed command/outcome}; omitted triage defaults to theoretical. Optional `impact`: `correctness` or `safety` (blocking, the only impacts that can reject), or `signal`, `user_experience` and `improvement` (warnings that approve; they stay in the verdict and file no task). Omitted impact is non-blocking: only `correctness` or `safety` can reject. Optional fields: `line` (non-negative 32-bit integer), `severity` (`blocking` or `warning`, default `blocking`; `high` aliases `blocking`), `code` (string, default empty), and `suggestion` (string or null). `description` and `message` alias `problem`; `fix` aliases `suggestion`. Example: [{\"file\": \"src/main.rs\", \"line\": 42, \"severity\": \"blocking\", \"category\": \"todo_comment\", \"code\": \"// TODO\", \"problem\": \"Found TODO\", \"suggestion\": \"Implement it\"}]"
    )]
    #[serde(default)]
    pub issues: Option<String>,

    /// What the review checked; a recorded rejection needs every review area.
    #[schemars(
        description = "JSON object naming each review area `clean` or `findings`, e.g. {\"criterion 1\":\"clean\",\"risk concurrency\":\"findings\"}. Required to reject."
    )]
    #[serde(default)]
    pub coverage: Option<String>,

    /// Whether the approach stands, and the simplest safe version.
    #[schemars(
        description = "JSON object {\"stands\":true|false,\"why\":\"...\",\"simplest\":\"...\"}. Required to reject a task that was rejected before."
    )]
    #[serde(default)]
    pub approach: Option<String>,

    /// Files that were reviewed
    #[schemars(description = "Comma-separated list of files that were reviewed")]
    #[serde(default)]
    pub files_reviewed: Option<String>,

    /// Explicit review duration; omitted values use durable timing boundaries.
    #[schemars(
        description = "Optional duration override in milliseconds. Omitted: child bound-to-consumed time, or dispatch-to-verdict fallback including review wait for direct verdicts."
    )]
    #[serde(default)]
    pub duration_ms: Option<u64>,

    /// Verification type: 'task' (default) or 'epic'
    #[schemars(description = "Verification type: 'task' (default) or 'epic'")]
    #[serde(default)]
    pub verification_type: Option<String>,

    /// Legacy explicit bearer compatibility. New task-verifier children use
    /// a sealed server-side handoff and omit this field.
    #[schemars(
        description = "Legacy explicit task-verifier bearer; new registered verifier children omit it and use their server-bound handoff"
    )]
    #[serde(default)]
    pub verifier_capability: Option<String>,

    /// Exact dispatch to resolve; a supervisor may omit it for one live active cycle.
    #[schemars(
        description = "Exact durable verification dispatch ID; supervisor add may infer the unique unexpired active dispatch; expired recovery requires an explicit ID"
    )]
    #[serde(default)]
    pub dispatch_id: Option<String>,
}

pub(crate) mod deser;
mod ops_secondary;

pub use crate::types::ops_secondary::{
    ArtifactRequest, CoordinationRequest, ExecuteRequest, FactoryRequest, KnowledgeRequest,
    SearchContextRequest, SystemRequest, TeamRequest, ThemeRequest, VerificationRequest,
};

#[cfg(test)]
#[path = "types_tests/tests.rs"]
mod tests;

#[cfg(test)]
mod worker_delivery_request_tests {
    use super::TaskRequest;

    #[test]
    fn legacy_close_request_omitting_completion_receipt_deserializes_unchanged() {
        let request: TaskRequest =
            serde_json::from_str(r#"{"action":"close","id":"cas-legacy","reason":"done"}"#)
                .unwrap();
        assert_eq!(request.action, "close");
        assert_eq!(request.id.as_deref(), Some("cas-legacy"));
        assert_eq!(request.reason.as_deref(), Some("done"));
        assert_eq!(request.no_delivery, None);
        assert!(request.completion_receipt.is_none());
        assert!(request.external_verification_receipt.is_none());
        assert_eq!(request.negative_result, None);
        assert!(request.negative_result_artifact_path.is_none());
        assert!(request.negative_result_reference.is_none());
    }

    #[test]
    fn completion_receipt_is_additive_opaque_json_at_the_mcp_boundary() {
        let request: TaskRequest = serde_json::from_str(
            r#"{"action":"close","id":"cas-new","completion_receipt":"{\"task_id\":\"cas-new\"}"}"#,
        )
        .unwrap();
        assert_eq!(
            request.completion_receipt.as_deref(),
            Some(r#"{"task_id":"cas-new"}"#)
        );
    }

    #[test]
    fn no_delivery_close_declaration_is_exposed_and_deserializes_cas_a94f() {
        let request: TaskRequest = serde_json::from_value(serde_json::json!({
            "action": "close", "id": "cas-helper", "reason": "Simulator released",
            "no_delivery": "true",
        }))
        .unwrap();
        assert_eq!(request.no_delivery, Some(true));
        assert!(request.execution_note.is_none());
        assert!(request.external_ref.is_none());
        let schema = serde_json::to_value(schemars::schema_for!(TaskRequest)).unwrap();
        let description = schema["properties"]["no_delivery"]["description"]
            .as_str()
            .unwrap();

        assert!(
            serde_json::from_value::<TaskRequest>(serde_json::json!({
                "action": "close", "no_delivery": {"reason": "untyped"},
            }))
            .is_err()
        );
    }

    #[test]
    fn external_verification_receipt_is_separate_from_worker_completion_receipt() {
        let request: TaskRequest = serde_json::from_str(
            r#"{"action":"close","id":"cas-external","external_verification_receipt":"dr-0123456789abcdef01234567"}"#,
        )
        .unwrap();
        assert_eq!(
            request.external_verification_receipt.as_deref(),
            Some("dr-0123456789abcdef01234567")
        );
        assert!(request.completion_receipt.is_none());
    }

    #[test]
    fn negative_result_receipts_are_additive_at_the_mcp_boundary() {
        let request: TaskRequest = serde_json::from_str(
            r#"{"action":"close","id":"cas-negative","reason":"experiment regressed","negative_result":true,"negative_result_artifact_path":"/durable/cas-negative/proof.json","negative_result_reference":"https://github.com/pippenz/cas/pull/242"}"#,
        )
        .unwrap();
        assert_eq!(request.negative_result, Some(true));
        assert_eq!(
            request.negative_result_artifact_path.as_deref(),
            Some("/durable/cas-negative/proof.json")
        );
        assert_eq!(
            request.negative_result_reference.as_deref(),
            Some("https://github.com/pippenz/cas/pull/242")
        );
    }

    #[test]
    fn request_changes_class_audit_fields_are_additive_at_the_mcp_boundary_cas_bc25() {
        let request: TaskRequest = serde_json::from_str(
            r#"{"action":"request_changes","id":"cas-x","reason":"fix","class_audit":"test(ui::)"}"#,
        )
        .unwrap();
        assert_eq!(request.class_audit.as_deref(), Some("test(ui::)"));
    }
}
