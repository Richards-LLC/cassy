//! Delivery content presence on targets and in parents.
use super::*;

pub use super::regenerated_artifacts::release_generated_output;

/// Content-level delivery proof for one immutable commit against one exact
/// target history (cas-b278 / GH #324).
///
/// Ancestry only proves that `delivery_commit` occurs somewhere in the target
/// history. A later merge conflict resolution can remove its hunks while leaving that
/// ancestry permanently true. This check materializes `target_ref` into an
/// isolated temporary Git index and asks whether the delivery commit's
/// first-parent patch can be reverse-applied there. When nearby sibling work
/// makes that context-sensitive proof fail, zero-context added hunks provide
/// a second positive proof that the delivery's own lines survive. A failure
/// is classified by carrying delivery-owned line ranges through descendant
/// history. Ordinary replacements must survive to the current target; a
/// merge must retain ownership from a proven parent. Pure deletions, reverts,
/// unrelated duplicates, and stale-side resolutions cannot revive ownership.
/// This preserves the #324 conflict-resolution loss fence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryContentPresence {
    Present {
        paths: Vec<String>,
    },
    Superseded {
        paths: Vec<String>,
        commits: Vec<String>,
    },
    Dropped {
        paths: Vec<String>,
    },
    Unknown {
        reason: String,
    },
}

pub(super) fn reverse_delivery_patch_applies_to_tree(
    repo_path: &std::path::Path,
    delivery_parent: &str,
    delivery_commit: &str,
    target_tree: &str,
    only_paths: &[&str],
) -> Result<bool, String> {
    use crate::bounded_process::Command;

    let temp = tempfile::tempdir()
        .map_err(|error| format!("failed to create isolated target index: {error}"))?;
    let index_path = temp.path().join("target.index");
    let read_tree = Command::new("git")
        .args(["read-tree", target_tree])
        .current_dir(repo_path)
        .env("GIT_INDEX_FILE", &index_path)
        .measurement_output()
        .map_err(|error| format!("failed to materialize target tree `{target_tree}`: {error}"))?;
    if !read_tree.status.success() {
        return Err(format!(
            "Git could not materialize target tree `{target_tree}` (exit {})",
            read_tree.status
        ));
    }

    let mut patch_command = Command::new("git");
    patch_command.args([
        "diff",
        "--binary",
        "--full-index",
        "--no-renames",
        delivery_parent,
        delivery_commit,
        "--",
    ]);
    patch_command.args(only_paths);
    let patch = patch_command
        .current_dir(repo_path)
        .measurement_output()
        .map_err(|error| format!("failed to render the delivery patch: {error}"))?;
    if !patch.status.success() || patch.stdout.is_empty() {
        return Err(format!(
            "Git could not render the delivery patch (exit {})",
            patch.status
        ));
    }

    let patch_path = temp.path().join("delivery.patch");
    std::fs::write(&patch_path, &patch.stdout)
        .map_err(|error| format!("failed to store the delivery patch: {error}"))?;
    Command::new("git")
        .args([
            "apply",
            "--cached",
            "--reverse",
            "--check",
            "--whitespace=nowarn",
        ])
        .arg(&patch_path)
        .current_dir(repo_path)
        .env("GIT_INDEX_FILE", &index_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .measurement_status()
        .map(|status| status.success())
        .map_err(|error| format!("failed to verify the delivery patch: {error}"))
}

/// cas-0424: split G-56's dropped paths into those whose delivered patch still
/// reverse-applies on the target (`stand`) and the rest (still dropped).
///
/// The per-commit walk judges a path a target-sync merge also touched one task
/// commit at a time, so a later merge that only extended the file beside the
/// task's hunks reads as a drop. The delivery's own effect is the anchor's diff
/// against its delivery base, and Git reverse-applies that on the target tree.
/// Only a lane merged into the target by a merge commit qualifies (a
/// fast-forwarded anchor's base is its own parent, not the lane). The patch
/// must be non-empty and keep its modes, the path must not have been deleted
/// after the anchor, and the lane must carry no revert commit for it, so the
/// reverted-delivery fences keep their verdict. Any failure to prove leaves
/// the path dropped.
pub(super) fn delivered_patch_stands_on_target(
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    paths: Vec<String>,
) -> (Vec<String>, Vec<String>) {
    let Some(target) = in_parent_target(repo_path, anchor, parent_branch)
        .and_then(|target| resolve_branch_sha(repo_path, &target))
    else {
        return (Vec::new(), paths);
    };
    let Some(base) = (crate::qa_evidence::receipt_on_first_parent(repo_path, anchor, &target)
        == Some(false))
    .then(|| DeliveryIdentity::measure(repo_path, anchor, &target, None))
    .flatten()
    .map(|identity| identity.base) else {
        return (Vec::new(), paths);
    };
    let anchor = resolve_branch_sha(repo_path, &format!("{anchor}^{{commit}}"))
        .unwrap_or_else(|| anchor.to_string());
    let log = |range: String, flags: &[&str], path: &str| {
        let mut args = vec!["log", "--full-history", "--no-renames"];
        args.extend_from_slice(flags);
        args.extend([range.as_str(), "--", path]);
        crate::git_evidence::git_text(repo_path, &args)
    };
    paths.into_iter().partition(|path| {
        reverse_delivery_patch_applies_to_tree(repo_path, &base, &anchor, &target, &[path.as_str()])
            == Ok(true)
            && crate::delivery_identity::mode_effect_stands(
                repo_path, &base, &anchor, &target, path, path,
            ) == Ok(true)
            && log(format!("{anchor}..{target}"), &["--diff-filter=D", "--format=%H", "-1"], path)
                .is_some_and(|deleted| deleted.is_empty())
            && log(format!("{base}..{anchor}"), &["--format=%B%x1e"], path).is_some_and(|messages| {
                !messages.split('\x1e').any(delivery_evolution::is_revert_message)
            })
    })
}

pub(super) fn commit_changes_path(
    repo_path: &std::path::Path,
    commit: &str,
    path: &str,
) -> Result<bool, String> {
    let status = crate::bounded_process::Command::new("git")
        .args([
            "diff",
            "--quiet",
            "--no-renames",
            &format!("{commit}^1"),
            commit,
            "--",
            path,
        ])
        .current_dir(repo_path)
        .measurement_status()
        .map_err(|error| format!("failed to inspect `{path}` at `{commit}`: {error}"))?;
    match status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(format!(
            "Git could not inspect `{path}` at `{commit}` (exit {status})"
        )),
    }
}

