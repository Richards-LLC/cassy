use std::collections::HashSet;

use chrono::{DateTime, Utc};

use crate::factory::director::data::DirectorData;

/// cas-03ff: whether the supervisor has a pending external reminder waiting
/// on this delivery: `ci_completed` for its tip, or `branch_contained_in`
/// for its tip or branch. Waiting on CI or on a merge to land is not a stall.
/// A reminder for some other delivery leaves this one's merge alarm alone.
pub fn supervisor_reminder_watches_delivery(
    data: &DirectorData,
    supervisor_name: &str,
    branch: &str,
    tip: Option<&str>,
) -> bool {
    let supervisor_ids: HashSet<&str> = data
        .agents
        .iter()
        .filter(|agent| agent.name == supervisor_name)
        .map(|agent| agent.id.as_str())
        .collect();
    let names_delivery = |value: &str| {
        let value = value.trim().trim_start_matches("origin/");
        if value == branch.trim_start_matches("origin/") {
            return true;
        }
        let Some(tip) = tip else {
            return false;
        };
        let (value, tip) = (value.to_ascii_lowercase(), tip.to_ascii_lowercase());
        let hex = |text: &str| text.len() >= 7 && text.chars().all(|c| c.is_ascii_hexdigit());
        hex(&value) && hex(&tip) && (tip.starts_with(&value) || value.starts_with(&tip))
    };
    data.reminders.iter().any(|reminder| {
        reminder.status == cas_store::ReminderStatus::Pending
            && (supervisor_ids.contains(reminder.target_id.as_str())
                || reminder.target_id == supervisor_name)
            && matches!(
                reminder.trigger_event.as_deref(),
                Some("ci_completed" | "branch_contained_in")
            )
            && reminder
                .trigger_filter
                .as_ref()
                .and_then(serde_json::Value::as_object)
                .is_some_and(|filter| {
                    ["sha", "commit", "branch_tip", "branch"]
                        .iter()
                        .filter_map(|key| filter.get(*key).and_then(serde_json::Value::as_str))
                        .any(names_delivery)
                })
    })
}

/// cas-f15d: whether the supervisor has a pending `ci_completed` reminder
/// scoped to `epic_id` in this factory session (e.g., waiting on a merged
/// release workflow). Waiting on that completion watch is not an assembly
/// stall; once the workflow finishes or fails, the reminder fires with the
/// outcome and is no longer pending.
pub fn supervisor_reminder_watches_epic_release(
    data: &DirectorData,
    supervisor_name: &str,
    session: Option<&str>,
    epic_id: &str,
    now: DateTime<Utc>,
) -> bool {
    let supervisor_ids: HashSet<&str> = data
        .agents
        .iter()
        .filter(|agent| agent.name == supervisor_name)
        .map(|agent| agent.id.as_str())
        .collect();
    data.reminders.iter().any(|reminder| {
        reminder.status == cas_store::ReminderStatus::Pending
            && reminder.trigger_type == cas_store::ReminderTriggerType::Event
            && reminder.trigger_event.as_deref() == Some("ci_completed")
            && reminder.task_id.as_deref() == Some(epic_id)
            && session.is_none_or(|session| {
                reminder
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .is_none_or(|id| id == session)
            })
            && (supervisor_ids.contains(reminder.target_id.as_str())
                || reminder.target_id == supervisor_name)
            && (reminder.ttl_secs == 0
                || (reminder.ttl_secs > 0
                    && now.signed_duration_since(reminder.created_at).num_seconds()
                        <= reminder.ttl_secs))
            && reminder.trigger_filter.as_ref().is_some_and(|filter| {
                filter.get("delivery_wake") != Some(&serde_json::Value::Bool(true))
                    && crate::factory::daemon::runtime::ci_watch::parse_ci_completed(filter)
                        .is_ok()
            })
    })
}
