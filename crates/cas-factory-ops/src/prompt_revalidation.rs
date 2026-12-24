use cas_types::{Task, TaskStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub use cas_types::{
    LifecycleEnvelope, parse_lifecycle_envelope,
    parse_verification_dispatch_envelope,
};

pub struct Application;

pub enum DeliveryContent {
    Present,
    Dropped,
    Unknown,
}

pub trait PromptRevalidationHooks {
    fn measured_branch(&self, repo: &Path, task: &Task, assignee: &str) -> String;
    fn delivery_content(&self, repo: &Path, branch_tip: &str, target_tip: &str) -> DeliveryContent;
    fn supervisor_prefix(&self) -> &'static str;
}

impl PromptRevalidationHooks for Application {
    fn measured_branch(&self, repo: &Path, task: &Task, assignee: &str) -> String {
        crate::host::host().measured_branch(repo, task, assignee)
    }

    fn delivery_content(&self, repo: &Path, branch_tip: &str, target_tip: &str) -> DeliveryContent {
        crate::host::host().delivery_content(repo, branch_tip, target_tip)
    }

    fn supervisor_prefix(&self) -> &'static str {
        crate::tool_prefix::supervisor_prefix()
    }
}

const MERGE_ENVELOPE_OPEN: &str = "<cas-merge-request>";
const MERGE_ENVELOPE_CLOSE: &str = "</cas-merge-request>";
const DELIVERY_PR_MERGED_ENVELOPE_CLOSE: &str = "</delivery-pr-merged>";

/// CAS-emitted envelopes that join `<cas-merge-request>` as things a
/// registered worker may wake an idle supervisor with.
///
/// Blocker and verification envelopes are attached by CAS; status/ready is
/// attached when a worker explicitly supplies `kind=status|ready`. The wake
/// gate also requires the server-stamped row origin, so the grammar alone is
/// not authority — see `FactoryDaemon::supervisor_wake_class`.
const BLOCKER_ENVELOPE_OPEN: &str = "<cas-blocker ";
const BLOCKER_ENVELOPE_CLOSE: &str = "</cas-blocker>";
const WORKER_ACTION_ENVELOPE_OPEN: &str = "<cas-worker-action ";
const WORKER_ACTION_ENVELOPE_CLOSE: &str = "</cas-worker-action>";
const VERIFICATION_DISPATCH_ENVELOPE_OPEN: &str = "<cas-verification-dispatch ";
const VERIFICATION_DISPATCH_ENVELOPE_CLOSE: &str = "</cas-verification-dispatch>";
const ASSIGNMENT_ENVELOPE_OPEN: &str = "<cas-assignment ";

fn assignment_phrase_end(prompt: &str) -> Option<usize> {
    let lowered = prompt.to_ascii_lowercase();
    [
        "you have been assigned",
        "you are assigned",
        "you're assigned",
        "assigned task",
        "you were spawned for task",
    ]
    .iter()
    .filter_map(|phrase| lowered.find(phrase).map(|start| (start, phrase.len())))
    .min_by_key(|(start, _)| *start)
    .map(|(start, len)| start + len)
}

/// Preserve the send-time task binding across daemon, hook and inbox delivery.
/// An ambiguous current assignment has no task id: uncertainty must deliver.
pub fn attach_assignment_envelope(message: &str, task_id: Option<&str>) -> String {
    let task_attribute = task_id
        .map(|id| format!(" task_id=\"{}\"", xml_attribute_value(id)))
        .unwrap_or_default();
    format!("<cas-assignment{task_attribute}/>\n{message}")
}

/// Queue advancement has already started the task. This server-owned intent
/// asks the worker to continue it, rather than replay an obsolete start prompt.
pub fn attach_queue_continuation(message: &str, task_id: &str) -> String {
    format!("<cas-assignment task_id=\"{}\" intent=\"continue\"/>\n{message}",
        xml_attribute_value(task_id))
}

/// A supervisor's answer about work this recipient already owns is conversation,
/// not another instruction to start it. Ingress validates ownership first.
pub fn attach_assignment_followup(message: &str, task_id: &str) -> String {
    format!("<cas-assignment task_id=\"{}\" intent=\"followup\"/>\n{message}",
        xml_attribute_value(task_id))
}

fn is_queue_continuation(prompt: &str) -> bool {
    prompt.starts_with(ASSIGNMENT_ENVELOPE_OPEN)
        && prompt.find('>').and_then(|end| xml_attribute(&prompt[..end], "intent")) == Some("continue")
}

/// Caller text cannot supply a durable server assignment binding. Remove
/// leading lookalikes at ingress before any server-authored framing is added.
pub fn strip_assignment_envelopes(mut message: &str) -> &str {
    loop {
        let candidate = message.trim_start();
        if !(candidate.starts_with(ASSIGNMENT_ENVELOPE_OPEN)
            || candidate.starts_with("<cas-assignment/>"))
        {
            return message;
        }
        let Some(end) = candidate.find('>') else {
            return message;
        };
        message = candidate[end + 1..].trim_start();
    }
}

pub fn is_assignment_prompt(prompt: &str) -> bool {
    assignment_phrase_end(prompt).is_some()
}

/// The task id an assignment-like prompt asks its recipient to start.
///
/// This is deliberately shared by daemon delivery and `inbox_poll`: an
/// assignment queued before a task reaches a terminal state must not become a
/// fresh-looking `task start` instruction merely because it took a different
/// transport. Spawn briefs use the same imperative shape and therefore belong
/// to this contract too.
pub fn assignment_solicited_task_id(prompt: &str) -> Option<String> {
    // Quiet delivery can prefix the server envelope after ingress framing.
    let prompt = prompt
        .strip_prefix(cas_store::QUIET_MESSAGE_MARKER)
        .map(str::trim_start)
        .unwrap_or(prompt);
    if prompt.starts_with(ASSIGNMENT_ENVELOPE_OPEN) || prompt.starts_with("<cas-assignment/>") {
        let tag = prompt.get(..prompt.find('>')?)?;
        if xml_attribute(tag, "intent") == Some("followup") {
            return None;
        }
        return xml_attribute(tag, "task_id")
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
    }
    // Legacy/director prompts have no binding. Only inspect the assignment
    // clause: a prior task's close receipt or quoted start command is context.
    let prompt = &prompt[assignment_phrase_end(prompt)?..];
    let lowered = prompt.to_ascii_lowercase();
    for marker in [
        "action=start id=",
        "task id:",
        "assigned task ",
        "spawned for task ",
    ] {
        if let Some(index) = lowered.find(marker)
            && let Some(id) = first_task_id_token(&prompt[index + marker.len()..])
        {
            return Some(id);
        }
    }
    first_task_id_token(prompt)
}

/// Return the task id named by an urgent assignment/recovery instruction.
///
/// Unlike ordinary stop messages, an urgent assignment is allowed to arm a
/// worker halt only when the named task exists and belongs to that worker.
/// Keep this parser narrow: the common supervisor form is `Task cas-xxxx is
/// assigned`, while the factory incident form is `new task cas-xxxx assigned`.
pub fn urgent_assignment_task_id(prompt: &str) -> Option<String> {
    if let Some(id) = assignment_solicited_task_id(prompt) {
        return Some(id);
    }

    let lowered = prompt.to_ascii_lowercase();
    for marker in ["new task ", "task "] {
        let mut search_from = 0;
        while let Some(relative) = lowered[search_from..].find(marker) {
            let marker_start = search_from + relative;
            let suffix_start = marker_start + marker.len();
            let suffix = &prompt[suffix_start..];
            let lowered_suffix = &lowered[suffix_start..];
            if let Some(id) = first_task_id_token(suffix)
                && lowered_suffix
                    .get(..lowered_suffix.len().min(96))
                    .is_some_and(|nearby| nearby.contains("assigned"))
            {
                return Some(id);
            }
            search_from = suffix_start;
        }
    }
    None
}

/// Terminal task states make an assignment's `task start` imperative stale.
/// Missing/unreadable state deliberately returns false: delivery must fail
/// open unless Cassy has positive terminal evidence.
pub fn assignment_targets_terminal_task(prompt: &str, status: TaskStatus) -> Option<String> {
    matches!(status, TaskStatus::Closed | TaskStatus::Cancelled)
        .then(|| assignment_solicited_task_id(prompt))
        .flatten()
}