pub fn delivery_content_presence_on_target(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    target_ref: &str,
) -> DeliveryContentPresence {
    delivery_content_presence_on_target_for_paths(repo_path, delivery_commit, target_ref, None, false, &[], ContentBoundary::Delivery)
}

pub fn delivery_content_presence_on_target_for_task(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    target_ref: &str,
    task_id: &str,
) -> DeliveryContentPresence {
    if let Some(base) = crate::qa_batch::release_close::delivery_base(repo_path, delivery_commit, target_ref) {
        return delivery_content_presence_from_base_on_target_for_task(
            repo_path, &base, delivery_commit, delivery_commit, target_ref, task_id,
        );
    }
    delivery_content_presence_on_target_for_paths(
        repo_path, delivery_commit, target_ref, None, false, &[task_id], ContentBoundary::Delivery,
    )
}

/// A release inventory binds the whole parked delivery range, including work
/// before its last commit. Reuse the verifier's content-continuity proof.
pub fn delivery_content_presence_from_base_on_target_for_task(
    repo: &std::path::Path,
    base: &str,
    anchor: &str,
    shipped: &str,
    target: &str,
    task_id: &str,
) -> DeliveryContentPresence {
    task_attribution::first_parent_delivery_content_presence(repo, base, anchor, shipped, target, task_id)
        .unwrap_or_else(|| DeliveryContentPresence::Unknown {
            reason: "delivery has no measurable task-owned first-parent content".into(),
        })
}

