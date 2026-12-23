//! Delivery drop review and the anchored delivery-content gate.
use super::*;

/// A foreign task's ordinary commit can deliberately retire delivered lines.
/// Qualify immutable history first, then ask the same ownership walk which
/// qualified commit actually removed a live owner. Path touches alone grant
/// nothing, and a merge loss cannot be revived by a later ordinary edit.
pub(super) fn epic_anchor_supersession(
    task: &Task,
    children: &[Task],
    repo: &std::path::Path,
    anchor: &str,
    target: &str,
    paths: &[String],
) -> Option<(DeliveryContentPresence, String)> {
    let target = preferred_diff_target_ref(repo, target);
    let target = resolve_branch_sha(repo, &target)?;
    let parent = resolve_branch_sha(repo, &format!("{anchor}^1"))?;
    let history = crate::bounded_process::Command::new("git")
        .args(["log", "--ancestry-path", "--reverse",
            "--format=%H%x1f%P%x1f%s%x1e", &format!("{anchor}..{target}"), "--"])
        .current_dir(repo).measurement_output().ok()?;
    if !history.status.success() { return None; }
    let history = String::from_utf8(history.stdout).ok()?;
    let records: Vec<_> = history.split('\u{1e}').map(str::trim).filter(|s| !s.is_empty()).collect();
    let mut qualified = std::collections::BTreeMap::new();
    for record in records {
        let mut fields = record.splitn(3, '\u{1f}');
        let sha = fields.next()?;
        let parents = fields.next()?;
        let subject = fields.next()?;
        if parents.split_whitespace().count() != 1 { continue; }
        let named = message_claims_other_task(subject, Some(&task.id)).then(|| {
            subject.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .find(|word| message_claims_other_task(word, None))
                .map(str::to_ascii_lowercase)
        }).flatten();
        let owner = named.or_else(|| children.iter().find(|child| {
            child.id != task.id && child.status == TaskStatus::Closed
                && child.has_delivery_to_integrate()
                && child.deliverables.factory_branch_anchor.as_deref() == Some(sha)
        }).map(|child| child.id.clone()));
        if let Some(owner) = owner { qualified.insert(sha.to_string(), owner); }
    }
    if qualified.is_empty() { return None; }
    let retirements: Vec<_> = qualified.keys().cloned().collect();
    let mut evidence = std::collections::BTreeSet::new();
    let mut commits = Vec::new();
    for path in paths {
        let Some(DeliveryContentPresence::Superseded { commits: owners, .. }) =
            delivery_evolution::line_content_presence_with_retirements(
                repo, &parent, anchor, &target, path, &retirements).ok()?
        else { return None; };
        let mut attributed = false;
        for sha in owners {
            if let Some(owner) = qualified.get(&sha) {
                evidence.insert(format!("anchor superseded by {sha} ({owner})"));
                attributed = true;
            }
            if !commits.contains(&sha) { commits.push(sha); }
        }
        if !attributed { return None; }
    }
    Some((DeliveryContentPresence::Superseded { paths: paths.to_vec(), commits },
        format!("{}; later task's single-parent rewrite, not merge-resolution loss",
            evidence.into_iter().collect::<Vec<_>>().join("; "))))
}

/// An epic must prove the child's delivery, not just the first-parent
/// imports of its target-sync merge. Use the same attributed history and
/// exact final-blob recovery as child close when that history is available.
/// Legacy anchors without task-attributed history retain their existing proof.
/// The recorded anchor is the only accepted snapshot: a reused live lane
/// cannot supply another task's final blob to this child's epic accounting.
pub fn epic_anchor_content_presence(
    task: &Task,
    children: &[Task],
    repo: &std::path::Path,
    anchor: &str,
    target: &str,
) -> (DeliveryContentPresence, Option<String>) {
    let audit = PromotionAudit::new();
    let (presence, note) = epic_anchor_content_presence_inner(task, children, repo, anchor, target);
    let note = if matches!(&presence, DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. }) {
        match (note, audit.note()) {
            (Some(note), Some(promotion)) => Some(format!("{note}; task {}: {promotion}", task.id)),
            (None, Some(promotion)) => Some(format!("task {}: {promotion}", task.id)),
            (note, None) => note,
        }
    } else {
        note
    };
    (presence, note)
}

