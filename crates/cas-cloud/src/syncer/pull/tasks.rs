use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::scope::{
    deserialize_pulled_entity, entity_matches_project, is_provenance_paragraph, project_ids_match,
    pull_scope_rejection, pull_wire_id, record_project_warning, record_pulled_accepted_proposal,
    render_task_proposal_provenance, take_rendered_provenance, task_wire_cloud_project,
};
use super::{TaskProofs, record_parked_pull_row, revision_reconciliation_required, unsaved_row_error};
use crate::syncer::{
    CloudSyncer, ConflictAction, ConflictResolution, KeptRevisions, SyncResult, TaskStatusTransition, UpsertResult,
};
use crate::{EntityType, PULL_ID_COLLISION, is_task_id_clash};
use crate::error::CasError;
use cas_project::task_audit as audit;
use crate::store::TaskStore;
use crate::types::{Task, TaskStatus};

fn task_wire_id(raw: &serde_json::Value) -> Option<&str> {
    raw.get("id").and_then(serde_json::Value::as_str)
}

fn task_wire_origin_project(raw: &serde_json::Value) -> Option<&str> {
    raw.get("origin_project")
        .and_then(serde_json::Value::as_str)
}

pub(super) fn task_wire_is_owner(raw: &serde_json::Value) -> bool {
    task_wire_origin_project(raw).is_some_and(|origin| {
        task_wire_cloud_project(raw)
            .is_some_and(|cloud_project| project_ids_match(origin, cloud_project))
    })
}