/// A spawn-time assignment is stale once the addressed worker has already
/// moved its assigned task past `Open`. This is separate from terminal-task
/// suppression: an in-progress or parked task is still valid work, but its
/// original `task start` boilerplate is no longer an actionable instruction.
/// Require the same assignee so another worker's progress cannot suppress a
/// message that this recipient may still need.
pub fn assignment_targets_started_task(
    prompt: &str,
    status: TaskStatus,
    assignee: Option<&str>,
    recipient: &str,
) -> Option<String> {
    if status == TaskStatus::InProgress && is_queue_continuation(prompt) {
        return None;
    }
    matches!(
        status,
        TaskStatus::InProgress
            | TaskStatus::Blocked
            | TaskStatus::AwaitingMerge
    )
    .then(|| assignment_solicited_task_id(prompt))
    .flatten()
    .filter(|_| cas_types::task_assignee_matches(assignee, "", recipient))
}

/// Return the task state that makes an assignment/start prompt stale at the
/// final transport boundary. Terminal states are stale for every recipient;
/// non-terminal progress is stale only when the addressed worker is still the
/// task assignee. Missing or unreadable task state remains a delivery-fail-open
/// condition in the callers that load the task record.
pub fn assignment_stale_task(
    prompt: &str,
    status: TaskStatus,
    assignee: Option<&str>,
    recipient: &str,
) -> Option<(String, TaskStatus)> {
    assignment_targets_terminal_task(prompt, status)
        .or_else(|| assignment_targets_started_task(prompt, status, assignee, recipient))
        .map(|task_id| (task_id, status))
}