pub(super) fn epic_anchor_content_presence_inner(
    task: &Task,
    children: &[Task],
    repo: &std::path::Path,
    anchor: &str,
    target: &str,
) -> (DeliveryContentPresence, Option<String>) {
    let shipped_target = shipped_delivery_content_target(repo, anchor, target);
    let target = shipped_target.as_deref().unwrap_or(target);
    let identity = TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: Vec::new(),
        start_base: None,
        task_id: Some(task.id.clone()),
        known_commits: vec![anchor.to_string()],
    };
    let owners = std::iter::once(task.id.as_str())
        .chain(children.iter().map(|child| child.id.as_str()))
        .collect::<Vec<_>>();
    if let Some((presence, note)) = delivery_landed_whole(repo, anchor, target, &identity, &owners) {
        return (presence, Some(note));
    }
    let presence = if git_commit_parent_count(repo, anchor) >= 2 {
        task_attribution::merge_tip_content_presence(repo, target, anchor, None, &identity, None)
            .unwrap_or_else(|| delivery_content_presence_in_parent(repo, anchor, target, &owners))
    } else {
        delivery_content_presence_in_parent(repo, anchor, target, &owners)
    };
    let DeliveryContentPresence::Dropped { paths } = &presence else {
        return (presence, None);
    };
    let (note, unpromoted) = without_promoted_changelog_fragments(repo, anchor, target, paths.clone(), &owners);
    note.into_iter().for_each(PromotionAudit::record);
    let (note, unpromoted) = without_promoted_doc_fragments(repo, anchor, target, unpromoted, &owners);
    note.into_iter().for_each(PromotionAudit::record);
    if unpromoted.is_empty() {
        return (DeliveryContentPresence::Present { paths: paths.clone() }, None);
    }
    let presence = DeliveryContentPresence::Dropped { paths: unpromoted };
    let DeliveryContentPresence::Dropped { paths } = &presence else {
        return (presence, None);
    };
    // cas-2ea6: the history-derived ledger is judged by regeneration.
    // Supervisor decision (cas-7f95): an epic close also accounts for its
    // children's changelog fragments.
    let (ledger_note, remaining) = without_regenerated_history(repo, anchor, target, paths.clone());
    if remaining.is_empty() {
        return (DeliveryContentPresence::Present { paths: paths.clone() }, ledger_note);
    }
    let presence = if ledger_note.is_some() {
        DeliveryContentPresence::Dropped { paths: remaining }
    } else {
        presence
    };
    let DeliveryContentPresence::Dropped { paths } = &presence else {
        return (presence, None);
    };
    let joined = |note: Option<String>| match (note, ledger_note.clone()) {
        (Some(note), Some(ledger)) => Some(format!("{note}; {ledger}")),
        (note, ledger) => note.or(ledger),
    };
    if let Some((commits, note)) = accepted_epic_delivery_drop_review(task, repo, anchor, target, paths) {
        return (DeliveryContentPresence::Superseded { paths: paths.clone(), commits }, joined(Some(note)));
    }
    if let Some((commits, note)) = delivery_evolution::worktree_regeneration_supersession(repo, anchor, target, paths) {
        return (DeliveryContentPresence::Superseded { paths: paths.clone(), commits }, joined(Some(note)));
    }
    if let Some((presence, note)) = epic_anchor_supersession(task, children, repo, anchor, target, paths) {
        return (presence, joined(Some(note)));
    }
    match target_identical_delivered_paths(task, repo, anchor, target, None, &identity, paths, false) {
        Some((note, remaining)) if remaining.is_empty() => {
            (DeliveryContentPresence::Present { paths: paths.clone() }, joined(note))
        }
        Some((note, remaining)) => (DeliveryContentPresence::Dropped { paths: remaining }, joined(note)),
        None => (presence, joined(None)),
    }
}

/// Read only the task-specific decision emitted by the child close gate,
/// rather than treating a requested `reviewed-drop:` reason as acceptance.
/// Keep this same input in the persisted epic verdict key.
pub(super) fn accepted_delivery_drop_decisions(task: &Task) -> impl Iterator<Item = &str> {
    let prefix = format!("DECISION: reviewed delivery content supersession accepted for task {}; ", task.id);
    task.notes.lines().filter_map(move |line| {
        let line = line.trim();
        let line = line.strip_prefix('[')
            .and_then(|line| line.split_once("] ").map(|(_, decision)| decision))
            .unwrap_or(line);
        line.strip_prefix(prefix.as_str())
    })
}

/// GH #1401: acceptance is tied to the recorded delivery, its reviewed paths
/// and the named commits' final state. Recheck both the accepted target and
/// today's target; a stale decision cannot waive new or unrelated loss.
pub(super) fn accepted_epic_delivery_drop_review(
    task: &Task,
    repo: &std::path::Path,
    anchor: &str,
    target: &str,
    paths: &[String],
) -> Option<(Vec<String>, String)> {
    let prefix = format!("anchor={anchor}; target=");
    for decision in accepted_delivery_drop_decisions(task) {
        let Some((accepted_target, rest)) = decision.strip_prefix(prefix.as_str())
            .and_then(|rest| rest.split_once("; dropped paths: ")) else { continue };
        // The writer records an immutable full SHA, never a mutable ref.
        if accepted_target.len() != 40 || !accepted_target.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some((reviewed_paths, rest)) = rest.split_once("; superseding commits: ") else { continue };
        let Some((commits, narrative)) = rest.split_once("; supervisor review: ") else { continue };
        let reviewed_paths: Vec<String> = reviewed_paths.split(", ").map(str::to_owned).collect();
        if paths.iter().any(|path| !reviewed_paths.contains(path)) {
            continue;
        }
        let reason = format!("reviewed-drop: {commits} -- {narrative}");
        if !matches!(validated_delivery_drop_review(repo, anchor, accepted_target, &reviewed_paths, Some(&reason)), Ok(Some(_))) {
            continue;
        }
        let origin = format!("origin/{target}");
        let current_ref = if git_ref_exists(repo, &origin) && git_commit_is_ancestor(repo, anchor, &origin) {
            origin.as_str()
        } else {
            target
        };
        let Some(current_target) = resolve_branch_sha(repo, current_ref) else { continue };
        if !git_commit_is_ancestor(repo, accepted_target, &current_target) {
            continue;
        }
        if let Ok(Some(review)) = validated_delivery_drop_review(repo, anchor, target, &reviewed_paths, Some(&reason)) {
            return Some((commits.split(", ").map(str::to_owned).collect(),
                format!("accepted reviewed-drop: {review}")));
        }
    }
    None
}