/// Generated-only losses still need real delivery evidence. Reuse the same
/// task-owned ranges as the content walk; a sync import or a zero-net red
/// control cannot supply that source evidence.
pub fn release_delivery_has_source(
    repo: &std::path::Path, base: &str, anchor: &str, task_id: &str,
) -> bool {
    !release_delivery_source_paths(repo, base, anchor, task_id).is_empty()
}

pub(super) fn release_delivery_source_paths(
    repo: &std::path::Path, base: &str, anchor: &str, task_id: &str,
) -> Vec<String> {
    let Some(ranges) = task_attribution::first_parent_delivery_ranges(repo, base, anchor, anchor, task_id) else { return Vec::new() };
    let Some(net) = delivery_git::text(repo, &["diff", "--name-only", "--no-renames", "-z", base, anchor, "--"]) else { return Vec::new() };
    let net: std::collections::HashSet<_> = net.split('\0').collect();
    ranges.into_iter().filter_map(|(_, paths, _)| paths).flatten().filter(|path| {
        net.contains(path.as_str()) && !path.starts_with("changelog.d/")
            && !release_generated_output(repo, path)
    }).collect()
}

/// GH #2026: for an anchor already on the release commit, the line walk also
/// reads later edits as drops: a sibling's merge resolution rewriting the
/// delivered lines, a rebuilt bundle, or the task's own sync merge resolving
/// an earlier draft. A dropped path is a real revert only when the task's
/// net range no longer changes it, a revert commit after the anchor touches
/// it, the target deleted it, or the target holds the pre-delivery content
/// again. Any other drop is evolution. A revert inside the delivered range
/// (the task's own, or a sibling's merged in) is already in the anchor's net
/// range and reverts nothing the release shipped (GH #2410, v4.53.0 cas-faa9).
/// A deletion that rides in the commit rewriting other source the delivery
/// shipped is evolution too (cas-7b48, v4.56.0 cas-8a96: a sibling replaced
/// the test and dropped its fixture logs); a delete-only commit stays a drop.
pub fn release_dropped_path_reverted(
    repo: &std::path::Path,
    base: &str,
    anchor: &str,
    target: &str,
    task_id: &str,
    path: &str,
) -> bool {
    use crate::bounded_process::Command;
    let git = |args: &[&str]| {
        Command::new("git").args(args).current_dir(repo).measurement_output().ok()
    };
    let text = |args: &[&str]| {
        git(args).filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
    };
    let exists = |rev: &str, file: &str| git(&["cat-file", "-e", &format!("{rev}:{file}")])
        .is_some_and(|output| output.status.success());
    if release_generated_output(repo, path) { return false; }
    let net_changes = git(&["diff", "--quiet", "--no-renames", base, anchor, "--", path])
        .is_some_and(|output| output.status.code() == Some(1));
    let deleted = exists(anchor, path) && !exists(target, path);
    let evolved_deletion = || {
        let range = format!("{base}..{target}");
        let log = text(&["log", "--full-history", "--no-renames", "--diff-filter=D", "--format=%H", &range, "--", path])?;
        let changed = text(&["diff-tree", "--no-commit-id", "--name-only", "-r", "--no-renames", "-z", log.lines().next()?])?;
        let shipped = release_delivery_source_paths(repo, base, anchor, task_id);
        Some(changed.split('\0').any(|other| other != path
            && shipped.iter().any(|owned| owned == other) && exists(target, other)))
    };
    if !net_changes || (deleted && !evolved_deletion().unwrap_or(false)) {
        return true;
    }
    let (Some(delivered), Some(history)) = (
        text(&["rev-list", &format!("{base}..{anchor}")]),
        text(&["log", "--full-history", "--no-renames", "--format=%H%x1f%B%x1e", &format!("{base}..{target}"), "--", path]),
    ) else {
        return true;
    };
    let imported_revert = history.split('\u{1e}').filter_map(|record| record.trim().split_once('\u{1f}'))
        .any(|(sha, message)| !delivered.lines().any(|commit| commit == sha)
            && delivery_evolution::is_revert_message(message));
    // The inverse patch applied in reverse is the delivery applied forward:
    // it applies only where the target again has the pre-delivery content.
    // A deleted path always does, so its revert is the revert commit alone.
    imported_revert || (!deleted && crate::delivery_identity::effect_stands(repo, anchor, base, target, path)
        .unwrap_or(true))
}