pub fn first_task_id_token(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .find(|token| {
            let Some(suffix) = token
                .strip_prefix("cas-")
                .or_else(|| token.strip_prefix("Cassy-"))
            else {
                return false;
            };
            // `<cas-blocker ...>` and `</cas-blocker>` are CAS envelope tags
            // appended after the caller's words, never task ids.
            let before = &text[..token.as_ptr() as usize - text.as_ptr() as usize];
            !before.ends_with('<')
                && !before.ends_with("</")
                && suffix.len() >= 4
                && suffix.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .map(|token| format!("cas-{}", &token[4..]))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRequestEnvelope {
    pub task_id: String,
    /// The tip the request is about, resolved LIVE at compose time unless
    /// source_freshness_unavailable marks it as unverified cached evidence.
    pub branch_tip: String,
    pub target_branch: String,
    pub target_branch_tip: String,
    /// The `factory_branch_anchor` recorded by the previous merge/close, when
    /// it differs from `branch_tip` (cas-b17c / GH #703).
    ///
    /// Present only on drift, and never used to decide suppression — it is
    /// carried so the supervisor can see that the worker has pushed past the
    /// last merge rather than having to infer it. Optional with a serde
    /// default so envelopes written by an older client still parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_tip: Option<String>,
    /// Number of commits in `branch_tip` that are not reachable from the
    /// target base at compose time.
    #[serde(default)]
    pub commits_not_on_target_base: u32,
    /// Pull request number when the worker or daemon already knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    /// A failed compose-time source refresh must remain deliverable across
    /// daemon and inbox revalidation; cached tips cannot authorize suppression.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_freshness_unavailable: Option<String>,
}

/// Daemon-authored lifecycle wake for a worker whose parked delivery PR has
/// merged. The receipt names the observed merge without asking the parked
/// worker to close again. Finalization belongs to the merge/verdict path;
/// missing approval is routed to supervisor reconciliation by the caller.
///
/// cas-d511: a delivery waiting on the release verdict owes the worker no
/// close (it would only answer WAITING FOR RELEASE VERDICT), so that notice is
/// quiet and says so.
pub fn delivery_pr_merged_envelope(
    task_id: &str,
    worker: &str,
    pr_number: u64,
    merge_commit: &str,
    release_wait: bool,
) -> String {
    let task_id = xml_attribute_value(task_id);
    let worker = xml_attribute_value(worker);
    let merge_commit = xml_attribute_value(merge_commit);
    let quiet = format!("{}\n", cas_store::QUIET_MESSAGE_MARKER);
    let next = if release_wait {
        format!("{task_id} waits for the release verdict, which closes it; nothing to do")
    } else {
        format!("{task_id} remains owned by Cassy's merge/verdict finalization; the worker owes no close action")
    };
    format!(
        "{quiet}<delivery-pr-merged task_id=\"{task_id}\" worker=\"{worker}\" pr_number=\"{pr_number}\" merge_commit=\"{merge_commit}\">\nPR #{pr_number} merged at {merge_commit}: {next}\n{DELIVERY_PR_MERGED_ENVELOPE_CLOSE}"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeRequestDecision {
    Pending { target_tip: String },
    AlreadyIntegrated { target_tip: String },
    Unverifiable,
}

/// What the daemon should do with a worker→supervisor merge request at
/// transport time (cas-6eab, GH #61).
///
/// The request is an instruction ("please merge `<tip>`"), so it is only worth
/// delivering while its premise holds. Two things can kill that premise
/// between the worker composing it and the supervisor reading it, and in the
/// reported sessions both routinely did — the supervisor had already merged
/// and already replied before the request arrived, on ~12 of ~20 closes:
///
/// - the branch tip is already an ancestor of the target branch (merged), or
/// - the task is no longer parked awaiting a merge (re-closed, reopened,
///   request_changes'd), so nothing is waiting on the supervisor at all, or
/// - the task's delivery anchor no longer names this request's immutable tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeRequestDelivery {
    /// Premise still holds — deliver, and tag the row so it can be retracted
    /// if the merge lands before the supervisor reads it.
    Deliver,
    /// The merge already landed. Suppress and tell the WORKER instead.
    SuppressLanded { target_tip: String },
    /// The task left `AwaitingMerge` — the request is moot whatever git says.
    SuppressResolved { status: TaskStatus },
    /// The task was reopened by `request_changes`, and this immutable tip is
    /// one of the delivery boundaries the supervisor explicitly declined.
    SuppressRequestChanges { status: TaskStatus },
    /// The task may have entered a later merge cycle, but the immutable tip
    /// this message asked the supervisor to merge was invalidated. This is
    /// deliberately distinct from `SuppressResolved`: a task can return to
    /// `AwaitingMerge` after request_changes, reset, or a reopen.
    SuppressInvalidatedAnchor { current_anchor: Option<String> },
}

/// Decide a merge request's fate from live state only (cas-6eab).
///
/// `task` is read fresh at transport time; `None` means it could not be read
/// at all. `envelope.branch_tip` is the delivery anchor captured when the
/// message was queued. `git` is the live reachability check for that anchor.
///
/// Fails open in exactly one direction: uncertainty (unreadable task,
/// unverifiable git) delivers. A suppression requires positive evidence that
/// the request is already satisfied, because the cost of wrongly suppressing
/// a genuine merge request is a stalled task, while the cost of delivering a
/// stale one is a supervisor round-trip.
pub fn merge_request_delivery_decision(
    task: Option<&Task>,
    envelope: &MergeRequestEnvelope,
    git: &MergeRequestDecision,
) -> MergeRequestDelivery {
    if envelope.source_freshness_unavailable.is_some() {
        return match task {
            Some(task) if task.is_terminal() => MergeRequestDelivery::SuppressResolved {
                status: task.status,
            },
            _ => MergeRequestDelivery::Deliver,
        };
    }
    if let Some(task) = task {
        if task.status != TaskStatus::AwaitingMerge {
            if task
                .deliverables
                .declined_factory_anchors()
                .iter()
                .any(|anchor| anchor == &envelope.branch_tip)
            {
                return MergeRequestDelivery::SuppressRequestChanges {
                    status: task.status,
                };
            }
            // A task with historical declined tips may have started a fresh
            // cycle. Its new branch tip is actionable; the old no-history
            // behavior remains moot for tasks that simply left AwaitingMerge.
            if task
                .deliverables
                .historical_factory_branch_anchors
                .is_empty()
            {
                return MergeRequestDelivery::SuppressResolved {
                    status: task.status,
                };
            }
        }
        let current_anchor = task.deliverables.factory_branch_anchor.as_deref();
        // An administrative reopen invalidates close authority, not a review
        // verdict. Its exact unreviewed tip is still an actionable delivery;
        // a newer active anchor or a terminal task remains authoritative.
        let recovered_unreviewed_tip = task.status != TaskStatus::AwaitingMerge
            && !task.is_terminal()
            && current_anchor.is_none()
            && task.deliverables.historical_factory_branch_anchors.contains(&envelope.branch_tip)
            && !task.deliverables.declined_factory_anchors().contains(&envelope.branch_tip);
        if current_anchor != Some(&envelope.branch_tip)
            && !(current_anchor.is_some() && envelope.anchor_tip.as_deref() == current_anchor)
            && !recovered_unreviewed_tip
        {
            return MergeRequestDelivery::SuppressInvalidatedAnchor {
                current_anchor: task.deliverables.factory_branch_anchor.clone(),
            };
        }
    }
    match git {
        MergeRequestDecision::AlreadyIntegrated { target_tip } => {
            MergeRequestDelivery::SuppressLanded {
                target_tip: target_tip.clone(),
            }
        }
        MergeRequestDecision::Pending { .. } | MergeRequestDecision::Unverifiable => {
            MergeRequestDelivery::Deliver
        }
    }
}

/// Guidance sent to the worker when the exact delivery anchor named by its
/// message has been invalidated. It may be tempting to describe an
/// `AwaitingMerge` task as still actionable here, but that can be a *later*
/// close cycle. Naming both anchors keeps the worker from asking the
/// supervisor to merge a declined or superseded tip.
pub fn merge_request_anchor_invalidated_guidance(
    task_id: &str,
    branch_tip: &str,
    current_anchor: Option<&str>,
) -> String {
    let current = current_anchor.unwrap_or("none (the prior delivery was invalidated)");
    format!(
        "Cassy suppressed your stale merge request for {task_id}: delivery anchor {branch_tip} \
         is no longer current (current anchor: {current}). Do not ask the supervisor to merge \
         the prior tip. Re-read the task with `task action=show id={task_id}` before sending \
         anything further about it."
    )
}

/// Human-readable annotation for a request composed after a worker pushed past
/// the task's parked anchor. The structured envelope carries the same values
/// for transport-time validation; this sentence keeps the supervisor's view
/// explicit about which tip is the current merge boundary.
pub fn merge_request_anchor_advanced_note(previous: &str, current: &str) -> String {
    format!(
        "Cassy delivery note: anchor advanced from `{previous}` to `{current}`; this merge request is for the current branch tip."
    )
}

/// Guidance sent to the worker when its merge request is suppressed because
/// the task is no longer parked (cas-6eab).
pub fn merge_request_moot_guidance(task_id: &str, status: TaskStatus) -> String {
    format!(
        "Cassy suppressed your merge request for {task_id}: the task is no longer awaiting a \
         merge (current status: {status}). Nothing is queued for the supervisor. Re-read the \
         task with `task action=show id={task_id}` before sending anything further about it."
    )
}

/// Guidance sent when a worker retries the exact delivery tip a supervisor
/// already declined with `request_changes`.
pub fn merge_request_request_changes_guidance(
    task_id: &str,
    branch_tip: &str,
    status: TaskStatus,
) -> String {
    format!(
        "Cassy suppressed your merge request for {task_id}: delivery tip {branch_tip} was already declined by the supervisor with request_changes (task is {status}). Do not ask the supervisor to merge that reviewed tip again; start a fresh task cycle and send only a new corrective tip."
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecyclePromptDecision {
    Deliver,
    SuppressStale { task_id: String },
    Unstructured,
}

/// What the daemon should do with a lifecycle prompt whose task state has
/// moved on (cas-7787, GH #160).
///
/// [`revalidate_lifecycle_prompt`] answers only "is this payload still true?".
/// That question is necessary but not sufficient, and treating it as
/// sufficient is the reported defect: in session cas-src-fast-pelican-83 the
/// `task_awaiting_merge` relays for cas-fe23 (18:51), cas-d897 (19:00),
/// cas-b69a (19:17) and cas-edee (19:26) were each enqueued correctly,
/// written to the supervisor's inbox, never transported, and then stamped
/// `suppressed_idle` at the exact second their task went
/// awaiting_merge → closed. Suppression was the right call for the PAYLOAD —
/// it had genuinely expired — and the wrong call for the FACT that a relay
/// the factory depends on had failed to arrive. Nothing recorded the failure,
/// so a human became the delivery mechanism for three finished lanes.
///
/// So staleness alone no longer decides. A stale row that was delivered is a
/// benign suppression; a stale row that was never transported is a delivery
/// FAILURE, and a wake-eligible one is a failure the factory cannot function
/// without knowing about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleStaleOutcome {
    /// Payload still true — hand it to transport.
    Deliver,
    /// Payload expired and the recipient already got it. Quiet suppression.
    SuppressDelivered { task_id: String },
    /// Payload expired and the recipient NEVER got it. Terminate the row (a
    /// live re-write would storm an expired premise) but record it loudly.
    UndeliveredRelayFailure { task_id: String },
}

/// Decide a stale lifecycle row's fate from the payload verdict plus the two
/// facts the payload cannot know: did it ever reach the recipient, and was it
/// load-bearing (cas-7787, GH #160).
///
/// Pure so the honesty contract is testable without a daemon or a harness.
///
/// Fails toward NOISE, deliberately and in one direction only: when a
/// wake-eligible relay is stale and undelivered we report a failure rather
/// than assume it was harmless. A false alarm costs the supervisor one glance
/// at `worker_status`; a missed one costs a parked lane an unbounded stall,
/// which is exactly what happened.
pub fn lifecycle_stale_outcome(
    decision: &LifecyclePromptDecision,
    wake_eligible: bool,
    transport_delivered: bool,
) -> LifecycleStaleOutcome {
    let LifecyclePromptDecision::SuppressStale { task_id } = decision else {
        return LifecycleStaleOutcome::Deliver;
    };
    // A non-wake lifecycle row (task_started / task_ready / task_closed) is
    // progress FYI. Losing one costs nothing the factory needs, so it keeps
    // the quiet path and does not train anyone to ignore the banner.
    if wake_eligible && !transport_delivered {
        return LifecycleStaleOutcome::UndeliveredRelayFailure {
            task_id: task_id.clone(),
        };
    }
    LifecycleStaleOutcome::SuppressDelivered {
        task_id: task_id.clone(),
    }
}

/// Operator-facing description of one positively stale, undelivered lifecycle relay
/// (cas-7787, GH #160).
///
/// States what did not happen and what to do, in that order, without
/// mentioning a queue stage or a prompt row — the reader is a supervisor
/// deciding whether a lane is waiting on them, not someone debugging Cassy.
pub fn undelivered_relay_notice(task_id: &str, summary: Option<&str>) -> String {
    let what = summary.unwrap_or("a task lifecycle transition");
    format!(
        "UNDELIVERED: the factory notified the supervisor that {task_id} needed them \
         ({what}) and that message never arrived. The task moved on before it could be \
         delivered, so it has been withdrawn rather than re-sent with an expired premise. \
         Check {task_id} directly — do not assume it was handled."
    )
}

/// Wake exhaustion is transport evidence, never evidence that a task moved on.
/// Task inference from the summary is diagnostic only; it cannot withdraw a row.
pub fn exhausted_wake_notice(
    notification_id: i64,
    prompt: &str,
    summary: Option<&str>,
    attempts: u32,
) -> String {
    let merge = parse_merge_request_envelope(prompt);
    let task_id = merge
        .as_ref()
        .map(|envelope| envelope.task_id.clone())
        .or_else(|| parse_lifecycle_envelope(prompt).map(|envelope| envelope.task_id))
        .or_else(|| parse_blocker_envelope(prompt).and_then(|envelope| envelope.task_id))
        .or_else(|| parse_worker_action_envelope(prompt).and_then(|envelope| envelope.task_id))
        .or_else(|| parse_verification_dispatch_envelope(prompt).map(|envelope| envelope.task_id))
        .or_else(|| summary.and_then(first_task_id_token));
    let subject = task_id.as_deref().unwrap_or("task unspecified");
    let mut notice = format!(
        "WAKE UNDELIVERED: notification_id={notification_id} ({subject}); wake retries exhausted \
         after {attempts} attempts. The message remains queued for the supervisor's next turn. \
         Read it with `coordination action=inbox_poll notification_id={notification_id}`; \
         do not assume it was handled."
    );
    if let Some(envelope) = merge {
        notice.push_str(&format!(
            " Review the merge request for {}: delivery {} into {}.",
            envelope.task_id, envelope.branch_tip, envelope.target_branch,
        ));
    } else if let Some(summary) = summary {
        notice.push_str(&format!(" Summary: {summary}"));
    }
    notice
}

/// Operator-facing description of one undelivered worker-death relay
/// (cas-3dcb, GH #168).
///
/// A death notice cannot be "stale" the way a task transition can — the worker
/// is still dead — so this says the opposite of the lifecycle notice: the fact
/// is still true, nobody was told, go look.
pub fn undelivered_worker_died_notice(worker_name: &str) -> String {
    format!(
        "UNDELIVERED: the factory tried to tell the supervisor that worker {worker_name} died \
         and that message never arrived. The worker is still gone and any work it held is \
         unattended. Run `factory action=worker_status` and re-assign {worker_name}'s \
         tasks — do not assume this was handled."
    )
}

/// cas-3dcb (GH #168): the worker-death relay wire format.
///
/// Producer ([`format_worker_died_relay`], called by orphan recovery) and
/// classifier ([`parse_worker_died_envelope`], called by the daemon's delivery
/// loop) share one definition on purpose. The daemon corroborates a
/// `lifecycle-wake:` source against a self-identifying envelope before it will
/// type anything into the supervisor pane, so a death notice that does not
/// parse here is silently demoted to ordinary chatter — the exact silence this
/// fixes. Keep the two functions adjacent and change them together.
const WORKER_DIED_ENVELOPE_OPEN: &str = "<worker-died ";
const SPAWN_PREASSIGN_FAILED_ENVELOPE_OPEN: &str = "<spawn-preassign-failed ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerDiedEnvelope {
    pub worker_id: String,
    pub worker_name: String,
    /// Death-incident identity — one incident yields one notice (cas-3dcb).
    pub incident: String,
    /// Durable `supervisor_queue.id` exposed to the recipient.
    pub notification_id: i64,
    /// Every registration UUID represented by this relay/batch.
    pub forensic_worker_ids: Vec<String>,
    /// Every durable notification represented by this relay/batch.
    pub coalesced_notification_ids: Vec<i64>,
    /// Tasks actually held when this registration died.
    pub held_tasks: Vec<String>,
    /// Tasks parked back to Open by orphan recovery.
    pub recovered_tasks: Vec<String>,
    /// Tasks whose unmerged pending deliveries were preserved (AwaitingMerge or
    /// Blocked; not released back to Open).
    pub preserved_delivery_tasks: Vec<String>,
    /// cas-2ffe (GH #915): the harness process's exit code, when observed.
    pub exit_code: Option<i32>,
    /// cas-2ffe: the signal that ended the harness process, when observed.
    pub exit_signal: Option<String>,
}

/// Why a worker's harness process ended (cas-2ffe, GH #915): the child-wait
/// status plus a bounded, redacted tail of its final output. Rendered as
/// structured envelope attributes and a quoted block, never spliced into the
/// relay's own lines, so harness output cannot impersonate them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerExitCause {
    pub exit_code: Option<i32>,
    pub exit_signal: Option<String>,
    pub output_tail: Option<String>,
}

impl WorkerExitCause {
    /// "terminated by signal …", "exited with code N" or a stated unknown.
    pub fn status(&self) -> String {
        match self
            .exit_signal
            .as_deref()
            .map(str::trim)
            .filter(|signal| !signal.is_empty())
        {
            Some(signal) => format!("terminated by signal {signal}"),
            None => match self.exit_code {
                Some(code) => format!("exited with code {code}"),
                None => "exit status unavailable".to_string(),
            },
        }
    }

    fn envelope_attributes(&self) -> String {
        let mut attributes = String::new();
        if let Some(code) = self.exit_code {
            attributes.push_str(&format!(" exit_code=\"{code}\""));
        }
        if let Some(signal) = self
            .exit_signal
            .as_deref()
            .map(xml_attribute_value)
            .filter(|signal| !signal.trim().is_empty())
        {
            attributes.push_str(&format!(" exit_signal=\"{signal}\""));
        }
        attributes
    }

    fn body_block(&self) -> String {
        let mut block = format!("Exit cause: {}\n", self.status());
        match self
            .output_tail
            .as_deref()
            .map(str::trim)
            .filter(|tail| !tail.is_empty())
        {
            Some(tail) => {
                block.push_str("Last harness output (bounded, redacted):\n");
                for line in tail.lines() {
                    // A fixed non-space prefix keeps every quoted line from
                    // matching a relay field (`Held at death:`, `</worker-died>`).
                    block.push_str("| ");
                    block.push_str(&line.replace("</worker-died>", "</worker-died\u{200b}>"));
                    block.push('\n');
                }
            }
            None => block.push_str("Last harness output: unavailable\n"),
        }
        block
    }
}

/// Render a worker-death relay for PTY injection into the supervisor's session.
#[allow(clippy::too_many_arguments)]
#[cfg(any(test, feature = "test-support"))]
pub fn format_worker_died_relay(
    worker_id: &str,
    worker_name: &str,
    incident: &str,
    reason: &str,
    held_tasks: &[String],
    recovered_tasks: &[String],
    notification_id: i64,
) -> String {
    format_worker_died_relay_with_exit(
        worker_id,
        worker_name,
        incident,
        reason,
        held_tasks,
        recovered_tasks,
        notification_id,
        None,
    )
}

/// [`format_worker_died_relay`] plus the harness exit cause (cas-2ffe). With
/// `exit = None` the output is byte-identical to the original relay.
#[allow(clippy::too_many_arguments)]
pub fn format_worker_died_relay_with_exit(
    worker_id: &str,
    worker_name: &str,
    incident: &str,
    reason: &str,
    held_tasks: &[String],
    recovered_tasks: &[String],
    notification_id: i64,
    exit: Option<&WorkerExitCause>,
) -> String {
    format_worker_died_relay_with_deliveries(
        worker_id,
        worker_name,
        incident,
        reason,
        held_tasks,
        recovered_tasks,
        &[],
        notification_id,
        exit,
    )
}

/// [`format_worker_died_relay_with_exit`] plus tasks preserved with unmerged
/// pending deliveries (not released to Open). When `preserved_delivery_tasks`
/// is empty, output is byte-identical to `format_worker_died_relay_with_exit`.
#[allow(clippy::too_many_arguments)]
pub fn format_worker_died_relay_with_deliveries(
    worker_id: &str,
    worker_name: &str,
    incident: &str,
    reason: &str,
    held_tasks: &[String],
    recovered_tasks: &[String],
    preserved_delivery_tasks: &[String],
    notification_id: i64,
    exit: Option<&WorkerExitCause>,
) -> String {
    let held = if held_tasks.is_empty() {
        "none".to_string()
    } else {
        held_tasks.join(", ")
    };
    let recovered = if recovered_tasks.is_empty() {
        "none".to_string()
    } else {
        recovered_tasks.join(", ")
    };
    let preserved_line = if preserved_delivery_tasks.is_empty() {
        String::new()
    } else {
        format!(
            "Preserved pending deliveries (not released to Open): {}\n",
            preserved_delivery_tasks.join(", ")
        )
    };
    let action_line = match (recovered_tasks.is_empty(), preserved_delivery_tasks.is_empty()) {
        (_, true) => "These tasks are unattended. Re-assign them or respawn a worker; `factory action=worker_status` shows the current fleet.",
        (true, false) => "Pending deliveries were preserved and NOT released to Open. Review/merge them or decline with `task action=request_changes` before spawning or reassigning a worker; `factory action=worker_status` shows the current fleet.",
        (false, false) => "Re-assign or respawn a worker for the Open tasks. Review/merge the preserved pending deliveries or decline with `task action=request_changes` before spawning or reassigning; `factory action=worker_status` shows the current fleet.",
    };
    let exit_attributes = exit
        .map(WorkerExitCause::envelope_attributes)
        .unwrap_or_default();
    let exit_block = exit.map(WorkerExitCause::body_block).unwrap_or_default();
    format!(
        "<worker-died worker_id=\"{worker_id}\" worker_name=\"{worker_name}\" \
         incident=\"{incident}\" notification_id=\"{notification_id}\"{exit_attributes}>\n\
         Worker {worker_name} died — {reason}.\n\
         Held at death: {held}\n\
         Parked back to Open: {recovered}\n\
         {preserved_line}{exit_block}{action_line}\n\
         Acknowledge this relay with `coordination action=message_ack \
         notification_id={notification_id}`. (`queue_ack` accepts the same durable ID.)\n\
         </worker-died>"
    )
}

/// Render one bounded summary for duplicate registry rows that expired without
/// holding or parking any task. The first notification remains the actionable
/// durable row; the rest are retained here as forensic identities and marked
/// coalesced in their two queue lanes before transport.
pub fn format_coalesced_worker_died_relay(
    worker_name: &str,
    worker_ids: &[String],
    incidents: &[String],
    notification_ids: &[i64],
) -> Option<String> {
    let worker_id = worker_ids.first()?;
    let incident = incidents.first()?;
    let notification_id = *notification_ids.first()?;
    Some(format!(
        "<worker-died worker_id=\"{worker_id}\" worker_name=\"{worker_name}\" \
         incident=\"{incident}\" notification_id=\"{notification_id}\" \
         coalesced_count=\"{}\">\n\
         Worker {worker_name} had {} duplicate registry rows expire.\n\
         No tasks were held or parked; no reassignment is required.\n\
         Forensic worker IDs: {}\n\
         Coalesced durable notification IDs: {}\n\
         Acknowledge this batch with `coordination action=message_ack \
         notification_id={notification_id}`. (`queue_ack` accepts the same durable ID.)\n\
         </worker-died>",
        worker_ids.len(),
        worker_ids.len(),
        worker_ids.join(", "),
        notification_ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", "),
    ))
}

fn worker_died_task_line(prompt: &str, prefix: &str) -> Vec<String> {
    let Some(value) = prompt
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(prefix))
    else {
        return Vec::new();
    };
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") || value.is_empty() {
        return Vec::new();
    }
    value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn worker_died_i64_line(prompt: &str, prefix: &str) -> Vec<i64> {
    worker_died_task_line(prompt, prefix)
        .into_iter()
        .filter_map(|value| value.parse().ok())
        .collect()
}

/// Parse a worker-death relay envelope, if this prompt is one.
pub fn parse_worker_died_envelope(prompt: &str) -> Option<WorkerDiedEnvelope> {
    let tag_end = prompt.find('>')?;
    let tag = &prompt[..tag_end];
    if !tag.starts_with(WORKER_DIED_ENVELOPE_OPEN) {
        return None;
    }
    let worker_id = xml_attribute(tag, "worker_id")?.to_string();
    let notification_id = xml_attribute(tag, "notification_id")?.parse().ok()?;
    let mut forensic_worker_ids = worker_died_task_line(prompt, "Forensic worker IDs:");
    if forensic_worker_ids.is_empty() {
        forensic_worker_ids.push(worker_id.clone());
    }
    let mut coalesced_notification_ids =
        worker_died_i64_line(prompt, "Coalesced durable notification IDs:");
    if coalesced_notification_ids.is_empty() {
        coalesced_notification_ids.push(notification_id);
    }
    Some(WorkerDiedEnvelope {
        worker_id,
        worker_name: xml_attribute(tag, "worker_name")?.to_string(),
        incident: xml_attribute(tag, "incident")?.to_string(),
        notification_id,
        forensic_worker_ids,
        coalesced_notification_ids,
        held_tasks: worker_died_task_line(prompt, "Held at death:"),
        recovered_tasks: worker_died_task_line(prompt, "Parked back to Open:"),
        preserved_delivery_tasks: worker_died_task_line(
            prompt,
            "Preserved pending deliveries (not released to Open):",
        ),
        exit_code: xml_attribute(tag, "exit_code").and_then(|code| code.parse().ok()),
        exit_signal: xml_attribute(tag, "exit_signal").map(str::to_string),
    })
}

/// Whether a prompt carries an envelope that authorizes a supervisor wake.
///
/// The `lifecycle-wake:` source marker states intent, but `prompt_queue.source`
/// is caller-settable, so the daemon corroborates it with the payload. Exactly
/// Factory health relays use the same constrained envelope boundary as task
/// lifecycle, worker-death, spawn, and CI alerts.
pub fn is_supervisor_wake_envelope(prompt: &str) -> bool {
    parse_lifecycle_envelope(prompt).is_some()
        || parse_worker_died_envelope(prompt).is_some()
        || parse_spawn_preassign_failed_envelope(prompt)
        || parse_ci_red_run_envelope(prompt)
        || parse_worker_attention_envelope(prompt)
        || parse_worker_action_envelope(prompt).is_some()
}

/// Worker idle/stall relay emitted by the factory daemon (cas-d4ae).
pub fn parse_worker_attention_envelope(prompt: &str) -> bool {
    cas_types::parse_worker_attention_envelope(prompt).is_some()
}

/// Spawn pre-assignment failures leave a registered worker idle and need the
/// same supervisor wake/retry semantics as other factory lifecycle failures.
pub fn parse_spawn_preassign_failed_envelope(prompt: &str) -> bool {
    prompt
        .strip_prefix(SPAWN_PREASSIGN_FAILED_ENVELOPE_OPEN)
        .is_some_and(|rest| {
            rest.contains("task_id=\"")
                && rest.contains("worker_name=\"")
                && rest.contains("notification_id=\"")
                && prompt.contains("</spawn-preassign-failed>")
        })
}

/// CI failures are emitted only by the daemon's GitHub watcher.  Keeping this
/// small, strict envelope check beside the existing lifecycle/death checks
/// preserves the supervisor PTY wake boundary: a caller-settable source alone
/// can never type arbitrary content into the supervisor pane.
pub fn parse_ci_red_run_envelope(prompt: &str) -> bool {
    cas_types::parse_ci_red_run_envelope(prompt).is_some()
}

pub fn select_unambiguous_merge_task<'a>(
    parked_tasks: &'a [Task],
    worker_id: &str,
    worker: &str,
    explicit_task_id: Option<&str>,
) -> Option<&'a Task> {
    let mut matches = parked_tasks.iter().filter(|task| {
        task.status == TaskStatus::AwaitingMerge
            && cas_types::task_assignee_matches(task.assignee.as_deref(), worker_id, worker)
            && explicit_task_id.is_none_or(|id| task.id == id)
    });
    let only = matches.next()?;
    matches.next().is_none().then_some(only)
}