/// cas-3f8c: name the delivered lines the target lacks, so a supervisor can
/// confirm a DELIVERY CONTENT DROPPED in seconds instead of diffing trees.
/// The delivery's own effect is measured against its first parent, or
/// against the target side of a worker's target-sync merge. Up to three
/// lines per path are shown, truncated. Empty when nothing can be named.
pub(super) fn dropped_line_samples(
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    paths: &[String],
) -> String {
    const PER_PATH: usize = 3;
    const MAX_CHARS: usize = 140;
    let git = |args: &[&str]| -> Option<String> {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo_path)
            .measurement_output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let base = if git_commit_parent_count(repo_path, anchor) >= 2 {
        format!("{anchor}^2")
    } else {
        format!("{anchor}^1")
    };
    let target = {
        let origin = format!("origin/{parent_branch}");
        if git_ref_exists(repo_path, &origin) && git_commit_is_ancestor(repo_path, anchor, &origin)
        {
            origin
        } else {
            parent_branch.to_string()
        }
    };
    let mut report = String::new();
    for path in paths {
        let Some(patch) = git(&[
            "diff",
            "--unified=0",
            "--no-renames",
            &base,
            anchor,
            "--",
            path,
        ]) else {
            continue;
        };
        let target_text = git(&["show", &format!("{target}:{path}")]).unwrap_or_default();
        let target_lines: std::collections::HashSet<&str> =
            target_text.lines().map(str::trim).collect();
        let missing: Vec<String> = task_attribution::hunk_lines(&patch)
            .filter_map(|(_, line)| line.strip_prefix('+'))
            .map(str::trim)
            .filter(|line| !line.is_empty() && !target_lines.contains(line))
            .take(PER_PATH)
            .map(|line| {
                let mut shown: String = line.chars().take(MAX_CHARS).collect();
                if line.chars().count() > MAX_CHARS {
                    shown.push('…');
                }
                format!("\n  {path}: `{shown}`")
            })
            .collect();
        for line in missing {
            report.push_str(&line);
        }
    }
    if report.is_empty() {
        report
    } else {
        format!(
            "\n\nDelivered line(s) not found verbatim on the target (first {PER_PATH} per path):{report}"
        )
    }
}

/// Only an authenticated supervisor's explicit content-drop review may
/// waive measured loss; ordinary risk waivers do not authorize it.
pub fn reviewed_delivery_drop_reason(reason: Option<&str>) -> Option<&str> {
    let review = reason?.trim().strip_prefix("reviewed-drop:")?.trim();
    (!review.is_empty()).then_some(review)
}

/// Narrative reviews alone cannot establish supersession. Resolve every named
/// commit, prove target reachability, and require first-parent path changes
/// whose resulting state survives on the target. A re-anchored delivery may
/// postdate the commits that superseded its earlier content (GH #1160).
/// The caller supplies a reason only after live supervisor authentication.
pub fn validated_delivery_drop_review(
    repo: &std::path::Path,
    anchor: &str,
    parent: &str,
    paths: &[String],
    reason: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(review) = reviewed_delivery_drop_reason(reason) else {
        return Ok(None);
    };
    let usage =
        "reviewed-drop: <superseding SHA>[,<SHA>...] -- <why the named paths were superseded>";
    let (commits, narrative) = review
        .split_once(" -- ")
        .filter(|(_, narrative)| !narrative.trim().is_empty())
        .ok_or_else(|| {
            format!("delivery review must name superseding commits: reason=\"{usage}\"")
        })?;
    let shipped_target = shipped_delivery_content_target(repo, anchor, parent);
    let parent = shipped_target.as_deref().unwrap_or(parent);
    let origin = format!("origin/{parent}");
    let target = if git_ref_exists(repo, &origin) && git_commit_is_ancestor(repo, anchor, &origin) {
        origin
    } else {
        parent.to_string()
    };
    let target =
        resolve_branch_sha(repo, &target).ok_or("delivery review target does not resolve")?;
    let anchor = resolve_branch_sha(repo, &format!("{anchor}^{{commit}}"))
        .ok_or("delivery review anchor does not resolve to a commit")?;
    if !git_commit_is_ancestor(repo, &anchor, &target) {
        return Err("delivery review anchor is not reachable on the target".into());
    }
    let mut covered = std::collections::HashSet::new();
    let mut resolved = Vec::new();
    for named in commits.split(',') {
        let sha = resolve_task_commit_receipt_sha(repo, named.trim())?;
        if sha == anchor || !git_commit_is_ancestor(repo, &sha, &target) {
            return Err(format!(
                "superseding commit `{sha}` must differ from anchor `{anchor}` and be reachable on target `{target}`"
            ));
        }
        let output = crate::bounded_process::Command::new("git")
            .args([
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                &format!("{sha}^1"),
                &sha,
                "--",
            ])
            .current_dir(repo)
            .measurement_output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!("cannot inspect superseding commit `{sha}`"));
        }
        let touched =
            String::from_utf8(output.stdout).map_err(|_| "superseding paths are not UTF-8")?;
        let affected: Vec<_> = paths
            .iter()
            .filter(|path| touched.split('\0').any(|touched| touched == path.as_str()))
            .collect();
        if affected.is_empty() {
            return Err(format!(
                "superseding commit `{sha}` does not touch any dropped path"
            ));
        }
        // Merely touching a path in old history is not supersession: the
        // named edit must establish its final target state. Comparing trees
        // also covers deletions/renames, file modes and binary content.
        let output = crate::bounded_process::Command::new("git")
            .args([
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                &sha,
                &target,
                "--",
            ])
            .args(affected.iter().map(|path| path.as_str()))
            .current_dir(repo)
            .measurement_output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "cannot compare superseding commit `{sha}` with target `{target}`"
            ));
        }
        let changed = String::from_utf8(output.stdout)
            .map_err(|_| "superseding comparison paths are not UTF-8")?;
        covered.extend(
            affected
                .into_iter()
                .filter(|path| !changed.split('\0').any(|changed| changed == path.as_str()))
                .cloned(),
        );
        if !resolved.contains(&sha) {
            resolved.push(sha);
        }
    }
    let uncovered: Vec<_> = paths
        .iter()
        .filter(|path| !covered.contains(*path))
        .cloned()
        .collect();
    if !uncovered.is_empty() {
        return Err(format!(
            "superseding commits do not cover final target state of dropped path(s): {}",
            uncovered.join(", ")
        ));
    }
    Ok(Some(format!(
        "anchor={anchor}; target={target}; dropped paths: {}; superseding commits: {}; supervisor review: {}",
        paths.join(", "),
        resolved.join(", "),
        narrative.trim()
    )))
}

