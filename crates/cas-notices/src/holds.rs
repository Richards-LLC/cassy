//! Why a blocked task is held, read from its notes, its structured hold and its
//! verification dispatch.

use cas_factory_ops::answered_blocker::read;
use cas_store::TaskStore;
use cas_types::TaskBlockedHold;

/// cas-7fc3: whether `task_id` is Blocked by nothing but the exact
/// verification-wait note for `dispatch_id`. Dependency blockers, external
/// dependencies, an independent hold or any other blocker note all mean a
/// different gate holds the task.
pub fn blocked_only_by_verification_wait(
    cas_dir: &std::path::Path,
    task_id: &str,
    dispatch_id: &str,
) -> bool {
    blocked_only_by_verification_wait_inner(cas_dir, task_id, dispatch_id).unwrap_or(false)
}

fn blocked_only_by_verification_wait_inner(
    cas_dir: &std::path::Path,
    task_id: &str,
    dispatch_id: &str,
) -> Option<bool> {
    use cas_types::TaskStatus;
    let tasks = crate::store::open_task_store_local(cas_dir).ok()?;
    let task = tasks.get(task_id).ok()?;
    if task.status != TaskStatus::Blocked
        || !tasks.get_blockers(task_id).ok()?.is_empty()
        || !cas_store::ExternalTaskDependencyStore::open(cas_dir)
            .ok()?
            .list_blocking_for_task(task_id)
            .ok()?
            .is_empty()
    {
        return Some(false);
    }
    // cas-16e1: a wait is the exact system-authored sentence for this
    // dispatch, never any text that merely mentions it.
    let wait = verification_wait_note(dispatch_id);
    let is_wait = |reason: &str| reason.trim() == wait;
    let hold = read(tasks.as_ref(), task_id).ok()?;
    if hold.as_ref().is_some_and(|hold| {
        hold.reason != "Task explicitly set to status=blocked."
            && !is_any_verification_wait_note(&hold.reason)
    }) {
        return Some(false);
    }
    // A new park starts a delivery cycle; old blocker notes cannot hold it.
    let notes = task.notes.rsplit("Task parked as awaiting_merge").next()?;
    // cas-7fc3: only blocker notes written in this dispatch's cycle can hold
    // it. An earlier, answered blocker ("need credentials") and a wait note
    // for an earlier dispatch both belong to finished cycles. Note stamps are
    // UTC minutes, so the bound is the request minute.
    let since = cas_store::get_verification_dispatch(cas_dir, dispatch_id)
        .ok()
        .map(|dispatch| dispatch.requested_at.format("%Y-%m-%d %H:%M").to_string());
    let blockers: Vec<String> = blocker_note_entries(notes)
        .into_iter()
        .filter(|(stamp, _)| since.as_deref().is_none_or(|since| stamp.as_str() >= since))
        .map(|(_, reason)| reason)
        .filter(|reason| is_wait(reason) || !is_any_verification_wait_note(reason))
        .collect();
    Some(
        !(blockers.iter().any(|reason| !is_wait(reason))
            || (!blockers.iter().any(|reason| is_wait(reason))
                && !hold.as_ref().is_some_and(|hold| is_wait(&hold.reason)))),
    )
}

/// cas-16e1: the one note a worker records to wait, blocked, on a pending
/// verification dispatch without waking its supervisor.
pub fn verification_wait_note(dispatch_id: &str) -> String {
    format!("Verification required: exact dispatch {dispatch_id} must record a verdict before close.")
}

/// Whether `reason` is exactly a [`verification_wait_note`] for some single
/// dispatch id, as opposed to free text that merely mentions one.
fn is_any_verification_wait_note(reason: &str) -> bool {
    reason
        .trim()
        .strip_prefix("Verification required: exact dispatch ")
        .and_then(|rest| rest.strip_suffix(" must record a verdict before close."))
        .is_some_and(|id| !id.is_empty() && !id.contains(char::is_whitespace))
}

