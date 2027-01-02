//! Pinned supervisor batch receipts and exact squash containment (GH1097).
use std::collections::BTreeMap;
use std::path::Path;
use crate::bounded_process::Command;

use super::lifecycle::close_ops::{
    DeliveryContentPresence, commit_is_merged_into_parent, delivery_content_presence_in_parent,
    effective_close_work_target, regenerated_artifact_drop_note, resolve_close_gate_repo_root,
    resolve_close_parent_branch, resolve_task_commit_receipt_sha, squash_text_paths_survive,
};
use crate::git_evidence::measurement::CommandExt as _;
use crate::CasCore;
use cas_types::{IntegrationBatchEvidence, Task, TaskStatus};

fn git(repo: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .measurement_output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}
fn revision(repo: &Path, reference: &str) -> Option<String> {
    if reference.is_empty() || reference.starts_with('-') {
        return None;
    }
    let output = git(
        repo,
        &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
    )?;
    Some(String::from_utf8(output).ok()?.trim().into())
}
fn ancestor(repo: &Path, older: &str, newer: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", older, newer]).is_some()
}

// Compare the squash's own changed paths and final blobs/modes. Old blobs
// need not match: the integration target may have advanced since batch cut.
// Raw, NUL-delimited paths and full object ids preserve binary and whitespace
// changes, deletions, mode changes and unusual filenames without patch fuzz.
fn full_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
fn tree_delta(repo: &Path, from: &str, to: &str) -> Option<BTreeMap<Vec<u8>, (String, String)>> {
    if !full_sha(from) || !full_sha(to) {
        return None;
    }
    let raw = git(
        repo,
        &[
            "diff",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "-z",
            from,
            to,
            "--",
        ],
    )?;
    let mut parts = raw.split(|byte| *byte == 0);
    let mut delta = BTreeMap::new();
    while let Some(header) = parts.next().filter(|part| !part.is_empty()) {
        let fields: Vec<_> = std::str::from_utf8(header)
            .ok()?
            .split_whitespace()
            .collect();
        if fields.len() != 5 || !fields[0].starts_with(':') {
            return None;
        }
        let path = parts.next()?.to_vec();
        if path.is_empty()
            || delta
                .insert(path, (fields[1].into(), fields[3].into()))
                .is_some()
        {
            return None;
        }
    }
    Some(delta)
}

fn final_delta(repo: &Path, from: &str, to: &str) -> Option<BTreeMap<Vec<u8>, (String, String)>> {
    tree_delta(repo, from, to).filter(|delta| !delta.is_empty())
}

fn squash_content_survives(
    repo: &Path, parent: &str, squash: &str, target: &str,
    squash_delta: &BTreeMap<Vec<u8>, (String, String)>,
) -> bool {
    let origin = format!("origin/{target}");
    let target = if ancestor(repo, squash, &origin) { &origin } else { target };
    let Some(target) = revision(repo, target) else { return false; };
    let Some(current) = tree_delta(repo, squash, &target) else { return false; };
    squash_content_survives_on_commit(repo, parent, squash, &target, squash_delta, &current)
}

fn squash_content_survives_on_commit(
    repo: &Path, parent: &str, squash: &str, target: &str,
    squash_delta: &BTreeMap<Vec<u8>, (String, String)>,
    current: &BTreeMap<Vec<u8>, (String, String)>,
) -> bool {
    let Some(before) = tree_delta(repo, squash, parent) else { return false; };
    for (path, (mode, blob)) in squash_delta {
        let Some((old_mode, old_blob)) = before.get(path) else { return false };
        let Some((now_mode, now_blob)) = current.get(path) else { continue };
        // The first three octal digits of a raw Git mode identify the entry
        // type, including 000 for absence. Binary paths have no line proof.
        if now_mode.get(..3) != mode.get(..3)
            || (old_mode != mode && now_mode != mode)
            || (old_blob != blob && now_blob == old_blob)
        {
            return false;
        }
    }
    let text_paths = before.keys().filter_map(|path| String::from_utf8(path.clone()).ok()).collect::<Vec<_>>();
    squash_text_paths_survive(repo, parent, squash, target, &text_paths)
}

