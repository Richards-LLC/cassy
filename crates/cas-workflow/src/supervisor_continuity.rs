//! Durable supervisor succession. Registry liveness and lane history are separate:
//! a successor receives evidence; workers keep their identities and task leases.
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;

use cas_store::{AgentStore, NotificationPriority, QueueOrigin, SqliteAgentStore, SurfacingSource};
use cas_types::{Agent, AgentRole};
use serde_json::Value;

use crate::worker_lifecycle::Application;

pub trait ContinuityHooks {
    fn merge_guard(&self, root: &Path) -> Box<dyn Fn(&dyn cas_store::TaskStore, &cas_types::Task) -> bool>;
    fn review_path(&self, task: &cas_types::Task, repo: &Path) -> &'static str;
}

const SOURCE: &str = "supervisor-handoff";
const RECOVERY_SOURCE: &str = "integrated-delivery-recovery";
/// Hard byte cap for serialized supervisor handoff receipts written to
/// `.cas/supervisor-handoffs/` (both session-end and auto-clear receipts).
/// Prevents 200–700 KB receipts while preserving open operator asks, active
/// tasks, and live workers.
pub const MAX_HANDOFF_RECEIPT_BYTES: usize = 64 * 1024;
const RECEIPT_CAP_NOTE: &str = "; receipt capped to fit size budget; full history in stores";
const DIRECTION_RECEIPT_LIMIT: usize = 40;
/// Prefix of the one-line pointer to an older unread handoff receipt.
const EARLIER_RECEIPT: &str = "- Earlier receipt: ";
/// cas-1dbd: the predecessor's same-session human directions.
const DIRECTIONS: &str = "Operator directions this session, newest first, kept as history. Check the receipt when one bears on your next action: the newest direction, correction or hold supersedes older ones and any plan built on them";

/// cas-27e3: each parked delivery costs a git integration check plus the
/// close merge/content guard, 2-21 s apiece on a 202-delivery store, which held
/// one supervisor SessionStart for 21 minutes. Past this budget the remaining
/// deliveries are listed unchecked; close still checks each one.
const RECOVERY_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
/// Time past the budget for the delivery already being checked to finish.
const RECOVERY_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Project facts, rather than a predecessor's session membership, determine
/// recovery. This is an actionable list, not the bounded historical preview.
/// Close remains the authority: startup never adopts, resolves or closes work.
fn integrated_recovery(root: &Path, agent_id: &str, deadline: std::time::Instant) -> anyhow::Result<String> {
    use cas_types::{TaskStatus, VerificationStatus};
    let Some(project) = cas_project::cloud::resolve_canonical_id(root) else { return Ok(String::new()) };
    let tasks = crate::store::open_task_store(root)?;
    let merge_allowed = Application.merge_guard(root);
    let mut parked = tasks.list(Some(TaskStatus::AwaitingMerge))?;
    parked.sort_by(|a, b| a.id.cmp(&b.id));
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    let mut unchecked = Vec::new();
    for task in parked {
        if !cas_landing::project_ownership::task_owned_by_project(&task, root, Some(&project))
            || task.deliverables.merge_conflicted
        {
            continue;
        }
        let Some(anchor) = task.deliverables.factory_branch_anchor.as_deref() else { continue };
        if std::time::Instant::now() >= deadline {
            unchecked.push(format!("- {}: commit_receipt={anchor}\n", task.id));
            continue;
        }
        let Ok((repo, target)) = crate::qa_batch::task_context(root, &task) else { continue };
        if crate::qa_batch::integration_state(&repo, anchor, &target) != Some(true)
            || !merge_allowed(tasks.as_ref(), &task)
        {
            continue;
        }
        // An adverse or unanswered decision is substantive review work, not
        // a missing receipt. A malformed row stays closed to recovery without
        // hiding the other deliveries or the already-claimed session handoff.
        let (dispatch, latest) = match cas_store::current_verification(root, &task.id) {
            Ok(metadata) => metadata,
            Err(error) => {
                skipped.push(format!("- {}: verification metadata unreadable; inspect/repair this row before retrying recovery ({error}).\n", task.id));
                continue;
            }
        };
        if latest.as_ref().is_some_and(|v| matches!(v.status, VerificationStatus::Rejected | VerificationStatus::SupervisorCall | VerificationStatus::Skipped)) {
            continue;
        }
        if dispatch.as_ref().is_some_and(|d| d.is_live_at(chrono::Utc::now())) {
            continue;
        }
        let review = Application.review_path(&task, &repo);
        let hold = match dispatch.as_ref().map(|dispatch| dispatch.state) {
            _ if task.deliverables.effective_merge_ci_admission() == cas_types::MergeCiAdmission::Override => "CI override; independent QA must be rechecked",
            Some(cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed | cas_types::VerificationDispatchState::TimedOut) => "expired verification request",
            _ if latest.as_ref().is_some_and(|v| v.status == VerificationStatus::Error) => "verification error",
            _ if latest.as_ref().is_some_and(|v| v.status == VerificationStatus::Approved) => "recorded approval; close gates need rechecking",
            _ => "close gates pending",
        };
        rows.push(format!("- {}: merged into {target}; hold: {hold}; review path: {review}; next: task action=close id={} commit_receipt={anchor} reason=\"Recover integrated delivery\"\n", task.id, task.id));
    }
    if rows.is_empty() && skipped.is_empty() && unchecked.is_empty() { return Ok(String::new()) }
    let mut body = rows.concat();
    if !skipped.is_empty() {
        body.push_str(&format!("Skipped recovery rows ({}):\n{}", skipped.len(), skipped.concat()));
    }
    if !unchecked.is_empty() {
        body.push_str(&format!(
            "Not checked within the {} s SessionStart budget ({}); `task action=close id=<id> commit_receipt=<sha> reason=\"Recover integrated delivery\"` checks merge state and every gate:\n{}",
            RECOVERY_BUDGET.as_secs(), unchecked.len(), unchecked.concat()
        ));
    }
    let text = format!(
        "Integrated deliveries to adopt/close ({}):\nThese project deliveries have passed the read-only merge/content guard. Close still checks branch attribution, upkeep, ledger format and evidence, QA and verification; legacy receipts may need repair. Adopt only rows you own and use the immutable commit_receipt below to recheck those gates. Tier 2 still needs its own verifier and adversarial probe.\n{body}",
        rows.len()
    );
    // cas-516f: the complete list also lives in a receipt, so an over-budget
    // SessionStart can compact it to a count and this path.
    let dir = root.join("supervisor-recovery");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{agent_id}.txt"));
    std::fs::write(&path, &text)?;
    Ok(format!("{text}Recovery receipt: {}\n", path.display()))
}

