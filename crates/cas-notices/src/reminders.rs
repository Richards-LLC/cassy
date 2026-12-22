//! Durable reminders on outside events, and those nobody is left to receive.

use std::path::Path;

pub const EXTERNAL_BRANCH_CONTAINED_EVENT: &str = "branch_contained_in";
pub const EXTERNAL_TAG_EXISTS_EVENT: &str = "tag_exists";

/// cas-0f05: fires once every GitHub Actions run for a commit has completed.
pub const EXTERNAL_CI_COMPLETED_EVENT: &str = "ci_completed";

/// Select the first usable alias, shared by reminder creation and execution.
/// A present but empty or malformed preferred key must not hide a valid alias.
pub fn external_filter_string(
    filter: &serde_json::Value,
    names: &[&str],
) -> Option<String> {
    let object = filter.as_object()?;
    names.iter().find_map(|name| {
        object
            .get(*name)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_whitespace))
            .map(str::to_string)
    })
}

/// How long both the owner and the target of a durable external reminder may
/// go without a heartbeat (and without a live process) before the reminder is
/// expired. A shorter gap is a restart or handoff, which the cross-session
/// takeover in `fire_reminder` is designed to survive.
pub const DEAD_SESSION_GRACE_SECS: i64 = 24 * 60 * 60;

/// Whether an agent's session is gone for a reminder created at
/// `reminder_created`: no heartbeat for [`DEAD_SESSION_GRACE_SECS`] and no
/// live process, or no agent row and a reminder older than that grace. A
/// store error is not evidence of death.
///
/// A missing row alone is not death: SessionEnd and factory teardown delete
/// agent rows, so a restarted or resumed factory has no row for its owner
/// until it registers again. Its durable reminders must survive that gap.
fn session_gone(
    agents: &dyn cas_store::AgentStore,
    agent_id: &str,
    reminder_created: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    process_alive: &dyn Fn(&cas_types::Agent) -> bool,
) -> bool {
    match agents.get(agent_id) {
        Err(cas_store::StoreError::NotFound(_)) => {
            (now - reminder_created).num_seconds() > DEAD_SESSION_GRACE_SECS
        }
        Err(_) => false,
        Ok(agent) => {
            (now - agent.last_heartbeat).num_seconds() > DEAD_SESSION_GRACE_SECS
                && !process_alive(&agent)
        }
    }
}

/// Pending reminders whose owner and target sessions are both gone (see
/// [`session_gone`]), and whether each should expire: an
/// external wake (`branch_contained_in`, `tag_exists`, `ci_completed`), or
/// a never-expiring internal-event or already-due time wake.
pub fn orphaned_reminders(
    cas_dir: &Path,
    now: chrono::DateTime<chrono::Utc>,
    process_alive: &dyn Fn(&cas_types::Agent) -> bool,
) -> Option<(std::sync::Arc<dyn cas_store::ReminderStore>, Vec<(cas_store::Reminder, bool)>)> {
    let (Ok(reminders), Ok(agents)) = (
        crate::store::open_reminder_store(cas_dir),
        crate::store::open_agent_store(cas_dir),
    ) else {
        return None;
    };
    let pending = reminders.list_all_pending().ok()?;
    let orphaned = pending
        .into_iter()
        .filter(|reminder| {
            let gone = |agent_id: &str| {
                session_gone(agents.as_ref(), agent_id, reminder.created_at, now, process_alive)
            };
            gone(&reminder.owner_id)
                && (reminder.target_id == reminder.owner_id || gone(&reminder.target_id))
        })
        .map(|reminder| {
            let external = matches!(
                reminder.trigger_event.as_deref(),
                Some(EXTERNAL_BRANCH_CONTAINED_EVENT | EXTERNAL_TAG_EXISTS_EVENT | EXTERNAL_CI_COMPLETED_EVENT)
            );
            let never_ends = external
                || (reminder.ttl_secs == 0
                    && (reminder.trigger_type == cas_store::ReminderTriggerType::Event
                        || reminder.trigger_at.is_some_and(|due| due <= now)));
            (reminder, never_ends)
        })
        .collect();
    Some((reminders, orphaned))
}

/// cas-c634: pending reminders whose issuer and recipient are both gone
/// (see [`session_gone`]). No live agent sees them otherwise.
pub fn orphaned_reminder_count(
    cas_dir: &Path,
    now: chrono::DateTime<chrono::Utc>,
    process_alive: &dyn Fn(&cas_types::Agent) -> bool,
) -> usize {
    orphaned_reminders(cas_dir, now, process_alive).map_or(0, |(_, orphaned)| orphaned.len())
}