/// Select the one task that can own an explicit merge request, including a
/// reopened task whose historical delivery anchors prove a prior
/// request_changes cycle. Fresh-cycle tasks remain eligible when their live
/// branch tip differs from those historical anchors.
pub fn select_merge_request_task<'a>(
    tasks: &'a [Task],
    worker_id: &str,
    worker: &str,
    explicit_task_id: Option<&str>,
) -> Option<&'a Task> {
    if let Some(task) = select_unambiguous_merge_task(tasks, worker_id, worker, explicit_task_id) {
        return Some(task);
    }
    // Preserve the old fail-closed behavior when several parked tasks could
    // own an implicit request. A reopened task must not become a surprising
    // fallback merely because an unrelated AwaitingMerge row made the normal
    // selector ambiguous.
    if tasks.iter().any(|task| {
        task.status == TaskStatus::AwaitingMerge
            && cas_types::task_assignee_matches(task.assignee.as_deref(), worker_id, worker)
            && explicit_task_id.is_none_or(|id| task.id == id)
    }) {
        return None;
    }
    // GH #986: only a reopened, still-live cycle may own the request. A task
    // that has since closed or been cancelled keeps its historical anchors as
    // audit identity, and treating them as ownership stamped a later task's
    // merge request with the finished task's id after the worker moved on.
    let mut matches = tasks.iter().filter(|task| {
        task.status != TaskStatus::AwaitingMerge
            && !task.is_terminal()
            && !task.deliverables.historical_factory_branch_anchors.is_empty()
            && cas_types::task_assignee_matches(task.assignee.as_deref(), worker_id, worker)
            && explicit_task_id.is_none_or(|id| task.id == id)
    });
    let only = matches.next()?;
    matches.next().is_none().then_some(only)
}

