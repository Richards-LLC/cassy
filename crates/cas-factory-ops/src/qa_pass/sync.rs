//! QA snapshots use the existing authenticated task transport. Ordinary note
//! writes cannot mint these reserved receipts; only QA lifecycle code does.
use std::path::Path;

use cas_store::QaBatchReceipt;
use cas_types::{QaPass, Task};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

const MARKER: &str = "QA_PASS_PROOF: ";
/// cas-6048: a batch receipt rides the same transport on each listed task.
const BATCH_MARKER: &str = "QA_BATCH_RECEIPT_PROOF: ";
/// A release verdict rides the same way under its own marker. A peer that predates
/// verdicts keeps the line as an ordinary note instead of refusing the task's sync.
const RELEASE_MARKER: &str = "RELEASE_VERDICT_PROOF: ";

fn receipt_marker(receipt: &QaBatchReceipt) -> &'static str {
    if matches!(receipt.schema_version, cas_store::RELEASE_VERDICT_SCHEMA | cas_store::RELEASE_TAG_VERDICT_SCHEMA) { RELEASE_MARKER } else { BATCH_MARKER }
}

#[derive(Serialize, Deserialize)]
pub struct Snapshot {
    pass: QaPass,
    changed_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    production_candidate: Option<cas_store::ProductionCandidate>,
}

