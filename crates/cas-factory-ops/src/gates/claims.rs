//! Gate-code reservations (GH #2496). A claim is one `G-CODE-CLAIM: <code>` line in a
//! task's notes: it lives in the Cassy store, so every branch and machine sees it before
//! any delivery lands, which a repo file cannot do.

use std::path::Path;

use anyhow::Context;
use cas_store::TaskStore;
use cas_types::{Task, TaskStatus};

const MARKER: &str = "G-CODE-CLAIM:";

/// Gate codes claimed in a task's notes.
pub(crate) fn claims(task: &Task) -> impl Iterator<Item = String> + '_ {
    task.notes.lines().filter_map(|line| {
        let after = line.split_once(MARKER)?.1.trim_start().strip_prefix("G-")?;
        let digits = after.split(|c: char| !c.is_ascii_digit()).next()?;
        (2..=3).contains(&digits.len()).then(|| format!("G-{digits}"))
    })
}

/// Another task that reserved `code`. A cancelled task never delivers, so it keeps nothing.
pub(crate) fn claimant<'a>(tasks: &'a [Task], task: &Task, code: &str) -> Option<&'a Task> {
    tasks.iter().find(|peer| {
        peer.id != task.id
            && peer.status != TaskStatus::Cancelled
            && !matches!((&peer.origin_project, &task.origin_project), (Some(peer), Some(own)) if peer != own)
            && claims(peer).any(|claimed| claimed == code)
    })
}

/// One past the highest `G-` number among `taken`, so a retired code is never handed out again.
pub(crate) fn next_free<'a>(taken: impl IntoIterator<Item = &'a str>) -> String {
    let highest = taken.into_iter().filter_map(|code| code.strip_prefix("G-")?.parse::<u32>().ok()).max();
    format!("G-{}", highest.unwrap_or(0) + 1)
}

/// Codes already declared in `repo` plus every code the registry ever retired.
pub(crate) fn registered_codes(repo: &Path) -> anyhow::Result<Vec<String>> {
    let mut codes: Vec<String> = super::declarations::scan(repo).map_err(anyhow::Error::msg)?
        .into_iter().map(|row| row.code).collect();
    let audit: serde_json::Value = serde_json::from_str(include_str!("retirements.json"))
        .context("parse gate retirements")?;
    codes.extend(audit["baseline_codes"].as_array().into_iter().flatten()
        .filter_map(|code| code.as_str().map(str::to_string)));
    Ok(codes)
}

/// Reserve the next free gate code for `task_id` and record the claim in its notes.
pub(crate) fn claim_next(store: &dyn TaskStore, task_id: &str, registered: &[String]) -> anyhow::Result<String> {
    store.get(task_id).with_context(|| format!("task {task_id}"))?;
    let claimed: Vec<String> = store.list(None)?.iter()
        .filter(|task| task.status != TaskStatus::Cancelled).flat_map(claims).collect();
    let code = next_free(registered.iter().chain(&claimed).map(String::as_str));
    let stamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    store.append_note(task_id, &format!("[{stamp}] 🔖 {MARKER} {code}"))?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::SqliteTaskStore;

    fn task(store: &SqliteTaskStore, id: &str) -> Task {
        store.add(&Task::new(id.into(), format!("{id} allocates a gate"))).unwrap();
        store.get(id).unwrap()
    }

    #[test]
    fn a_claim_is_recorded_per_task_and_the_next_claim_and_collision_check_see_it() {
        let temp = tempfile::TempDir::new().unwrap();
        let store = SqliteTaskStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let (alice, bob) = (task(&store, "cas-a1"), task(&store, "cas-b2"));
        let registered = vec!["G-171".to_string(), "G-9".to_string()];

        let first = claim_next(&store, &alice.id, &registered).unwrap();
        let second = claim_next(&store, &bob.id, &registered).unwrap();
        assert_eq!((first.as_str(), second.as_str()), ("G-172", "G-173"));

        // The claim sits on the claiming task, readable by a hand-written note too.
        store.append_note(&bob.id, "[2026-12-01 15:14] 📝 PROGRESS G-CODE-CLAIM: G-180.").unwrap();
        let tasks = store.list(None).unwrap();
        let (alice, bob) = (store.get(&alice.id).unwrap(), store.get(&bob.id).unwrap());
        assert_eq!(claims(&alice).collect::<Vec<_>>(), ["G-172"]);
        assert_eq!(claims(&bob).collect::<Vec<_>>(), ["G-173", "G-180"]);

        // A second task claiming the same code finds the claimant; the claimant itself does not.
        assert_eq!(claimant(&tasks, &bob, "G-172").map(|task| task.id.as_str()), Some("cas-a1"));
        assert!(claimant(&tasks, &alice, "G-172").is_none());
        assert!(claimant(&tasks, &bob, "G-174").is_none());
    }
}