/// One release member's measured delivery: `(base, anchor, shipped, task_id)`
/// as `delivery_content_presence_from_base_on_target_for_task` takes them, or
/// no base for `delivery_content_presence_on_target_for_task`.
pub struct TaskDeliveryRange<'a> {
    pub base: Option<&'a str>,
    pub anchor: &'a str,
    pub shipped: &'a str,
    pub task_id: &'a str,
}

/// cas-0e29e: before a release judges its members one at a time, enumerate
/// every ordinary line walk their content presence will request on `target`
/// and walk each delivered path once, carrying every member's owners. The
/// per-member calls then read those answers. Walks that depend on an earlier
/// answer (a dropped path's resolution, task-cycle, rename or regeneration
/// proofs) cannot be enumerated here and still run when reached.
pub fn prewalk_task_deliveries(repo: &std::path::Path, target: &str, deliveries: &[TaskDeliveryRange<'_>]) {
    let mut requests = Vec::new();
    for delivery in deliveries {
        let (base, anchor) = match delivery.base {
            Some(base) => (Some(base.to_string()), delivery.anchor),
            None => (crate::qa_batch::release_close::delivery_base(repo, delivery.shipped, target), delivery.shipped),
        };
        let ranges = match base {
            Some(base) => task_attribution::first_parent_delivery_ranges(repo, &base, anchor, delivery.shipped, delivery.task_id),
            None => Some(vec![(delivery.shipped.to_string(), None, ContentBoundary::Delivery)]),
        };
        for (commit, paths, boundary) in ranges.into_iter().flatten() {
            requests.extend(line_requests(repo, &commit, target, paths.as_deref(), &boundary));
        }
    }
    delivery_evolution::prewalk_line_content_presence(repo, target, &requests);
}

/// cas-0e29e: a close measures each attributed task commit in its parent
/// branch separately (`delivery_content_presence_in_parent_leaving_artifacts`),
/// and every commit walked its paths through the same epic history. Walk each
/// `(path, target)` once for all of them first; the per-commit measurements
/// then read those answers.
pub(in super::super) fn prewalk_in_parent_deliveries(
    repo: &std::path::Path,
    commits: &[String],
    parent_branch: &str,
    carrier: &str,
    carries_source: &std::sync::OnceLock<bool>,
) {
    let mut by_target: std::collections::BTreeMap<String, Vec<_>> = Default::default();
    let requested = measure_in_parallel(commits, |commit| {
        let selected = match in_parent_artifact_split(repo, commit, parent_branch, carrier, carries_source) {
            None => None,
            Some((_, _, measured)) if measured.is_empty() => return None,
            Some((_, _, measured)) => Some(measured),
        };
        let target = in_parent_target(repo, commit, parent_branch)?;
        let requests = line_requests(repo, commit, &target, selected.as_deref(), &ContentBoundary::AttributedCommit);
        Some((target, requests))
    });
    for (target, requests) in requested.into_iter().flatten() {
        by_target.entry(target).or_default().extend(requests);
    }
    for (target, requests) in by_target {
        delivery_evolution::prewalk_line_content_presence(repo, &target, &requests);
    }
}

/// The ordinary line walks one `delivery_content_presence_on_target_for_paths`
/// call requests; none when its range is refused.
pub(super) fn line_requests(
    repo: &std::path::Path,
    commit: &str,
    target: &str,
    paths: Option<&[String]>,
    boundary: &ContentBoundary,
) -> Vec<delivery_evolution::LineRequest> {
    let Ok(range) = delivery_line_range(repo, commit, target, paths, boundary) else { return Vec::new() };
    range.paths.into_iter().map(|path| delivery_evolution::LineRequest {
        parent: range.base.clone(),
        delivery: range.source.clone(),
        path,
    }).collect()
}

pub fn delivery_content_presence_on_target_for_paths(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    target_ref: &str,
    selected_paths: Option<&[String]>,
    resolution_only: bool,
    owners: &[&str],
    boundary: ContentBoundary,
) -> DeliveryContentPresence {
    let presence = delivery_content_presence_on_target_for_paths_raw(
        repo_path,
        delivery_commit,
        target_ref,
        selected_paths,
        resolution_only,
        &boundary,
    );
    let DeliveryContentPresence::Dropped { paths } = presence else {
        return presence;
    };
    let remaining = crate::qa_batch::release_close::transformed_paths(
        repo_path, delivery_commit, target_ref, paths.clone(), owners,
    );
    // A release cut consumes per-task fragments after promoting their entries
    // into CHANGELOG.md. Apply that content-equivalence rule at the shared
    // target seam so close, merge and epic callers cannot disagree.
    let (note, remaining) = without_promoted_changelog_fragments(
        repo_path,
        delivery_commit,
        target_ref,
        remaining,
        owners,
    );
    if let Some(note) = note {
        PromotionAudit::record(note);
    }
    let (note, remaining) = without_promoted_doc_fragments(
        repo_path, delivery_commit, target_ref, remaining, owners,
    );
    if let Some(note) = note {
        PromotionAudit::record(note);
    }
    if remaining.is_empty() {
        DeliveryContentPresence::Present { paths }
    } else {
        DeliveryContentPresence::Dropped { paths: remaining }
    }
}

pub(super) fn delivery_line_range(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    target_ref: &str,
    selected_paths: Option<&[String]>,
    boundary: &ContentBoundary,
) -> Result<DeliveryIdentity, DeliveryContentPresence> {
    type Key = (std::path::PathBuf, String, String, Option<Vec<String>>, ContentBoundary);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<Key, DeliveryIdentity>>> = std::sync::OnceLock::new();
    let immutable = delivery_git::oid(delivery_commit) && delivery_git::oid(target_ref)
        && match boundary {
            ContentBoundary::Recorded(base) => delivery_git::oid(base),
            _ => true,
        };
    let key = (repo_path.to_path_buf(), delivery_commit.to_string(), target_ref.to_string(),
        selected_paths.map(<[String]>::to_vec), boundary.clone());
    let cache = CACHE.get_or_init(Default::default);
    if immutable && let Some(range) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return Ok(range);
    }
    let range = delivery_line_range_uncached(repo_path, delivery_commit, target_ref, selected_paths, boundary)?;
    if immutable && let Ok(mut cache) = cache.lock() {
        if cache.len() >= 4096 { cache.clear(); }
        cache.insert(key, range.clone());
    }
    Ok(range)
}