/// The reason this blocked task is held for now: the structured hold the
/// last `status=blocked` recorded when it is not older than the newest blocker
/// note, otherwise that note (GH #1904). An older worker blocker note must not
/// outrank a later hold the supervisor recorded for the operator.
pub fn current_hold_reason(
    task_store: &dyn TaskStore,
    task_id: &str,
    notes: &str,
) -> Option<String> {
    let hold = read(task_store, task_id).ok().flatten();
    let note = blocker_note_entries(notes).pop();
    // Notes stamp only the minute (UTC); the hold carries its full instant.
    // A hold recorded in the note's own minute or later wins, so the common
    // sequence (the worker blocks, the supervisor holds right after) is not
    // decided by truncating the hold to the minute.
    let at_or_after = |note_minute: &str, hold: &TaskBlockedHold| {
        chrono::NaiveDateTime::parse_from_str(&format!("{note_minute}:00"), "%Y-%m-%d %H:%M:%S")
            .is_ok_and(|minute| hold.when.naive_utc() >= minute)
    };
    match (note, hold) {
        (Some((at, _)), Some(hold)) if at_or_after(&at, &hold) => Some(hold.reason),
        (Some((_, reason)), _) => Some(reason),
        (None, hold) => hold.map(|hold| hold.reason),
    }
}

/// Whether a blocker reason is currently gated on an operator decision.
/// Keep the explicit `owner:` marker authoritative, matching the progress
/// watchdog's cas-e239 exclusion; older notes without it retain the operator
/// mention fallback.
pub fn reason_is_operator_owned(reason: &str) -> bool {
    let words: Vec<_> = reason
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    words
        .windows(2)
        .find(|pair| pair[0] == "owner")
        .map_or_else(
            || words.iter().any(|word| word == "operator"),
            |pair| pair[1] == "operator",
        )
}

/// The full text of every blocker note, across all of its lines. A note
/// entry starts at a `[YYYY-MM-DD HH:MM] ` line and runs to the next one.
/// Each entry is returned with its `YYYY-MM-DD HH:MM` stamp.
fn blocker_note_entries(notes: &str) -> Vec<(String, String)> {
    let starts_entry = |line: &str| {
        let bytes = line.as_bytes();
        bytes.len() > 19 && bytes[0] == b'[' && bytes[17] == b']' && bytes[18] == b' '
            && line[1..17].chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | ' ' | ':'))
    };
    let mut entries: Vec<String> = Vec::new();
    for line in notes.lines() {
        match entries.last_mut() {
            Some(entry) if !starts_entry(line) => {
                entry.push('\n');
                entry.push_str(line);
            }
            _ => entries.push(line.to_string()),
        }
    }
    entries.into_iter()
        .filter_map(|entry| {
            let body = entry.get(19..)?.strip_prefix("🚫 BLOCKER")?.trim().to_string();
            Some((entry.get(1..17)?.to_string(), body))
        })
        .collect()
}

/// GH #2383: task-note marker for the gate holding Cassy's no-delivery close.
pub const NO_DELIVERY_CLOSE_HELD: &str = "CASSY NO-DELIVERY CLOSE HELD on dispatch";

/// The latest recorded gate holding Cassy's no-delivery close of `dispatch_id`.
pub fn no_delivery_close_hold<'a>(notes: &'a str, dispatch_id: &str) -> Option<&'a str> {
    let marker = format!("{NO_DELIVERY_CLOSE_HELD} {dispatch_id}: ");
    notes.lines().rev().find_map(|line| line.split_once(marker.as_str()).map(|(_, reason)| reason.trim()))
}

/// Exact numeric notification references, without prefix collisions (#12 != #123).
pub fn note_notification_ids(text: &str) -> Vec<i64> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '#' && c != '=')
        .filter_map(|token| {
            token
                .strip_prefix('#')
                .or_else(|| token.strip_prefix("notification_id="))
        })
        .filter_map(|id| id.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .collect()
}