/// Summary of a startup message for an over-budget SessionStart: keeps the
/// title, counts and receipt paths (including earlier-receipt pointers), drops
/// the row bodies and the recovery preamble. Every row stays reachable through
/// the named receipt.
pub fn compact_startup(text: &str) -> String {
    text.lines()
        .filter(|line| {
            (!line.starts_with("- ") || line.starts_with(EARLIER_RECEIPT))
                && !line.starts_with("These project deliveries")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn receipt_path(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        line.strip_prefix("Receipt: ").or_else(|| line.strip_prefix("Recovery receipt: "))
    })
}

/// Bound on [`StartupMail::pointer`]. Past about 10 KB of SessionStart context,
/// Codex cuts the middle and Claude shows a 2 KB preview, so the pointer and any
/// project hold above it must fit that head.
const POINTER_BYTES: usize = 1_500;

/// Unread succession mail for one SessionStart. Nothing is marked read until
/// [`Self::confirm_shown`] sees the final context.
#[derive(Default)]
pub struct StartupMail {
    pub text: String,
    recipient: String,
    factory_session: Option<String>,
    /// A line that has no queue row, such as a recovery timeout.
    notice: Option<String>,
    /// Newest handoff, recovery, then earlier handoffs.
    rows: Vec<StartupRow>,
}

struct StartupRow {
    id: i64,
    /// The text that proves the row was shown: its receipt path or first line.
    proof: String,
    pointer: String,
}

impl StartupMail {
    /// Smallest useful form: what each row is and where its receipt is.
    /// SessionStart keeps this even when its protected guidance alone is over
    /// budget. A row that does not fit is only counted, so it stays pending.
    pub fn pointer(&self) -> String {
        let mut text = String::from("Details omitted to fit. Read each receipt below before acting.");
        for line in &self.notice {
            text.push_str(&format!("\n{}", line.trim_end()));
        }
        let mut waiting = 0;
        for row in &self.rows {
            if text.len() + row.pointer.len() < POINTER_BYTES {
                text.push_str(&format!("\n{}", row.pointer));
            } else {
                waiting += 1;
            }
        }
        if waiting > 0 {
            text.push_str(&format!("\n{waiting} more unread: delivered on a later turn."));
        }
        text
    }

    /// Record a receipt for each row `context` shows. A row that was left out
    /// stays pending for the recipient's next turn or startup.
    pub fn confirm_shown(&self, root: &Path, context: &str) -> anyhow::Result<()> {
        let ids: Vec<i64> = self.rows.iter()
            .filter(|row| context.contains(&row.proof))
            .map(|row| row.id)
            .collect();
        if !ids.is_empty() {
            crate::store::open_prompt_queue_store(root)?.surface_wake_named_for_recipient(
                &self.recipient, self.factory_session.as_deref(), &ids,
            )?;
        }
        Ok(())
    }
}

pub(crate) fn clip_text(text: &str, limit: usize) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = clean.chars().filter(|c| !c.is_control()).take(limit).collect();
    if clean.chars().count() > limit {
        out.push_str("...");
    }
    out
}

pub(crate) fn is_operator_approval(line: &str) -> bool {
    line.contains("DECISION") && line.to_ascii_lowercase().contains("operator")
}

/// Keep live workers and active tasks (`awaiting_merge`, or `in_progress` /
/// `blocked` not exclusively owned by dead workers). A worker respawned under
/// an old shutdown row's name keeps its task (cas-7d06).
pub(crate) fn prune_inactive_workers_and_tasks(snapshot: &mut cas_store::SupervisorLaneSnapshot) {
    let (live, dead): (Vec<Value>, Vec<Value>) = std::mem::take(&mut snapshot.workers)
        .into_iter()
        .partition(|worker| matches!(worker["status"].as_str(), Some("active" | "idle")));
    let owners = |workers: &[Value]| {
        workers
            .iter()
            .flat_map(|worker| ["id", "name"].map(|key| worker[key].as_str().map(str::to_owned)))
            .flatten()
            .collect::<BTreeSet<_>>()
    };
    let dead_owners = &owners(&dead) - &owners(&live);
    snapshot.workers = live;
    snapshot.tasks.retain(|task| match task["status"].as_str() {
        Some("awaiting_merge") => true,
        Some("in_progress" | "blocked") => {
            !dead_owners.iter().any(|owner| cas_types::task_assignee_matches(task["assignee"].as_str(), owner, ""))
        }
        _ => false,
    });
}

pub(crate) fn compact_task_fields(task: &mut Value) {
    let decisions: Vec<&str> = task["notes"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("DECISION"))
        .collect();
    // The last three decisions, and the last three operator approvals even behind newer decisions.
    let approvals: Vec<usize> = (0..decisions.len())
        .rev()
        .filter(|index| is_operator_approval(decisions[*index]))
        .take(3)
        .collect();
    let notes = decisions
        .iter()
        .enumerate()
        .filter(|(index, _)| index + 3 >= decisions.len() || approvals.contains(index))
        .map(|(_, line)| clip_text(line, 320))
        .collect::<Vec<_>>()
        .join("\n");
    task["notes"] = Value::String(notes);
    for (key, limit) in [("title", 90), ("external_ref", 180)] {
        if let Some(text) = task[key].as_str() {
            task[key] = Value::String(clip_text(text, limit));
        }
    }
    // Long proof histories remain in the task store, not each new context.
    let mut refs = serde_json::Map::new();
    for key in ["parked_branch", "parked_head", "factory_branch_anchor", "pr_url", "target_branch"] {
        if let Some(text) = task["deliverables"][key].as_str() {
            refs.insert(key.into(), Value::String(clip_text(text, 180)));
        }
    }
    task["deliverables"] = Value::Object(refs);
    if let Some(obj) = task.as_object_mut() {
        for (key, value) in obj.iter_mut() {
            if key != "notes"
                && let Some(text) = value.as_str()
                && text.chars().count() > 240
            {
                *value = Value::String(clip_text(text, 240));
            }
        }
    }
}

pub(crate) fn compact_operator_asks(asks: &mut [Value]) {
    for ask in asks {
        if let Some(obj) = ask.as_object_mut() {
            // `key` is an unbounded dedup copy of the full prompt text; nothing reads it after capture.
            obj.remove("key");
            for (field, limit) in [("ask", 140), ("next_step", 120)] {
                if let Some(text) = obj.get(field).and_then(Value::as_str)
                    && text.chars().count() > limit
                {
                    obj.insert(field.into(), Value::String(clip_text(text, limit)));
                }
            }
        }
    }
}

pub(crate) fn compact_directions(directions: &mut Vec<Value>) {
    directions.truncate(DIRECTION_RECEIPT_LIMIT);
    for direction in directions {
        if let Some(obj) = direction.as_object_mut()
            && let Some(text) = obj.get("prompt").and_then(Value::as_str)
            && text.chars().count() > 240
        {
            obj.insert("prompt".into(), Value::String(clip_text(text, 240)));
        }
    }
}