impl CasCore {
    pub(crate) fn prepare_integration_batch(
        &self,
        task: &Task,
        selector: &str,
    ) -> Result<Option<IntegrationBatchEvidence>, String> {
        let supervisor = self.resolve_live_supervisor_authority().map_err(|_| {
            "INTEGRATION BATCH REJECTED: merged_into requires a live registered supervisor"
                .to_string()
        })?;
        let selector = selector.trim();
        if selector.is_empty() {
            return Ok(None);
        }
        if task.status != TaskStatus::AwaitingMerge {
            return Err(
                "INTEGRATION BATCH REJECTED: only a parked awaiting_merge delivery can be staged"
                    .into(),
            );
        }
        let head = task
            .deliverables
            .factory_branch_anchor
            .as_deref()
            .ok_or("INTEGRATION BATCH REJECTED: parked delivery has no recorded anchor")?;
        let (branch, tip) = selector
            .rsplit_once('@')
            .ok_or("INTEGRATION BATCH REJECTED: expected merged_into=<batch-ref>@<commit SHA>")?;
        if branch.is_empty() || branch.starts_with('-') {
            return Err("INTEGRATION BATCH REJECTED: unsafe or empty batch ref".into());
        }
        let parent = self
            .open_task_store()
            .map_err(|err| err.to_string())?
            .get_parent_epic(&task.id)
            .map_err(|err| err.to_string())?;
        let context = effective_close_work_target(task, parent.as_ref())
            .map(|target| super::repo_context::resolve_repo_context(&self.cas_root, &target))
            .transpose()?;
        let repo = match &context {
            Some(context) => context.repo_root.clone(),
            None => resolve_close_gate_repo_root(&self.cas_root)?,
        };
        let target = match context {
            Some(context) => context.target_branch,
            None => resolve_close_parent_branch(
                None,
                parent.as_ref().and_then(|epic| epic.branch.clone()),
                parent.as_ref().and_then(|epic| {
                    epic.deliverables
                        .work_target
                        .as_ref()
                        .map(|target| target.target_branch.clone())
                }),
                &repo,
            )?,
        };
        let tip = resolve_task_commit_receipt_sha(&repo, tip)?;
        // A worker checkout's local integration ref can lag the published
        // branch. An existing origin ref is authoritative, even on mismatch.
        let published_tip = if branch.starts_with("origin/") || branch.starts_with("refs/") {
            revision(&repo, branch)
        } else {
            revision(&repo, &format!("origin/{branch}"))
                .or_else(|| revision(&repo, branch))
        };
        if published_tip.as_deref() != Some(tip.as_str()) {
            return Err(
                "INTEGRATION BATCH REJECTED: batch ref does not resolve to the supplied exact tip"
                    .into(),
            );
        }
        let carried = ancestor(&repo, head, &tip)
            && match delivery_content_presence_in_parent(&repo, head, &tip, &[task.id.as_str()]) {
                DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. } => true,
                DeliveryContentPresence::Dropped { paths } => {
                    regenerated_artifact_drop_note(&repo, head, &paths).is_some()
                }
                DeliveryContentPresence::Unknown { .. } => false,
            };
        if !carried {
            return Err("INTEGRATION BATCH REJECTED: pinned batch must contain the parked anchor and its delivery content".into());
        }
        let live_target = revision(&repo, &format!("origin/{target}"))
            .or_else(|| revision(&repo, &target))
            .ok_or("INTEGRATION BATCH REJECTED: target cannot be resolved")?;
        let base = if ancestor(&repo, &tip, &live_target) {
            revision(&repo, &format!("{tip}^1"))
                .ok_or("INTEGRATION BATCH REJECTED: landed batch has no first parent")?
        } else {
            let base = git(&repo, &["merge-base", &live_target, &tip])
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .map(|text| text.trim().to_string())
                .ok_or("INTEGRATION BATCH REJECTED: batch has no target merge base")?;
            final_delta(&repo, &base, &tip)
                .ok_or("INTEGRATION BATCH REJECTED: batch delta is empty or unknowable")?;
            base
        };
        Ok(Some(IntegrationBatchEvidence {
            branch: branch.into(),
            tip,
            base,
            delivered_head: head.into(),
            supervisor_id: supervisor.id,
            recorded_at: chrono::Utc::now(),
        }))
    }
}

