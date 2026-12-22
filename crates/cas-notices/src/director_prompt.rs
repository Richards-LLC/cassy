//! A prompt the director sends, and its durable form in the prompt queue.

/// A prompt to be injected into an agent's terminal
#[derive(Debug, Clone)]
pub struct Prompt {
    /// Immutable delivery identity for CI-completed signals. Final release
    /// must not substitute a later tip from the reused worker lane.
    pub merge_alert: Option<MergeAlertEvidence>,
    /// Green CI intent assigned by the readiness producer, independent of prose.
    pub merge_ready: bool,
    /// Target agent name (worker name or "supervisor")
    pub target: String,
    /// Typed routing for a routine worker stall nudge; always uses the durable queue.
    pub stall_nudge_task: Option<String>,
    /// Prompt text to inject
    pub text: String,
    /// cas-ed6c/cas-38e3: `Some(worker)` when this prompt is a taskless-worker
    /// alert about `worker` (`WorkerIdle` or `AgentRegistered`) — threaded down
    /// to `deliver_to_worker` so the
    /// queued inbox row can be tagged for later retraction
    /// (`TeamsManager::prune_stale_idle_alerts`) if the worker gains a real
    /// assignment before the recipient ever reads it. `None` for every
    /// other prompt kind, INCLUDING MERGE REQUIRED alerts — those use
    /// `retract_task` instead (see its doc).
    pub retract_worker: Option<String>,
    /// cas-e48f: `Some(task_id)` when this prompt is the actionable MERGE
    /// REQUIRED / `AwaitingMerge` idle alert (`merge_required_idle_prompt_text`)
    /// — threaded down to `deliver_to_worker` so the queued inbox row can be
    /// tagged for later retraction (`TeamsManager::prune_stale_merge_alerts`)
    /// if the merge lands, or the task leaves `AwaitingMerge`, before the
    /// recipient ever reads it. Deliberately NOT `retract_worker`: a merge
    /// alert's staleness is about this task's live unmerged-commit count
    /// against the CURRENT epic tip, not about the named worker's assignment
    /// state — a worker can be reassigned elsewhere while its own merge is
    /// still genuinely outstanding, and a merge can land while the worker
    /// stays idle with no new assignment at all. `None` for every other
    /// prompt kind, including the plain informational (non-merge)
    /// close-rejected idle wording, which still uses `retract_worker`.
    pub retract_task: Option<String>,
    /// Epic id carried by an `EpicAllSubtasksClosed` occurrence. The same id
    /// drives the last-mile live-state check and best-effort retraction of an
    /// unread Teams inbox row if the epic closes or a subtask reopens.
    pub retract_epic: Option<String>,
    /// Taskless worker prompts must be checked once more against a fresh
    /// store snapshot immediately before their PTY/inbox injection. Epic
    /// prompts use `retract_epic` for the same last-mile race; this field is
    /// specific to worker-assignment currency.
    pub drop_if_worker_assigned: Option<String>,
    /// cas-ae6d (GH #100): this prompt is loss-intolerant — dropping it leaves
    /// a worker parked with an assignment it was never told about, and the
    /// event detector's `task_assigned_announced` guard guarantees no second
    /// chance. The daemon routes such a prompt through the durable
    /// `prompt_queue` (readiness-gated + retrying) whenever the recipient's
    /// channel is a PTY that cannot take it right now, and re-queues it if a
    /// direct attempt fails or is deferred. `false` for informational prompts,
    /// which keep their historical one-shot delivery.
    pub durable_retry: bool,
}

impl Prompt {
    pub fn is_merge_ready(&self) -> bool {
        self.merge_ready && self.merge_alert.is_some()
    }
}

/// Live evidence backing a MERGE REQUIRED idle alert, computed at send time
/// (cas-6883) so the alert is self-verifying instead of asserting stale
/// state. `epic_sha` is the epic branch's tip at the moment the unmerged
/// count was computed — if a supervisor's own `epic_status` shows a
/// different SHA, the branch has moved and this alert may already be
/// out of date again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MergeAlertEvidence {
    pub task_id: String,
    pub factory_branch: String,
    pub factory_tip: String,
    pub unmerged_count: u32,
    pub epic_sha: String,
    /// Exact local or remote-tracking epic ref used for the count.
    pub checked_epic_ref: String,
    /// Present when local and remote-tracking refs both resolved but did
    /// not describe the same tip/count.
    pub ref_disagreement: Option<String>,
    /// The local epic already contains the factory work, but the authoritative
    /// origin epic does not. The supervisor should push the epic, not repeat
    /// the local merge.
    pub push_required: bool,
}

/// Retraction identity must survive a queued director wake's wait for input.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct DirectorPromptContext {
    // Preserve the released delivery tip across queue delays and worker reuse.
    #[serde(default)]
    pub merge_alert: Option<MergeAlertEvidence>,
    pub retract_worker: Option<String>,
    pub retract_task: Option<String>,
    pub retract_epic: Option<String>,
    pub drop_if_worker_assigned: Option<String>,
}

/// Only a daemon-stamped queue row may use this context for wake authority.
pub fn parse_director_prompt(
    target: &str,
    text: &str,
) -> Option<Prompt> {
    let (body, json) = text.rsplit_once("\n\n<cas-director-prompt>")?;
    let context: DirectorPromptContext =
        serde_json::from_str(json.strip_suffix("</cas-director-prompt>")?).ok()?;
    Some(Prompt {
        target: target.into(), text: body.into(),
        retract_worker: context.retract_worker, retract_task: context.retract_task,
        retract_epic: context.retract_epic, drop_if_worker_assigned: context.drop_if_worker_assigned,
        merge_ready: false, merge_alert: context.merge_alert, stall_nudge_task: None, durable_retry: true,
    })
}