fn compact_pending_value(row: &mut Value) {
    if row["inherited_handoff"].is_string() {
        return;
    }
    if let Some(obj) = row.as_object_mut() {
        for value in obj.values_mut() {
            if let Some(text) = value.as_str()
                && text.chars().count() > 160
            {
                *value = Value::String(clip_text(text, 160));
            }
        }
    }
}

fn encode_json(snapshot: &cas_store::SupervisorLaneSnapshot, pretty: bool) -> anyhow::Result<Vec<u8>> {
    Ok(if pretty {
        serde_json::to_vec_pretty(snapshot)?
    } else {
        serde_json::to_vec(snapshot)?
    })
}

fn shrink_vec(vec: &mut Vec<Value>, excess: usize, from_front: bool, pretty: bool) {
    if vec.is_empty() {
        return;
    }
    let current = if pretty {
        serde_json::to_vec_pretty(vec).map_or(0, |b| b.len())
    } else {
        serde_json::to_vec(vec).map_or(0, |b| b.len())
    };
    let avg = (current / vec.len()).max(1);
    let drop = (excess.div_ceil(avg) / 2).max(1).min(vec.len());
    if from_front {
        vec.drain(..drop);
    } else {
        vec.truncate(vec.len() - drop);
    }
}

/// Serialize a supervisor handoff receipt within [`MAX_HANDOFF_RECEIPT_BYTES`].
/// Small receipts stay untouched; oversized snapshots progressively compact
/// dead/inactive rows, history, and verbose fields while preserving open
/// operator asks, active tasks, and live workers.
pub(crate) fn encode_bounded_receipt(
    snapshot: &mut cas_store::SupervisorLaneSnapshot,
) -> anyhow::Result<Vec<u8>> {
    let max_bytes = MAX_HANDOFF_RECEIPT_BYTES;
    let mut encoded = encode_json(snapshot, true)?;
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }

    prune_inactive_workers_and_tasks(snapshot);
    for task in &mut snapshot.tasks {
        compact_task_fields(task);
    }
    compact_operator_asks(&mut snapshot.operator_asks);
    compact_directions(&mut snapshot.directions);
    for row in &mut snapshot.pending {
        compact_pending_value(row);
    }
    if !snapshot.reason.contains("receipt capped") {
        snapshot.reason.push_str(RECEIPT_CAP_NOTE);
    }
    encoded = encode_json(snapshot, true)?;
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }

    while encoded.len() > max_bytes && !snapshot.directions.is_empty() {
        shrink_vec(&mut snapshot.directions, encoded.len() - max_bytes, false, true);
        encoded = encode_json(snapshot, true)?;
    }
    if encoded.len() > max_bytes {
        snapshot.operator_asks.retain(|ask| ask["answered_at"].is_null() || ask["status"] == "in_progress");
        encoded = encode_json(snapshot, true)?;
    }
    if encoded.len() > max_bytes && !snapshot.pending.is_empty() {
        snapshot.pending.sort_by_key(|row| !row["inherited_handoff"].is_string() && row["delivery"] != "uncertain");
        while encoded.len() > max_bytes && !snapshot.pending.is_empty() {
            shrink_vec(&mut snapshot.pending, encoded.len() - max_bytes, false, true);
            encoded = encode_json(snapshot, true)?;
        }
    }
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }

    encoded = encode_json(snapshot, false)?;
    if encoded.len() <= max_bytes {
        return Ok(encoded);
    }
    for task in &mut snapshot.tasks {
        if let Some(obj) = task.as_object_mut() {
            obj.remove("notes");
            obj.remove("retired_lease");
        }
    }
    snapshot.tasks.sort_by_key(|task| task["status"].as_str() != Some("awaiting_merge"));
    encoded = encode_json(snapshot, false)?;
    while encoded.len() > max_bytes {
        let excess = encoded.len() - max_bytes;
        let asks_bytes = serde_json::to_vec(&snapshot.operator_asks).map_or(0, |b| b.len());
        let tasks_bytes = serde_json::to_vec(&snapshot.tasks).map_or(0, |b| b.len());
        let workers_bytes = serde_json::to_vec(&snapshot.workers).map_or(0, |b| b.len());
        if !snapshot.operator_asks.is_empty()
            && ((snapshot.tasks.is_empty() && snapshot.workers.is_empty()) || asks_bytes > max_bytes / 3)
        {
            shrink_vec(&mut snapshot.operator_asks, excess, true, false);
        } else if !snapshot.tasks.is_empty() && (tasks_bytes >= workers_bytes || snapshot.workers.is_empty()) {
            shrink_vec(&mut snapshot.tasks, excess, false, false);
        } else if !snapshot.workers.is_empty() {
            shrink_vec(&mut snapshot.workers, excess, false, false);
        } else if !snapshot.operator_asks.is_empty() {
            shrink_vec(&mut snapshot.operator_asks, excess, true, false);
        } else if snapshot.reason.len() > 64 {
            snapshot.reason = clip_text(&snapshot.reason, 64);
        } else {
            break;
        }
        encoded = encode_json(snapshot, false)?;
    }
    Ok(encoded)
}

fn preview(value: &serde_json::Value) -> serde_json::Value {
    let Some(fields) = value.as_object() else {
        return value.clone();
    };
    let mut result = serde_json::Map::new();
    for (key, value) in fields {
        if matches!(key.as_str(), "notes" | "retired_lease")
            || value.is_null()
            || value.as_str() == Some("")
        {
            continue;
        }
        if value.as_object().is_some_and(|v| v.is_empty())
            || value.as_array().is_some_and(|v| v.is_empty())
        {
            continue;
        }
        let projected = if key == "deliverables" {
            let mut delivery = serde_json::Map::new();
            for key in ["parked_branch", "factory_branch_anchor"] {
                if let Some(value) = value.get(key) {
                    delivery.insert(key.into(), value.clone());
                }
            }
            serde_json::Value::Object(delivery)
        } else if let Some(text) = value.as_str() {
            let limit = if matches!(key.as_str(), "prompt" | "payload" | "message") {
                160
            } else {
                100
            };
            let mut brief: String = text.chars().take(limit).collect();
            if text.chars().count() > limit {
                brief.push_str("...");
            }
            serde_json::Value::String(brief)
        } else {
            value.clone()
        };
        result.insert(key.clone(), projected);
    }
    serde_json::Value::Object(result)
}