/// cas-b412: a content proof that cannot decide (for example a fix committed
/// inside a merge resolution, cas-f2eb) is not evidence of loss, but it
/// still fails closed. A live registered supervisor who has inspected the
/// delivery may name the commits that carry it:
/// `reason="reviewed-content: <SHA>[,<SHA>...] -- <what was inspected>"`.
/// Each commit must be reachable on the target and be either the anchor
/// itself or a strict descendant of it (the commit that carried it onto the
/// target). Each must carry a non-empty first-parent diff. The caller supplies
/// a reason only after live supervisor authentication.
pub(super) fn validated_delivery_content_review(
    repo: &std::path::Path,
    anchor: &str,
    parent: &str,
    reason: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(review) = reason
        .and_then(|reason| reason.trim().strip_prefix("reviewed-content:"))
        .map(str::trim)
        .filter(|review| !review.is_empty())
    else {
        return Ok(None);
    };
    let usage = "reviewed-content: <delivery SHA>[,<SHA>...] -- <what was inspected>";
    let (commits, narrative) = review
        .split_once(" -- ")
        .filter(|(_, narrative)| !narrative.trim().is_empty())
        .ok_or_else(|| format!("content review must name delivery commits: reason=\"{usage}\""))?;
    let origin = format!("origin/{parent}");
    let target = if git_ref_exists(repo, &origin) && git_commit_is_ancestor(repo, anchor, &origin) {
        origin
    } else {
        parent.to_string()
    };
    let target =
        resolve_branch_sha(repo, &target).ok_or("content review target does not resolve")?;
    let anchor = resolve_branch_sha(repo, &format!("{anchor}^{{commit}}"))
        .ok_or("content review anchor does not resolve to a commit")?;
    if !git_commit_is_ancestor(repo, &anchor, &target) {
        return Err("content review anchor is not reachable on the target".into());
    }
    let mut resolved = Vec::new();
    for named in commits.split(',').map(str::trim).filter(|named| !named.is_empty()) {
        let sha = resolve_task_commit_receipt_sha(repo, named)?;
        if !git_commit_is_ancestor(repo, &anchor, &sha) || !git_commit_is_ancestor(repo, &sha, &target)
        {
            return Err(format!(
                "delivery commit `{sha}` must be anchor `{anchor}` or a descendant of it, and be \
                 reachable on target `{target}`"
            ));
        }
        let output = crate::bounded_process::Command::new("git")
            .args(["diff", "--name-only", "--no-renames", "-z", &format!("{sha}^1"), &sha, "--"])
            .current_dir(repo)
            .measurement_output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!("cannot inspect delivery commit `{sha}`"));
        }
        if output.stdout.iter().all(|byte| *byte == 0) {
            return Err(format!("delivery commit `{sha}` has an empty first-parent diff"));
        }
        if !resolved.contains(&sha) {
            resolved.push(sha);
        }
    }
    if resolved.is_empty() {
        return Err(format!("content review must name delivery commits: reason=\"{usage}\""));
    }
    Ok(Some(format!(
        "anchor={anchor}; target={target}; delivery commits: {}; supervisor review: {}",
        resolved.join(", "),
        narrative.trim()
    )))
}

pub(super) const DELIVERY_GATE_BUDGET: std::time::Duration = std::time::Duration::from_secs(35);

pub(super) fn delivery_gate_timeout(gate: &'static str, message: String) -> MergeStateGateOutcome {
    if let Some(receipt) = crate::tools::service::mutation_receipt::current() {
        let _ = receipt.close_gate_timeout.set(gate);
    }
    MergeStateGateOutcome::Unresolved(crate::gates::tag(gate, message))
}