/// The branch a task's merge request is about: the parked branch it was
/// delivered on; else, with a repository to look in, the branch the close
/// gate measures for this task (cas-b3ab): its per-task
/// `factory/<assignee>-<task>` when that exists, never a default branch whose
/// commits claim another task; else the worker's own `factory/<assignee>`.
///
/// A resumed task has no parked branch. Judging it by `factory/<assignee>`,
/// which may hold an earlier task's merged delivery, suppressed a live merge
/// request as "already landed" (cas-f530).
///
/// Shared by the compose path and the queued-delivery path (cas-b17c) so the
/// two cannot disagree about which branch to resolve.
pub fn merge_request_branch(
    task: Option<&cas_types::Task>,
    repo_root: Option<&Path>,
) -> Option<String> {
    merge_request_branch_with_hooks(task, repo_root, &Application)
}

pub fn merge_request_branch_with_hooks(
    task: Option<&cas_types::Task>,
    repo_root: Option<&Path>,
    hooks: &impl PromptRevalidationHooks,
) -> Option<String> {
    let task = task?;
    if let Some(parked) = task.deliverables.parked_branch.clone() {
        return Some(parked);
    }
    let assignee = task.assignee.as_deref()?;
    let Some(repo_root) = repo_root else {
        return Some(format!("factory/{assignee}"));
    };
    let branch = hooks.measured_branch(repo_root, task, assignee);
    // The live-tip resolver reads both the local and the origin ref itself.
    Some(
        branch
            .strip_prefix("origin/")
            .map(str::to_string)
            .unwrap_or(branch),
    )
}