pub(super) fn delivery_line_range_uncached(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    target_ref: &str,
    selected_paths: Option<&[String]>,
    boundary: &ContentBoundary,
) -> Result<DeliveryIdentity, DeliveryContentPresence> {
    if !is_safe_git_refname(delivery_commit) || !is_safe_git_refname(target_ref)
        || matches!(boundary, ContentBoundary::Recorded(base) if !is_safe_git_refname(base)) {
        return Err(DeliveryContentPresence::Unknown {
            reason: "delivery commit or target ref is not safe to pass to Git".to_string(),
        });
    }
    let Some(mut identity) = DeliveryIdentity::for_content(repo_path, delivery_commit, target_ref, boundary) else {
        return Err(DeliveryContentPresence::Unknown {
            reason: format!("could not measure delivery `{delivery_commit}` against `{target_ref}`"),
        });
    };
    identity.paths.retain(|path| path != ".cas" && !path.starts_with(".cas/")
        && selected_paths.is_none_or(|selected| selected.contains(path)));
    if identity.paths.is_empty() {
        return Err(DeliveryContentPresence::Unknown {
            reason: format!("delivery commit `{delivery_commit}` has no measurable delivery tree effect"),
        });
    }
    Ok(identity)
}

pub(super) fn delivery_content_presence_on_target_for_paths_raw(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    target_ref: &str,
    selected_paths: Option<&[String]>,
    resolution_only: bool,
    boundary: &ContentBoundary,
) -> DeliveryContentPresence {
    let DeliveryIdentity { base: delivery_parent, source: delivery, target, paths, .. } =
        match delivery_line_range(repo_path, delivery_commit, target_ref, selected_paths, boundary) {
            Ok(range) => range,
            Err(unknown) => return unknown,
        };
    let delivery_commit = delivery.as_str();

    let mut dropped = Vec::new();
    let mut evolved = Vec::new();
    let mut commits = Vec::new();
    // cas-bdd2: each path's ownership walk is independent of the others.
    // Measure them concurrently, then decide in the original order: the first
    // path that cannot be measured still decides the answer, as before.
    let proofs = measure_in_parallel(&paths, |path| {
        let delivery_evolution::WalkProof { presence, target_path } = delivery_evolution::line_content_proof(
            repo_path, &delivery_parent, delivery_commit, &target, path, &[], resolution_only,
        )?;
        match presence {
            Some(proof @ (DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. })) => {
                crate::delivery_identity::mode_effect_stands(repo_path, &delivery_parent, delivery_commit, &target, path, &target_path)
                    .map(|stands| if stands { proof } else { DeliveryContentPresence::Dropped { paths: vec![path.clone()] } })
            }
            Some(proof) => Ok(proof),
            None => match crate::delivery_identity::effect_stands_at(repo_path, &delivery_parent, delivery_commit, &target, path, &target_path) {
                Ok(true) => Ok(DeliveryContentPresence::Present { paths: vec![path.clone()] }),
                Ok(false) => Ok(DeliveryContentPresence::Dropped { paths: vec![path.clone()] }),
                Err(reason) => Err(reason),
            },
        }
    });
    for (path, proof) in paths.iter().zip(proofs) {
        let proof = match proof {
            Ok(proof) => proof,
            Err(reason) => return DeliveryContentPresence::Unknown { reason },
        };
        match proof {
            DeliveryContentPresence::Present { .. } => {},
            DeliveryContentPresence::Dropped { .. } => dropped.push(path.clone()),
            DeliveryContentPresence::Superseded { commits: owners, .. } => {
                evolved.push(path.clone());
                for owner in owners { if !commits.contains(&owner) { commits.push(owner); } }
            },
            DeliveryContentPresence::Unknown { reason } => return DeliveryContentPresence::Unknown { reason },
        }
    }
    if !dropped.is_empty() { DeliveryContentPresence::Dropped { paths: dropped } }
    else if !evolved.is_empty() { DeliveryContentPresence::Superseded { paths: evolved, commits } }
    else { DeliveryContentPresence::Present { paths } }

}