/// A squash can retain its whole net delta while omitting a reverted member.
/// Check the member's own range against the exact commit under inspection.
fn effect_survives(repo: &Path, base: Option<&str>, head: &str, build: &str) -> bool {
    if !full_sha(head) || !full_sha(build) { return false; }
    let parent;
    let base = match base {
        Some(base) if full_sha(base) && ancestor(repo, base, head) => base,
        Some(_) => return false,
        None => {
            let Some(first) = revision(repo, &format!("{head}^1")) else { return false; };
            parent = first;
            &parent
        }
    };
    let Some(delta) = final_delta(repo, base, head) else { return false; };
    build_retains_delta(repo, base, head, build, &delta)
}

fn build_retains_delta(
    repo: &Path, base: &str, head: &str, build: &str,
    delta: &BTreeMap<Vec<u8>, (String, String)>,
) -> bool {
    if head == build { return true; }
    let Some(changes) = tree_delta(repo, head, build) else { return false; };
    let mut evolved = false;
    for path in delta.keys().filter(|path| changes.contains_key(*path)) {
        let Ok(path) = std::str::from_utf8(path) else { return false; };
        // Line ownership alone has no added lines to follow for a deletion.
        if !crate::delivery_identity::effect_stands(repo, base, head, build, path).unwrap_or(false) {
            return false;
        }
        evolved = true;
    }
    !evolved || (ancestor(repo, head, build)
        && squash_content_survives_on_commit(repo, base, head, build, delta, &changes))
}

/// The installed Cassy binary can only attest to its own source repository.
pub(crate) fn installed_build(repo: &Path) -> Option<(String, String)> {
    if !crate::quality_ledger::is_cassy_source(&repo.join(".cas")) { return None; }
    let (version, Some(hash)) = crate::factory_binary_skew::installed_identity()? else { return None; };
    if !(7..=64).contains(&hash.len()) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let sha = revision(repo, &hash)?;
    sha.starts_with(&hash).then_some((version, sha))
}

fn epic_tip_survives(repo: &Path, target: &str, tip: &str, base: Option<&str>, build: &str) -> bool {
    if !full_sha(tip) || !ancestor(repo, tip, target) || !ancestor(repo, tip, build) {
        return false;
    }
    if let Some(base) = base {
        return effect_survives(repo, Some(base), tip, build);
    }
    // A root-only epic ref carries no epic commits. Read the raw parent headers
    // so a shallow boundary cannot masquerade as an empty branch.
    if git(repo, &["cat-file", "commit", tip]).is_some_and(|raw|
        raw.split(|byte| *byte == b'\n').nth(1).is_some_and(|line| line.starts_with(b"author ")))
    {
        return true;
    }
    let range = format!("{tip}..{target}");
    let Some(merges) = git(repo, &["rev-list", "--first-parent", "--merges", "--parents",
        "--max-parents=2", &range, "--"]) else { return false; };
    String::from_utf8_lossy(&merges).lines().any(|line| {
        let mut fields = line.split_whitespace();
        let (Some(merge), Some(parent), Some(source)) = (fields.next(), fields.next(), fields.next())
            else { return false; };
        source == tip && ancestor(repo, merge, build)
            && effect_survives(repo, Some(parent), merge, build)
    })
}