pub fn record(cas_root: &Path, task_id: &str) -> anyhow::Result<()> {
    let store = crate::store::open_task_store(cas_root)?;
    let task = match store.get(task_id) {
        Ok(task) => task,
        // A QA child can arrive before its delivery in an incremental pull.
        // Claiming it remains valid; there is no owner row to publish yet.
        Err(cas_store::StoreError::TaskNotFound(_)) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let existing = snapshots(&task.notes, task_id);
    for pass in cas_store::list_qa_passes(cas_root, task_id)? {
        if existing
            .iter()
            .rev()
            .find(|old| old.pass.id == pass.id)
            .is_some_and(|old| old.pass == pass)
        {
            continue;
        }
        let snapshot = Snapshot {
            pass,
            changed_at: Utc::now(),
            production_candidate: None,
        };
        store.append_trusted_note(
            task_id,
            &format!("{MARKER}{}", serde_json::to_string(&snapshot)?),
        )?;
    }
    Ok(())
}

pub fn record_production_waiver(
    root: &Path, pass: &QaPass, candidate: cas_store::ProductionCandidate,
) -> anyhow::Result<()> {
    let snapshot = Snapshot { pass: pass.clone(), changed_at: Utc::now(), production_candidate: Some(candidate) };
    crate::store::open_task_store(root)?.append_trusted_note(&pass.task_id, &format!("{MARKER}{}", serde_json::to_string(&snapshot)?))?;
    Ok(())
}

/// Whether `id` holds a production waiver for `candidate`. `delivered` is the delivery's own tip
/// when the candidate merges more than that delivery (a raw merge of a head that carries it);
/// otherwise the candidate's source is the waived tip.
pub fn has_production_waiver(
    root: &Path, repo: &Path, id: &str, candidate: &cas_store::ProductionCandidate, delivered: Option<&str>,
) -> Result<bool, String> {
    let passes = cas_store::list_qa_passes(root, id).map_err(|error| error.to_string())?;
    if passes.is_empty() { return Ok(false); }
    let store = crate::store::open_task_store(root).map_err(|error| error.to_string())?;
    let task = store.get(id).map_err(|error| error.to_string())?;
    let tip = delivered.unwrap_or(&candidate.source_sha);
    Ok(snapshots(&task.notes, id).into_iter().any(|snapshot| {
        snapshot.production_candidate.as_ref().is_some_and(|waived| waiver_covers(repo, waived, candidate, tip))
            && passes.iter().any(|pass| {
                pass == &snapshot.pass
                    && pass.bound_head == tip
                    && pass.state == cas_types::QaPassState::Waived
                    && pass.issuer_agent_id.as_deref().is_some_and(|issuer| !issuer.trim().is_empty())
                    && pass.summary.as_deref().is_some_and(|reason| !reason.trim().is_empty())
            })
    }))
}

/// cas-6647: a waiver logged for `waived` also covers `candidate` when the delivery is the same
/// tip, contained in the candidate's source, the target only moved forward since, and the
/// delivery's own diff over its merge base with that target is unchanged. A later delivery commit,
/// a rewritten tip or a rewound target is not covered; the release walk still covers the shipped build.
fn waiver_covers(
    repo: &Path, waived: &cas_store::ProductionCandidate, candidate: &cas_store::ProductionCandidate, tip: &str,
) -> bool {
    waived == candidate
        || (waived.source_sha == tip
            && crate::host::host().ancestor(repo, tip, &candidate.source_sha) == Some(true)
            && crate::host::host().ancestor(repo, &waived.base_sha, &candidate.base_sha) == Some(true)
            && super::change_patch_id(repo, tip, &waived.base_sha)
                .is_some_and(|delivery| super::change_patch_id(repo, tip, &candidate.base_sha) == Some(delivery)))
}

/// Publish a freshly recorded batch receipt on each task it lists, so a peer
/// machine's close gate can accept it after task sync (cas-6048).
pub fn record_batch(cas_root: &Path, receipt: &QaBatchReceipt) -> anyhow::Result<()> {
    let store = crate::store::open_task_store(cas_root)?;
    let line = format!("{}{}", receipt_marker(receipt), serde_json::to_string(receipt)?);
    for task_id in receipt.task_heads.keys() {
        if !store.get(task_id)?.notes.lines().any(|existing| existing == line) {
            store.append_trusted_note(task_id, &line)?;
        }
    }
    Ok(())
}

fn batch_receipts(notes: &str, task_id: &str) -> Vec<QaBatchReceipt> {
    notes
        .lines()
        .filter_map(|line| line.strip_prefix(BATCH_MARKER).or_else(|| line.strip_prefix(RELEASE_MARKER)))
        .filter_map(|json| serde_json::from_str::<QaBatchReceipt>(json).ok())
        .filter(|receipt| receipt.task_heads.contains_key(task_id))
        .collect()
}

fn snapshots(notes: &str, task_id: &str) -> Vec<Snapshot> {
    notes
        .lines()
        .filter_map(|line| line.strip_prefix(MARKER))
        .filter_map(|json| serde_json::from_str::<Snapshot>(json).ok())
        .filter(|snapshot| snapshot.pass.task_id == task_id)
        .collect()
}

/// Remove receipt lines before ordinary task reconciliation can neutralize
/// them. The caller restores/imports them only after accepting the owner row.
pub fn take(notes: &mut String, task_id: &str) -> Vec<String> {
    let receipts = snapshots(notes, task_id)
        .into_iter()
        .filter_map(|snapshot| serde_json::to_string(&snapshot).ok())
        .map(|json| format!("{MARKER}{json}"))
        .chain(
            batch_receipts(notes, task_id)
                .into_iter()
                .map(|receipt| QaBatchReceipt {
                    imported: false,
                    ..receipt
                })
                .filter_map(|receipt| {
                    let json = serde_json::to_string(&receipt).ok()?;
                    Some(format!("{}{json}", receipt_marker(&receipt)))
                }),
        )
        .collect();
    *notes = notes
        .lines()
        .filter(|line| {
            !line.starts_with(MARKER) && !line.starts_with(BATCH_MARKER) && !line.starts_with(RELEASE_MARKER)
        })
        .collect::<Vec<_>>()
        .join("\n");
    receipts
}

fn is_busy(error: &cas_store::StoreError) -> bool {
    matches!(error, cas_store::StoreError::Database(error) if cas_store::shared_db::is_busy_error(error))
}

/// Import every receipt that can be read and report the others together. A
/// busy database stops at once, as its own error, so that a pull can repeat.
pub fn import(cas_root: &Path, task: &Task, receipts: &[String]) -> anyhow::Result<()> {
    let store = crate::store::open_task_store_local(cas_root)?;
    let mut errors = Vec::new();
    for receipt in receipts {
        let mut accepted = true;
        for batch in batch_receipts(receipt, &task.id) {
            if let Err(error) = cas_store::import_qa_batch_receipt(cas_root, &batch) {
                if is_busy(&error) {
                    return Err(error.into());
                }
                errors.push(format!("{}: {error}", batch.id));
                accepted = false;
            }
        }
        for snapshot in snapshots(receipt, &task.id) {
            if let Err(error) =
                cas_store::import_qa_pass(cas_root, &snapshot.pass, snapshot.changed_at)
            {
                if is_busy(&error) {
                    return Err(error.into());
                }
                errors.push(format!("{}: {error}", snapshot.pass.id));
                accepted = false;
            }
        }
        if accepted {
            store.append_trusted_note(&task.id, receipt)?;
        }
    }
    anyhow::ensure!(errors.is_empty(), "{}", errors.join("; "));
    Ok(())
}