/// Resolve the tip a merge request must actually be judged against
/// (cas-b17c / GH #703).
///
/// The recorded `factory_branch_anchor` is evidence about the *previous* merge
/// cycle, not about the branch now. Preferring it meant that after a merge at
/// A, the commits B and C a worker pushed next were revalidated as A — A is an
/// ancestor of the target with its content present, so the request was
/// suppressed with "Merge already landed" and the worker was told an unmerged
/// fix had shipped. That is the reported defect, and it is the one direction
/// this check must never fail in.
///
/// So the tip is resolved live, from the branch itself: the remote ref
/// (`refs/remotes/origin/<branch>`) and the local ref, whichever is newer — the
/// one that has the other as an ancestor. If neither contains the other the
/// branch has diverged and there is no single "the tip", so this returns the
/// remote one and the caller's ancestor check decides on real evidence; if
/// nothing resolves it returns `None`, and the caller must treat that as
/// unverifiable rather than falling back to the anchor. The anchor is kept by
/// callers only as a reported datum so the drift is visible.
pub fn resolve_live_branch_tip(
    repo_path: &Path,
    branch: &str,
    _recorded_anchor: Option<&str>,
) -> Option<String> {
    use crate::git_evidence::{git_commit_is_ancestor, resolve_branch_sha};

    let remote = resolve_branch_sha(repo_path, &format!("refs/remotes/origin/{branch}"));
    let local = resolve_branch_sha(repo_path, branch);

    match (remote, local) {
        (Some(remote), Some(local)) => {
            if remote == local {
                return Some(remote);
            }
            // Newer wins: the tip that already contains the other is the one a
            // merge request is really about.
            if git_commit_is_ancestor(repo_path, &local, &remote) {
                Some(remote)
            } else if git_commit_is_ancestor(repo_path, &remote, &local) {
                Some(local)
            } else {
                // Diverged. Report the published side; the caller's ancestor
                // and content checks then decide from evidence, and neither
                // side can be declared integrated on the other's behalf.
                Some(remote)
            }
        }
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// Refresh the published source before a typed request can be suppressed.
/// A cached remote-tracking ref is not live origin evidence (GH #1179).
/// Local delivery keeps its local authority. `Ok(false)` means freshness is
/// unavailable: queue the request without an already-landed check. Only an
/// unsafe refname refuses the request.
pub fn refresh_merge_request_source(
    repo_path: &Path,
    branch: &str,
    delivery_mode: cas_types::DeliveryMode,
) -> Result<bool, String> {
    use crate::git_evidence::{BoundedFetch, git_text, is_safe_git_refname, run_bounded_git_fetch};

    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    if !is_safe_git_refname(branch) {
        return Err("Merge request source freshness unavailable: unsafe source branch. No merge request was queued.".into());
    }
    if delivery_mode == cas_types::DeliveryMode::LocalMerge
        || git_text(repo_path, &["remote", "get-url", "origin"]).is_none()
    {
        return Ok(true);
    }
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    match run_bounded_git_fetch(repo_path, &["fetch", "--quiet", "origin", &refspec]) {
        BoundedFetch::Succeeded => Ok(true),
        outcome => {
            tracing::warn!(branch, ?outcome, "merge request source freshness unavailable; delivering without suppression");
            Ok(false)
        }
    }
}

/// Resolve the integration branch tip a merge request is judged against
/// (GH #986).
///
/// The local `refs/heads/<target>` in a shared factory repository is only
/// moved by whichever checkout has it checked out, so it routinely lags the
/// supervisor's pushed merges. Reading it alone stamped envelopes with a stale
/// `target_branch_tip` and judged "already landed" against old history. The
/// target is resolved exactly like a worker branch: origin's remote-tracking
/// ref and the local ref, the newer of the two (the one containing the other),
/// and origin when they have diverged. A repository with no origin keeps using
/// its local ref, so local-merge delivery is unchanged.
pub fn resolve_target_branch_tip(repo_path: &Path, target_branch: &str) -> Option<String> {
    resolve_live_branch_tip(repo_path, target_branch, None)
}

/// The tip a merge request is judged by (cas-afa9): the live branch tip only
/// when it is, or descends from, the tip the request names; otherwise the
/// requested tip itself.
///
/// The live tip exists to see commits pushed after the request (GH #703).
/// A live tip that does not contain the requested delivery is another
/// delivery: the cas-3508 request named 26d56299 on its new per-task branch,
/// but the task still recorded the previous cycle's `parked_branch`, whose
/// already-merged tip read as "merge already landed" on an unchanged target.
pub fn merge_request_judged_tip(
    repo_root: &Path,
    live_tip: Option<String>,
    requested_tip: &str,
) -> String {
    match live_tip {
        Some(live)
            if live == requested_tip
                || crate::git_evidence::git_commit_is_ancestor(repo_root, requested_tip, &live) =>
        {
            live
        }
        _ => requested_tip.to_string(),
    }
}

/// The git decision for a queued merge request at delivery time: the tip
/// [`merge_request_judged_tip`] picks, judged against the envelope's target.
/// "Already landed" therefore always means the requested delivery is on the
/// target; an unchanged target keeps the request live.
pub fn queued_merge_request_decision(
    repo_root: &Path,
    task: Option<&Task>,
    envelope: &MergeRequestEnvelope,
) -> MergeRequestDecision {
    queued_merge_request_decision_with_hooks(repo_root, task, envelope, &Application)
}

pub fn queued_merge_request_decision_with_hooks(
    repo_root: &Path,
    task: Option<&Task>,
    envelope: &MergeRequestEnvelope,
    hooks: &impl PromptRevalidationHooks,
) -> MergeRequestDecision {
    if envelope.source_freshness_unavailable.is_some() {
        return MergeRequestDecision::Unverifiable;
    }
    let live_branch_tip = merge_request_branch_with_hooks(task, Some(repo_root), hooks)
        .and_then(|branch| {
            resolve_live_branch_tip(repo_root, &branch, Some(envelope.branch_tip.as_str()))
        });
    let judged = merge_request_judged_tip(repo_root, live_branch_tip, &envelope.branch_tip);
    revalidate_merge_request_with_hooks(repo_root, &judged, &envelope.target_branch, hooks)
}

pub fn revalidate_merge_request(
    repo_path: &Path,
    branch_tip: &str,
    target_branch: &str,
) -> MergeRequestDecision {
    revalidate_merge_request_with_hooks(repo_path, branch_tip, target_branch, &Application)
}

pub fn revalidate_merge_request_with_hooks(
    repo_path: &Path,
    branch_tip: &str,
    target_branch: &str,
    hooks: &impl PromptRevalidationHooks,
) -> MergeRequestDecision {
    let Some(target_tip) = resolve_target_branch_tip(repo_path, target_branch) else {
        return MergeRequestDecision::Unverifiable;
    };
    if crate::git_evidence::git_commit_is_ancestor(
        repo_path,
        branch_tip,
        &target_tip,
    ) {
        match hooks.delivery_content(repo_path, branch_tip, &target_tip) {
            DeliveryContent::Present => MergeRequestDecision::AlreadyIntegrated { target_tip },
            // cas-b278: a reachable commit with absent hunks is still pending
            // delivery. Never suppress its supervisor alert as "landed".
            DeliveryContent::Dropped => MergeRequestDecision::Pending { target_tip },
            DeliveryContent::Unknown => MergeRequestDecision::Unverifiable,
        }
    } else {
        MergeRequestDecision::Pending { target_tip }
    }
}

pub fn attach_merge_request_envelope(
    message: &str,
    envelope: &MergeRequestEnvelope,
) -> String {
    let encoded = serde_json::to_string(envelope)
        .expect("MergeRequestEnvelope contains only JSON-serializable strings");
    format!("{message}\n\n{MERGE_ENVELOPE_OPEN}{encoded}{MERGE_ENVELOPE_CLOSE}")
}

/// Rewrite the opaque merge-request envelope with the target tip observed at
/// delivery time.
///
/// The human body is the worker's original merge request and must remain
/// byte-for-byte intact. Only the machine-readable receipt is refreshed: a
/// queue delay can span several supervisor merges, so the tip captured when
/// the worker enqueued the request is evidence about then, not now.
pub fn refresh_merge_request_target_tip(prompt: &str, target_tip: &str) -> Option<String> {
    let start = prompt.rfind(MERGE_ENVELOPE_OPEN)? + MERGE_ENVELOPE_OPEN.len();
    let end = prompt[start..].find(MERGE_ENVELOPE_CLOSE)? + start;
    let mut envelope: MergeRequestEnvelope = serde_json::from_str(&prompt[start..end]).ok()?;
    envelope.target_branch_tip = target_tip.to_string();
    let encoded = serde_json::to_string(&envelope).ok()?;
    Some(format!("{}{}{}", &prompt[..start], encoded, &prompt[end..]))
}

pub fn merge_landed_guidance(
    task_id: &str,
    branch_tip: &str,
    target_branch: &str,
    target_tip: &str,
) -> String {
    format!(
        "Merge already landed; Cassy suppressed your stale merge request.\n\n\
         Task: {task_id}\nBranch tip: {branch_tip}\nTarget: {target_branch} at {target_tip}\n\n\
         The merge verdict closes or reopens the task; wait for its result."
    )
}

/// Reply for a merge request whose parked delivery anchor already landed while
/// the pushed factory branch carries newer, unmerged commits (GH #1022).
///
/// "Merge already landed" was true of the anchor and false of the branch the
/// worker asked about. The anchor stays frozen (GH #703), so the new commits
/// are a new delivery: the supervisor reopens the cycle with `request_changes`.
pub fn merge_request_beyond_landed_anchor_guidance(
    task_id: &str,
    anchor: &str,
    live_tip: &str,
    target_branch: &str,
) -> String {
    merge_request_beyond_landed_anchor_guidance_with_hooks(
        task_id,
        anchor,
        live_tip,
        target_branch,
        &Application,
    )
}

pub fn merge_request_beyond_landed_anchor_guidance_with_hooks(
    task_id: &str,
    anchor: &str,
    live_tip: &str,
    target_branch: &str,
    hooks: &impl PromptRevalidationHooks,
) -> String {
    let supervisor_prefix = hooks.supervisor_prefix();
    format!(
        "No merge request was queued: task {task_id}'s delivery anchor {anchor} already \
         landed on {target_branch}, but the pushed factory branch tip {live_tip} is not on \
         it. Commits after a landed anchor are a new delivery.\n\n\
         Next: message the supervisor with blocker=true asking for \
         `{supervisor_prefix}task action=request_changes id={task_id}`; after that verdict, \
         close again so {live_tip} is parked, then request its merge."
    )
}

pub fn parse_merge_request_envelope(prompt: &str) -> Option<MergeRequestEnvelope> {
    let start = prompt.rfind(MERGE_ENVELOPE_OPEN)? + MERGE_ENVELOPE_OPEN.len();
    let end = prompt[start..].find(MERGE_ENVELOPE_CLOSE)? + start;
    serde_json::from_str(&prompt[start..end]).ok()
}

/// cas-9c34: a supervisor acting on a parked task (worktree_merge, even one
/// refused while CI is pending, or request_changes) has read that task's
/// merge request. Acknowledge each unacked merge_request envelope for
/// `task_id` addressed to `supervisor` in its factory session, so neither the
/// supervisor_unread alarm nor the sender's stall bounce calls it unread.
/// Only typed envelopes for exactly this task qualify; other mail is untouched.
pub fn ack_merge_requests_acted_on(
    queue: &dyn cas_store::PromptQueueStore,
    supervisor: &cas_types::Agent,
    task_id: &str,
) -> usize {
    let Some(session) = supervisor.factory_session.as_deref() else {
        return 0;
    };
    if supervisor.role != cas_types::AgentRole::Supervisor || task_id.trim().is_empty() {
        return 0;
    }
    let rows = queue
        .unacked_for_targets_naming(&[supervisor.name.as_str(), "supervisor"], session, task_id, 50)
        .unwrap_or_default();
    rows.into_iter()
        .filter(|row| {
            parse_merge_request_envelope(&row.prompt).is_some_and(|envelope| envelope.task_id == task_id)
        })
        .filter(|row| queue.ack(row.id).is_ok())
        .count()
}

/// A worker's CAS-framed blocker escalation (cas-8725).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockerEnvelope {
    /// The registry display name CAS resolved for the sender. Reported, never
    /// trusted: the wake gate authenticates the sender from the row's stamped
    /// origin, not from this attribute.
    pub worker: String,
    /// The task the sender is blocked on, when it named one.
    pub task_id: Option<String>,
}

/// A worker's explicitly typed status or ready action for its supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerActionKind {
    Status,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerActionEnvelope {
    pub kind: WorkerActionKind,
    pub worker: String,
    pub task_id: Option<String>,
}

/// Attribute values are written by CAS from registry/store values, but a task
/// id or worker name is still data. Dropping the quote and angle characters
/// keeps a hostile value from closing the tag early and inventing attributes —
/// the parse would otherwise read a forged `task_id` out of the body.
pub fn xml_attribute_value(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '"' | '<' | '>' | '\n' | '\r'))
        .collect()
}

