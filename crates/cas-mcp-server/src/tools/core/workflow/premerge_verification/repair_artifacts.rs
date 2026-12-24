//! Same-commit pre-merge repair artifact discovery, verification, and
//! dispatch-bound materialization (cas-6ef5).

use super::*;

/// Verified task repair artifact bound to one pre-merge verification
/// dispatch so delta verdict enforcement and verifier prompt construction
/// stay pinned to the exact artifact(s) identified for that dispatch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RepairArtifactScope {
    pub artifact_id: String,
    pub name: String,
    pub sha256: String,
    pub path: PathBuf,
}

struct VerifiedRepairArtifact {
    record: cas_store::PublishedArtifact,
    local_path: Option<PathBuf>,
}

/// The one active-repair predicate shared by G-104 admission, repair-artifact
/// materialization, candidate context hashing, and dispatch scope binding.
/// A repair receipt only applies in its own delivery cycle while the active tip
/// is still `rejected_anchor`; once a newer source commit `C2 != rejected_anchor`
/// is pushed, same-commit repair artifacts from `C1` are no longer active.
pub(crate) fn active_premerge_repair(
    root: &Path,
    task: &Task,
    active_tip: Option<&str>,
) -> Option<cas_types::PremergeRepair> {
    let fresh = crate::store::open_task_store(root)
        .ok()
        .and_then(|tasks| tasks.get(&task.id).ok());
    let source = fresh.as_ref().unwrap_or(task);
    let repair = source.deliverables.premerge_repair.as_ref()?;
    let same_cycle = repair.repair_cycle == source.deliverables.delivery_cycle
        || (source.deliverables.delivery_cycle == 0 && repair.repair_cycle == 1);
    let tip = active_tip.or(source.deliverables.factory_branch_anchor.as_deref())?;
    (same_cycle && tip.eq_ignore_ascii_case(&repair.rejected_anchor)).then(|| repair.clone())
}

fn verify_repair_artifact_record(
    root: &Path,
    task_id: &str,
    record: cas_store::PublishedArtifact,
) -> Result<VerifiedRepairArtifact, String> {
    let unavailable = |error: anyhow::Error| {
        format!(
            "Repair artifact {} ({}) unavailable: {error:#}",
            record.id, record.name
        )
    };
    let local_path = if record.status == "committed" {
        crate::artifacts::proof::validate(&record, task_id).map_err(unavailable)?;
        None
    } else {
        Some(verified_local_artifact_path(root, task_id, &record).map_err(unavailable)?)
    };
    Ok(VerifiedRepairArtifact { record, local_path })
}

fn materialize_verified_repair_artifact(
    root: &Path,
    task_id: &str,
    artifact: VerifiedRepairArtifact,
) -> Result<(cas_store::PublishedArtifact, PathBuf), String> {
    match artifact.local_path {
        Some(path) => Ok((artifact.record, path)),
        None => crate::artifacts::proof::fetch_task(root, task_id, &artifact.record.id).map_err(
            |error| {
                format!(
                    "Repair artifact {} ({}) unavailable: {error:#}",
                    artifact.record.id, artifact.record.name
                )
            },
        ),
    }
}

fn referenced_repair_artifacts(
    root: &Path,
    task: &Task,
    repair: &cas_types::PremergeRepair,
) -> Result<Vec<VerifiedRepairArtifact>, String> {
    let named = cas_store::premerge_repair_named_artifacts(root, &task.id, repair)
        .map_err(|error| error.to_string())?;
    named
        .into_iter()
        .map(|record| verify_repair_artifact_record(root, &task.id, record))
        .collect()
}

fn repair_artifact_prompt_entry(
    record: &cas_store::PublishedArtifact,
    path: PathBuf,
) -> serde_json::Value {
    let frame_review_evidence =
        (record.name == "LEDGER.md").then(|| crate::qa_batch::frame_review::for_ledger(&path));
    serde_json::json!({
        "task_id": record.task_id,
        "name": record.name,
        "artifact_id": record.id,
        "path": path,
        "sha256": record.sha256,
        "repair_artifact": true,
        "frame_review_evidence": frame_review_evidence,
    })
}