/// Exact proof that a delivery landed whole, at a cost that does not grow with
/// its size. The merge that brought `anchor` onto the target must have the tree
/// Git's own merge of its two parents gives, so the landing dropped nothing,
/// and a delivered path no target commit has touched since is still delivered.
/// Only the touched paths (a release consumes every changelog fragment) are
/// measured line by line, over the delivery's net change. `None` proves nothing
/// either way and the caller makes the full measurement. That covers a delivery
/// holding a revert, only other tasks' commits or a sync that lost its content,
/// and a task the target already named before this landing, whose earlier
/// content this merge says nothing about.
fn delivery_landed_whole(
    repo: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    identity: &TaskCommitIdentity,
    owners: &[&str],
) -> Option<(DeliveryContentPresence, String)> {
    use super::content_presence::in_parent_target;
    use crate::delivery_identity::{changed_paths, merged_tree};
    let anchor = resolve_branch_sha(repo, &format!("{anchor}^{{commit}}"))?;
    let target = resolve_branch_sha(repo, &in_parent_target(repo, &anchor, parent_branch)?)?;
    let merges = crate::git_evidence::git_text(repo, &[
        "rev-list", "--first-parent", "--merges", "--parents", &format!("{anchor}..{target}"),
    ])?;
    let (landing, before) = merges.lines().find_map(|line| {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            [landing, before, merged] if merged == anchor => Some((landing, before)),
            _ => None,
        }
    })?;
    if resolve_branch_sha(repo, &format!("{landing}^{{tree}}"))? != merged_tree(repo, before, &anchor)? {
        return None;
    }
    let base = crate::git_evidence::git_text(repo, &["merge-base", before, &anchor])?;
    let messages = crate::git_evidence::git_text(repo, &["log", "--format=%B%x1e", &format!("{base}..{anchor}")])?;
    if messages.split('\u{1e}').any(delivery_evolution::is_revert_message)
        || !crate::git_evidence::git_text(repo, &["log", "-1", "--format=%H", "-i", "-F", "--grep", owners.first()?, &base])?.is_empty()
        || task_attribution::lane_commits_all_claim_other_tasks(repo, &anchor, &base, identity, None) != Some(false)
        || task_attribution::lane_merges_kept_content(repo, &base, &anchor, identity) != Some(true)
    {
        return None;
    }
    let delivered = changed_paths(repo, &base, &anchor)?;
    if delivered.is_empty() {
        return None;
    }
    // Every touch counts, so a path removed and recreated is not "unchanged".
    let since = crate::git_evidence::git_text(repo, &[
        "log", "--first-parent", "-m", "--no-renames", "--name-only", "-z", "--format=", &format!("{landing}..{target}"),
    ])?;
    let since: std::collections::HashSet<&str> = since.split('\0').map(str::trim).collect();
    // What the landing itself changed is what must still stand. Git merges an
    // edit into a file the target had renamed, so that can be a path the
    // delivery never named; the line measurement below could not follow it.
    let landed = changed_paths(repo, before, landing)?;
    if delivered.iter().any(|path| !landed.contains(path))
        || landed.iter().any(|path| since.contains(path.as_str()) && !delivered.contains(path))
    {
        return None;
    }
    let changed: Vec<String> = delivered.iter().filter(|path| since.contains(path.as_str())).cloned().collect();
    let presence = if changed.is_empty() {
        DeliveryContentPresence::Present { paths: delivered.clone() }
    } else {
        delivery_content_presence_on_target_for_paths(
            repo, &anchor, &target, Some(&changed), false, owners, ContentBoundary::Recorded(base),
        )
    };
    if !matches!(presence, DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. }) {
        return None;
    }
    let mut note = format!(
        "landing merge {landing} has exactly the tree Git's own merge of its parents gives, and {} of {} delivered path(s) are untouched since on {parent_branch} at {target}",
        delivered.len() - changed.len(), delivered.len(),
    );
    if !changed.is_empty() {
        note.push_str(&format!("; the rest passed the line measurement: {}", changed.join(", ")));
    }
    Some((presence, note))
}