/// cas-bdd2: run independent per-path proofs on scoped threads, each under
/// the caller's measurement deadline, and return the answers in input order.
/// Only the Git work overlaps; every decision stays sequential in the caller.
/// A panic in a proof is re-raised here, as it would have been inline.
pub(in super::super) fn measure_in_parallel<T, R>(items: &[T], measure: impl Fn(&T) -> R + Sync) -> Vec<R>
where
    T: Sync,
    R: Send,
{
    if items.len() <= 1 {
        return items.iter().map(measure).collect();
    }
    let deadline = epic_measurement::deadline();
    let promotion_notes = PromotionAudit::current();
    let reads = crate::git_evidence::ReadMemo::current();
    let width = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .clamp(1, 8);
    // Threads take the next item as they finish, so one slow path does not
    // hold up the rest.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut answers: Vec<Option<R>> = items.iter().map(|_| None).collect();
    std::thread::scope(|scope| {
        let (measure, next) = (&measure, &next);
        let running: Vec<_> = (0..width.min(items.len()))
            .map(|_| {
                let promotion_notes = promotion_notes.clone();
                let reads = reads.clone();
                scope.spawn(move || {
                    let _deadline = epic_measurement::Scope::inherit(deadline);
                    let _audit = PromotionAudit::inherit(promotion_notes);
                    let _reads = reads.as_ref().map(crate::git_evidence::ReadMemo::enter);
                    let mut mine = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(item) = items.get(index) else { break mine };
                        mine.push((index, measure(item)));
                    }
                })
            })
            .collect();
        for proofs in running {
            match proofs.join() {
                Ok(mine) => mine.into_iter().for_each(|(index, answer)| answers[index] = Some(answer)),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    answers.into_iter().map(|answer| answer.expect("every item was measured")).collect()
}

/// Retain the existing text ownership/revert fence for a batch squash.
/// Binary paths have no line proof; the batch guard compares their blobs.
pub(crate) fn squash_text_paths_survive(
    repo: &std::path::Path,
    parent: &str,
    squash: &str,
    target: &str,
    paths: &[String],
) -> bool {
    paths.iter().all(|path| matches!(
        delivery_evolution::line_content_presence(repo, parent, squash, target, path),
        Ok(None | Some(DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. }))
    ))
}

/// Verify delivery content on the authoritative parent view. Prefer the
/// remote-tracking target when it already contains the delivery commit;
/// otherwise use the local target. This preserves the existing local-merge
/// recovery while preventing a stale local checkout from overruling a
/// published target tree.
pub(crate) fn delivery_content_presence_in_parent(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    parent_branch: &str,
    owners: &[&str],
) -> DeliveryContentPresence {
    delivery_content_presence_in_parent_for_paths(
        repo_path, delivery_commit, parent_branch, None, false, owners, ContentBoundary::AttributedCommit,
    )
}

/// cas-bdd2: [`delivery_content_presence_in_parent`] for a commit inside a
/// delivery that carries source. Its regenerable build artifacts are left to
/// cas-baf7's rule, reported dropped as the callers already treat them,
/// instead of being walked line by line through every rebuilt epic commit;
/// only its other paths are measured. With nothing to leave, or when the
/// commit's paths cannot be listed, this is the ordinary measurement.
pub(in super::super) fn delivery_content_presence_in_parent_leaving_artifacts(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    parent_branch: &str,
    carrier: &str,
    carries_source: &std::sync::OnceLock<bool>,
    owners: &[&str],
) -> DeliveryContentPresence {
    let Some((paths, artifacts, measured)) =
        in_parent_artifact_split(repo_path, delivery_commit, parent_branch, carrier, carries_source)
    else {
        return delivery_content_presence_in_parent_for_paths(
            repo_path, delivery_commit, parent_branch, None, false, owners, ContentBoundary::AttributedCommit,
        );
    };
    let inner = (!measured.is_empty()).then(|| {
        delivery_content_presence_in_parent_for_paths(
            repo_path,
            delivery_commit,
            parent_branch,
            Some(&measured),
            false,
            owners,
            ContentBoundary::AttributedCommit,
        )
    });
    match inner {
        Some(DeliveryContentPresence::Unknown { reason }) => {
            DeliveryContentPresence::Unknown { reason }
        }
        Some(DeliveryContentPresence::Dropped { paths: dropped }) => DeliveryContentPresence::Dropped {
            paths: paths
                .into_iter()
                .filter(|path| artifacts.contains(path) || dropped.contains(path))
                .collect(),
        },
        _ => DeliveryContentPresence::Dropped { paths: artifacts },
    }
}

/// The commit's paths, those left to cas-baf7's rule and those measured, as
/// [`delivery_content_presence_in_parent_leaving_artifacts`] splits them; `None`
/// when it makes the ordinary measurement instead.
pub(super) fn in_parent_artifact_split(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    parent_branch: &str,
    carrier: &str,
    carries_source: &std::sync::OnceLock<bool>,
) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    let paths = crate::bounded_process::Command::new("git")
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &format!("{delivery_commit}^1"),
            delivery_commit,
            "--",
        ])
        .current_dir(repo_path)
        .measurement_output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .map(|path| String::from_utf8(path.to_vec()).ok())
                .collect::<Option<Vec<_>>>()
        })?;
    let (artifacts, measured): (Vec<_>, Vec<_>) = paths.iter().cloned().partition(|path| {
        artifact_left_to_regeneration_rule(repo_path, carrier, path, carries_source)
    });
    if artifacts.is_empty() || in_parent_target(repo_path, delivery_commit, parent_branch).is_none() {
        return None;
    }
    Some((paths, artifacts, measured))
}