/// Verify and materialize repair artifacts for a verifier prompt.
/// When `bound` is `Some(scopes)` (from the dispatch's recorded review scope),
/// re-verifies only those exact artifacts bound to that dispatch so later
/// decision notes cannot widen the dispatch and newer source commits never read
/// abandoned artifacts from an earlier rejected tip.
pub(crate) fn materialize_repair_artifacts_for_prompt(
    root: &Path,
    task: &Task,
    active_tip: Option<&str>,
    bound: Option<&[RepairArtifactScope]>,
    already_fetched: &std::collections::BTreeSet<String>,
) -> Result<(Vec<String>, Vec<serde_json::Value>), String> {
    let verified = match bound {
        Some(scopes) => {
            if scopes.is_empty() {
                return Ok((Vec::new(), Vec::new()));
            }
            let store =
                cas_store::SqliteArtifactStore::open(root).map_err(|error| error.to_string())?;
            let mut items = Vec::with_capacity(scopes.len());
            for scoped in scopes {
                let record = store
                    .get(&scoped.artifact_id)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| {
                        format!(
                            "Repair artifact {} ({}) unavailable: missing from artifact store",
                            scoped.artifact_id, scoped.name
                        )
                    })?;
                if record.task_id != task.id
                    || record.name != scoped.name
                    || record.sha256 != scoped.sha256
                {
                    return Err(format!(
                        "Repair artifact {} ({}) no longer matches the artifact bound to this dispatch",
                        scoped.artifact_id, scoped.name
                    ));
                }
                items.push(verify_repair_artifact_record(root, &task.id, record)?);
            }
            items
        }
        None => {
            let Some(repair) = active_premerge_repair(root, task, active_tip) else {
                return Ok((Vec::new(), Vec::new()));
            };
            referenced_repair_artifacts(root, task, &repair)?
        }
    };
    let mut ids = Vec::with_capacity(verified.len());
    let mut entries = Vec::new();
    for artifact in verified {
        let expected_sha = artifact.record.sha256.clone();
        ids.push(artifact.record.id.clone());
        if already_fetched.contains(&artifact.record.id) {
            continue;
        }
        let (record, path) = materialize_verified_repair_artifact(root, &task.id, artifact)?;
        if record.sha256 != expected_sha {
            return Err(format!(
                "Repair artifact {} ({}) digest drifted during materialization",
                record.id, record.name
            ));
        }
        entries.push(repair_artifact_prompt_entry(&record, path));
    }
    Ok((ids, entries))
}

pub(crate) fn materialize_repair_artifacts(
    root: &Path,
    task: &Task,
    active_tip: Option<&str>,
) -> Result<Vec<RepairArtifactScope>, String> {
    let Some(repair) = active_premerge_repair(root, task, active_tip) else {
        return Ok(Vec::new());
    };
    let verified = referenced_repair_artifacts(root, task, &repair)?;
    let mut scopes = Vec::with_capacity(verified.len());
    for artifact in verified {
        let (record, path) = materialize_verified_repair_artifact(root, &task.id, artifact)?;
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        scopes.push(RepairArtifactScope {
            artifact_id: record.id,
            name: record.name,
            sha256: record.sha256,
            path,
        });
    }
    Ok(scopes)
}

pub(super) fn repair_artifact_digest(
    root: &Path,
    task: &Task,
    active_tip: Option<&str>,
) -> Result<Option<Vec<u8>>, String> {
    let Some(repair) = active_premerge_repair(root, task, active_tip) else {
        return Ok(None);
    };
    let verified = referenced_repair_artifacts(root, task, &repair)?;
    if verified.is_empty() {
        return Ok(None);
    }
    let records: Vec<&cas_store::PublishedArtifact> =
        verified.iter().map(|artifact| &artifact.record).collect();
    serde_json::to_vec(&records)
        .map(Some)
        .map_err(|error| error.to_string())
}