// gate[G-56 close-after-merge integrity]: Delivery content presence (content dropped, unverifiable, timed out, review rejected)
pub fn anchored_delivery_content_gate(
    task: &Task,
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    content_window: Option<&TaskCommitReceiptWindow>,
    content_identity: &TaskCommitIdentity,
    commit_receipt: Option<&str>,
    supervisor_override_reason: Option<&str>,
) -> Option<MergeStateGateOutcome> {
    let _phase = crate::tools::service::mutation_receipt::phase("G-56");
    let _scope = epic_measurement::deadline().is_none()
        .then(|| epic_measurement::Scope::new(DELIVERY_GATE_BUDGET));
    let audit = PromotionAudit::new();
    let started = std::time::Instant::now();
    let outcome = anchored_delivery_content_gate_unbounded(
        task,
        repo_path,
        anchor,
        parent_branch,
        content_window,
        content_identity,
        commit_receipt,
        supervisor_override_reason,
    );
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let expired = epic_measurement::expired();
    tracing::info!(
        target: "cas::close",
        stage = "delivery_content_gate",
        task_id = %task.id,
        anchor = %anchor,
        elapsed_ms,
        expired,
        "cas-24d8: delivery content gate finished"
    );
    if expired {
        // An expired probe surfaces as an error, and some callers read an
        // error as dropped content. Never report a verdict measured past the
        // budget: refuse with the retry instead.
        return Some(delivery_gate_timeout("G-56", format!(
            "DELIVERY CONTENT CHECK TIMED OUT: proving task {}'s delivery {anchor} on {parent_branch} exhausted the remaining delivery proof budget ({elapsed_ms} ms in this check). No close or park was authorized. The time needed grows with the files delivered and the commits landed since, so a retry of a large delivery is likely to end the same way.",
            task.id
        )));
    }
    match (outcome, audit.note()) {
        (None | Some(MergeStateGateOutcome::Proceed), Some(note)) => {
            Some(MergeStateGateOutcome::ProceedWithNote(format!(
                "DECISION: delivery content accepted for task {}: {note}.", task.id
            )))
        }
        (Some(MergeStateGateOutcome::ProceedWithNote(note)), Some(promotion)) => {
            Some(MergeStateGateOutcome::ProceedWithNote(format!("{note}; {promotion}")))
        }
        (outcome, _) => outcome,
    }
}