/// Escape CAS envelope openers in a worker-authored message before CAS adds
/// its own typed suffix. The queue wake gate treats these tags as authority,
/// so a worker's quoted transcript must remain ordinary text.
pub fn neutralize_worker_authored_envelope_tags(message: &str) -> String {
    message.replace("<cas-", "&lt;cas-")
}

/// Frame a worker's blocker escalation so it can wake an idle supervisor
/// (cas-8725).
///
/// The human body is untouched and comes first: the supervisor reads the
/// worker's own words, and the envelope is the machine-readable receipt that
/// says CAS — not the sender — classified this row as a blocker.
pub fn attach_blocker_envelope(
    message: &str,
    worker: &str,
    task_id: Option<&str>,
) -> String {
    let task_attribute = task_id
        .map(|id| format!(" task_id=\"{}\"", xml_attribute_value(id)))
        .unwrap_or_default();
    format!(
        "{message}\n\n{BLOCKER_ENVELOPE_OPEN}worker=\"{}\"{task_attribute}>\
         BLOCKED — {} is waiting on the supervisor.{BLOCKER_ENVELOPE_CLOSE}",
        xml_attribute_value(worker),
        xml_attribute_value(worker),
    )
}

/// Parse a blocker envelope, if this prompt carries one at its end.
///
/// Anchored on the trailing close tag rather than a bare substring search: a
/// body that merely QUOTES the grammar (a transcript pasted into a status
/// message) must not read as an envelope.
pub fn parse_blocker_envelope(prompt: &str) -> Option<BlockerEnvelope> {
    if !prompt.ends_with(BLOCKER_ENVELOPE_CLOSE) {
        return None;
    }
    let open = prompt.rfind(BLOCKER_ENVELOPE_OPEN)?;
    let tag_end = prompt[open..].find('>')? + open;
    let tag = &prompt[open..tag_end];
    let worker = xml_attribute(tag, "worker").filter(|value| !value.is_empty())?;
    Some(BlockerEnvelope {
        worker: worker.to_string(),
        task_id: xml_attribute(tag, "task_id")
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    })
}

/// Frame a typed worker status/ready message so it may wake an idle supervisor.
///
/// This is a machine-readable type marker; the worker's words stay first.
pub fn attach_worker_action_envelope(
    message: &str,
    kind: WorkerActionKind,
    worker: &str,
    task_id: Option<&str>,
) -> String {
    let kind = match kind {
        WorkerActionKind::Status => "status",
        WorkerActionKind::Ready => "ready",
    };
    let task_attribute = task_id
        .map(|id| format!(" task_id=\"{}\"", xml_attribute_value(id)))
        .unwrap_or_default();
    format!(
        "{message}\n\n{WORKER_ACTION_ENVELOPE_OPEN}kind=\"{kind}\" worker=\"{}\"{task_attribute}>\
         </cas-worker-action>",
        xml_attribute_value(worker),
    )
}