// Keep native Codex's visible handoff readable. The immutable JSON receipt
// retains every field, including long notes, branches and earlier receipts.
fn codex_handoff_row(row: &serde_json::Value) -> String {
    fn text(value: &str, limit: usize) -> String {
        let clean = value.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut result: String = clean.chars().filter(|c| !c.is_control()).take(limit).collect();
        if clean.chars().count() > limit {
            result.push_str("...");
        }
        result
    }
    let field = |key: &str| row[key].as_str().unwrap_or_default();
    if !field("title").is_empty() {
        let mut line = format!("- {} ({})\n  {}", text(field("title"), 60), field("id"), field("status"));
        if !field("assignee").is_empty() {
            line.push_str(&format!("; assigned to {}", text(field("assignee"), 40)));
        }
        line.push('\n');
        if let Some(branch) = row["deliverables"]["parked_branch"].as_str() {
            line.push_str(&format!("  Parked: {}\n", text(branch, 68)));
        }
        if !field("external_ref").is_empty() {
            line.push_str(&format!("  Review: {}\n", text(field("external_ref"), 68)));
        }
        line
    } else if !field("name").is_empty() {
        format!("- {}: {}\n", text(field("name"), 45), text(field("status"), 20))
    } else {
        let message = ["prompt", "message", "event_type"].into_iter()
            .find_map(|key| row[key].as_str()).unwrap_or("Queued decision; see receipt");
        let summary = if let Some(status) = message.lines().next().unwrap_or_default().strip_prefix("status:") {
            format!("{}: delivery {}", field("source"), status.trim())
        } else {
            message.lines().next().unwrap_or(message).to_string()
        };
        format!("- {}\n", text(&summary, 72))
    }
}

pub fn record_end(root: &Path, id: &str, reason: Option<&str>) -> anyhow::Result<()> {
    let store = SqliteAgentStore::open(root)?;
    store.init()?;
    store.record_session_end(id, reason)?;
    Ok(())
}

/// SessionEnd records the current incarnation before it queues Cloud cleanup.
/// If cleanup fails, the supervisor can still have an active registry row.
pub fn supervisor_session_ended(root: &Path, agent: &Agent) -> cas_store::Result<bool> {
    Ok(agent.role == AgentRole::Supervisor
        && (agent.status == cas_types::AgentStatus::Shutdown
            || SqliteAgentStore::open(root)?.session_end_recorded(&agent.id)?
            || crate::cloud::shutdown::is_ended(root, agent).map_err(cas_store::StoreError::Other)?))
}

/// Both reconnect and late SessionEnd must identify the original live harness.
pub fn owns_retired_session(end: &cas_store::SupervisorLaneSnapshot, harness: u32) -> bool {
    let (owner, stamp) = match end.ppid {
        Some(parent) => (Some(parent), end.parent_starttime),
        None => (end.pid, end.pid_starttime),
    };
    harness > 1 && owner == Some(harness)
        && stamp.is_some_and(|start| cas_runtime::process_liveness::pid_matches_fingerprint(harness, start))
}

pub fn record_harness_end(
    root: &Path,
    session: &str,
    observed: Option<&Agent>,
    reason: Option<&str>,
) -> anyhow::Result<Option<Agent>> {
    if let Some(agent) = observed && agent.role != AgentRole::Supervisor {
        record_end(root, &agent.id, reason)?;
        return Ok(Some(agent.clone()));
    }
    let reason = match reason.map(str::trim) {
        None | Some("" | "unknown") => "session_end",
        Some(reason) => reason,
    };
    // Harness discovery may run ps. Keep it outside the store write transaction.
    let harness = observed.is_none().then(crate::agent_id::get_cc_pid_for_hook);
    let store = SqliteAgentStore::open(root)?;
    store.init()?;
    store.record_harness_end(session, observed, reason, |end| {
        harness.is_some_and(|pid| owns_retired_session(end, pid))
    }).map_err(Into::into)
}