// gate-audit[accepted_by]: close_task_with_dispositions_inner
// gate-audit[supervisor_override_reason]: input Delegates recorded review reasons to validated content-proof consumers; Git resolves delivery identity.
pub(super) fn anchored_delivery_content_gate_unbounded(
    task: &Task,
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
    content_window: Option<&TaskCommitReceiptWindow>,
    content_identity: &TaskCommitIdentity,
    commit_receipt: Option<&str>,
    supervisor_override_reason: Option<&str>,
) -> Option<MergeStateGateOutcome> {
    let shipped_target = shipped_delivery_content_target(repo_path, anchor, parent_branch);
    let parent_branch = shipped_target.as_deref().unwrap_or(parent_branch);
    let task_id = &task.id;
    // A supervisor-declined anchor is history, not this cycle's final tree.
    // A re-delivered merge container identical to the current target is an
    // exact snapshot; don't measure the rejected version inside its history.
    // Require the active anchor to be the live assigned tip, so serial work
    // cannot authorize an older task, and preserve unmerged/unknown failures.
    if crate::qa_batch::release_close::delivery_base(repo_path, anchor, parent_branch).is_none()
        && let Some(active) = resolve_branch_sha(repo_path, anchor)
        && let Some(assignee) = task.assignee.as_deref()
        && resolve_branch_sha(
            repo_path,
            &close_measured_factory_branch(repo_path, task, assignee),
        )
        .as_deref()
            == Some(active.as_str())
        && task
            .deliverables
            .historical_factory_branch_anchors
            .iter()
            .any(|old| old != &active && git_commit_is_ancestor(repo_path, old, &active))
    {
        let origin = format!("origin/{parent_branch}");
        let target = if git_commit_is_ancestor(repo_path, &active, &origin) {
            origin
        } else {
            parent_branch.to_string()
        };
        if git_commit_is_ancestor(repo_path, &active, &target)
            && let Some(tree) = resolve_branch_sha(repo_path, &format!("{active}^{{tree}}"))
            && resolve_branch_sha(repo_path, &format!("{target}^{{tree}}")) == Some(tree)
        {
            return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                "DECISION: current delivery anchor {active} for task {task_id} exactly matches {target}'s tree after supervisor recovery; declined anchors remain attribution history, not current content proof."
            )));
        }
    }
    if let Some((_, note)) = delivery_landed_whole(repo_path, anchor, parent_branch, content_identity, &[task_id]) {
        return Some(MergeStateGateOutcome::ProceedWithNote(format!(
            "DECISION: delivery content accepted for task {task_id}: {note}."
        )));
    }
    // cas-f7c8 / GH #819: a worker may merge the integration target into its
    // factory branch before handing it back. The resulting merge tip can have
    // no first-parent tree effect, so proving that tip alone rejects a
    // delivery whose task commits are present on the tip's first-parent side.
    // Attribute the non-merge task commits instead. A merge with no
    // task-attributed content remains Unknown and therefore fail-closed.
    // cas-01dc: an ordinary empty checkpoint also carries its preceding
    // task delivery. Prove that attributed range, never emptiness itself.
    let presence = if let Some((base, target)) = task_attribution::rebound_delivery_base(repo_path, parent_branch, anchor) {
        // GH #2168: the fresh lane's first parent is already target content,
        // not this task's delivery. A retained old start/receipt must not
        // charge that imported history to the rebound delivery.
        delivery_content_presence_on_target_for_paths(repo_path, anchor, &target, None, false, &[task_id], ContentBoundary::Recorded(base))
    } else if let Some(base) = crate::qa_batch::release_close::delivery_base(repo_path, anchor, parent_branch) {
        delivery_content_presence_from_base_on_target_for_task(repo_path, &base, anchor, anchor, parent_branch, task_id)
    } else if git_commit_parent_count(repo_path, anchor) >= 2
        || task_attribution::has_first_parent_tree_effect(repo_path, anchor) == Some(false)
    {
        task_attribution::merge_tip_content_presence(
            repo_path,
            parent_branch,
            anchor,
            content_window,
            content_identity,
            commit_receipt,
        )
        .unwrap_or_else(|| {
            if merge_only_delivery(repo_path, anchor, parent_branch)
                && git_commit_parent_count(repo_path, anchor) == 2
                && let Some(base) = resolve_branch_sha(repo_path, &format!("{anchor}^1"))
                && let Some(merged) = resolve_branch_sha(repo_path, &format!("{anchor}^2"))
                && task_attribution::lane_commits_all_claim_other_tasks(
                    repo_path, &base, &merged, content_identity, None,
                ) == Some(true)
                && let Some(tree) = crate::git_evidence::git_text(
                    repo_path, &["merge-tree", "--write-tree", &base, &merged],
                )
                && resolve_branch_sha(repo_path, &format!("{anchor}^{{tree}}")) == Some(tree)
            {
                return delivery_content_presence_on_target_for_paths(
                    repo_path, anchor, parent_branch, None, false, &[task_id], ContentBoundary::Recorded(base),
                );
            }
            DeliveryContentPresence::Unknown {
                reason: format!(
                    "delivery commit `{anchor}` has no task-attributed non-merge content commits with a tree effect"
                ),
            }
        })
    } else {
        task_attribution::ordinary_anchor_content_presence(repo_path, parent_branch, anchor, content_identity)
    };

    match presence {
        DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. } => {
            None
        }
        DeliveryContentPresence::Dropped { paths } => {
            // cas-2ea6: the history-derived ledger is judged by regeneration,
            // and its note rides on whichever check accepts the rest.
            let (ledger_note, paths) = without_regenerated_history(repo_path, anchor, parent_branch, paths);
            let with_ledger = |note: String| match &ledger_note {
                Some(ledger) if note.is_empty() => ledger.clone(),
                Some(ledger) => format!("{note}; {ledger}"),
                None => note,
            };
            if paths.is_empty() {
                return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                    "DECISION: delivery content accepted for task {task_id}: {}.",
                    with_ledger(String::new())
                )));
            }
            if let Some((_, note)) = delivery_evolution::worktree_regeneration_supersession(
                repo_path, anchor, parent_branch, &paths,
            ) {
                return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                    "DECISION: delivery content accepted for task {task_id}: {}.", with_ledger(note)
                )));
            }
            // cas-24d8: decide an artifacts-only drop by the cas-baf7 rule
            // before the byte-identity proof walks those bundles again.
            if let Some(note) = regenerated_artifact_drop_note(repo_path, anchor, &paths) {
                return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                    "DECISION: delivery content accepted for task {task_id}: {}.",
                    with_ledger(note)
                )));
            }
            let (identical, paths) = match target_identical_delivered_paths(
                task,
                repo_path,
                anchor,
                parent_branch,
                content_window,
                content_identity,
                &paths,
                true,
            ) {
                Some(proof) => proof,
                None => (None, paths),
            };
            if paths.is_empty() {
                return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                    "DECISION: delivery content accepted for task {task_id}: {}.",
                    with_ledger(identical.unwrap_or_default())
                )));
            }
            if let Some(note) = regenerated_artifact_drop_note(repo_path, anchor, &paths) {
                return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                    "DECISION: delivery content accepted for task {task_id}: {}.",
                    with_ledger(note)
                )));
            }
            // cas-0424: a path whose delivered patch still reverse-applies on
            // the target kept its effect, whatever a later merge added beside it.
            let (standing, paths) = delivered_patch_stands_on_target(repo_path, anchor, parent_branch, paths);
            if paths.is_empty() {
                return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                    "DECISION: delivery content accepted for task {task_id}: {}.",
                    with_ledger(format!("the delivered patch reverse-applies on {parent_branch} for {}", standing.join(", ")))
                )));
            }
            let (artifact_note, paths) = without_regenerated_artifacts(repo_path, paths);
            match validated_delivery_drop_review(
                repo_path,
                anchor,
                parent_branch,
                &paths,
                supervisor_override_reason,
            ) {
                Ok(Some(review)) => {
                    let review = match artifact_note {
                        Some(note) => format!("{review}; {note}"),
                        None => review,
                    };
                    return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                        "DECISION: reviewed delivery content supersession accepted for task {task_id}; {}",
                        with_ledger(review)
                    )));
                }
                Err(reason) => {
                    return Some(MergeStateGateOutcome::Reject(crate::gates::tag("G-56", format!(
                        "DELIVERY REVIEW REJECTED: {reason}"
                    ))));
                }
                Ok(None) => {}
            }
            Some(MergeStateGateOutcome::Reject(crate::gates::tag("G-56", format!(
                "⚠️ DELIVERY CONTENT DROPPED\n\n\
                 task close rejected: delivery anchor `{anchor}` is reachable from \
                 `{parent_branch}`, but its tree effect is absent from the current \
                 target tree. Reachability alone cannot prove delivery.\n\n\
                 Dropped path(s): {}{}\n\n\
                 Cassy measured the missing tree effect without a later replacement proof. \
                 Restore the missing delivery content on the assigned factory branch, \
                 commit it, and retry close. If the content was intentionally superseded, \
                 a live registered supervisor may close with supervisor_override=true \
                 (or operator_decision=<id> under an operator recovery decision) and \
                 reason=\"reviewed-drop: <superseding SHA>[,<SHA>...] -- <why>\"{}. \
                 Each named commit must differ from the anchor, be reachable on the \
                 target, and change dropped paths to their final target state. The \
                 commit may predate the anchor. The resolved commits, paths, and \
                 review are recorded.",
                paths.join(", "),
                dropped_line_samples(repo_path, anchor, parent_branch, &paths),
                // A concrete candidate: the latest target commit that changed
                // the dropped paths. The supervisor still reviews it.
                git_stdout_lines(repo_path, &[&["log", "-1", "--format=%H", parent_branch, "--"][..],
                    &paths.iter().map(String::as_str).collect::<Vec<_>>()[..]].concat())
                    .ok().and_then(|lines| lines.into_iter().next())
                    .filter(|sha| !sha.is_empty() && sha.as_str() != anchor)
                    .map(|sha| format!(", for example reason=\"reviewed-drop: {sha} -- <why>\""))
                    .unwrap_or_default(),
            ))))
        }
        DeliveryContentPresence::Unknown { reason } => {
            match validated_delivery_content_review(
                repo_path,
                anchor,
                parent_branch,
                supervisor_override_reason,
            ) {
                Ok(Some(review)) => {
                    return Some(MergeStateGateOutcome::ProceedWithNote(format!(
                        "DECISION: reviewed delivery content accepted for task {task_id} after \
                         an undecidable content proof ({reason}); {review}"
                    )));
                }
                Err(review_error) => {
                    return Some(MergeStateGateOutcome::Reject(crate::gates::tag("G-56", format!(
                        "DELIVERY REVIEW REJECTED: {review_error}"
                    ))));
                }
                Ok(None) => {}
            }
            Some(MergeStateGateOutcome::Reject(crate::gates::tag("G-56", format!(
                "⚠️ DELIVERY CONTENT UNVERIFIABLE\n\n\
                 task close rejected: delivery anchor `{anchor}` is reachable from \
                 `{parent_branch}`, but Cassy could not prove its tree effect is still \
                 present: {reason}.\n\n\
                 Reachability alone is not sufficient. Inspect the named delivery \
                 commit and target tree for task {task_id}, then retry. If the \
                 delivery is verifiably on the target (for example a fix committed \
                 inside a merge resolution), a live registered supervisor may close \
                 with supervisor_override=true reason=\"reviewed-content: \
                 <delivery SHA>[,<SHA>...] -- <what was inspected>\". Each named \
                 commit must be the anchor or a descendant of it, be reachable on \
                 the target, and carry a non-empty diff. The resolved commits and \
                 review are recorded."
            ))))
        }
    }
}

