//! Durable supervisor succession. Registry liveness and lane history are separate:
//! a successor receives evidence; workers keep their identities and task leases.
use std::path::Path;

use cas_store::{AgentStore, NotificationPriority, QueueOrigin, SqliteAgentStore};
use cas_types::{Agent, AgentRole};

use crate::worker_lifecycle::Application;

pub trait ContinuityHooks {
    fn owned_by_project(&self, task: &cas_types::Task, root: &Path, project: &str) -> bool;
    fn merge_guard(&self, root: &Path) -> Box<dyn Fn(&dyn cas_store::TaskStore, &cas_types::Task) -> bool>;
    fn review_path(&self, task: &cas_types::Task, repo: &Path) -> &'static str;
}

const SOURCE: &str = "supervisor-handoff";
const RECOVERY_SOURCE: &str = "integrated-delivery-recovery";
/// Prefix of the one-line pointer to an older unread handoff receipt.
const EARLIER_RECEIPT: &str = "- Earlier receipt: ";
/// cas-1dbd: the predecessor's same-session human directions.
const DIRECTIONS: &str = "Operator directions this session, newest first. Before acting, read each in the receipt and reconcile: the newest direction, correction or hold supersedes older ones and any plan built on them";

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
    let verifications = crate::store::open_verification_store(root)?;
    let mut parked = tasks.list(Some(TaskStatus::AwaitingMerge))?;
    parked.sort_by(|a, b| a.id.cmp(&b.id));
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    let mut unchecked = Vec::new();
    for task in parked {
        if !Application.owned_by_project(&task, root, &project)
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
        let metadata = (|| -> anyhow::Result<_> {
            Ok((verifications.get_latest_for_task(&task.id)?,
                cas_store::get_latest_verification_dispatch(root, &task.id)?))
        })();
        let (latest, dispatch) = match metadata {
            Ok(metadata) => metadata,
            Err(error) => {
                skipped.push(format!("- {}: verification metadata unreadable; inspect/repair this row before retrying recovery ({error}).\n", task.id));
                continue;
            }
        };
        if latest.as_ref().is_some_and(|v| matches!(v.status, VerificationStatus::Rejected | VerificationStatus::SupervisorCall | VerificationStatus::Skipped)) {
            continue;
        }
        if dispatch.as_ref().is_some_and(|d| {
            matches!(d.state, cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed)
                && d.deadline_at > chrono::Utc::now()
        }) {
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
    for predecessor in store.supervisor_handoffs_claimed_by(successor)? {
        let moved = queue.retarget_operator_rows_to_successor(
            &predecessor.name,
            predecessor.factory_session.as_deref(),
            &successor.name,
            successor.factory_session.as_deref(),
        )?;
        rerouted.insert(predecessor.id, moved);
    }
    for handoff in claimed {
        let dir = root.join("supervisor-handoffs");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", handoff.id));
        let temporary = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer_pretty(temporary.as_file(), &handoff)?;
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
        detail.push_str(&open_operator_asks(&handoff.operator_asks));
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
            detail.push_str(&format!("{label} ({}):\n", rows.len()));
            let mut used = 0;
            let mut ordered: Vec<_> = rows.iter().collect();
            ordered.sort_by_key(|row| {
                if codex && row["name"].is_string() {
                    !matches!(row["status"].as_str(), Some("active" | "idle"))
                } else {
                    row["deliverables"]["parked_branch"].is_null()
                }
            });
            for (index, row) in ordered.iter().enumerate() {
                let line = if let Some(inherited) = row["inherited_handoff"].as_str() {
                    format!(
                        "{EARLIER_RECEIPT}{}\n",
                        dir.join(format!("{inherited}.json")).display()
                    )
                } else if label == DIRECTIONS {
                    format!("- #{} at {} from {}\n", row["id"],
                        row["created_at"].as_str().unwrap_or_default(), row["source"].as_str().unwrap_or_default())
                } else if codex {
                    codex_handoff_row(row)
                } else {
                    format!("- {}\n", serde_json::to_string(&preview(row))?)
                };
                // Reserve startup space for every group and the exact
                // receipt path. Long timelines and large fleets stay in JSON.
                if used + line.len() > 650 || (codex && index >= 2 && label != DIRECTIONS) {
                    detail.push_str(&format!(
                        "- {} additional row(s): see receipt.\n",
                        rows.len() - index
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

/// cas-131a: the predecessor's asks lead the handoff, one numbered line each
/// (ask, time, status, next step). The newest eight fit startup; the receipt
/// keeps the rest.
fn open_operator_asks(asks: &[serde_json::Value]) -> String {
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
        "OPEN OPERATOR ASKS ({}). In your first reply, read them back one line per ask: done, in progress with its next step, or dropped and why. Where asks conflict, the newest wins.\n",
        asks.len()
    );
    if older > 0 {
        text.push_str(&format!("- {older} older ask(s): see receipt.\n"));
    }
    for (index, ask) in asks.iter().enumerate().skip(older) {
        let status = if ask["answered_at"].is_null() { "no answer recorded".to_owned() } else { format!("answered {}", clock(&ask["answered_at"])) };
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

pub fn startup_context(root: &Path, id: &str) -> anyhow::Result<String> {
    startup_context_within(root, id, RECOVERY_BUDGET)
}

pub fn startup_context_within(root: &Path, id: &str, budget: std::time::Duration) -> anyhow::Result<String> {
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
    // GH #2519: claims queue oldest first and the drain is id-ordered, so a
    // single surfaced row was the stalest receipt. Lead with the newest exit;
    // earlier unread receipts stay as pointers to their complete JSON.
    let mut messages = queue
        .surface_unseen_from_sources_for_recipient(
            &agent.name,
            agent.factory_session.as_deref(),
            &[SOURCE],
            usize::MAX,
        )?;
    messages.sort_by_key(|row| std::cmp::Reverse(row.id));
    for row in messages.iter_mut().skip(1) {
        row.prompt = format!(
            "{EARLIER_RECEIPT}{}",
            row.prompt.lines().find_map(|line| line.strip_prefix("Receipt: ")).unwrap_or_default()
        );
    }
    if !held {
        messages.extend(queue.surface_unseen_from_sources_for_recipient(
            &agent.name, agent.factory_session.as_deref(), &[RECOVERY_SOURCE], 1,
        )?);
    }
    Ok(messages
        .into_iter()
        .map(|row| row.prompt)
        .chain(inline)
        .collect::<Vec<_>>()
        .join("\n"))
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