/// Claim first, then publish to the durable inbox before marking the handoff
/// queued. Interrupted publication retries with the same prompt idempotency key.
pub fn resume(root: &Path, successor: &Agent) -> anyhow::Result<()> {
    if successor.role != AgentRole::Supervisor {
        return Ok(());
    }
    let store = SqliteAgentStore::open(root)?;
    store.init()?;
    let claimed = store.claim_supervisor_handoffs(successor)?;
    // Phone and Violet mail the predecessor never read belongs to the
    // claiming successor. Re-check every claimed handoff, not just new ones,
    // so a message left behind before this ran still moves; a moved row no
    // longer matches, so repeats are no-ops.
    let queue = crate::store::open_prompt_queue_store(root)?;
    let mut rerouted = std::collections::HashMap::new();
    let predecessors = store.supervisor_handoffs_claimed_by(successor)?;
    for predecessor in &predecessors {
        let moved = queue.retarget_operator_rows_to_successor(
            &predecessor.name,
            predecessor.factory_session.as_deref(),
            &successor.name,
            successor.factory_session.as_deref(),
        )?;
        rerouted.insert(predecessor.id.clone(), moved);
    }
    for mut handoff in claimed {
        // Handoffs from one lane repeat the same rows. The latest one that
        // holds a row states it; every receipt keeps its own full copy.
        let later = predecessors
            .iter()
            .position(|end| end.id == handoff.id)
            .map_or(&[][..], |index| &predecessors[index + 1..]);
        let asks: Vec<Value> = handoff
            .operator_asks
            .iter()
            .filter(|ask| {
                let text = ask["key"].as_str().or_else(|| ask["ask"].as_str()).unwrap_or_default();
                !cas_store::is_session_noise(text)
                    && !later.iter().flat_map(|end| &end.operator_asks).any(|newer| {
                        newer["id"] == ask["id"]
                            || (ask["key"].is_string()
                                && newer["key"] == ask["key"]
                                && newer["id"].as_i64() > ask["id"].as_i64())
                    })
            })
            .cloned()
            .collect();
        let dir = root.join("supervisor-handoffs");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", handoff.id));
        let receipt_bytes = encode_bounded_receipt(&mut handoff)?;
        let temporary = tempfile::NamedTempFile::new_in(&dir)?;
        temporary.as_file().write_all(&receipt_bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(&path)?;
        #[cfg(unix)]
        std::fs::File::open(&dir)?.sync_all()?;
        let codex = cas_core::env_overlay::var("CAS_HOOK_HARNESS")
            .map(|h| h.eq_ignore_ascii_case("codex"))
            .unwrap_or_else(|_| crate::harness_policy::own_harness_from_env() == cas_mux::SupervisorCli::Codex);
        let mut detail = if codex {
            format!(
                "Supervisor handoff from {}: {}.\n{} tasks, {} worker records, {} pending records.\nReceipt: {}\n",
                handoff.name, handoff.reason, handoff.tasks.len(),
                handoff.workers.len(), handoff.pending.len(), path.display()
            )
        } else {
            format!(
                "Supervisor handoff from {} ({}), end reason: {}.\nReceipt: {}\n",
                handoff.name, handoff.agent_id, handoff.reason, path.display()
            )
        };
        let open: Vec<_> = asks.iter().filter(|ask| ask["answered_at"].is_null()).collect();
        detail.push_str(&active_objective(&asks));
        detail.push_str(&open_operator_asks(&open));
        // The complete immutable receipt remains readable when a large lane
        // exceeds startup's context budget. Each projection has an explicit count.
        for (label, rows) in [
            ("Tasks and parked deliveries", &handoff.tasks),
            ("Workers (original session retained)", &handoff.workers),
            ("Pending asks and blockers", &handoff.pending),
            (DIRECTIONS, &handoff.directions),
        ] {
            if label == DIRECTIONS && rows.is_empty() {
                continue;
            }
            let mut used = 0;
            let mut ordered: Vec<_> = rows.iter().collect();
            ordered.sort_by_key(|row| {
                if codex && row["name"].is_string() {
                    !matches!(row["status"].as_str(), Some("active" | "idle"))
                } else {
                    row["deliverables"]["parked_branch"].is_null()
                }
            });
            let visible: Vec<_> = if label == "Pending asks and blockers" {
                ordered
                    .into_iter()
                    .filter(|row| {
                        !pending_row_covered_by_asks(row, &handoff.operator_asks)
                            && !later.iter().flat_map(|end| &end.pending).any(|newer| same_pending_row(row, newer))
                    })
                    .collect()
            } else {
                ordered
            };
            detail.push_str(&format!("{label} ({}):\n", visible.len()));
            for (rendered, row) in visible.iter().enumerate() {
                let line = if let Some(inherited) = row["inherited_handoff"].as_str() {
                    format!(
                        "{EARLIER_RECEIPT}{}\n",
                        dir.join(format!("{inherited}.json")).display()
                    )
                } else if label == DIRECTIONS {
                    format!("- #{} at {} from {}\n", row["id"],
                        row["created_at"].as_str().unwrap_or_default(), row["source"].as_str().unwrap_or_default())
                } else if row["delivery"] == "uncertain" {
                    format!("- Commander #{} delivery uncertain. Check the receipt before acting. Do not replay.\n", row["id"])
                } else if codex {
                    codex_handoff_row(row)
                } else {
                    format!("- {}\n", serde_json::to_string(&preview(row))?)
                };
                // Reserve startup space for every group and the exact
                // receipt path. Long timelines and large fleets stay in JSON.
                if used + line.len() > 650 || (codex && rendered >= 2 && label != DIRECTIONS) {
                    detail.push_str(&format!(
                        "- {} additional row(s): see receipt.\n",
                        visible.len() - rendered
                    ));
                    break;
                }
                used += line.len();
                detail.push_str(&line);
            }
        }
        if let Some(moved) = rerouted.get(&handoff.id).filter(|ids| !ids.is_empty()) {
            let ids: Vec<String> = moved.iter().map(|id| format!("#{id}")).collect();
            detail.push_str(&format!(
                "Unread operator or Violet messages re-routed to you: {}. Preserve each message's original routing: \
                 reply to Slack through Violet in its original thread. Answer Commander messages once in your final pane reply; \
                 use explicit routing only for disabled or unmirrored Commander delivery \
                 (cas-supervisor/references/reference.md#verified-commander-messages).\n",
                ids.join(", ")
            ));
        }
        detail.push_str("Review the receipt and explicitly adopt owned epics. Worker rows are retirement-time evidence; verify current liveness before recovery.\n");
        queue.enqueue_idempotent(
            SOURCE,
            &successor.name,
            &detail,
            successor.factory_session.as_deref(),
            Some(SOURCE),
            Some(NotificationPriority::High),
            &format!(
                "supervisor-handoff:{}:{}:{}",
                handoff.id,
                successor.id,
                successor.registered_at.to_rfc3339()
            ),
            Some(&QueueOrigin::Daemon),
        )?;
        store.mark_supervisor_handoff_queued(&handoff.id, successor)?;
    }
    Ok(())
}

/// Pending rows come from several tables whose IDs overlap, and receipts clip
/// their text, so match the ID and the columns that name the source table.
fn same_pending_row(a: &Value, b: &Value) -> bool {
    a["id"] == b["id"]
        && a["inherited_handoff"] == b["inherited_handoff"]
        && ["prompt", "event_type", "trigger_type"]
            .iter()
            .all(|key| a[*key].is_null() == b[*key].is_null())
}

/// Suppress raw `pending` / `uncertain` Commander rows in `Pending asks and
/// blockers` when `operator_asks` already covers the same ask (by ID, key, or
/// stripped threaded prompt / compacted excerpt) so each open ask renders once,
/// or when the row is a session command or reaction with nothing to resolve.
fn pending_row_covered_by_asks(row: &Value, asks: &[Value]) -> bool {
    if !matches!(row["delivery"].as_str(), Some("uncertain" | "pending")) {
        return false;
    }
    if row["prompt"].as_str().is_some_and(cas_store::is_session_noise) {
        return true;
    }
    let normalized_prompt = row["prompt"].as_str().map(|prompt| {
        cas_store::strip_cas_reply_prefix(prompt)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    });
    asks.iter().any(|ask| {
        if ask["id"] == row["id"] {
            return true;
        }
        let Some(prompt_key) = normalized_prompt.as_deref().filter(|key| !key.is_empty()) else {
            return false;
        };
        if let Some(ask_key) = ask["key"].as_str() {
            let normalized_key = ask_key
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            return normalized_key == prompt_key;
        }
        if let Some(ask_text) = ask["ask"].as_str() {
            let normalized_ask = ask_text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            if normalized_ask == prompt_key {
                return true;
            }
            if let Some(prefix) = normalized_ask
                .strip_suffix('…')
                .or_else(|| normalized_ask.strip_suffix("..."))
                && !prefix.is_empty()
            {
                if prompt_key.starts_with(prefix) {
                    return true;
                }
                if let Some(prompt_prefix) = prompt_key.strip_suffix("...")
                    && prompt_prefix.len() >= 40
                    && prefix.starts_with(prompt_prefix)
                {
                    return true;
                }
            }
        }
        false
    })
}

pub(crate) fn active_objective(asks: &[Value]) -> String {
    let Some(ask) = asks.iter().rev().find(|ask| ask["status"] == "in_progress") else {
        return String::new();
    };
    format!(
        "Active objective (reply sent) — {}\nNext step — {}\n",
        ask["ask"].as_str().unwrap_or_default(),
        ask["next_step"].as_str().unwrap_or_default(),
    )
}

/// cas-131a: the predecessor's asks lead the handoff, one numbered line each
/// (ask, time, status, next step). The newest eight fit startup; the receipt
/// keeps the rest.
fn open_operator_asks(asks: &[&serde_json::Value]) -> String {
    const SHOWN: usize = 8;
    if asks.is_empty() {
        return String::new();
    }
    let clock = |at: &serde_json::Value| {
        let text = at.as_str().unwrap_or("unknown time");
        chrono::DateTime::parse_from_rfc3339(text)
            .map(|at| at.with_timezone(&chrono::Utc))
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f").map(|at| at.and_utc()))
            .map_or_else(|_| text.to_owned(), cas_runtime::fs_stamp::eastern_time)
    };
    let older = asks.len().saturating_sub(SHOWN);
    let mut text = format!(
        "OPEN OPERATOR ASKS ({}). Check what remains of each and resolve it; where asks conflict, the newest wins. Do not recite this list or earlier conversation to the operator: raise an ask only when it needs their decision or bears on their request.\n",
        asks.len()
    );
    if older > 0 {
        text.push_str(&format!("- {older} older ask(s): see receipt.\n"));
    }
    for (index, ask) in asks.iter().enumerate().skip(older) {
        let status = if ask["status"] == "uncertain" {
            format!("Commander #{} delivery uncertain", ask["id"])
        } else if ask["status"] == "surfaced" {
            format!("Commander #{} received, completion unknown", ask["id"])
        } else {
            "no answer recorded".to_owned()
        };
        text.push_str(&format!(
            "{}. \"{}\" at {}: {status}; next: {}.\n",
            index + 1,
            ask["ask"].as_str().unwrap_or_default(),
            clock(&ask["at"]),
            ask["next_step"].as_str().unwrap_or_default(),
        ));
    }
    text
}

/// Runs recovery off-thread on its own store connections, so neither the task
/// scan nor one delivery's guard can hold startup: the scan stops listing at
/// `budget`, and past `budget` plus grace startup goes on without it. `Err` is
/// that timeout's one line, shown inline and not queued, so the next startup
/// for this registration retries.
pub fn bounded_recovery(root: &Path, agent_id: &str, budget: std::time::Duration) -> Result<String, String> {
    let limit = budget + RECOVERY_GRACE;
    let deadline = std::time::Instant::now() + budget;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let (root_path, id) = (root.to_path_buf(), agent_id.to_string());
    let spawned = std::thread::Builder::new().name("integrated-recovery".into()).spawn(move || {
        let result = cas_store::shared_db::with_private_connections(|| integrated_recovery(&root_path, &id, deadline));
        let _ = sender.send(result.map_err(|error| error.to_string()));
    });
    let result = match spawned {
        Ok(_) => match receiver.recv_timeout(limit) {
            Ok(result) => result,
            Err(_) => return Err(format!(
                "Integrated delivery recovery did not finish within {} s of SessionStart; the next startup retries. \
                 `task action=list status=awaiting_merge` lists parked deliveries and close checks each.\n",
                limit.as_secs()
            )),
        },
        Err(error) => Err(error.to_string()),
    };
    Ok(result.unwrap_or_else(|error| format!(
        "Integrated delivery recovery unavailable: {error}. The supervisor handoff is retained; inspect recovery metadata before retrying.\n"
    )))
}

pub fn startup_context(root: &Path, id: &str) -> anyhow::Result<StartupMail> {
    startup_context_within(root, id, RECOVERY_BUDGET)
}

pub fn startup_context_within(root: &Path, id: &str, budget: std::time::Duration) -> anyhow::Result<StartupMail> {
    let agents = crate::store::open_agent_store(root)?;
    let agent = agents.get(id)?;
    resume(root, &agent)?;
    let queue = crate::store::open_prompt_queue_store(root)?;
    let held = cas_store::project_hold::is_held(root);
    // cas-27e3: a compact keeps the registration, so its recovery row is
    // already queued; the marker skips recomputing what the dedupe key drops.
    let key = format!("{RECOVERY_SOURCE}:{}:{}", agent.id, agent.registered_at.to_rfc3339());
    let marker = root.join("supervisor-recovery").join(format!("{}.queued", agent.id));
    let mut inline = None;
    if agent.role == AgentRole::Supervisor && !held
        && std::fs::read_to_string(&marker).ok().as_deref() != Some(key.as_str())
    {
        match bounded_recovery(root, &agent.id, budget) {
            Ok(recovery) if !recovery.is_empty() => {
                queue.enqueue_idempotent(
                    RECOVERY_SOURCE, &agent.name, &recovery, agent.factory_session.as_deref(),
                    Some(RECOVERY_SOURCE), Some(NotificationPriority::High), &key,
                    Some(&QueueOrigin::Daemon),
                )?;
                let _ = std::fs::write(&marker, &key);
            }
            Ok(_) => {}
            Err(timed_out) => inline = Some(timed_out),
        }
    }
    let mut unread = Vec::new();
    for row in queue.peek_unseen_for_recipient(&agent.name, agent.factory_session.as_deref(), usize::MAX)? {
        // A transport that already holds the row delivers it itself.
        if [SOURCE, RECOVERY_SOURCE].contains(&row.source.as_str())
            && matches!(queue.recipient_receipt(row.id, &agent.name)?, None | Some(SurfacingSource::TransportDelivered))
            && !queue.teams_body_fallback_claimed(row.id, &agent.name)?
        {
            unread.push(row);
        }
    }
    // GH #2519: claims queue oldest first, so a single surfaced row was the
    // stalest receipt. Lead with the newest exit; earlier unread receipts stay
    // as pointers to their complete JSON.
    let (mut messages, mut recovery): (Vec<_>, Vec<_>) = unread.into_iter().partition(|row| row.source == SOURCE);
    messages.sort_by_key(|row| std::cmp::Reverse(row.id));
    recovery.truncate(usize::from(!held));
    let earlier = |prompt: &str| format!("{EARLIER_RECEIPT}{}", receipt_path(prompt).unwrap_or_default());
    let rows = messages.iter().take(1).chain(&recovery).chain(messages.iter().skip(1))
        .enumerate()
        .map(|(index, row)| {
            let title = row.prompt.lines().next().unwrap_or_default();
            let path = receipt_path(&row.prompt);
            let pointer = match path {
                Some(_) if index > 0 && row.source == SOURCE => earlier(&row.prompt),
                Some(path) => format!("{title}\nReceipt: {path}"),
                None => title.to_owned(),
            };
            StartupRow { id: row.id, proof: path.unwrap_or(title).to_owned(), pointer }
        })
        .collect();
    for row in messages.iter_mut().skip(1) {
        row.prompt = earlier(&row.prompt);
    }
    let text = messages
        .into_iter()
        .chain(recovery)
        .map(|row| row.prompt)
        .chain(inline.clone())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(StartupMail { text, recipient: agent.name, factory_session: agent.factory_session, notice: inline, rows })
}

/// Local-only history for worker_status and peers, independent of Cloud.
pub fn status_section(root: &Path) -> String {
    let result = (|| -> anyhow::Result<String> {
        let store = SqliteAgentStore::open(root)?;
        let rows = store.recent_session_ends(&Agent::get_or_generate_machine_id(), 5)?;
        if rows.is_empty() {
            return Ok(String::new());
        }
        let mut text = "\nRecent supervisor session ends:\n".to_string();
        for row in rows {
            text.push_str(&format!(
                "- {}: {}\n  Handoff: {}\n",
                row.name, row.reason, row.id
            ));
        }
        Ok(text)
    })();
    result.unwrap_or_else(|error| format!("\nSession-end history unavailable: {error}\n"))
}

#[cfg(test)]
mod tests {
    use super::{MAX_HANDOFF_RECEIPT_BYTES, SOURCE, encode_bounded_receipt, record_end, resume};
    use cas_store::{
        AgentStore, OperatorStamp, OperatorTurn, OperatorTurnMetadata, PromptQueueStore, QueueOrigin,
        SqliteAgentStore, SqlitePromptQueueStore,
    };
    use cas_types::{Agent, AgentRole, Task, TaskStatus};
    use serde_json::json;

    /// cas-a865: oversized handoffs (200-700 KB) stay strictly within the hard
    /// receipt byte cap across both `resume` and pathological active-task load
    /// while preserving open operator asks, active tasks, and live workers.
    #[test]
    fn handoff_receipt_enforces_size_cap_preserving_asks_active_tasks_and_live_workers() {
        // 1. Real store-to-disk `record_end` -> `resume` path with >300 KB of bloat.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let agents = SqliteAgentStore::open(&root).unwrap();
        agents.init().unwrap();
        let queue = SqlitePromptQueueStore::open(&root).unwrap();
        queue.init().unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let machine = Agent::get_or_generate_machine_id();

        let mut predecessor = Agent::new_with_role("sup-old".into(), "calm-heron".into(), AgentRole::Supervisor);
        predecessor.machine_id = Some(machine.clone());
        predecessor.factory_session = Some("factory-a865".into());
        agents.register(&predecessor).unwrap();

        let mut live_worker = Agent::new_with_role("w-live".into(), "swift-owl".into(), AgentRole::Worker);
        live_worker.parent_id = Some(predecessor.id.clone());
        live_worker.factory_session = Some("factory-a865".into());
        agents.register(&live_worker).unwrap();

        for i in 0..40 {
            let mut dead = Agent::new_with_role(format!("w-dead-{i}"), format!("dead-otter-{i}"), AgentRole::Worker);
            dead.parent_id = Some(predecessor.id.clone());
            dead.factory_session = Some("factory-a865".into());
            dead.status = cas_types::AgentStatus::Shutdown;
            agents.register(&dead).unwrap();
        }

        let mut active_task = Task::new("cas-active-1".into(), "Active worker task".into());
        active_task.status = TaskStatus::InProgress;
        active_task.assignee = Some("swift-owl".into());
        active_task.notes = format!(
            "[2026-12-16 11:00] ✅ DECISION OPERATOR APPROVED: keep this approval\n{}",
            "verbose progress log line ".repeat(2_000)
        );
        tasks.add(&active_task).unwrap();

        let mut parked_task = Task::new("cas-parked-1".into(), "Parked delivery".into());
        parked_task.status = TaskStatus::AwaitingMerge;
        parked_task.assignee = Some("dead-otter-0".into());
        parked_task.deliverables.parked_branch = Some("factory/dead-otter-0".into());
        tasks.add(&parked_task).unwrap();

        for i in 0..35 {
            let mut stale = Task::new(format!("cas-stale-{i}"), format!("Stale backlog {i}"));
            stale.assignee = Some(predecessor.id.clone());
            stale.notes = "stale task history ".repeat(400);
            tasks.add(&stale).unwrap();
        }

        let stamp = OperatorStamp {
            operator: "Operator".into(),
            device_id: "phone-1".into(),
            device_label: "Phone".into(),
            scopes: vec!["message:send".into()],
            verified: true,
        };
        let direction = "Finish the release for cas-active-1";
        let replied = queue.enqueue_operator_message(
            "commander:op@Phone", "calm-heron", direction, Some("factory-a865"),
            None, None, false, None, &stamp,
        ).unwrap().id();
        queue.record_operator_turn(&OperatorTurn {
            source: "supervisor",
            target: "operator",
            prompt: &json!({
                "schema_version": 2, "kind": "answer", "reply_to": replied,
                "device_id": "phone-1", "summary": "Started", "message": "The worker is on it."
            }).to_string(),
            factory_session: Some("factory-a865"),
            metadata: OperatorTurnMetadata {
                origin: Some(&QueueOrigin::Daemon),
                kind: Some("answer"),
                acknowledge_prompt_id: Some(replied),
                ..Default::default()
            },
        }).unwrap();
        let open_ask_prompt = format!("Check abundant-mines release status {}", "log ".repeat(3_000));
        let open_ask_id = queue
            .enqueue_operator_message(
                "commander:op@Phone",
                "calm-heron",
                &open_ask_prompt,
                Some("factory-a865"),
                None,
                None,
                false,
                None,
                &stamp,
            )
            .unwrap()
            .id();
        queue.mark_processed(open_ask_id).unwrap();

        for i in 0..25 {
            let prompt = format!("Old pasted log #{i}: {}", "trace_frame ".repeat(800));
            queue
                .record_terminal_transcript_turn(
                    "factory-a865",
                    "pane",
                    &format!("t-{i}"),
                    &prompt,
                    chrono::Utc::now() - chrono::Duration::minutes(30 - i),
                )
                .unwrap();
        }

        // Verify raw snapshot before capping exceeds 200 KB (reproducing the incident).
        let raw = agents.supervisor_lane_snapshot(&predecessor.id, "prompt_input_exit").unwrap().unwrap();
        let raw_bytes = serde_json::to_vec_pretty(&raw).unwrap().len();
        assert!(raw_bytes > 200_000, "fixture must exceed 200 KB before capping, got {raw_bytes}");

        record_end(&root, &predecessor.id, Some("prompt_input_exit")).unwrap();
        agents.unregister(&predecessor.id).unwrap();

        let mut successor = Agent::new_with_role("sup-new".into(), "bright-fox".into(), AgentRole::Supervisor);
        successor.machine_id = Some(machine);
        successor.factory_session = Some("factory-a865-next".into());
        successor.registered_at = predecessor.registered_at + chrono::Duration::seconds(5);
        agents.register(&successor).unwrap();

        resume(&root, &successor).unwrap();

        let receipt_path = std::fs::read_dir(root.join("supervisor-handoffs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let bytes = std::fs::read(&receipt_path).unwrap();
        assert!(
            bytes.len() <= MAX_HANDOFF_RECEIPT_BYTES,
            "receipt bytes {} exceeded cap {}",
            bytes.len(),
            MAX_HANDOFF_RECEIPT_BYTES
        );
        let parsed: cas_store::SupervisorLaneSnapshot = serde_json::from_slice(&bytes).unwrap();
        assert!(
            parsed.operator_asks.iter().any(|ask| ask["id"] == open_ask_id && ask["answered_at"].is_null()),
            "open operator ask #{open_ask_id} must survive receipt cap"
        );
        assert!(
            parsed.tasks.iter().any(|task| task["id"] == "cas-active-1")
                && parsed.tasks.iter().any(|task| task["id"] == "cas-parked-1"),
            "active and parked tasks must survive receipt cap"
        );
        assert!(
            !parsed.tasks.iter().any(|task| task["id"].as_str().is_some_and(|id| id.starts_with("cas-stale-"))),
            "stale open tasks must be pruned when over cap"
        );
        assert_eq!(parsed.workers.len(), 1, "only live workers survive when over cap");
        assert_eq!(parsed.workers[0]["name"], "swift-owl");

        let active = parsed.operator_asks.iter().find(|ask| ask["id"] == replied).unwrap();
        assert!(active["answered_at"].is_string());
        assert_eq!(active["status"], "in_progress");
        let startup = queue.peek_all(100).unwrap().into_iter()
            .find(|row| row.target == "bright-fox" && row.prompt.contains("Supervisor handoff")).unwrap();
        assert!(startup.prompt.contains("Active objective (reply sent) — Finish the release for cas-active-1"));
        assert!(startup.prompt.contains("Check progress on cas-active-1 with swift-owl"));

        // 2. Extreme pathological load: 500 active tasks + live workers + open asks.
        let mut extreme: cas_store::SupervisorLaneSnapshot = serde_json::from_value(json!({
            "id": "extreme",
            "agent_id": "sup",
            "name": "heron",
            "reason": "automatic context clear",
            "registered_at": "2026-12-16T12:00:00Z",
            "tasks": (0..500).map(|i| json!({
                "id": format!("cas-run-{i}"),
                "title": format!("Active task {i} {}", "x".repeat(60)),
                "status": if i < 3 { "awaiting_merge" } else { "in_progress" },
                "assignee": "swift-owl",
                "notes": format!("[2026-12-16 12:00] ✅ DECISION note {i} {}", "y".repeat(250)),
            })).collect::<Vec<_>>(),
            "workers": [
                {"id": "w-1", "name": "swift-owl", "status": "active"},
                {"id": "w-2", "name": "calm-badger", "status": "idle"},
            ],
            "pending": (0..100).map(|i| json!({"id": i, "prompt": "pending ".repeat(100)})).collect::<Vec<_>>(),
            "directions": (0..100).map(|i| json!({"id": i, "prompt": "dir ".repeat(100)})).collect::<Vec<_>>(),
            "operator_asks": [
                {"id": 99, "key": "k".repeat(20_000), "ask": "Do not drop this ask", "at": "2026-12-16T11:51:00Z", "status": "unanswered", "answered_at": null, "next_step": "answer it or do it now"},
                {"id": 100, "key": "done", "ask": "Already answered", "at": "2026-12-16T11:00:00Z", "status": "answered", "answered_at": "2026-12-16T11:05:00Z", "next_step": "confirm it is done"},
            ],
        }))
        .unwrap();
        let extreme_bytes = encode_bounded_receipt(&mut extreme).unwrap();
        assert!(
            extreme_bytes.len() <= MAX_HANDOFF_RECEIPT_BYTES,
            "extreme receipt {} exceeded cap {}",
            extreme_bytes.len(),
            MAX_HANDOFF_RECEIPT_BYTES
        );
        let parsed_extreme: cas_store::SupervisorLaneSnapshot = serde_json::from_slice(&extreme_bytes).unwrap();
        assert!(
            parsed_extreme.operator_asks.iter().any(|ask| ask["id"] == 99 && ask["answered_at"].is_null()),
            "unanswered ask must survive extreme truncation"
        );
        assert_eq!(parsed_extreme.workers.len(), 2, "live workers must survive extreme task bloat");
        assert!(
            (0..3).all(|i| parsed_extreme.tasks.iter().any(|t| t["id"] == format!("cas-run-{i}"))),
            "parked awaiting_merge tasks must sort ahead of trimmed in_progress tasks"
        );

        // 3. Two lanes of one factory session end before a successor claims
        // them, so both receipts hold the same history.
        let replay = "factory-replay";
        let typed = |turn: &str, text: &str| {
            queue.record_terminal_transcript_turn(replay, "pane", turn, text, chrono::Utc::now()).unwrap()
        };
        let question = "Which region does the export use?";
        let ship = "Ship the export tonight.";
        let hold = "Hold the export until I confirm.";
        let blocker = "Export job lacks a storage credential";
        let command = typed("1", "<command-name>/mcp</command-name>\n  <command-message>mcp</command-message>\n  <command-args></command-args>");
        let reaction = typed("2", "Love it!");
        typed("3", question);
        typed("4", ship);
        queue.enqueue_with_session("swift-owl", "lane-heron", blocker, replay).unwrap();
        for (id, offset) in [("lane-1", 10), ("lane-2", 20)] {
            if id == "lane-2" {
                typed("5", hold);
            }
            let mut lane = Agent::new_with_role(id.into(), "lane-heron".into(), AgentRole::Supervisor);
            lane.machine_id = successor.machine_id.clone();
            lane.factory_session = Some(replay.into());
            lane.registered_at = successor.registered_at + chrono::Duration::seconds(offset);
            agents.register(&lane).unwrap();
            record_end(&root, id, Some("prompt_input_exit")).unwrap();
            agents.unregister(id).unwrap();
        }
        let mut heir = Agent::new_with_role("heir".into(), "late-fox".into(), AgentRole::Supervisor);
        heir.machine_id = successor.machine_id.clone();
        heir.factory_session = Some("factory-replay-next".into());
        heir.registered_at = successor.registered_at + chrono::Duration::seconds(30);
        agents.register(&heir).unwrap();
        resume(&root, &heir).unwrap();

        let handoffs: Vec<_> = queue.peek_all(100).unwrap().into_iter()
            .filter(|row| row.target == "late-fox" && row.source == SOURCE)
            .map(|row| row.prompt)
            .collect();
        assert_eq!(handoffs.len(), 2, "{handoffs:?}");
        let startup = handoffs.join("\n");
        for unresolved in [question, ship, hold, blocker] {
            assert_eq!(startup.matches(unresolved).count(), 1, "{unresolved}: {startup}");
        }
        assert!(startup.contains("OPEN OPERATOR ASKS (3)"), "{startup}");
        assert!(startup.find(ship) < startup.find(hold), "the newer hold follows what it supersedes: {startup}");
        for history in ["/mcp", "Love it", "read them back", "first reply"] {
            assert!(!startup.contains(history), "{history}: {startup}");
        }
        for handoff in &handoffs {
            let path = handoff.lines().find_map(|line| line.strip_prefix("Receipt: ")).unwrap();
            let receipt: cas_store::SupervisorLaneSnapshot =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            for id in [command, reaction] {
                assert!(receipt.directions.iter().any(|row| row["id"] == id), "history #{id} left the receipt");
            }
            assert_eq!(receipt.operator_asks.iter().filter(|ask| ask["ask"] == question).count(), 1);
            assert!(receipt.pending.iter().any(|row| row["prompt"] == blocker));
        }
    }
}