/// Parse the typed worker action at the very end of a prompt.
pub fn parse_worker_action_envelope(prompt: &str) -> Option<WorkerActionEnvelope> {
    if !prompt.ends_with(WORKER_ACTION_ENVELOPE_CLOSE) {
        return None;
    }
    let open = prompt.rfind(WORKER_ACTION_ENVELOPE_OPEN)?;
    let tag_end = prompt[open..].find('>')? + open;
    let tag = &prompt[open..tag_end];
    let kind = match xml_attribute(tag, "kind")? {
        "status" => WorkerActionKind::Status,
        "ready" => WorkerActionKind::Ready,
        _ => return None,
    };
    let worker = xml_attribute(tag, "worker")
        .filter(|value| !value.is_empty())?
        .to_string();
    Some(WorkerActionEnvelope {
        kind,
        worker,
        task_id: xml_attribute(tag, "task_id")
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    })
}

/// Build the verification-dispatch handoff CAS enqueues for the supervisor
/// when a worker's close creates a dispatch (cas-8725).
pub fn verification_dispatch_envelope(
    dispatch_id: &str,
    task_id: &str,
    owner: &str,
    deadline: &str,
    worker: &str,
    close_reason: Option<&str>,
    bound_head: Option<&str>,
    approved_verdict_id: Option<&str>,
) -> String {
    let bound_head_attribute = bound_head
        .map(|head| format!(" bound_head=\"{}\"", xml_attribute_value(head)))
        .unwrap_or_default();
    let approved_verdict_attribute = approved_verdict_id
        .map(|verdict| {
            format!(
                " approved_verdict_id=\"{}\"",
                xml_attribute_value(verdict)
            )
        })
        .unwrap_or_default();
    format!(
        "{VERIFICATION_DISPATCH_ENVELOPE_OPEN}dispatch_id=\"{dispatch}\" task_id=\"{task}\" \
         owner=\"{owner}\" deadline=\"{deadline}\"{bound_head_attribute}{approved_verdict_attribute}>\n\
         Task {task} is ready to close and is parked on verification dispatch {dispatch}, \
         delivered by {worker}.\n\
         {reason}\
         Retry task action=close id={task} to start Cassy's daemon-owned verifier on this exact dispatch. \
         For mechanical evidence only, record it directly with verification action=add task_id={task} dispatch_id={dispatch}. \
         Do not message {worker} to close: a PASS closes an eligible merged delivery (otherwise its supervisor owns ordinary close recovery), \
         and a FAIL on a merged delivery returns it to {worker} with the findings.\n\
         {VERIFICATION_DISPATCH_ENVELOPE_CLOSE}",
        dispatch = xml_attribute_value(dispatch_id),
        task = xml_attribute_value(task_id),
        owner = xml_attribute_value(owner),
        deadline = xml_attribute_value(deadline),
        worker = xml_attribute_value(worker),
        reason = close_reason
            .map(|reason| format!("Proposed close reason: {reason}\n"))
            .unwrap_or_default(),
    )
}

/// The same durable dispatch identity, with its pre-publication continuation.
pub fn candidate_verification_dispatch_envelope(
    dispatch: &cas_types::VerificationDispatch,
    worker: &str,
    reason: &str,
    retry: &str,
) -> String {
    let head = dispatch.repository.as_ref().map(|proof| proof.head_commit.as_str()).unwrap_or("");
    format!(
        "{VERIFICATION_DISPATCH_ENVELOPE_OPEN}dispatch_id=\"{id}\" task_id=\"{task}\" owner=\"{owner}\" deadline=\"{deadline}\" bound_head=\"{head}\">\n\
         Task {task}, delivered by {worker}, awaits its required pre-merge candidate review.\n\
         {reason}\n\
         Retry {retry} to start Cassy's daemon-owned verifier on this exact dispatch. \
         For mechanical evidence only, record it directly with verification action=add task_id={task} dispatch_id={id}. \
         A PASS continues the merge; a FAIL or unresolved verdict holds this delivery.\n\
         {VERIFICATION_DISPATCH_ENVELOPE_CLOSE}",
        id = xml_attribute_value(&dispatch.id), task = xml_attribute_value(&dispatch.task_id),
        owner = xml_attribute_value(&dispatch.owner_agent_id), deadline = dispatch.deadline_at.to_rfc3339(),
        head = xml_attribute_value(head), worker = xml_attribute_value(worker),
    )
}

fn xml_attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

#[cfg(any(test, feature = "test-support"))]
pub fn revalidate_lifecycle_prompt(
    prompt: &str,
    current_status: TaskStatus,
    current_updated_at: DateTime<Utc>,
) -> LifecyclePromptDecision {
    revalidate_lifecycle_prompt_with_anchor(prompt, current_status, current_updated_at, None)
}

/// Revalidate a lifecycle relay against the complete current task record.
///
/// `AwaitingMerge` is a reusable status: `request_changes` can reopen a task
/// and a later close can park it there again. Status equality alone therefore
/// cannot prove that an old relay is still current. Anchored parked relays are
/// also tied to the merge boundary they announced; a changed or cleared anchor
/// is positive evidence that a later decision superseded that relay.
pub fn revalidate_lifecycle_prompt_against_task(
    prompt: &str,
    task: &Task,
) -> LifecyclePromptDecision {
    revalidate_lifecycle_prompt_with_anchor(
        prompt,
        task.status,
        task.updated_at,
        task.deliverables.factory_branch_anchor.as_deref(),
    )
}

fn revalidate_lifecycle_prompt_with_anchor(
    prompt: &str,
    current_status: TaskStatus,
    current_updated_at: DateTime<Utc>,
    current_branch_tip: Option<&str>,
) -> LifecyclePromptDecision {
    let Some(envelope) = parse_lifecycle_envelope(prompt) else {
        return LifecyclePromptDecision::Unstructured;
    };
    if current_status != envelope.new_status {
        return LifecyclePromptDecision::SuppressStale {
            task_id: envelope.task_id,
        };
    }
    // cas-f02b (GH #101) carved out parked states from the equality test below
    // because a parked task keeps accruing writes while it waits. cas-0147
    // (GH #167) measured what the equality test did to every OTHER state and
    // found the carve-out was not a special case — the test was unpassable.
    //
    // Occurrence identity is derived from the caller's `task.updated_at`
    // (`occurrence_from_updated_at`, set at `lifecycle.rs` before the write),
    // but `TaskStore::update` re-stamps `updated_at = Utc::now()` inside the
    // UPDATE and discards the caller's value. Two clock reads means the two
    // timestamps are NEVER equal, so `current_updated_at == occurrence` was
    // false even when revalidated microseconds after the write it describes.
    // Measured on the live queue: of 389 suppressed rows joinable to their
    // task, ZERO matched exactly, 379 had an occurrence strictly earlier than
    // the persisted `updated_at`, and 97 differed only below the millisecond
    // (e.g. cas-0147's own `task_started`: occurrence 00:25:48.953756486 vs
    // updated_at 00:25:48.953778358 — 21.9 microseconds apart). The result was
    // a four-day outage in which 353 of 361 supervisor lifecycle relays —
    // including 34 of 36 `task_awaiting_merge` and 34 of 36
    // `task_close_rejected` — were destroyed before transport.
    //
    // So staleness is the status question and only the status question, which
    // is the one already answered above: while the task is still IN the state
    // the envelope announces, the signal is still true, whatever else has been
    // written to the task since. The cost of relaxing this is at worst one
    // duplicate FYI when a task re-enters the same status while an older
    // notification is still queued; the cost of keeping it was near-total
    // signal loss. This module's stated policy is to fail toward noise.
    //
    // `current_updated_at` stays load-bearing for the one thing it can still
    // decide soundly: a task whose persisted state PREDATES the occurrence the
    // envelope claims cannot have produced that occurrence — the row describes
    // a write that is not in this task's history (replayed, rewound, or
    // addressed to a recycled id). That is genuinely stale.
    if current_updated_at < envelope.occurrence {
        return LifecyclePromptDecision::SuppressStale {
            task_id: envelope.task_id,
        };
    }
    if envelope.new_status == TaskStatus::AwaitingMerge
        && let Some(relay_tip) = envelope.branch_tip.as_deref()
        && current_branch_tip != Some(relay_tip)
    {
        return LifecyclePromptDecision::SuppressStale {
            task_id: envelope.task_id,
        };
    }
    LifecyclePromptDecision::Deliver
}

#[cfg(test)]
mod cas_8aee_assignment_delivery_tests;

#[cfg(test)]
mod cas_7787_relay_honesty_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cas_3dcb_worker_died_relay_tests;