/// Choose the content-proof anchor for a parked delivery. The immutable
/// parked anchor remains the task's attribution boundary, but a descendant
/// factory tip that is already integrated is the final delivery a worker
/// actually submitted. Proving the old anchor in that shape mistakes the
/// task's own later correction for content loss.
///
/// A recycled branch cannot clear an older task: advancing to the live tip is
/// allowed only when the recorded anchor is its ancestor and that exact tip is
/// already reachable from the target. Unmerged serial work therefore keeps
/// the historical task-specific anchor and continues through the existing
/// fail-closed checks.
pub(super) fn delivery_content_anchor_at_close<'a>(
    repo_path: &std::path::Path,
    recorded_anchor: &'a str,
    factory_branch: &'a str,
    parent_branch: &str,
    validated_receipt: Option<&'a str>,
) -> &'a str {
    // GH #895 / GH #846: a target-sync merge can advance the factory tip
    // without changing the delivered file; a supervisor merge can later
    // advance that mutable ref again. The validated non-merge receipt is the
    // narrowest durable content anchor. Do not accept an arbitrary receipt:
    // callers first prove its topology, attribution, diff, and target content.
    if let Some(receipt) = validated_receipt
        && git_commit_parent_count(repo_path, receipt) < 2
        && commit_is_merged_into_parent(repo_path, receipt, parent_branch)
    {
        return receipt;
    }
    if git_ref_exists(repo_path, factory_branch)
        && git_commit_is_ancestor(repo_path, recorded_anchor, factory_branch)
        && commit_is_merged_into_parent(repo_path, factory_branch, parent_branch)
        && !merge_tip_contains_recorded_anchor(repo_path, factory_branch, recorded_anchor)
        && factory_branch != recorded_anchor
        && resolve_branch_sha(repo_path, factory_branch).as_deref() != Some(recorded_anchor)
    {
        factory_branch
    } else {
        recorded_anchor
    }
}


/// Backwards-compatible shim: evaluate the gate with no delivery-scoping
/// evidence (whole-branch semantics). Used by callers that have no close
/// request in hand (e.g. the `AwaitingMerge` delivery precheck) and by the
/// pre-cas-e74c unit tests.
#[cfg(any(test, feature = "test-support"))]
pub fn run_factory_branch_merge_gate(
    task: &Task,
    req: &TaskCloseRequest,
    parent_branch: &str,
    repo_path: &std::path::Path,
) -> MergeStateGateOutcome {
    run_factory_branch_merge_gate_with_attribution(
        task,
        req,
        parent_branch,
        repo_path,
        TaskCommitAttribution::default(),
    )
}