/// Integration, landing identity and child content are independent requirements.
/// A newer destination tip never substitutes for the commit of the observed build.
// gate-audit[evidence_only]: selector Skips a child closed without code in a read-only epic containment report; no refusal is waived and code children still need proof.
// gate-audit[negative_result]: selector Skips a child closed on a measured negative result in a read-only epic containment report; no refusal is waived and code children still need proof.
pub(crate) fn build_contains_epic(
    repo: &Path, epic: &Task, children: &[Task], destination: &str,
    squash: Option<&str>, build: &str,
) -> bool {
    use cas_landing::close_target::freshest_target_ref;

    let d = &epic.deliverables;
    let target = freshest_target_ref(repo, destination);
    let landings = [squash, d.delivery_pr_merge_commit.as_deref(), d.merge_commit.as_deref(),
        d.green_merge_commit.as_deref()];
    for landing in landings.into_iter().flatten() {
        if !full_sha(landing) || !ancestor(repo, landing, &target)
            || !ancestor(repo, landing, build) || !effect_survives(repo, None, landing, build) {
            return false;
        }
    }
    let branch = epic.branch.as_deref().filter(|branch| *branch != destination);
    let source = branch.and_then(|branch| revision(repo, &freshest_target_ref(repo, branch)));
    let has_landing = landings.iter().any(Option::is_some);
    if !has_landing {
        if branch.is_some() && source.is_none() { return false; }
        let base = d.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
        for tip in [d.factory_branch_anchor.as_deref(), source.as_deref()].into_iter().flatten() {
            if !epic_tip_survives(repo, &target, tip, base, build) { return false; }
        }
    }
    let mut proven = has_landing;
    for child in children {
        let delivery = &child.deliverables;
        if child.status == TaskStatus::Cancelled || crate::qa_pass::is_no_code(child)
            || delivery.evidence_only.is_some() || delivery.negative_result.is_some() {
            continue;
        }
        if child.status != TaskStatus::Closed || missing_current_anchor(child) { return false; }
        let Some(head) = delivery.factory_branch_anchor.as_deref()
            .or(delivery.delivery_pr_merge_commit.as_deref())
            .or(delivery.merge_commit.as_deref())
            .or(delivery.green_merge_commit.as_deref()) else { return false; };
        let base = delivery.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
        if !effect_survives(repo, base, head, build) { return false; }
        for landing in landings.into_iter().flatten() {
            if !effect_survives(repo, base, head, landing) { return false; }
            if !ancestor(repo, head, landing) && !source.as_deref().is_some_and(|tip|
                ancestor(repo, head, tip) && tree_delta(repo, tip, landing).is_some_and(|d| d.is_empty()))
            {
                return false;
            }
        }
        if !has_landing && (!ancestor(repo, head, &target) || !tag_ships_delivery(repo, child, build)) {
            return false;
        }
        proven = true;
    }
    proven
}

fn missing_current_anchor(task: &Task) -> bool {
    let d = &task.deliverables;
    d.factory_branch_anchor.is_none()
        && (!d.historical_factory_branch_anchors.is_empty() || d.delivery_cycle != 0
            || d.published_delivery.is_some() || d.integration_batch.is_some())
}