/// A frozen epic may have shipped through staging and then main. Content
/// proof follows that downstream history, including later rewrites, without
/// retargeting the task. Both the anchor and the recorded epic tip must have
/// landed; arbitrary side branches and immutable review snapshots cannot
/// supply later content. Prefer origin so unpublished local work grants no
/// additional proof when a published integration ref exists.
pub(super) fn shipped_delivery_content_target(
    repo: &std::path::Path,
    anchor: &str,
    parent: &str,
) -> Option<String> {
    let branch = parent
        .strip_prefix("refs/remotes/origin/")
        .or_else(|| parent.strip_prefix("origin/"))
        .or_else(|| parent.strip_prefix("refs/heads/"))
        .unwrap_or(parent);
    if !branch.starts_with("epic/") {
        return None;
    }
    let recorded_ref = preferred_diff_target_ref(repo, branch);
    let recorded = resolve_branch_sha(repo, &recorded_ref)?;
    let mut target = recorded.clone();
    for integration in ["staging", "main"] {
        let reference = preferred_diff_target_ref(repo, integration);
        let Some(tip) = resolve_branch_sha(repo, &reference) else { continue };
        if tip != target
            && git_commit_is_ancestor(repo, &target, &tip)
            && git_commit_is_ancestor(repo, anchor, &tip)
        {
            target = tip;
        }
    }
    (target != recorded).then_some(target)
}