pub(super) fn task_wire_updated_at(raw: &serde_json::Value) -> Option<DateTime<Utc>> {
    raw.get("updated_at")
        .or_else(|| raw.get("updatedAt"))
        .and_then(serde_json::Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
}

/// Collapse duplicate task IDs in a team envelope before deserialization and
/// upsert. A row whose origin matches its cloud project key is the owner row;
/// owner status wins even when a foreign replica row has a newer timestamp.
/// Rows without an owner signal retain timestamp ordering, but are still
/// reduced to one row so wire order cannot make the result nondeterministic.
pub(super) fn select_owner_task_rows(
    raw_tasks: Vec<serde_json::Value>,
) -> (Vec<serde_json::Value>, Vec<(String, serde_json::Value)>) {
    let mut grouped = BTreeMap::<String, Vec<serde_json::Value>>::new();
    let mut unkeyed = Vec::new();
    for raw in raw_tasks {
        let Some(id) = task_wire_id(&raw) else {
            unkeyed.push(raw);
            continue;
        };
        grouped.entry(id.to_owned()).or_default().push(raw);
    }

    let mut selected = unkeyed;
    let mut discarded = Vec::new();
    for (id, mut rows) in grouped {
        if rows.len() == 1 {
            selected.push(rows.pop().expect("one-row task group is non-empty"));
            continue;
        }

        let winner_index = rows
            .iter()
            .enumerate()
            .max_by(|(left_index, left), (right_index, right)| {
                task_wire_is_owner(left)
                    .cmp(&task_wire_is_owner(right))
                    .then_with(|| task_wire_updated_at(left).cmp(&task_wire_updated_at(right)))
                    .then_with(|| left_index.cmp(right_index))
            })
            .map(|(index, _)| index)
            .expect("multi-row task group is non-empty");
        let winner = rows.swap_remove(winner_index);
        discarded.extend(rows.into_iter().map(|row| (id.clone(), row)));
        selected.push(winner);
    }
    (selected, discarded)
}

/// cas-fc52: detect a teammate's web-initiated close (cloud contract §4).
///
/// The cloud server records a web close as a soft tombstone merged into the
/// task's `data`: `closed_via == "web"` (plus `status="closed"`,
/// `close_reason`, `closed_at`) with a bumped `updated_at`. The marker arrives
/// at the top level of the pulled task JSON (the same level the strongly-typed
/// `Task` deserializes from). `closed_via == "web"` is the discriminator: the
/// client's OWN pushed closes never carry it, so this never reconciles a
/// self-close as web-initiated (no loop, no double-close).
pub(super) fn is_web_close_tombstone(raw: &serde_json::Value) -> bool {
    raw.get("closed_via").and_then(|v| v.as_str()) == Some("web")
}

/// cas-fc52: apply a teammate's web-initiated close as the authoritative local
/// close (cloud contract §4). Unlike the timestamp-gated [`upsert_task_with_strategy`], this
/// forces the closed status even when the local row looks newer — a web close
/// is an explicit instruction, not a data-merge race.
///
/// Side effects mirror a real close at the task-store level: status becomes
/// `Closed` (carried on the tombstone `Task`, along with `close_reason` /
/// `closed_at`), and the task's `assignee` is cleared so no stale ownership
/// lingers on the closed task. The separate agent-lease row (if any) is left to
/// the existing lease GC — a closed task is not claimable, so a lingering lease
/// is inert.
///
/// Idempotent: a task already locally `Closed` is a no-op.
pub(super) fn reconcile_web_close(
    store: &dyn TaskStore,
    task: Task,
    sync_id: &str,
    source: &str,
) -> Result<UpsertResult, CasError> {
    match store.get(&task.id) {
        Ok(local) => {
            if local.status == TaskStatus::Closed {
                // Already closed locally — nothing to do.
                return Ok(UpsertResult::Skipped("local_conflict"));
            }
            // Merge ONLY the close signal onto the local row. A full overwrite
            // with the remote tombstone would clobber locally-authored,
            // not-yet-pushed content (notes / description / acceptance_criteria):
            // the web close is authoritative about the CLOSE, not the body.
            let mut merged = local.clone();
            merged.status = TaskStatus::Closed;
            merged.close_reason = task.close_reason.clone();
            merged.closed_at = task.closed_at.or(merged.closed_at);
            merged.updated_at = task.updated_at;
            merged.assignee = None;
            append_sync_status_provenance(&mut merged, &local, sync_id, source);
            match store.update_if_current(&merged, &local) {
                // Someone saved the task since it was read. The web close
                // still wins, so apply it to the row as it is now.
                Err(cas_store::StoreError::Other(_))
                    if store.get(&task.id)?.updated_at != local.updated_at =>
                {
                    return reconcile_web_close(store, task, sync_id, source);
                }
                written => written?,
            };
            tracing::info!(
                task_id = %task.id,
                "cas-fc52: reconciled web-initiated close from cloud pull"
            );
            Ok(UpsertResult::Updated)
        }
        Err(cas_store::StoreError::TaskNotFound(_)) => {
            // Never had this task locally — record the closed tombstone as-is
            // (no local content to preserve).
            let mut tombstone = task;
            tombstone.assignee = None;
            store.add(&tombstone)?;
            Ok(UpsertResult::Created)
        }
        Err(e) => Err(e.into()),
    }
}

/// The local task `id`, or `None` when there is none. What this decides is
/// whether the next step replaces or hides that task, so a task that cannot be
/// read is an error and never an absent one (cas-0b93).
pub(super) fn local_task(store: &dyn TaskStore, id: &str) -> Result<Option<Task>, CasError> {
    match store.get(id) {
        Ok(task) => Ok(Some(task)),
        Err(cas_store::StoreError::TaskNotFound(_) | cas_store::StoreError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The pull that a task row belongs to.
pub(super) struct TaskPull<'a> {
    pub project_id: &'a str,
    /// How a team pull resolves conflicts. `None` in a personal pull.
    pub strategy: Option<ConflictResolution>,
    pub sync_id: &'a str,
    pub source: &'static str,
    /// Refused tasks and their status when this pull asked for a full
    /// inventory. Empty in an incremental pull.
    pub asked: &'a std::collections::HashMap<String, String>,
}

/// What a pull does with a task row that exists locally. Deciding it writes nothing, so a
/// preview and the pull that follows share the decision.
pub(super) enum TaskPlan {
    Keep { skipped: &'static str, journal: KeptTask },
    Replace { row: Box<Task>, winner: &'static str, strategy: &'static str },
    /// A parked local task takes only the peer's target correction.
    CorrectPark(Box<Task>),
}

/// What the conflict journal records about a kept local task.
pub(super) enum KeptTask {
    Nothing,
    Lifecycle,
    DeliveryRegression,
    NotOwner,
    UnsentEdit(KeptRevisions),
}

impl TaskPlan {
    fn keep(skipped: &'static str, journal: KeptTask) -> Self {
        Self::Keep { skipped, journal }
    }

    fn replace(row: Task, winner: &'static str, strategy: &'static str) -> Self {
        Self::Replace { row: Box::new(row), winner, strategy }
    }
}

/// Merge append-only task-note blocks without allowing a whole-row conflict
/// resolution to discard one machine's timeline.
pub fn merge_task_notes(local: &str, remote: &str) -> String {
    use cas_store::task_note_markers::{compact_gate_notes, compacted_fingerprints, remove_compacted_blocks};
    // cas-a8e2: the remote row's provenance is rendered fresh from Cloud's
    // attested record, so it replaces the local copy. A union would keep both
    // whenever a field's formatting differs (received_at did) and leave two
    // server-attested sections, which no reader can trust.
    let remote_has_provenance = remote.split("\n\n").any(is_provenance_paragraph);
    // GH #2309: blocks an intentional compaction archived on either machine
    // stay archived; a peer's older copy cannot restore them.
    let mut archived = compacted_fingerprints(local);
    archived.extend(compacted_fingerprints(remote));
    let local = remove_compacted_blocks(local, &archived);
    let remote = remove_compacted_blocks(remote, &archived);
    let local = compact_gate_notes(&local);
    let remote = compact_gate_notes(&remote);
    let mut blocks = Vec::<(Option<chrono::NaiveDateTime>, usize, String)>::new();
    // cas-3588: a timestamped note can be read with a different untimestamped
    // tail on each machine (note_blocks glues a following orphan paragraph to
    // it). One note entry is its timestamp, type and body, so a copy whose
    // paragraphs are a prefix of another copy's is the same entry; the longer
    // copy, which holds everything, is kept.
    fn paragraphs(block: &str) -> Vec<&str> {
        block.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).collect()
    }
    for (is_local, notes) in [(true, local.as_ref()), (false, remote.as_ref())] {
        for block in cas_store::task_note_markers::note_blocks(notes) {
            let block = block.trim();
            if block.is_empty()
                || (is_local && remote_has_provenance && is_provenance_paragraph(block))
                || blocks.iter().any(|(_, _, existing)| existing == block)
            {
                continue;
            }
            let timestamp = block
                .strip_prefix('[')
                .and_then(|value| value.split_once(']'))
                .and_then(|(value, _)| {
                    chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M").ok()
                });
            if timestamp.is_some() {
                let new = paragraphs(block);
                if blocks.iter().any(|(at, _, existing)| *at == timestamp && paragraphs(existing).starts_with(&new)) {
                    continue;
                }
                if let Some((_, _, existing)) = blocks
                    .iter_mut()
                    .find(|(at, _, existing)| *at == timestamp && new.starts_with(&paragraphs(existing)))
                {
                    *existing = block.to_string();
                    continue;
                }
            }
            let order = blocks.len();
            blocks.push((timestamp, order, block.to_string()));
        }
    }
    blocks.sort_by_key(|(timestamp, order, _)| (timestamp.is_none(), *timestamp, *order));
    let merged = blocks
        .into_iter()
        .map(|(_, _, note)| note)
        .collect::<Vec<_>>()
        .join("\n\n");
    compact_gate_notes(&merged).into_owned()
}

/// Parked and terminal deliveries are lifecycle outcomes, not whole-row LWW
/// projections. A newer body/replica clock alone cannot authorize rework.
fn rejects_delivery_regression(local: &Task, remote: &Task) -> bool {
    let regresses = (local.is_terminal() && !remote.is_terminal())
        || (local.status == crate::types::TaskStatus::AwaitingMerge
            && matches!(
                remote.status,
                crate::types::TaskStatus::Open | crate::types::TaskStatus::InProgress
            ));
    (regresses && !has_explicit_remote_reopen(local, remote))
        || closes_before_local_park(local, remote)
}

/// A terminal row for another anchor, closed before this machine's latest
/// park, is the previous cycle's outcome. A newer row clock cannot let it end
/// the park.
fn closes_before_local_park(local: &Task, remote: &Task) -> bool {
    let minute = |at: DateTime<Utc>| at.timestamp().div_euclid(60);
    let latest_park = local
        .notes
        .split("\n\n")
        .filter_map(lifecycle_audit_note)
        .filter(|(_, event)| event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
        .map(|(at, _)| at)
        .max();
    local.status == TaskStatus::AwaitingMerge
        && remote.is_terminal()
        && remote.deliverables.factory_branch_anchor != local.deliverables.factory_branch_anchor
        && remote
            .closed_at
            .zip(latest_park)
            .is_some_and(|(closed, parked)| minute(closed) < minute(parked))
}

fn target_correction_note(task: &Task) -> Option<(DateTime<Utc>, &str)> {
    let target = task.deliverables.work_target.as_ref()?;
    let ending = format!(
        " Work target is now {} @ {}. Ordinary delivery and close proofs still apply; no failed-review verdict was recorded.",
        target.repo_selector, target.target_branch,
    );
    cas_store::task_note_markers::note_blocks(&task.notes).into_iter().rev().find_map(|block| {
        let (at, event) = lifecycle_audit_note(block)?;
        let decision = event.strip_prefix(audit::PROOF_SCOPE_FIX)?;
        decision.ends_with(&ending).then_some((exact_correction_time(decision).unwrap_or(at), block.trim()))
    })
}

/// A note's own stamp has minute precision; new corrections also record their
/// exact instant. Older notes have no marker and keep the minute stamp.
fn exact_correction_time(decision: &str) -> Option<DateTime<Utc>> {
    let (_, reason) = decision.split_once("): ")?;
    let (stamp, _) = reason.strip_prefix(audit::PROOF_SCOPE_FIX_AT)?.split_once(']')?;
    Some(DateTime::parse_from_rfc3339(stamp).ok()?.with_timezone(&Utc))
}

pub fn parked_retarget_projection(local: &Task, peer: &Task) -> Option<Task> {
    let (parked, other) = match (local.status, peer.status) {
        (TaskStatus::AwaitingMerge, TaskStatus::Open | TaskStatus::AwaitingMerge) => (local, peer),
        (TaskStatus::Open, TaskStatus::AwaitingMerge) => (peer, local),
        _ => return None,
    };
    let parked_target = parked.deliverables.work_target.as_ref()?;
    let other_target = other.deliverables.work_target.as_ref()?;
    let anchor = parked.deliverables.factory_branch_anchor.as_deref()?;
    if !parked.same_parked_source(other)
        || parked_target.repo_selector != other_target.repo_selector
        || [parked, other].iter().any(|task| task.deliverables.declined_factory_anchors()
            .iter().any(|tip| tip.eq_ignore_ascii_case(anchor)))
        || !parked.notes.split("\n\n").filter_map(lifecycle_audit_note).any(|(_, event)|
            event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
        || (other.status == TaskStatus::AwaitingMerge && parked_target == other_target
            && parked.deliverables.work_target_pinned == other.deliverables.work_target_pinned)
    {
        return None;
    }
    if other.status == TaskStatus::Open {
        let (_, correction) = target_correction_note(other)?;
        if has_explicit_remote_reopen_except(parked, other, Some(correction)) {
            return None;
        }
    }
    let retargeted = [local, peer].into_iter().filter_map(|task| {
        let (at, note) = target_correction_note(task)?;
        Some(((at, task.updated_at, note), task))
    }).max_by_key(|(key, _)| *key)?.1;

    let mut projected = if peer.updated_at > local.updated_at { peer.clone() } else { local.clone() };
    projected.status = TaskStatus::AwaitingMerge;
    projected.pending_verification = retargeted.pending_verification && other.status != TaskStatus::Open;
    projected.pending_worktree_merge = if other.status == TaskStatus::Open {
        parked.pending_worktree_merge
    } else {
        retargeted.pending_worktree_merge
    };
    projected.deliverables = if other.status == TaskStatus::Open {
        parked.deliverables.clone()
    } else {
        retargeted.deliverables.clone()
    };
    projected.deliverables.work_target = retargeted.deliverables.work_target.clone();
    projected.deliverables.work_target_pinned = retargeted.deliverables.work_target_pinned;
    projected.deliverables.prior_work_targets = retargeted.deliverables.prior_work_targets.clone();
    projected.deliverables.record_prior_work_target(parked.deliverables.work_target.as_ref());
    projected.deliverables.record_prior_work_target(other.deliverables.work_target.as_ref());
    if other.status == TaskStatus::Open {
        projected.deliverables.clear_target_proof();
        for receipt in &other.deliverables.test_receipts {
            if !projected.deliverables.test_receipts.contains(receipt) {
                projected.deliverables.test_receipts.push(receipt.clone());
            }
        }
    }
    projected.notes = merge_task_notes(&local.notes, &peer.notes);
    Some(projected)
}

#[derive(Deserialize)]
pub struct TaskLifecycleConflict {
    pub local: Task,
    pub rejected_remote: Task,
    pub reason: String,
}

/// The peer park a lifecycle conflict can restore on an Open local row.
pub fn peer_park_projection(local: &Task, peer: &Task) -> Option<Task> {
    parked_retarget_projection(local, peer).or_else(|| receipted_park_projection(local, peer))
}

/// A receiver's later bookkeeping clock cannot hide a completed peer park
/// for the exact execution already recorded here. This imports no approval
/// or publication authority; merge admission still checks the pushed tip.
/// The receiver's own scope edit (its work target) is a field edit, not a
/// lifecycle event: the park wins the lifecycle and the edit is kept, whichever
/// clock is newer (cas-b3f4).
fn receipted_park_projection(local: &Task, remote: &Task) -> Option<Task> {
    if !matches!(local.status, TaskStatus::Open | TaskStatus::InProgress | TaskStatus::Blocked)
        || remote.status != TaskStatus::AwaitingMerge
        || local.deliverables.delivery_cycle != remote.deliverables.delivery_cycle
        || local.assignee != remote.assignee
        || local.deliverables.factory_branch_start != remote.deliverables.factory_branch_start
        || has_explicit_remote_reopen(remote, local)
    { return None; }
    let anchor = remote.deliverables.factory_branch_anchor.as_deref()?;
    let branch = remote.deliverables.parked_branch.as_deref()?;
    if anchor.len() != 40 || !anchor.bytes().all(|b| b.is_ascii_hexdigit())
        || local.deliverables.factory_branch_anchor.as_deref().is_some_and(|tip| tip != anchor)
        || local.deliverables.declined_factory_anchors().iter().any(|tip| tip.eq_ignore_ascii_case(anchor))
        || !remote.notes.split("\n\n").filter_map(lifecycle_audit_note).any(|(_, event)|
            event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
    { return None; }
    // A recorded start names the exact execution this park must belong to.
    // A task with no declared target never records one, so there is nothing
    // further to compare for it. A park may name the start's target or the
    // receiver's current one: after a proof-scope retarget the start still
    // names the target the worker began on.
    if let Some(start) = local.deliverables.factory_branch_start.as_ref()
        && (local.assignee.as_deref() != Some(start.assignee.as_str())
            || branch != start.branch
            || remote.deliverables.work_target.as_ref().is_none_or(|target| {
                *target != start.work_target
                    && local.deliverables.work_target.as_ref() != Some(target)
            }))
    { return None; }
    // Open is still a review decision. A builder which acknowledged this
    // owner's exact request_changes and then parked that cycle can supersede
    // it. The owner's own proof-scope correction opens the row without a
    // verdict, so a park it never saw supersedes it; an unrelated Open row or
    // a later decision stays held.
    if local.status == TaskStatus::Open {
        let decision = local.notes.rsplit("\n\n").find(|block|
            lifecycle_audit_note(block).is_some_and(|(_, event)|
                event.starts_with(cas_store::REQUEST_CHANGES_AUDIT_PREFIX)
                    || event.starts_with(audit::PROOF_SCOPE_FIX)))?;
        let scope_fix = lifecycle_audit_note(decision)
            .is_some_and(|(_, event)| event.starts_with(audit::PROOF_SCOPE_FIX));
        if !scope_fix {
            let mut after = remote.notes.split("\n\n").skip_while(|block| block.trim() != decision.trim());
            after.next()?;
            if !after.filter_map(lifecycle_audit_note).any(|(_, event)|
                event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE))
            { return None; }
        }
    }
    // The newer row carries the other fields; the park supplies the lifecycle
    // and the receiver keeps its own target edit.
    let remote_newer = remote.updated_at > local.updated_at;
    let mut projected = if remote_newer { remote.clone() } else { local.clone() };
    projected.status = remote.status;
    projected.pending_verification = remote.pending_verification;
    projected.pending_worktree_merge = remote.pending_worktree_merge;
    projected.deliverables = remote.deliverables.clone();
    let edited = &local.deliverables;
    if !remote_newer
        || edited.work_target.is_some()
        || edited.work_target_cleared
        || !edited.prior_work_targets.is_empty()
    {
        projected.deliverables.work_target = edited.work_target.clone();
        projected.deliverables.work_target_pinned = edited.work_target_pinned;
        projected.deliverables.work_target_cleared = edited.work_target_cleared;
        projected.deliverables.prior_work_targets = edited.prior_work_targets.clone();
    }
    projected.notes = merge_task_notes(&local.notes, &remote.notes);
    Some(projected)
}

fn peer_close_ends_local_park(local: &Task, remote: &Task) -> bool {
    local.status == TaskStatus::AwaitingMerge
        && remote.status == TaskStatus::Closed
        && remote.closed_at.is_some()
        && matches!(remote.terminal_outcome, None | Some(cas_types::TaskTerminalOutcome::Delivered))
        && local.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor| {
            remote.deliverables.declined_factory_anchors().iter()
                .any(|declined| declined.eq_ignore_ascii_case(anchor))
        })
}

/// A later receiver note is not a new delivery. Import only the completion
/// of its exact approved, merged cycle; body LWW and explicit rework remain
/// independent. The caller still applies this through the store's atomic
/// mutation/live-delivery guard, never a forced status write.
fn receipted_terminal_projection(local: &Task, remote: &Task) -> Option<Task> {
    if !matches!(local.status, TaskStatus::Blocked | TaskStatus::AwaitingMerge)
        || remote.status != TaskStatus::Closed || remote.updated_at > local.updated_at
        || remote.closed_at.is_none() || remote.close_reason.as_deref()?.trim().is_empty()
        || remote.pending_verification || remote.pending_worktree_merge
        || has_explicit_remote_reopen(remote, local)
        || local.deliverables.delivery_cycle != remote.deliverables.delivery_cycle
        || local.deliverables.work_target.is_none()
        || local.deliverables.work_target != remote.deliverables.work_target
    { return None; }
    let anchor = local.deliverables.factory_branch_anchor.as_deref()?;
    let merged = remote.deliverables.green_merge_commit.as_deref()?;
    let full_sha = |sha: &str| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    let approval = remote.deliverables.premerge_approval.as_ref()?;
    if !full_sha(anchor) || !full_sha(merged)
        || remote.deliverables.factory_branch_anchor.as_deref() != Some(anchor)
        || local.deliverables.declined_factory_anchors().iter().any(|sha| sha.eq_ignore_ascii_case(anchor))
        || approval.approved_anchor != anchor
        || approval.delivery_cycle != remote.deliverables.delivery_cycle
        || approval.verdict_id.trim().is_empty() || approval.dispatch_id.trim().is_empty()
    { return None; }
    let mut projected = local.clone();
    projected.status = remote.status;
    projected.closed_at = remote.closed_at;
    projected.close_reason = remote.close_reason.clone();
    projected.terminal_outcome = remote.terminal_outcome.clone();
    projected.pending_verification = remote.pending_verification;
    projected.pending_worktree_merge = remote.pending_worktree_merge;
    projected.deliverables = remote.deliverables.clone();
    projected.notes = merge_task_notes(&local.notes, &remote.notes);
    Some(projected)
}

pub fn lifecycle_audit_note(note: &str) -> Option<(chrono::DateTime<chrono::Utc>, &str)> {
    let (timestamp, event) = note.trim().strip_prefix('[')?.split_once(']')?;
    let timestamp = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M").ok()?;
    Some((timestamp.and_utc(), event.trim_start()))
}

/// The replicated timeline is the existing authorization contract: reopen
/// names an actor/reason, request_changes a supervisor/reason, reset its
/// explicit transition/recovery reason, and a re-park follows the close it
/// replaces. Previously observed actions cannot undo a later park, even if a
/// replica uploads them under a newer row clock.
fn has_explicit_remote_reopen(local: &Task, remote: &Task) -> bool {
    has_explicit_remote_reopen_except(local, remote, None)
}

fn has_explicit_remote_reopen_except(local: &Task, remote: &Task, correction: Option<&str>) -> bool {
    let local_boundary = local
        .notes
        .split("\n\n")
        .filter_map(|block| {
            let (at, event) = lifecycle_audit_note(block)?;
            let is_boundary = if local.is_terminal() {
                event.starts_with(audit::CLOSED) || event.starts_with(audit::CANCELLED)
            } else {
                event.starts_with(audit::PARKED) && event.contains(audit::PARKED_STATE)
            };
            is_boundary.then_some((at, block.trim()))
        })
        .max_by_key(|(at, _)| *at);
    // A prior cycle can leave closed_at on a reset row. Only a terminal
    // state uses it; a current park is anchored to its own lifecycle note.
    // CAS_SYNC_STATUS is apply provenance and never establishes a new park.
    let boundary = (local.is_terminal().then_some(local.closed_at).flatten())
        .or(local_boundary.map(|(at, _)| at))
        .unwrap_or(local.updated_at);
    cas_store::task_note_markers::note_blocks(&remote.notes).into_iter().any(|block| {
        if correction == Some(block.trim()) {
            return false;
        }
        let Some((at, event)) = lifecycle_audit_note(block) else {
            return false;
        };
        let known = local
            .notes
            .split("\n\n")
            .any(|known| known.trim() == block.trim());
        let reopen = [audit::REOPENED, audit::REVIEW_SCOPE_RESET, audit::UNBLOCKED]
            .into_iter()
            .find_map(|prefix| event.strip_prefix(prefix))
            .and_then(|audit| audit.trim().strip_prefix("actor="))
            .and_then(|audit| audit.split_once(" reason="))
            .is_some_and(|(actor, reason)| !actor.trim().is_empty() && !reason.trim().is_empty());
        let request_changes = event
            .strip_prefix(cas_store::REQUEST_CHANGES_AUDIT_PREFIX)
            .is_some_and(|reason| !reason.trim().is_empty());
        let reset = event
            .strip_prefix(audit::RESET)
            .and_then(|audit| audit.split_once("→Open (prior assignee: "))
            .and_then(|(_, audit)| audit.split_once(") — "))
            .is_some_and(|(_, reason)| !reason.trim().is_empty());
        let scope_fix = event
            .strip_prefix(audit::PROOF_SCOPE_FIX)
            .is_some_and(|decision| !decision.trim().is_empty());
        let merge_recovery = remote.status == crate::types::TaskStatus::InProgress
            && event
                .strip_prefix(audit::MERGE_RECOVERY)
                .is_some_and(|decision| !decision.trim().is_empty());
        // A machine that never applied this close cannot name a reopen. Its
        // park after the close still starts a new cycle, even when an earlier
        // refused pull already copied that park into local notes.
        let repark = local.is_terminal()
            && remote.status == crate::types::TaskStatus::AwaitingMerge
            && event.starts_with(audit::PARKED)
            && event.contains(audit::PARKED_STATE);
        if known && !repark {
            return false;
        }
        if !(reopen || request_changes || reset || scope_fix || merge_recovery || repark) {
            return false;
        }
        // Notes have minute precision. At an equal minute require causal
        // ordering in the remote timeline, rather than an arbitrary grace.
        match at
            .timestamp()
            .div_euclid(60)
            .cmp(&boundary.timestamp().div_euclid(60))
        {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => !known && local_boundary.is_some_and(|(_, prior)| {
                remote
                    .notes
                    .find(prior)
                    .zip(remote.notes.find(block.trim()))
                    .is_some_and(|(prior, action)| prior < action)
            }),
        }
    })
}

/// Whether both rows are tasks of this project.
fn both_owned(local: &Task, remote: &Task, project_id: &str) -> bool {
    [local, remote].into_iter().all(|task| {
        task.origin_project.as_deref().is_some_and(|origin| project_ids_match(origin, project_id))
    })
}

/// Whether `remote` is another task of this project under `local`'s id.
pub(super) fn is_other_task(local: &Task, remote: &Task, project_id: &str) -> bool {
    both_owned(local, remote, project_id)
        && is_task_id_clash((&local.title, local.created_at), (&remote.title, remote.created_at))
}

/// Whether a pull that kept `local` may also settle its Cloud revision.
///
/// GH #2318: a delivery regression is a settled local-wins decision,
/// like a lifecycle timestamp. Without it a parked or closed local row
/// never adopts the cloud revision that rejected its push.
pub(super) fn can_settle_task(
    local: &Task,
    remote: &Task,
    incoming_is_owner: bool,
    skipped: &str,
) -> bool {
    incoming_is_owner
        && local.origin_project.as_deref().zip(remote.origin_project.as_deref())
            .is_some_and(|(local, remote)| project_ids_match(local, remote))
        && matches!(skipped, "local_conflict" | "lifecycle_timestamp" | "delivery_lifecycle_event")
}

/// The row that settling a kept `local` task saves, if it changes, and whether
/// that is Cloud's outcome. `refused`: Cloud refused this task's upload.
pub(super) fn settled_task(local: &Task, remote: &Task, refused: bool) -> Option<(Task, bool)> {
    let replay_park = refused && local.status == TaskStatus::AwaitingMerge;
    let adopts_remote = replay_park
        && !matches!(remote.status, TaskStatus::Open | TaskStatus::InProgress);
    // The one exception to the conflict rule: when Cloud refused a park,
    // Cloud's text wins and the replaced local copy goes to `cas cloud
    // conflicts`. A park moves the task's clock like a text edit, so the
    // two cannot be told apart, and a lead's edit must survive the park.
    let mut merged = if replay_park { remote.clone() } else { local.clone() };
    if replay_park && !adopts_remote {
        merged.status = local.status;
        merged.branch = local.branch.clone();
        merged.pending_verification = local.pending_verification;
        merged.pending_worktree_merge = local.pending_worktree_merge;
        merged.deliverables.factory_branch_anchor = local.deliverables.factory_branch_anchor.clone();
        merged.deliverables.parked_branch = local.deliverables.parked_branch.clone();
        merged.deliverables.parked_close_reason = local.deliverables.parked_close_reason.clone();
        merged.deliverables.delivery_cycle = local.deliverables.delivery_cycle;
    }
    merged.notes = merge_task_notes(&local.notes, &remote.notes);
    (replay_park || merged.notes != local.notes).then_some((merged, adopts_remote))
}

fn append_imported_park_provenance(task: &mut Task, sync_id: &str, source: &str) {
    if task.status != cas_types::TaskStatus::AwaitingMerge { return }
    let note = format!("[{}] [CAS_SYNC_STATUS] sync_id={sync_id} source={source} prior_status=not_present applied_status=awaiting_merge observer_machine={} observed_at={}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"), cas_types::Agent::get_or_generate_machine_id(), chrono::Utc::now().to_rfc3339());
    if !task.notes.is_empty() { task.notes.push_str("\n\n"); }
    task.notes.push_str(&note);
}

fn append_sync_status_provenance(merged: &mut Task, local: &Task, sync_id: &str, source: &str) {
    let machine = cas_types::Agent::get_or_generate_machine_id();
    // A same-state refresh can be this machine's first observation of a park.
    // Old snapshots have no observation clock and must stay unmeasurable.
    let first_park_observation = merged.status == cas_types::TaskStatus::AwaitingMerge
        && !local.notes.lines().any(|line| line.contains("[CAS_SYNC_STATUS]")
            && line.contains("applied_status=awaiting_merge")
            && line.split_whitespace().any(|word| word == format!("observer_machine={machine}")));
    if local.status == merged.status && !first_park_observation { return; }

    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    let prior_close_reason = local
        .close_reason
        .as_deref()
        .unwrap_or("<none>")
        .replace(['\n', '\r'], " ");
    let note = format!(
        "[{timestamp}] [CAS_SYNC_STATUS] sync_id={sync_id} source={source} prior_status={} prior_close_reason={prior_close_reason} applied_status={} observer_machine={} observed_at={}",
        local.status, merged.status, cas_types::Agent::get_or_generate_machine_id(), chrono::Utc::now().to_rfc3339(),
    );
    if merged.notes.is_empty() {
        merged.notes = note;
    } else {
        merged.notes.push_str("\n\n");
        merged.notes.push_str(&note);
    }
}

impl CloudSyncer {
    /// A newer task body must preserve the owner's review verdict and published
    /// proof. Restore only when the incoming row owns this local task.
    /// Apply one pulled task. A failure names the row, and the pull goes on.
    pub(super) fn apply_pulled_task(
        &self,
        raw: serde_json::Value,
        store: &dyn TaskStore,
        pull: &TaskPull,
        result: &mut SyncResult,
    ) {
        let id = pull_wire_id(&raw).into_owned();
        if let Err(error) = self.apply_task_row(raw, store, pull, result) {
            result.errors.push(unsaved_row_error("Task", &id, &error));
        }
    }

    fn apply_task_row(
        &self,
        mut raw: serde_json::Value,
        store: &dyn TaskStore,
        pull: &TaskPull,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        let project_id = pull.project_id;
        if !entity_matches_project(&raw, project_id, "task") {
            let (strategy, reason) = pull_scope_rejection(&raw, project_id);
            return self.park_pulled_task_row(store, &raw, strategy, &reason, project_id);
        }
        // cas-fc52: a teammate's web-initiated close arrives in a personal pull
        // as a soft tombstone (closed_via == "web"). The CLI owns the real
        // local close, so it is applied authoritatively rather than via the
        // timestamp-gated upsert.
        let web_close = pull.strategy.is_none() && is_web_close_tombstone(&raw);
        let wire_is_owner = pull.strategy.is_some() && task_wire_is_owner(&raw);
        let revision = crate::wire_revision(&raw);
        if let Some(id) = raw.get("id").and_then(serde_json::Value::as_str) {
            self.note_incoming_revision(EntityType::Task, id, &raw);
        }
        if let Some(cas_root) = self.push_cas_root.as_deref() {
            record_pulled_accepted_proposal(cas_root, &raw, project_id);
        }
        let rendered = render_task_proposal_provenance(&mut raw);
        let mut remote: Task = match deserialize_pulled_entity(raw.clone(), "task") {
            Ok(task) => task,
            Err(e) => {
                self.park_pulled_task_row(store, &raw, "pull_deserialize", &e, project_id)?;
                result.errors.push(e);
                return Ok(());
            }
        };
        let provenance = take_rendered_provenance(&mut remote.notes, rendered);
        let proofs = self.pull_hooks.take_task_proofs(&mut remote);
        // cas-7a63: a row without its own origin cannot be attributed. Its
        // project scope field echoes the request, so stamping it (as this code
        // once did) gave a foreign legacy row the puller's identity and let it
        // replace a local task by id alone.
        let Some(origin) = remote.origin_project.as_deref() else {
            return self.park_unattributed_task_row(store, &raw, &remote.id, project_id);
        };
        let incoming_is_owner = wire_is_owner || project_ids_match(origin, project_id);
        if self.park_task_id_clash(store, &raw, &remote, project_id)? {
            return Ok(());
        }
        let previous_status = local_task(store, &remote.id)?.map(|task| task.status);
        let mut outcome =
            self.save_with_provenance(store, &remote.id, provenance.as_deref(), |store| {
                if web_close {
                    reconcile_web_close(store, remote.clone(), pull.sync_id, pull.source)
                } else {
                    self.upsert_task_with_owner_preference(
                        store, remote.clone(), incoming_is_owner, pull.strategy, pull.sync_id,
                        pull.source,
                    )
                }
            })?;
        let root = self.push_cas_root.as_deref();
        if let Err(error) =
            self.restore_task_proofs(root, store, &remote, incoming_is_owner, &proofs)
        {
            // A rejected proof stays rejected without discarding other task
            // rows in this authenticated incremental batch.
            result.errors.push(format!(
                "task {} proof restore: {error}\n      The task was saved without this proof. \
                 `cas cloud pull --full` asks for it again, but can replace local edits that \
                 Cloud does not have. Copy those edits first.",
                remote.id
            ));
        } else {
            match self.settle_task_revision(
                store, &remote, revision, &Ok(outcome), incoming_is_owner, pull, result,
            ) {
                Ok(Some(applied)) => outcome = applied,
                Ok(None) => {}
                Err(error) => result.errors.push(unsaved_row_error("Task", &remote.id, &error)),
            }
        }
        if matches!(outcome, UpsertResult::Skipped(_)) {
            result.record_local_conflict();
            return Ok(());
        }
        result.pulled_tasks += 1;
        let to = store.get(&remote.id).map_or(remote.status, |task| task.status);
        if let Some(from) = previous_status.filter(|from| *from != to) {
            result.task_status_transitions.push(TaskStatusTransition {
                task_id: remote.id,
                project_id: project_id.to_string(),
                source: pull.source.to_string(),
                from,
                to,
            });
        }
        Ok(())
    }

    /// Save a pulled task together with its server-attested `provenance` note.
    /// Added after the save, a failure lost the note: a repeated pull skips a
    /// task it has saved (cas-0b93). A save that does not go through the handle,
    /// as a peer's target correction, gets the note after it; for the others
    /// that is a no-op.
    fn save_with_provenance(
        &self,
        store: &dyn TaskStore,
        id: &str,
        provenance: Option<&str>,
        save: impl FnOnce(&dyn TaskStore) -> Result<UpsertResult, CasError>,
    ) -> Result<UpsertResult, CasError> {
        let Some(note) = provenance else { return save(store) };
        let step = cas_store::SqliteTaskStore::synced_note_step(note.to_owned());
        let saving = store.with_commit_step(&self.queue.db_path(), step);
        let outcome = save(saving.as_deref().unwrap_or(store))?;
        if matches!(outcome, UpsertResult::Created | UpsertResult::Updated) {
            store.append_synced_note(id, note)?;
        }
        Ok(outcome)
    }

    pub(super) fn restore_task_proofs(
        &self,
        root: Option<&std::path::Path>,
        store: &dyn TaskStore,
        remote: &Task,
        incoming_is_owner: bool,
        proofs: &TaskProofs,
    ) -> Result<(), CasError> {
        if !incoming_is_owner {
            return Ok(());
        }
        let local = store.get(&remote.id)?;
        let same_owner = match (&local.origin_project, &remote.origin_project) {
            (Some(local), Some(remote)) => project_ids_match(local, remote),
            (local, remote) => local == remote,
        };
        if !same_owner {
            return Ok(());
        }
        for proof in &proofs.published {
            store.append_synced_note(&remote.id, proof)?;
        }
        self.pull_hooks
            .restore_task_qa(root, store, &local, remote, &proofs.qa_receipts)
    }

    /// Apply Cloud's copy of a task when Cloud has it parked. Returns Cloud's
    /// status, or `None` when Cloud has no such task.
    pub fn pull_task_park(
        &self,
        store: &dyn TaskStore,
        task_id: &str,
    ) -> Result<Option<TaskStatus>, CasError> {
        self.pull_one_task(store, task_id, "refresh parked task", "merge_task_pull", |status| {
            status == TaskStatus::AwaitingMerge
        })
    }

    /// Save Cloud's copy of a task this store does not have, whatever its
    /// status. Returns whether Cloud has it.
    pub fn pull_missing_task(
        &self,
        store: &dyn TaskStore,
        task_id: &str,
    ) -> Result<bool, CasError> {
        self.pull_one_task(store, task_id, "fetch missing task", "missing_task_pull", |_| true)
            .map(|status| status.is_some())
    }

    fn pull_one_task(
        &self,
        store: &dyn TaskStore,
        task_id: &str,
        operation: &str,
        source: &str,
        applies: impl Fn(TaskStatus) -> bool,
    ) -> Result<Option<TaskStatus>, CasError> {
        let root = self.queue.cas_dir();
        crate::store::detect::guard_implicit_worktree_write(root, operation)?;
        let project = self.personal_push_project_id()?;
        let team = self.cloud_config.active_team_id();
        self.cloud_config.validate_team_only().map_err(CasError::Other)?;
        let token = self.cloud_config.token.as_deref().filter(|token| !token.is_empty())
            .ok_or_else(|| CasError::Other("Cloud login is unavailable".into()))?;
        let mut url = url::Url::parse(&self.cloud_config.endpoint)
            .map_err(|_| CasError::Other("invalid Cloud endpoint".into()))?;
        {
            let mut path = url.path_segments_mut()
                .map_err(|_| CasError::Other("invalid Cloud endpoint".into()))?;
            path.clear().push("api");
            if let Some(team) = team.as_deref() {
                path.push("teams").push(team);
            }
            path.push("sync").push("task").push(task_id);
        }
        url.query_pairs_mut().append_pair("project_id", &project);
        let agent = ureq::AgentBuilder::new().redirects(0).build();
        let mut row: serde_json::Value = match agent.get(url.as_str())
            .set("Authorization", &format!("Bearer {token}"))
            .timeout(self.config.timeout)
            .call()
        {
            Ok(response) => response.into_json()
                .map_err(|_| CasError::Other("invalid Cloud task response".into()))?,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(ureq::Error::Status(status, _)) => {
                return Err(CasError::Other(format!("Cloud task endpoint returned HTTP {status}")));
            }
            Err(_) => return Err(CasError::Other("Cloud task request failed".into())),
        };
        if task_wire_id(&row) != Some(task_id)
            || !task_wire_origin_project(&row).is_some_and(|origin| project_ids_match(origin, &project))
            || !entity_matches_project(&row, &project, "task")
        {
            return Err(CasError::Other("Cloud returned a different task or project".into()));
        }
        let rendered = render_task_proposal_provenance(&mut row);
        let raw = row.clone();
        let mut task: Task = deserialize_pulled_entity(row, "task").map_err(CasError::Other)?;
        if self.park_task_id_clash(store, &raw, &task, &project)? {
            return Err(CasError::Other(format!("Cloud holds a different task under {task_id}")));
        }
        if !applies(task.status) {
            return Ok(Some(task.status));
        }
        let provenance = take_rendered_provenance(&mut task.notes, rendered);
        let proofs = self.pull_hooks.take_task_proofs(&mut task);
        let strategy = team.map(|_| self.config.team_conflict_resolution);
        let sync_id = uuid::Uuid::new_v4().to_string();
        self.begin_pull(self.cloud_config.active_team_id().as_deref());
        self.save_with_provenance(store, task_id, provenance.as_deref(), |store| {
            self.upsert_task_with_owner_preference(
                store, task.clone(), true, strategy, &sync_id, source,
            )
        })?;
        self.restore_task_proofs(Some(root), store, &task, true, &proofs)?;
        Ok(Some(task.status))
    }

    /// Park a pulled task row that will not be applied (cas-7a63, GH #1000).
    ///
    /// The quarantine ledger is keyed by bare task id, and short ids collide
    /// across projects. When the id already names a live local task that
    /// belongs to this project, quarantining it would hide that local task
    /// from the board and drop its queued pushes. So that row goes only to the
    /// conflict journal and the local task is left untouched: as
    /// [`PULL_ID_COLLISION`] when it is a different task that shares the id,
    /// which `cas doctor` reports, or under the original strategy when it is a
    /// copy of the same task. A row of another project, or of none, is
    /// different when its title is; a row of this project must also have been
    /// created at another time ([`is_task_id_clash`]). Every
    /// other rejected row keeps the park-and-quarantine behaviour.
    pub(super) fn park_pulled_task_row(
        &self,
        task_store: &dyn TaskStore,
        raw: &serde_json::Value,
        strategy: &str,
        reason: &str,
        current_project_id: &str,
    ) -> Result<(), CasError> {
        let id = &*pull_wire_id(raw);
        let local = local_task(task_store, id)?.filter(|local| {
            local
                .origin_project
                .as_deref()
                .is_none_or(|origin| project_ids_match(origin, current_project_id))
        });
        let Some(local) = local else {
            return record_parked_pull_row(
                &self.queue,
                EntityType::Task.as_str(),
                raw,
                strategy,
                reason,
            );
        };
        let title = raw.get("title").and_then(serde_json::Value::as_str);
        // A row of this project may be the same task retitled, so it needs the
        // whole clash rule. An unreadable creation time proves nothing.
        let this_project = task_wire_origin_project(raw)
            .is_some_and(|origin| project_ids_match(origin, current_project_id));
        let same_task = if this_project {
            !raw.get("created_at")
                .and_then(serde_json::Value::as_str)
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| {
                    is_task_id_clash((&local.title, local.created_at), (title.unwrap_or_default(), at.to_utc()))
                })
        } else {
            title == Some(local.title.as_str())
        };
        let journal_strategy = if same_task {
            strategy
        } else {
            PULL_ID_COLLISION
        };
        if !same_task {
            record_project_warning(
                "task",
                task_wire_origin_project(raw).unwrap_or("<unattributed>"),
                &format!(
                    "parking task '{id}' — a different pulled task shares the id of local task \
                     '{}' ({reason}); the local task is unchanged",
                    local.title
                ),
            );
        }
        let discarded = serde_json::json!({
            "row": raw,
            "reason": reason,
            "parked_as": strategy,
            "local_title": local.title,
            "local_origin_project": local.origin_project,
        })
        .to_string();
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            id,
            &discarded,
            "local",
            journal_strategy,
            None,
            crate::wire_revision(raw),
        )
    }

    /// Park a pulled row that is a different task of this project under a
    /// local task's id (cas-b885). Two machines can each have issued the id
    /// before syncing. Applying the row would replace the local task, or mix
    /// its notes and Cloud revision with the other task's.
    pub(super) fn park_task_id_clash(
        &self,
        task_store: &dyn TaskStore,
        raw: &serde_json::Value,
        remote: &Task,
        current_project_id: &str,
    ) -> Result<bool, CasError> {
        let Some(local) = local_task(task_store, &remote.id)?
            .filter(|local| both_owned(local, remote, current_project_id))
        else {
            return Ok(false);
        };
        if is_task_id_clash((&local.title, local.created_at), (&remote.title, remote.created_at)) {
            let reason = format!(
                "created {}, the local task {}", remote.created_at.to_rfc3339(), local.created_at.to_rfc3339(),
            );
            self.park_pulled_task_row(task_store, raw, PULL_ID_COLLISION, &reason, current_project_id)?;
            return Ok(true);
        }
        // Retitled to match since it was parked: record that the pair agrees.
        if local.created_at != remote.created_at
            && !self.queue.pull_id_collisions(Some(&remote.id))?.is_empty()
        {
            let row = serde_json::json!({ "row": raw, "reason": "titles now match" }).to_string();
            self.queue.record_conflict(
                EntityType::Task.as_str(), &remote.id, &row, "local", PULL_ID_COLLISION, None,
                crate::wire_revision(raw),
            )?;
        }
        Ok(false)
    }

    /// Park a pulled task row that carries no `origin_project` (cas-7a63).
    ///
    /// The cloud stamps `project_id` with the scope the client asked for, so
    /// on a row without its own origin that field only repeats the request.
    /// Adopting it gave foreign legacy rows the puller's identity and made
    /// them look like the local task with the same id. The store would stamp
    /// a missing origin with this project too, so no such row can be admitted
    /// without being mis-attributed: it is parked instead.
    pub(super) fn park_unattributed_task_row(
        &self,
        task_store: &dyn TaskStore,
        raw: &serde_json::Value,
        task_id: &str,
        current_project_id: &str,
    ) -> Result<(), CasError> {
        let reason = format!(
            "no origin_project for {task_id}; the project scope on a pulled row echoes the \
             request and cannot prove which project owns it"
        );
        record_project_warning(
            "task",
            "<missing>",
            &format!("parking task '{task_id}' — {reason}"),
        );
        self.park_pulled_task_row(
            task_store,
            raw,
            "pull_missing_origin",
            &reason,
            current_project_id,
        )
    }

    pub(super) fn record_owner_conflict_value(
        &self,
        task_id: &str,
        discarded_row: &serde_json::Value,
    ) -> Result<(), CasError> {
        let discarded_row_json = serde_json::to_string(&serde_json::json!({
            "rejected_remote": discarded_row,
            "reason": "owner_wins",
        }))
        .map_err(|error| {
            CasError::Other(format!("Could not serialize owner sync conflict: {error}"))
        })?;
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            task_id,
            &discarded_row_json,
            "owner",
            "owner_wins",
            None,
            None,
        )?;
        Ok(())
    }

    #[cfg(test)]
    fn upsert_owner_task(
        &self,
        store: &dyn TaskStore,
        task: Task,
        sync_id: &str,
        source: &str,
    ) -> Result<UpsertResult, CasError> {
        self.save_planned(store, task, sync_id, source, |local, task| {
            Ok(self.plan_owner_task(local, task, sync_id, source))
        })
    }

    fn plan_owner_task(
        &self,
        local: &Task,
        task: &Task,
        sync_id: &str,
        source: &str,
    ) -> TaskPlan {
        if rejects_delivery_regression(local, task) {
            return TaskPlan::keep("delivery_lifecycle_event", KeptTask::DeliveryRegression);
        }
        if !local.lifecycle_matches(task) && task.updated_at <= local.updated_at {
            return TaskPlan::keep("lifecycle_timestamp", KeptTask::Lifecycle);
        }
        let mut merged = task.clone();
        if local.notes != task.notes {
            merged.notes = merge_task_notes(&local.notes, &merged.notes);
        }
        append_sync_status_provenance(&mut merged, local, sync_id, source);
        TaskPlan::replace(merged, "owner", "owner_wins")
    }

    /// Create a pulled `task`, or carry out what `plan` decides for it against
    /// the local one.
    fn save_planned(
        &self,
        store: &dyn TaskStore,
        mut task: Task,
        sync_id: &str,
        source: &str,
        plan: impl FnOnce(&Task, &Task) -> Result<TaskPlan, CasError>,
    ) -> Result<UpsertResult, CasError> {
        let Some(local) = local_task(store, &task.id)? else {
            append_imported_park_provenance(&mut task, sync_id, source);
            store.add(&task)?;
            return Ok(UpsertResult::Created);
        };
        let (skipped, journal) = match plan(&local, &task)? {
            TaskPlan::Keep { skipped, journal } => (skipped, journal),
            TaskPlan::Replace { row, winner, strategy } => {
                return self.apply_task_from_sync(store, &row, &local, winner, strategy);
            }
            TaskPlan::CorrectPark(projected) => {
                return self.apply_correction_to_local_park(store, &local, &task, *projected);
            }
        };
        match journal {
            KeptTask::Nothing => {}
            KeptTask::Lifecycle => self.record_task_lifecycle_conflict(&local, &task, skipped)?,
            KeptTask::DeliveryRegression => self.record_delivery_regression_conflict(&local, &task)?,
            KeptTask::NotOwner => {
                let discarded = serde_json::to_value(&task).map_err(|error| {
                    CasError::Other(format!("Could not serialize owner sync conflict: {error}"))
                })?;
                self.record_owner_conflict_value(&task.id, &discarded)?;
            }
            KeptTask::UnsentEdit(revisions) => {
                self.journal_unsent_edit(EntityType::Task, &task.id, &task, revisions)?;
            }
        }
        Ok(UpsertResult::Skipped(skipped))
    }

    /// Apply owner identity before the ordinary timestamp/strategy resolver.
    /// A local row carrying a different owner is a replica and cannot replace
    /// the owner row. Conversely, an owner row replaces a foreign replica even
    /// when its timestamp is older, provided the lifecycle is unchanged.
    /// Lifecycle writes still require freshness and explicit terminal reopen.
    // gate-audit[incoming_is_owner]: selector Resolves replica conflicts using the origin role established by Cloud routing; lifecycle guards still apply.
    pub(super) fn upsert_task_with_owner_preference(
        &self,
        store: &dyn TaskStore,
        task: Task,
        incoming_is_owner: bool,
        strategy: Option<ConflictResolution>,
        sync_id: &str,
        source: &str,
    ) -> Result<UpsertResult, CasError> {
        self.save_planned(store, task, sync_id, source, |local, task| {
            self.plan_task(local, task, incoming_is_owner, strategy, sync_id, source)
        })
    }

    /// Decide what [`Self::upsert_task_with_owner_preference`] does.
    pub(super) fn plan_task(
        &self,
        local: &Task,
        task: &Task,
        incoming_is_owner: bool,
        strategy: Option<ConflictResolution>,
        sync_id: &str,
        source: &str,
    ) -> Result<TaskPlan, CasError> {
        let origins_differ = match (
            local.origin_project.as_deref(),
            task.origin_project.as_deref(),
        ) {
            (Some(local), Some(incoming)) => !project_ids_match(local, incoming),
            (None, None) => false,
            _ => true,
        };
        if incoming_is_owner && !origins_differ
            && let Some(mut projected) = parked_retarget_projection(local, task)
        {
            if let Some(row) = self.queue.kept_parked_retarget(&local.id)? {
                let kept: TaskLifecycleConflict = serde_json::from_str(&row)?;
                if local.lifecycle_matches(&kept.local)
                    && task.lifecycle_matches(&kept.rejected_remote)
                {
                    return Ok(TaskPlan::keep("parked_retarget_kept_local", KeptTask::Nothing));
                }
            }
            if strategy == Some(ConflictResolution::LocalWins) {
                return Ok(TaskPlan::keep("parked_retarget_local_wins", KeptTask::Lifecycle));
            }
            if local.status == TaskStatus::Open
                && let Err(error) = self
                    .pull_hooks
                    .verify_live_parked_source(self.queue.cas_dir(), &projected)
            {
                tracing::warn!(task_id = %local.id, %error, "Peer park source could not be confirmed");
                return Ok(TaskPlan::keep("parked_retarget_source_unconfirmed", KeptTask::Lifecycle));
            }
            append_sync_status_provenance(&mut projected, local, sync_id, source);
            if local.status == TaskStatus::AwaitingMerge {
                return Ok(TaskPlan::CorrectPark(Box::new(projected)));
            }
            return Ok(TaskPlan::replace(projected, "merged", "parked_retarget"));
        }
        if local.status == TaskStatus::AwaitingMerge
            && incoming_is_owner && !origins_differ
            && !peer_close_ends_local_park(local, task)
            && self.queue.task_has_revision_conflict(&task.id, self.pulled_team().as_deref())?
            && (task.deliverables.delivery_cycle > local.deliverables.delivery_cycle
                || has_explicit_remote_reopen(local, task)
                || (task.deliverables.factory_branch_anchor != local.deliverables.factory_branch_anchor
                    && (task.deliverables.factory_branch_anchor.is_some()
                        || !matches!(task.status, TaskStatus::Open | TaskStatus::InProgress))))
        {
            return Ok(TaskPlan::keep("revision_lifecycle_conflict", KeptTask::Lifecycle));
        }
        if incoming_is_owner && !origins_differ
            && strategy != Some(ConflictResolution::LocalWins)
            && let Some(mut projected) = receipted_park_projection(local, task)
        {
            append_sync_status_provenance(&mut projected, local, sync_id, source);
            return Ok(TaskPlan::replace(projected, "merged", "receipted_park"));
        }
        if incoming_is_owner && !origins_differ
            && strategy != Some(ConflictResolution::LocalWins)
            && let Some(mut projected) = receipted_terminal_projection(local, task)
        {
            append_sync_status_provenance(&mut projected, local, sync_id, source);
            return Ok(TaskPlan::replace(projected, "merged", "receipted_terminal"));
        }
        if incoming_is_owner && origins_differ {
            return Ok(self.plan_owner_task(local, task, sync_id, source));
        }
        if !incoming_is_owner && origins_differ && local.origin_project.is_some() {
            // Preserve the existing terminal guard's conflict strategy and
            // audit shape for an active row attempting to reopen a close.
            if local.is_terminal() && !task.is_terminal() {
                return self.plan_task_by_strategy(
                    local, task, strategy.unwrap_or_default(), sync_id, source,
                );
            }
            return Ok(TaskPlan::keep("local_conflict", KeptTask::NotOwner));
        }

        self.plan_task_by_strategy(local, task, strategy.unwrap_or_default(), sync_id, source)
    }

    /// Returns `Updated` when settlement wrote the local row, so the pull
    /// caller reports that applied write instead of the original skip.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn settle_task_revision(
        &self,
        store: &dyn TaskStore,
        remote: &Task,
        revision: Option<i64>,
        outcome: &Result<UpsertResult, CasError>,
        incoming_is_owner: bool,
        pull: &TaskPull,
        result: &mut SyncResult,
    ) -> Result<Option<UpsertResult>, CasError> {
        let TaskPull { sync_id, source, asked, .. } = *pull;
        let asked_in = asked.get(&remote.id).map(String::as_str);
        let pulled_team = self.pulled_team();
        if revision.is_none() && !matches!(outcome, Ok(UpsertResult::Updated)) { return Ok(None) }
        let local = store.get(&remote.id)?;
        let can_reconcile = matches!(outcome, Ok(UpsertResult::Skipped(skipped))
            if can_settle_task(&local, remote, incoming_is_owner, skipped));
        // A store veto may represent an in-flight delivery, live execution or
        // a concurrent mutation. It is not a settled local-wins decision and
        // must stay an explicit conflict until that authority permits a pull.
        let refused = can_reconcile
            && self.queue.task_has_revision_conflict(&remote.id, pulled_team.as_deref())?;
        let replay_park = refused && local.status == TaskStatus::AwaitingMerge;
        let mut applied = None;
        if can_reconcile && let Some((mut merged, adopts_remote)) = settled_task(&local, remote, refused) {
            if merged.status != local.status {
                append_sync_status_provenance(&mut merged, &local, sync_id, source);
            }
            let written = self.apply_task_from_sync(
                store, &merged, &local,
                if adopts_remote { "remote" } else { "merged" },
                "revision_settlement",
            )?;
            if !matches!(written, UpsertResult::Updated) {
                self.queue.park_revision_conflicts(
                    EntityType::Task, &remote.id, pulled_team.as_deref(), self.config.max_retries,
                    asked_in,
                )?;
                result.errors.push(revision_reconciliation_required(EntityType::Task.as_str(), &remote.id));
                return Ok(None);
            }
            if adopts_remote {
                result.conflicts_resolved += 1;
                result.conflicts_resolved_remote += 1;
            } else {
                result.record_local_conflict();
            }
            applied = Some(UpsertResult::Updated);
        }
        // A settled park took Cloud's text, so that counts as replaced.
        let replaced = Ok(UpsertResult::Updated);
        let outcome = if replay_park { &replaced } else { outcome };
        let team_id = crate::store::share_policy::resolve_team_id(&self.cloud_config);
        self.settle_pulled_revision(
            EntityType::Task, &remote.id, revision, outcome, can_reconcile, refused,
            replay_park, asked_in,
            |previous_payload| {
                // Scope is stored in the intent/queued wire body, not in the
                // task table. Preserve that authority when loading canonical state.
                let previous: serde_json::Value = serde_json::from_str(previous_payload
                    .ok_or_else(|| CasError::Other("task reconciliation has no queued payload".into()))?)?;
                Ok(crate::store::load_canonical_sync_payload(
                    store.get(&remote.id)?,
                    previous.get("scope").and_then(serde_json::Value::as_str) == Some("global"),
                    team_id.as_deref(), self.cloud_config.team_only && team_id.is_some(),
                )?.payload)
            }, result,
        );
        Ok(applied)
    }

    /// The cursor may already have consumed a rejected row, or Cloud may no
    /// longer return it. Keep every unresolved identity and next action in
    /// the pull result even after the one full reconciliation attempt.
    pub(super) fn report_task_revision_conflicts(
        &self,
        team_id: Option<&str>,
        project_id: &str,
        asked: &std::collections::HashMap<String, String>,
        result: &mut SyncResult,
    ) {
        let conflicts = match self.queue.revision_conflicts(
            EntityType::Task, team_id, project_id, self.config.max_retries,
        ) {
            Ok(conflicts) => conflicts,
            Err(error) => {
                return result.errors.push(format!(
                    "Could not list the rejected task writes: {error}; inspect cas cloud queue --verbose"
                ));
            }
        };
        for (id, _) in conflicts {
            if let Err(error) =
                self.queue.park_revision_conflicts(
                    EntityType::Task, &id, team_id, self.config.max_retries, asked.get(&id).map(String::as_str),
                )
            {
                let line = unsaved_row_error("Task", &id, &error);
                if !result.errors.contains(&line) { result.errors.push(line); }
                continue;
            }
            let diagnostic = revision_reconciliation_required(EntityType::Task.as_str(), &id);
            if !result.errors.contains(&diagnostic) { result.errors.push(diagnostic); }
        }
    }

    fn apply_correction_to_local_park(
        &self,
        store: &dyn TaskStore,
        local: &Task,
        remote: &Task,
        projected: Task,
    ) -> Result<UpsertResult, CasError> {
        let mut corrected = local.clone();
        corrected.notes = projected.notes;
        corrected.updated_at = projected.updated_at.max(local.updated_at);
        if local.deliverables.work_target == projected.deliverables.work_target
            && local.deliverables.work_target_pinned == projected.deliverables.work_target_pinned
        {
            return self.apply_task_from_sync(store, &corrected, local, "merged", "parked_retarget");
        }
        corrected.deliverables.work_target = projected.deliverables.work_target;
        corrected.deliverables.work_target_pinned = projected.deliverables.work_target_pinned;
        let actor = target_correction_note(&corrected)
            .and_then(|(_, note)| note.split_once("): "))
            .and_then(|(actor, _)| actor.rsplit_once(" ("))
            .map(|(_, id)| id);
        if let Some(actor) = actor {
            self.journal_local_overwrite(
                EntityType::Task, &local.id, local, "merged", "parked_retarget",
            )?;
            match cas_store::correct_parked_delivery_proof_scope(
                self.queue.cas_dir(), &corrected, local.updated_at, actor,
                "Apply the peer's target correction to the same parked delivery",
            ) {
                Ok(_) => return Ok(UpsertResult::Updated),
                Err(error) => tracing::warn!(task_id = %local.id, %error, "Peer target correction could not be applied"),
            }
        }
        let current = store.get(&local.id)?;
        self.record_task_lifecycle_conflict(&current, remote, "parked_retarget_correction_refused")?;
        Ok(UpsertResult::Skipped("parked_retarget_correction_refused"))
    }

    fn apply_task_from_sync(
        &self,
        store: &dyn TaskStore,
        remote: &Task,
        expected: &Task,
        winner_side: &str,
        strategy: &str,
    ) -> Result<UpsertResult, CasError> {
        // Journal first (cas-575b): a refused or failed write leaves a spare
        // copy, never an overwritten row without one. The store replaces only a
        // row still on `expected`'s clock and status.
        self.journal_local_overwrite(
            EntityType::Task,
            &remote.id,
            expected,
            winner_side,
            strategy,
        )?;
        if store.update_from_sync(remote, expected)?.is_some() {
            return Ok(UpsertResult::Updated);
        }
        // Local mutations, live execution leases and delivery transactions win
        // atomically in the store. Preserve the rejected row in the same
        // conflict journal used by the terminal guard; do not bump task time.
        let current = store.get(&remote.id)?;
        self.record_task_lifecycle_conflict(
            &current,
            remote,
            "local_mutation_or_delivery_or_live_execution",
        )?;
        Ok(UpsertResult::Skipped(
            "local_mutation_or_delivery_or_live_execution",
        ))
    }

    fn record_task_lifecycle_conflict(
        &self,
        local: &Task,
        remote: &Task,
        reason: &str,
    ) -> Result<(), CasError> {
        let discarded = serde_json::to_string(&serde_json::json!({
            "local": local,
            "rejected_remote": remote,
            "reason": reason,
        }))?;
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            &local.id,
            &discarded,
            "local",
            "task_lifecycle_guard",
            None,
            None,
        )
    }

    fn record_delivery_regression_conflict(
        &self,
        local: &Task,
        remote: &Task,
    ) -> Result<(), CasError> {
        if local.is_terminal() {
            self.record_terminal_regression_conflict(local, remote)
        } else {
            self.record_task_lifecycle_conflict(local, remote, "delivery_lifecycle_event")
        }
    }

    /// A consumed peer close remains attention-worthy after its pull cursor
    /// advances. Both pull scopes report the durable guard until this local
    /// delivery's lifecycle changes, without fetching or journaling it again.
    /// Policy conflicts are excluded: LocalWins honors operator choice, a
    /// non-superseding row has no newer authority, and owner-wins rejects a
    /// non-owner replica. Those remain ordinary conflict counts/journal rows,
    /// rather than repeated lifecycle-guard warnings (cas-963f).
    pub(super) fn report_guarded_peer_closes(
        &self,
        task_store: &dyn TaskStore,
        result: &mut SyncResult,
    ) -> Result<(), CasError> {
        for guarded in self.guarded_peer_closes(task_store)? {
            result.errors.push(match guarded {
                Ok((id, guard)) => format!(
                    "Task {}: remote {} skipped; local awaiting_merge\n      Guard: {}\n      Inspect: cas cloud conflicts --json",
                    id, guard.rejected_remote.status, guard.reason,
                ),
                Err(error) => error,
            });
        }
        Ok(())
    }

    /// The peer closes that still wait on an unchanged local delivery, and an
    /// error for each journal row that cannot be read.
    #[allow(clippy::type_complexity)]
    pub(super) fn guarded_peer_closes(
        &self,
        task_store: &dyn TaskStore,
    ) -> Result<Vec<Result<(String, TaskLifecycleConflict), String>>, CasError> {
        let mut guarded = Vec::new();
        for (id, row) in self.queue.latest_task_lifecycle_conflicts()? {
            let guard: TaskLifecycleConflict = match serde_json::from_str(&row) {
                Ok(guard) => guard,
                Err(error) => {
                    guarded.push(Err(format!("Task {id}: lifecycle guard journal error: {error}")));
                    continue;
                }
            };
            if guard.local.status != TaskStatus::AwaitingMerge
                || !guard.rejected_remote.is_terminal()
            {
                continue;
            }
            let current = match task_store.get(&id) {
                Ok(task) => task,
                Err(cas_store::StoreError::TaskNotFound(_)) => continue,
                Err(error) => return Err(error.into()),
            };
            if current.lifecycle_matches(&guard.local) {
                guarded.push(Ok((id, guard)));
            }
        }
        Ok(guarded)
    }

    fn record_terminal_regression_conflict(
        &self,
        local: &Task,
        remote: &Task,
    ) -> Result<(), CasError> {
        let discarded_row_json = serde_json::to_string(&serde_json::json!({
            "local": local,
            "rejected_remote": remote,
            "reason": "terminal_status_guard",
        }))
        .map_err(|error| {
            CasError::Other(format!(
                "Could not serialize terminal sync conflict: {error}"
            ))
        })?;
        self.queue.record_conflict(
            EntityType::Task.as_str(),
            &local.id,
            &discarded_row_json,
            "local",
            "terminal_status_guard",
            None,
            None,
        )?;
        tracing::warn!(
            task_id = %local.id,
            local_status = %local.status,
            remote_status = %remote.status,
            "cloud pull rejected an unproven terminal task regression"
        );
        Ok(())
    }

    /// Task ids the quarantine ledger still hides from this pull.
    ///
    /// The ledger is keyed by bare id and short ids collide across projects,
    /// so an entry covers the row that existed when it was written. A wire row
    /// this project owns and that was created after the entry is another row
    /// (cas-581f). The ledger's own staleness rule needs a local task to
    /// compare, and honoring the entry here kept that task from ever
    /// arriving: prowl's `cas-d9c2` and `cas-727d` were dropped on soundwave
    /// by ids quarantined a week before they were created.
    pub(super) fn pull_quarantined_task_ids(
        &self,
        wire_rows: &[serde_json::Value],
        current_project_id: &str,
    ) -> Result<BTreeSet<String>, CasError> {
        let mut hidden = self.queue.quarantined_ids(EntityType::Task.as_str())?;
        if hidden.is_empty() {
            return Ok(hidden);
        }
        let at = |raw: &str| DateTime::parse_from_rfc3339(raw).ok();
        let quarantined_at: BTreeMap<String, String> = self
            .queue
            .quarantined_rows(EntityType::Task.as_str())?
            .into_iter()
            .map(|row| (row.entity_id, row.quarantined_at))
            .collect();
        for raw in wire_rows {
            let id = &*pull_wire_id(raw);
            let created = raw
                .get("created_at")
                .and_then(serde_json::Value::as_str)
                .and_then(at);
            let reissued = created
                .zip(quarantined_at.get(id).map(String::as_str).and_then(at))
                .is_some_and(|(created, quarantined)| created > quarantined)
                && task_wire_origin_project(raw).is_some_and(|origin| {
                    origin != "unknown" && project_ids_match(origin, current_project_id)
                });
            if reissued {
                hidden.remove(id);
            }
        }
        Ok(hidden)
    }

    /// Re-assert the local quarantine after a pull has written rows
    /// (cas-4342 / GH #701).
    ///
    /// Hiding is computed from the ledger at read time, so a re-pulled row
    /// cannot resurface on the board no matter how often its content is
    /// rewritten — that part needs no work and is why the quarantine count
    /// stays flat across pulls. What *can* drift is the push side: any code
    /// path that enqueues on write would hand a quarantined row to the next
    /// push, and a quarantine decision must never leave this machine. So the
    /// invariant is enforced here rather than assumed, and what it removed is
    /// logged instead of being silently swallowed.
    ///
    /// Deliberately infallible: a pull that succeeded must not be reported as
    /// failed because a local suppression ledger could not be read.
    pub(super) fn reassert_quarantine(&self) {
        let ids = match self.queue.quarantined_ids(crate::QUARANTINE_TASK) {
            Ok(ids) if !ids.is_empty() => ids,
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(
                    "[Cassy sync] could not read the local quarantine ledger after pull ({error}); \
                     quarantined rows stay hidden but their push suppression was not re-checked"
                );
                return;
            }
        };

        let mut dropped = 0usize;
        for id in &ids {
            match self
                .queue
                .drop_queued_pushes_for(crate::QUARANTINE_TASK, id)
            {
                Ok(count) => dropped += count,
                Err(error) => tracing::warn!(
                    "[Cassy sync] could not clear queued pushes for quarantined row {id}: {error}"
                ),
            }
        }
        if dropped > 0 {
            tracing::info!(
                "[Cassy sync] dropped {dropped} queued push(es) for {} quarantined row(s) after pull",
                ids.len()
            );
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn upsert_task_with_strategy(
        &self,
        store: &dyn TaskStore,
        task: Task,
        strategy: ConflictResolution,
        sync_id: &str,
        source: &str,
    ) -> Result<UpsertResult, CasError> {
        self.save_planned(store, task, sync_id, source, |local, task| {
            self.plan_task_by_strategy(local, task, strategy, sync_id, source)
        })
    }

    fn plan_task_by_strategy(
        &self,
        local: &Task,
        task: &Task,
        strategy: ConflictResolution,
        sync_id: &str,
        source: &str,
    ) -> Result<TaskPlan, CasError> {
        if rejects_delivery_regression(local, task) {
            return Ok(TaskPlan::keep("delivery_lifecycle_event", KeptTask::DeliveryRegression));
        }
        if !local.lifecycle_matches(task) && task.updated_at <= local.updated_at {
            return Ok(TaskPlan::keep("lifecycle_timestamp", KeptTask::Lifecycle));
        }
        let (action, unsent) = self.decide_conflict(
            EntityType::Task, &task.id, local.updated_at, task.updated_at, false, strategy,
        )?;
        Ok(match action {
            ConflictAction::UseRemote => {
                let notes_differ = local.notes != task.notes;
                let mut merged = task.clone();
                if notes_differ {
                    merged.notes = merge_task_notes(&local.notes, &merged.notes);
                }
                append_sync_status_provenance(&mut merged, local, sync_id, source);
                if notes_differ {
                    TaskPlan::replace(merged, "merged", "notes_union")
                } else {
                    TaskPlan::replace(merged, "remote", strategy.as_str())
                }
            }
            ConflictAction::UseLocal | ConflictAction::Skip => TaskPlan::keep(
                "local_conflict",
                unsent.map_or(KeptTask::Nothing, KeptTask::UnsentEdit),
            ),
        })
    }
}

// cas-fc52: web-initiated close reconcile (cloud contract §4)
#[cfg(test)]
mod web_close_tests;
// The CLI's sync integration tests drive these with its note writers.
#[cfg(any(test, feature = "test-support"))]
mod web_close_checks;