/// Check the reviewed delivery against a specific release commit, even when
/// the default branch has since moved on. Never promote a retired review tip.
pub fn tag_ships_delivery(repo: &Path, task: &Task, tag_sha: &str) -> bool {
    use crate::qa_batch::{release_tag_ships_delivery, resolved_delivery_anchor};

    let d = &task.deliverables;
    if missing_current_anchor(task) {
        return false;
    }
    let Some(anchor) = resolved_delivery_anchor(repo, task, tag_sha) else {
        return false;
    };
    if let Some(batch) = &d.integration_batch {
        if batch.delivered_head != anchor || !full_sha(&batch.base) || !full_sha(&batch.tip)
            || !ancestor(repo, &batch.base, &batch.tip) || !ancestor(repo, &anchor, &batch.tip)
        {
            return false;
        }
        if !ancestor(repo, &batch.tip, tag_sha) {
            // A multi-task squash has a different tree from the individual
            // review. Prove its complete pinned delta and survival on this tag.
            let base = d.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
            return effect_survives(repo, base, &anchor, &batch.tip)
                && effect_survives(repo, base, &anchor, tag_sha)
                && tag_contains_batch_squash(repo, batch, tag_sha);
        }
    }
    release_tag_ships_delivery(&repo.join(".cas"), repo, task, &anchor, tag_sha)
}

/// A squash accepted on the epic branch can be on a second parent of
/// the release. Search only non-merge commits reachable from the watched
/// commit since the batch base. Never consult a moving branch here.
fn tag_contains_batch_squash(repo: &Path, batch: &IntegrationBatchEvidence, tag_sha: &str) -> bool {
    let Some(expected) = final_delta(repo, &batch.base, &batch.tip) else { return false };
    let range = format!("{}..{tag_sha}", batch.base);
    let Some(history) = git(repo, &["rev-list", "--parents", "--no-merges", &range, "--"]) else {
        return false;
    };
    String::from_utf8_lossy(&history).lines().any(|line| {
        let Some((candidate, parent)) = line.split_once(' ') else { return false };
        final_delta(repo, parent, candidate).as_ref() == Some(&expected)
            && build_retains_delta(repo, parent, candidate, tag_sha, &expected)
    })
}

/// Accept only a target-reachable commit whose own first-parent delta matches
/// the complete pinned batch. A dropped or added squash path is never containment.
/// Later evolution is allowed; restoring pre-squash content or dropping
/// text ownership through a labelled/inverse revert is not delivery.
/// Keep the original anchor for review, evidence and executable-hook scope.
pub(crate) fn landed_batch_squash(
    task: &Task,
    repo: &Path,
    target: &str,
    receipt: Option<&str>,
) -> Option<String> {
    let batch = task.deliverables.integration_batch.as_ref()?;
    if !full_sha(&batch.base)
        || !full_sha(&batch.tip)
        || !full_sha(&batch.delivered_head)
        || task.deliverables.factory_branch_anchor.as_deref() != Some(batch.delivered_head.as_str())
        || !ancestor(repo, &batch.delivered_head, &batch.tip)
    {
        return None;
    }
    let expected = final_delta(repo, &batch.base, &batch.tip)?;
    let mut candidates = Vec::new();
    if let Some(receipt) =
        receipt.and_then(|receipt| resolve_task_commit_receipt_sha(repo, receipt).ok())
    {
        candidates.push(receipt);
    }
    for reference in [target.to_string(), format!("origin/{target}")] {
        let Some(tip) = revision(repo, &reference) else {
            continue;
        };
        // The recorded base bounds the search to changes since batch cut.
        let range = format!("{}..{tip}", batch.base);
        if let Some(history) = git(repo, &["rev-list", "--first-parent", &range, "--"]) {
            candidates.extend(String::from_utf8(history).ok()?.lines().map(str::to_string));
        }
    }
    let mut seen = std::collections::HashSet::new();
    for candidate in candidates {
        if !seen.insert(candidate.clone())
            || !commit_is_merged_into_parent(repo, &candidate, target)
        {
            continue;
        }
        let Some(parent) = revision(repo, &format!("{candidate}^1")) else {
            continue;
        };
        // A merge commit is an ordinary topology proof, not a squash receipt.
        if revision(repo, &format!("{candidate}^2")).is_some() {
            continue;
        }
        if final_delta(repo, &parent, &candidate).as_ref() == Some(&expected)
            && squash_content_survives(repo, &parent, &candidate, target, &expected)
        {
            return Some(candidate);
        }
    }
    None
}