/// The parent ref [`delivery_content_presence_in_parent_for_paths`] measures
/// on: the remote branch when it holds the delivery, else the local one.
pub(super) fn in_parent_target(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    parent_branch: &str,
) -> Option<String> {
    if let Some(target) = shipped_delivery_content_target(repo_path, delivery_commit, parent_branch) {
        return Some(target);
    }
    let origin_parent = format!("origin/{parent_branch}");
    if git_ref_exists(repo_path, &origin_parent)
        && git_commit_is_ancestor(repo_path, delivery_commit, &origin_parent)
    {
        Some(origin_parent)
    } else if git_ref_exists(repo_path, parent_branch)
        && git_commit_is_ancestor(repo_path, delivery_commit, parent_branch)
    {
        Some(parent_branch.to_string())
    } else {
        None
    }
}

pub(super) fn delivery_content_presence_in_parent_for_paths(
    repo_path: &std::path::Path,
    delivery_commit: &str,
    parent_branch: &str,
    selected_paths: Option<&[String]>,
    resolution_only: bool,
    owners: &[&str],
    boundary: ContentBoundary,
) -> DeliveryContentPresence {
    let Some(target) = in_parent_target(repo_path, delivery_commit, parent_branch) else {
        return DeliveryContentPresence::Unknown {
            reason: format!(
                "delivery commit `{delivery_commit}` is not reachable from `{parent_branch}` or `origin/{parent_branch}`"
            ),
        };
    };
    delivery_content_presence_on_target_for_paths(
        repo_path,
        delivery_commit,
        &target,
        selected_paths,
        resolution_only,
        owners,
        boundary,
    )
}

pub(super) fn git_branch_name(repo_path: &std::path::Path) -> Option<String> {
    let output = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["branch", "--show-current"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!branch.is_empty()).then_some(branch)
}
