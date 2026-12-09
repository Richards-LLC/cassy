//! Shared task delivery attribution for close gates and their receipt display.
use super::*;

use std::collections::HashSet;
use std::path::Path;
use crate::bounded_process::Command;

#[derive(Debug)]
struct DeliveryRange {
    base: String,
    tip: String,
}

use super::delivery_git::text as git_text;

pub(crate) struct StartedDelivery {
    pub branch: String,
    pub commits: Vec<String>,
}

/// A supervisor's typed cancellation link transfers the predecessor's
/// recorded delivery, never arbitrary commits merely sharing a worker lane.
/// The current target is excluded so already-integrated history stays upstream.
pub(super) fn include_superseded_commits(
    repo: &Path,
    task: &Task,
    identity: &mut TaskCommitIdentity,
) -> Result<(), String> {
    let Some(target) = task.deliverables.work_target.as_ref() else { return Ok(()) };
    let Ok((primary, _)) = crate::mcp::tools::core::task::repo_context::git_layout(repo) else { return Ok(()) };
    let root = primary.join(".cas");
    if !root.join("cas.db").is_file()
        || !crate::mcp::tools::core::task::repo_context::repo_answers_to(&primary, &target.repo_selector)
    {
        return Ok(());
    }
    let store = crate::store::open_task_store_local(&root).map_err(|error| error.to_string())?;
    let target = preferred_diff_target_ref_for_delivery(repo, &target.target_branch, task.delivery_mode);
    for previous in store.list(Some(TaskStatus::Cancelled)).map_err(|error| error.to_string())? {
        if previous.id == task.id || !matches!(
            &previous.terminal_outcome,
            Some(cas_types::TaskTerminalOutcome::Cancelled { superseded_by: Some(id) }) if id == &task.id
        ) || !previous.deliverables.work_target.as_ref().is_some_and(|target|
            crate::mcp::tools::core::task::repo_context::repo_answers_to(&primary, &target.repo_selector))
        {
            continue;
        }
        let receipt = cas_store::get_latest_worker_delivery(&root, &previous.id)
            .ok().flatten().map(|(receipt, _)| receipt.commit_sha);
        let previous_identity = task_commit_identity(&previous, receipt);
        for anchor in &previous_identity.known_commits {
            if !matches!(anchor.len(), 40 | 64) || !anchor.bytes().all(|byte| byte.is_ascii_hexdigit())
                || resolve_branch_sha(repo, anchor).is_none()
            {
                continue;
            }
            let history = git_text(repo, &[
                "log", "-n", "201", "--format=%H%x1f%B%x1e", anchor, &format!("^{target}"), "--",
            ]).ok_or_else(|| format!("Cannot inspect superseded delivery {} at {anchor}.", previous.id))?;
            let records: Vec<_> = history.split('\u{1e}').map(str::trim)
                .filter(|record| !record.is_empty()).collect();
            if records.len() > 200 {
                return Err(format!("Superseded delivery {} exceeds the 200-commit attribution limit.", previous.id));
            }
            for record in records {
                let Some((sha, message)) = record.split_once('\u{1f}') else { continue };
                if (previous_identity.matches_known_commit(sha)
                    || (!subject_claims_another_task(message, &previous_identity)
                        && message_references_task(message, &previous.id)))
                    && !identity.superseded_commits.iter().any(|known| known == sha)
                {
                    identity.superseded_commits.push(sha.to_string());
                }
            }
        }
    }
    Ok(())
}

/// cas-f45f: the tips Cassy recorded in this task's delivery cycles (the
/// commit hook's own-branch commits and every park) are this task's commits
/// while they lead to an anchor the task still holds. That exact record
/// outranks a commit subject naming another task. A retired false park, no
/// longer under any held anchor, adds nothing (cas-255b), and an unreadable
/// store adds nothing, so attribution falls back to the subject rule.
pub(crate) fn include_cycle_anchors(repo: &Path, task: &Task, identity: &mut TaskCommitIdentity) {
    let held: Vec<String> = identity.known_commits.clone();
    if held.is_empty() {
        return;
    }
    let Some(target) = task.deliverables.work_target.as_ref() else { return };
    let Ok((primary, _)) = crate::mcp::tools::core::task::repo_context::git_layout(repo) else { return };
    let root = primary.join(".cas");
    if !root.join("cas.db").is_file()
        || !crate::mcp::tools::core::task::repo_context::repo_answers_to(&primary, &target.repo_selector)
    {
        return;
    }
    let Ok(cycles) = cas_store::delivery_cycles(&root, &task.id) else { return };
    for anchor in cycles.into_iter().flat_map(|cycle| cycle.anchors) {
        if !identity.matches_known_commit(&anchor)
            && held.iter().any(|tip| git_commit_is_ancestor(repo, &anchor, tip))
        {
            identity.known_commits.push(anchor);
        }
    }
}

pub(crate) fn started_delivery(
    repo: &Path,
    task: &Task,
) -> Result<Option<StartedDelivery>, String> {
    Ok(validated_started_delivery(repo, task)?.filter(|delivery| !delivery.commits.is_empty()))
}

/// Keep a validated boundary after integration empties the off-target graph.
/// QA still needs that baseline; absence checks use `started_delivery` above.
pub(super) fn validated_started_delivery(
    repo: &Path,
    task: &Task,
) -> Result<Option<StartedDelivery>, String> {
    let Some(start) = task.deliverables.factory_branch_start.as_ref() else {
        return Ok(None);
    };
    let Some(current_target) = task.deliverables.work_target.as_ref() else { return Ok(None); };
    // Linked factory checkouts may have no local project pin. The shared
    // primary repository still supplies their identity, as it does at start.
    let repository_matches = |root: &Path| {
        crate::mcp::tools::core::task::repo_context::repo_answers_to(
            root,
            &current_target.repo_selector,
        )
    };
    // Inherited identity proves repository membership, not checkout-local
    // attribution for an unnamed empty checkpoint.
    let checkout_identity_matches = repository_matches(repo)
        && (!crate::mcp::tools::core::task::repo_context::canonical_selector(
            &current_target.repo_selector,
        ).starts_with("project:")
            || crate::cloud::canonical_id_from_config_toml(&repo.join(".cas"))
                .is_some_and(|id| !id.trim().is_empty()));
    if !(checkout_identity_matches
        || crate::mcp::tools::core::task::repo_context::git_layout(repo)
            .is_ok_and(|(primary, _)| repository_matches(&primary)))
    {
        return Ok(None);
    }
    let refuse = |reason: &str| {
        format!(
            "DELIVERY BRANCH UNRESOLVED: task {}: {reason}.", task.id,
        )
    };
    let resolve = |branch: &str| {
        [branch.to_string(), format!("origin/{branch}")].into_iter()
            .find(|branch| is_safe_git_refname(branch) && git_ref_exists(repo, branch))
    };
    let branch = task.deliverables.parked_branch.as_deref().and_then(resolve).or_else(|| {
        if task.assignee.as_deref() == Some(start.assignee.as_str()) {
            resolve(&start.branch)
        } else {
            task.assignee.as_deref().and_then(|assignee| worker_task_branch_ref(repo, assignee, &task.id))
        }
    });
    let Some(branch) = branch else { return Ok(None); };
    let mut tip = resolve_branch_sha(repo, &format!("{branch}^{{commit}}"))
        .ok_or_else(|| refuse("the delivery tip cannot be read"))?;
    // GH #1442: once parked, the worker's next task may reuse the lane. The
    // immutable park anchor ends this delivery; in-progress anchors never
    // truncate WIP, and an anchor off this start or tip keeps the live tip.
    if matches!(task.status, TaskStatus::AwaitingMerge | TaskStatus::Closed)
        && let Some(anchor) = task.deliverables.factory_branch_anchor.as_deref()
        && git_commit_is_ancestor(repo, &start.base_sha, anchor)
        && git_commit_is_ancestor(repo, anchor, &tip)
    {
        tip = resolve_branch_sha(repo, &format!("{anchor}^{{commit}}"))
            .ok_or_else(|| refuse("the parked delivery cannot be read"))?;
    }
    let mut target = preferred_diff_target_ref_for_delivery(
        repo,
        &current_target.target_branch,
        task.delivery_mode,
    );
    // cas-985f: a worker told to merge the released trunk into its lane brings
    // in other tasks' already-released commits. They are upstream, not foreign.
    // cas-faa9: so is history from an earlier epic/train target of this task.
    if !git_ref_exists(repo, &target) {
        // GH #2307: a retired target whose delivered tip already sits on the
        // released trunk is measured there; otherwise name the way out.
        let trunk = (task.delivery_mode != cas_types::DeliveryMode::LocalMerge)
            .then(|| published_trunk_for_gone_target(repo, &current_target.target_branch, &[tip.as_str()]))
            .flatten()
            .ok_or_else(|| refuse(&format!(
                "its target `{}` no longer exists and the delivery is not on the released trunk. \
                 Restore that branch, or a supervisor retargets with `task action=update id={} \
                 proof_scope_fix=true target_branch=<trunk> reason=\"<approval>\"`",
                current_target.target_branch, task.id,
            )))?;
        target = preferred_diff_target_ref_for_delivery(repo, &trunk, task.delivery_mode);
    }
    let base = if git_commit_is_ancestor(repo, &start.base_sha, &tip) {
        start.base_sha.clone()
    } else {
        git_text(repo, &["merge-base", &target, &tip])
            .ok_or_else(|| refuse("the delivery and target have no readable common base"))?
    };
    let upstream: Vec<String> = released_trunk_ref(repo, &target).into_iter()
        .chain(gated_prior_target_refs(repo, &target, task))
        .map(|reference| format!("^{reference}"))
        .collect();
    let is_upstream = |sha: &str| {
        git_commit_is_ancestor(repo, sha, &target)
            || upstream.iter().any(|reference| git_commit_is_ancestor(repo, sha, &reference[1..]))
    };
    let mut identity = task_commit_identity(task, None);
    include_superseded_commits(repo, task, &mut identity)?;
    include_cycle_anchors(repo, task, &mut identity);
    let range = format!("{base}..{tip}");
    // Rebasing onto the target puts integrated ordinary commits on the lane
    // after the start base. They belong to the target, not this delivery.
    let lane_history = git_text(
        repo,
        &[
            "log",
            "--first-parent",
            "-n",
            "201",
            "--format=%H %P%x1f%B%x1e",
            &range,
            &format!("^{target}"),
        ]
        .into_iter()
        .chain(upstream.iter().map(String::as_str))
        .chain(["--"])
        .collect::<Vec<_>>(),
    )
    .ok_or_else(|| refuse("the lane history cannot be read"))?;
    let lane: Vec<_> = lane_history.split('\u{1e}').map(str::trim)
        .filter(|record| !record.is_empty()).collect();
    if lane.len() > 200 {
        return Err(refuse("the start-to-delivery range exceeds 200 commits"));
    }
    // Walk each unapproved side from its own tip. Excluding an approved
    // SHA globally would hide the same foreign work on a different parent.
    let mut sides = Vec::new();
    for record in &lane {
        let (metadata, _) = record.split_once('\u{1f}')
            .ok_or_else(|| refuse("the commit metadata cannot be read"))?;
        sides.extend(metadata.split_whitespace().skip(2)
            .filter(|parent| !identity.approved_merge_parents.iter().any(|sha| sha == *parent)));
    }
    sides.sort_unstable();
    sides.dedup();
    sides.retain(|parent| !is_upstream(parent));
    let side_history = if sides.is_empty() {
        String::new()
    } else {
        git_text(
            repo,
            &["log", "-n", "201", "--format=%H %P%x1f%B%x1e"]
                .into_iter()
                .chain(sides)
                .chain([format!("^{base}").as_str(), format!("^{target}").as_str()])
                .chain(upstream.iter().map(String::as_str))
                .chain(["--"])
                .collect::<Vec<_>>(),
        ).ok_or_else(|| refuse("the off-target history cannot be read"))?
    };
    let side = side_history.split('\u{1e}').map(str::trim).filter(|record| !record.is_empty());
    let records = lane.into_iter().map(|record| (true, record))
        .chain(side.map(|record| (false, record)));
    let mut seen = HashSet::new();
    let mut commits = Vec::new();
    for (on_lane, record) in records {
        let (metadata, message) = record
            .split_once('\u{1f}')
            .ok_or_else(|| refuse("the commit metadata cannot be read"))?;
        let mut metadata = metadata.split_whitespace();
        let sha = metadata
            .next()
            .ok_or_else(|| refuse("a commit id cannot be read"))?;
        if !seen.insert(sha) {
            continue;
        }
        if seen.len() > 200 {
            return Err(refuse("the start-to-delivery range exceeds 200 commits"));
        }
        if is_upstream(sha) {
            continue;
        }
        let parents: Vec<String> = metadata.map(str::to_owned).collect();
        let merged = parents.get(1..).unwrap_or_default();
        let approved_import = merged.iter().any(|parent| identity.approved_merge_parents.contains(parent));
        if !approved_import && !merged.is_empty() && merged.iter().all(|parent| is_upstream(parent))
        {
            continue;
        }
        if claims_another_task(repo, sha, message, &identity) {
            // cas-aa98: a no-code task delivers no commits, so the worker's
            // next task committing on this lane is that task's work, not
            // foreign work inside this delivery.
            if task.execution_note.as_deref() == Some("no-code") {
                continue;
            }
            let subject = message.trim().lines().next().unwrap_or("");
            return Err(refuse(&format!(
                "foreign commit {sha} ({subject}) follows the base. If this task should deliver \
                 that commit, a supervisor adopts it with `task action=request_changes` and \
                 `merge_source={sha}` in the reason"
            )));
        }
        if on_lane
            && (merged.is_empty()
                || !merge_brings_foreign_work(repo, &parents[0], merged, &target,
                    &upstream.iter().map(|reference| reference[1..].to_string()).collect::<Vec<_>>(), &identity))
            // The inherited repository identity can recover real WIP, but
            // cannot make an unnamed, unrecorded empty checkpoint task-owned.
            // Such metadata-only commits still need their own attribution.
            && (checkout_identity_matches
                || commit_is_task_attributable(repo, sha, &identity)
                || has_first_parent_tree_effect(repo, sha) == Some(true))
        {
            commits.push(sha.to_string());
        }
    }
    Ok(Some(StartedDelivery { branch, commits }))
}

/// A legacy start may name the previous task's lane, before the worker
/// switched to its own. An already-integrated, attributable receipt can
/// retire that stale boundary for close; it cannot rebind a live delivery or
/// waive any of the ordinary receipt/content/review gates.
/// The validated retirement is kept in memory with its original-base audit;
/// it may persist if a later gate refuses and saves the task. Retrying close
/// still runs every other gate against the immutable delivery evidence.
pub(super) fn recover_stale_start_for_integrated_receipt(
    repo: &Path,
    task: &mut Task,
    receipt: &str,
    lease_history: &[cas_store::LeaseHistoryEntry],
) -> bool {
    let Some(start) = task.deliverables.factory_branch_start.as_ref() else {
        return false;
    };
    let Some(target) = task.deliverables.work_target.as_ref() else {
        return false;
    };
    let started = started_delivery(repo, task);
    let oversized = started.as_ref().is_err_and(|reason| {
        reason.contains("start-to-delivery range exceeds 200 commits")
    });
    if target != &start.work_target
        || task.assignee.as_deref() != Some(start.assignee.as_str())
        || !crate::mcp::tools::core::task::repo_context::repo_answers_to(repo, &target.repo_selector)
        || !is_safe_git_refname(&start.branch)
        || !matches!(start.base_sha.len(), 40 | 64)
        || !start.base_sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        || (start.branch == crate::factory_isolation::worker_task_branch(&start.assignee, &task.id)
            && !oversized)
        || started.is_ok()
    {
        return false;
    }
    let Ok(receipt) = resolve_task_commit_receipt_sha(repo, receipt) else {
        return false;
    };
    let identity = task_commit_identity(task, None);
    if commit_claims_another_task(repo, &receipt, &identity) {
        return false;
    }
    let own_tip = worker_task_branch_ref(repo, &start.assignee, &task.id)
        .and_then(|branch| resolve_branch_sha(repo, &branch));
    // A large source graph is irrelevant only after proving this exact
    // delivery's tree landed as a squash. A rewritten base still refuses.
    if oversized && !own_tip.as_deref().is_some_and(|tip| {
        git_commit_is_ancestor(repo, &start.base_sha, tip)
            && task.deliverables.factory_branch_anchor.as_deref() == Some(tip)
            && target_reachable_squash_of(repo, tip, &receipt, &target.target_branch)
    }) {
        return false;
    }
    if own_tip.as_deref() != Some(receipt.as_str())
        && !commit_is_task_attributable(repo, &receipt, &identity)
    {
        return false;
    }
    fetch_parent_branch_best_effort(repo, &target.target_branch);
    let window = resolve_task_commit_receipt_window(task.created_at, lease_history, identity);
    // No supervisor override here: recovery itself needs actual integrated
    // content within this task's attributable work window.
    if validate_task_commit_receipt(repo, &receipt, &target.target_branch, &window).is_err() {
        return false;
    }
    let audit = format!(
        "[{}] DECISION: integrated commit_receipt {receipt} resolved task {} after delivery validation. \
         Retired stale start boundary {} at {}; no branch ref was moved. All normal close gates remain required.",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"), task.id, start.branch, start.base_sha,
    );
    task.deliverables.factory_branch_start = None;
    if !task.notes.is_empty() {
        task.notes.push_str("\n\n");
    }
    task.notes.push_str(&audit);
    true
}

fn references_foreign_task(message: &str, identity: &TaskCommitIdentity) -> bool {
    message
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| {
            word.get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cas-"))
                && word.get(4..).is_some_and(|id| {
                    (4..=8).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                && identity.task_id.as_deref() != Some(word)
        })
}

/// cas-f38ca / cas-f2eb: the subject line names the task that owns a
/// commit. One whose subject claims another task, and not this one, is that
/// task's work even when its body mentions this task as context ("workers on
/// cas-940f base on this").
fn subject_claims_another_task(message: &str, identity: &TaskCommitIdentity) -> bool {
    let subject = message.trim().lines().next().unwrap_or("");
    // Conventional task scopes/prefixes and trailing task annotations claim
    // ownership; a task named in explanatory prose after ':' is context.
    let prefix = subject.split_once(':').map_or(subject, |(prefix, _)| prefix);
    let mut trailing = subject.trim_end();
    let mut foreign_annotation = false;
    while let Some((rest, annotation)) = trailing.strip_suffix(')')
        .and_then(|text| text.rsplit_once('('))
        .or_else(|| trailing.strip_suffix(']').and_then(|text| text.rsplit_once('[')))
    {
        foreign_annotation |= references_foreign_task(annotation, identity);
        trailing = rest.trim_end();
    }
    !identity
        .task_id
        .as_deref()
        .is_some_and(|id| message_references_task(subject, id))
        && (references_foreign_task(prefix, identity)
            || foreign_annotation)
}

/// GH #1151: whether `commit` is another task's work under the subject rule
/// above. An unreadable commit is not shown to be foreign.
pub(crate) fn commit_claims_another_task(
    repo: &Path,
    commit: &str,
    identity: &TaskCommitIdentity,
) -> bool {
    is_safe_git_refname(commit)
        && git_text(repo, &["log", "-1", "--format=%B", commit, "--"])
            .is_some_and(|message| claims_another_task(repo, commit, &message, identity))
}

/// The subject rule yields to explicit authority: a cancelled predecessor's
/// successor link (cas-aacc) or a supervisor's `merge_source` grant. cas-8144:
/// the grant adopts the named commit and its ancestors whether they arrived by
/// merge or by fast-forward, so a lane moved onto a commit whose subject names
/// another task needs no rewrite or cancel-and-recreate. Descendants of the
/// grant are still judged by the subject rule.
fn claims_another_task(repo: &Path, sha: &str, message: &str, identity: &TaskCommitIdentity) -> bool {
    // cas-f45f: a commit Cassy recorded for this task is never another task's.
    !identity.matches_known_commit(sha)
        && subject_claims_another_task(message, identity)
        && !identity
            .approved_merge_parents
            .iter()
            .any(|source| git_commit_is_ancestor(repo, sha, source))
}

/// GH #1133, #1151: whether every commit `lane` holds beyond `target` (and
/// beyond `origin/<target>` when that exists) claims another task. An unnamed
/// commit may be this task's own work (cas-2387), so it answers `false`.
/// Artifact-only absence checks may also exclude a published upstream ref;
/// epic delivery accounting keeps its original target-only measurement.
/// `None` when Git cannot read the range or it is too large to judge.
pub(super) fn lane_commits_all_claim_other_tasks(
    repo: &Path,
    lane: &str,
    target: &str,
    identity: &TaskCommitIdentity,
    upstream: Option<&str>,
) -> Option<bool> {
    const LIMIT: usize = 200;
    if !is_safe_git_refname(lane) || !is_safe_git_refname(target) {
        return None;
    }
    // GH #1167: a checkout may track the target only on origin. Measure
    // against whichever exists; neither is unknowable (None).
    let origin_target = format!("origin/{target}");
    let local_target = git_ref_exists(repo, target);
    if !local_target && !git_ref_exists(repo, &origin_target) {
        return None;
    }
    let limit = (LIMIT + 1).to_string();
    let mut args = vec![
        "log".to_string(),
        "--no-merges".to_string(),
        "-n".to_string(),
        limit,
        "--format=%H%x1f%B%x1e".to_string(),
        lane.to_string(),
    ];
    if local_target {
        args.push(format!("^{target}"));
    }
    if git_ref_exists(repo, &origin_target) {
        args.push(format!("^{origin_target}"));
    }
    // Artifact-only work may sync published trunk for its report tooling.
    // That imported history is upstream, just as in the started-delivery walk.
    if let Some(upstream) = upstream {
        args.push(format!("^{upstream}"));
    }
    args.push("--".to_string());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let history = git_text(repo, &args)?;
    let records: Vec<&str> = history
        .split('\u{1e}')
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .collect();
    if records.len() > LIMIT {
        return None;
    }
    Some(records.iter().all(|record| {
        record
            .split_once('\u{1f}')
            .is_some_and(|(sha, message)| claims_another_task(repo, sha, message, identity))
    }))
}

/// cas-93db: what `branch`'s recent first-parent work claims, under the
/// subject rule above. Returns the first commit claiming this task, if any,
/// and the newest commit claiming only another task (its subject line), if
/// any, among the last 50 non-merge first-parent commits. `None` when Git
/// cannot read the branch.
pub(crate) fn branch_task_claims(
    repo: &Path,
    branch: &str,
    identity: &TaskCommitIdentity,
) -> Option<(Option<String>, Option<String>)> {
    let history = git_text(
        repo,
        &[
            "log",
            "--first-parent",
            "--no-merges",
            "-n",
            "50",
            "--format=%H%x1f%B%x1e",
            branch,
            "--",
        ],
    )?;
    let mut own = None;
    let mut foreign = None;
    for record in history.split('\u{1e}') {
        let Some((sha, message)) = record.trim().split_once('\u{1f}') else {
            continue;
        };
        if claims_another_task(repo, sha, message, identity) {
            if foreign.is_none() {
                let subject = message.trim().lines().next().unwrap_or("").trim();
                foreign = Some(format!("{} {subject}", &sha[..sha.len().min(9)]));
            }
        } else if own.is_none()
            && (identity.matches_known_commit(sha)
                || identity
                    .task_id
                    .as_deref()
                    .is_some_and(|id| message_references_task(message, id)))
        {
            own = Some(sha.to_string());
        }
    }
    Some((own, foreign))
}

/// cas-f2eb: a lane merge is task delivery only when everything it brings in
/// is this task's work. A merge that brings a commit claimed by another task,
/// or another lane's commit already on the target, imports someone else's
/// content: its first-parent diff is theirs. Unnamed commits off the target
/// stay attributable (a worker's own side branch). Unknowable Git state keeps
/// the merge, as before. GH #2163: an unnamed commit already on the released
/// trunk is upstream work too, like one on the target.
fn merge_brings_foreign_work(
    repo: &Path,
    first_parent: &str,
    merged_parents: &[String],
    target: &str,
    released: &[String],
    identity: &TaskCommitIdentity,
) -> bool {
    for parent in merged_parents {
        if identity.approved_merge_parents.contains(parent) {
            continue;
        }
        let exclude_first = format!("^{first_parent}");
        let exclude_target = format!("^{target}");
        let Some(brought) = git_text(
            repo,
            &[
                "log",
                "--no-merges",
                "--format=%H%x1f%B%x1e",
                parent,
                &exclude_first,
            ],
        ) else {
            return false;
        };
        let exclude_released: Vec<String> = released.iter().map(|reference| format!("^{reference}")).collect();
        let Some(off_target) = git_text(
            repo,
            &["rev-list", "--no-merges", parent, &exclude_first, &exclude_target]
                .into_iter()
                .chain(exclude_released.iter().map(String::as_str))
                .collect::<Vec<_>>(),
        ) else {
            return false;
        };
        let off_target: HashSet<&str> = off_target.lines().collect();
        for record in brought.split('\u{1e}') {
            let Some((sha, message)) = record.trim().split_once('\u{1f}') else {
                continue;
            };
            if identity.matches_known_commit(sha) {
                continue;
            }
            // cas-f45f (GH #1988): a supervisor grant adopts the named commit
            // and its ancestors here too, not only at the start-walk check.
            if claims_another_task(repo, sha, message, identity) {
                return true;
            }
            let named = identity
                .task_id
                .as_deref()
                .is_some_and(|id| message_references_task(message, id));
            if !named && !off_target.contains(sha) {
                return true;
            }
        }
    }
    false
}

/// Exclusions (`^ref`) for released trunk and immutable task-scoped imports
/// recorded by request_changes. Never infer authority from ordinary notes.
pub(super) fn upstream_refs(repo: &Path, target: &str, task: &Task) -> Vec<String> {
    let mut refs: Vec<String> = released_trunk_ref(repo, target)
        .map(|reference| format!("^{reference}"))
        .into_iter()
        .collect();
    refs.extend(gated_prior_target_refs(repo, target, task).into_iter().map(|reference| format!("^{reference}")));
    refs.extend(authorized_merge_parents(task).into_iter().map(|sha| format!("^{sha}")));
    refs
}

/// cas-faa9: refs of this task's earlier targets that are epic or release
/// train lanes. Their history passed that lane's gates, so a lane cut from
/// one (a briefed train, the predecessor after a G-100 retarget) carries
/// upstream, not foreign, work. An arbitrary branch name never qualifies:
/// the store must hold an epic that owns the lane, in the same repository.
pub(crate) fn gated_prior_target_refs(repo: &Path, target: &str, task: &Task) -> Vec<String> {
    let Some(current) = task.deliverables.work_target.as_ref() else { return Vec::new() };
    let target = target.strip_prefix("origin/").unwrap_or(target);
    let mut candidates: Vec<&str> = task.deliverables.prior_work_targets.iter()
        .chain(task.deliverables.factory_branch_start.as_ref().map(|start| &start.work_target))
        .filter(|prior| prior.repo_selector == current.repo_selector)
        .map(|prior| prior.target_branch.as_str())
        .filter(|branch| *branch != target && *branch != current.target_branch && is_safe_git_refname(branch))
        .collect();
    candidates.dedup();
    if candidates.is_empty() {
        return Vec::new();
    }
    let Ok((primary, _)) = crate::mcp::tools::core::task::repo_context::git_layout(repo) else { return Vec::new() };
    let root = primary.join(".cas");
    if !root.join("cas.db").is_file() {
        return Vec::new();
    }
    let Ok(store) = crate::store::open_task_store_local(&root) else { return Vec::new() };
    let mut refs = Vec::new();
    for branch in candidates {
        if !store.epic_for_branch(branch).ok().flatten().is_some_and(|epic| epic.task_type == TaskType::Epic) {
            continue;
        }
        let reference = preferred_diff_target_ref_for_delivery(repo, branch, task.delivery_mode);
        if git_ref_exists(repo, &reference) && !refs.contains(&reference) {
            refs.push(reference);
        }
    }
    refs
}

pub(super) fn authorized_merge_parents(task: &Task) -> Vec<String> {
    task.deliverables.authorized_merge_sources.iter().filter(|source| {
        Some(&source.work_target) == task.deliverables.work_target.as_ref()
            && !source.supervisor_id.trim().is_empty()
            && matches!(source.commit.len(), 40 | 64)
            && source.commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    }).map(|source| source.commit.to_ascii_lowercase()).collect()
}

/// GH #2307: the trunk branch that stands in for `target` once it is gone
/// locally and on origin and every `proof` commit already sits on the released
/// trunk. A missing branch alone is never evidence (cas-04c6).
pub(crate) fn published_trunk_for_gone_target(repo: &Path, target: &str, proof: &[&str]) -> Option<String> {
    let target = target.strip_prefix("origin/").unwrap_or(target);
    if proof.is_empty()
        || !is_safe_git_refname(target)
        || git_ref_exists(repo, &format!("refs/heads/{target}"))
        || git_ref_exists(repo, &format!("refs/remotes/origin/{target}"))
    {
        return None;
    }
    let released = released_trunk_ref(repo, target)?;
    proof.iter().all(|commit| git_commit_is_ancestor(repo, commit, &released)).then(|| {
        released.strip_prefix("refs/remotes/origin/").or_else(|| released.strip_prefix("refs/heads/"))
            .unwrap_or(&released).to_string()
    })
}

/// The ref whose history counts as released upstream for a lane bound to
/// `target`: `refs/remotes/origin/<trunk>` when it exists (cas-3d57: a local
/// trunk can be ahead of origin or moved by hand, so it never vouches for release), else
/// the local trunk in a repository without that remote ref. None when the
/// trunk is the target itself or unresolvable.
pub(crate) fn released_trunk_ref(repo: &Path, target: &str) -> Option<String> {
    let trunk = crate::mcp::tools::core::task::repo_context::resolve_default_branch(repo).ok()?;
    let target = target.strip_prefix("origin/").unwrap_or(target);
    if trunk == target || !is_safe_git_refname(&trunk) {
        return None;
    }
    [
        format!("refs/remotes/origin/{trunk}"),
        format!("refs/heads/{trunk}"),
    ]
    .into_iter()
    .find(|reference| git_ref_exists(repo, reference))
}

fn is_target_sync_merge(repo: &Path, merged_parents: &[String], target: &str) -> bool {
    !merged_parents.is_empty()
        && merged_parents.iter().all(|parent| {
            Command::new("git")
                .args(["merge-base", "--is-ancestor", parent, target])
                .current_dir(repo)
                .status()
                .is_ok_and(|status| status.success())
        })
}

/// Current-cycle commits and durably identified earlier-cycle commits share
/// the same epoch contract in selection and receipt validation.
pub(super) fn in_work_window(window: &TaskCommitReceiptWindow, epoch: i64, owned: bool) -> bool {
    epoch
        >= window
            .not_before
            .timestamp()
            .saturating_sub(COMMIT_RECEIPT_CLOCK_SKEW_SECS)
        || (owned
            && epoch
                >= window
                    .task_floor
                    .timestamp()
                    .saturating_sub(COMMIT_RECEIPT_CLOCK_SKEW_SECS))
}

/// Select first-parent delivery segments once for every close consumer.
/// Target-reachable history needs durable task identity. Unmerged history may
/// also use the lease window. A receipt expands through unnamed predecessors
/// in that window, stopping at another task or the task's time boundary.
fn task_delivery_ranges(
    repo: &Path,
    parent: &str,
    window: &TaskCommitReceiptWindow,
    tip: Option<&str>,
) -> Option<Vec<DeliveryRange>> {
    task_delivery_selection(repo, parent, window, tip, true).map(|selection| selection.ranges)
}

/// A no-delivery declaration requires no attributed commits, including
/// empty commits and changes later reverted to the original tree.
pub(super) fn has_delivery_commits(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    tip: &str,
) -> Option<bool> {
    task_delivery_ranges(repo, target, window, Some(tip)).map(|ranges| !ranges.is_empty())
}

/// The selected delivery ranges, plus whether a target-sync merge that would
/// otherwise have been selected was excluded (cas-2664 defect 7), or a merge
/// that brought another task's work (cas-f2eb). Empty
/// ranges with that flag set are a positive finding, "this task only brought
/// the target into its lane", not an attribution failure.
struct DeliverySelection {
    ranges: Vec<DeliveryRange>,
    excluded_target_sync: bool,
}

fn task_delivery_selection(
    repo: &Path,
    parent: &str,
    window: &TaskCommitReceiptWindow,
    tip: Option<&str>,
    include_unowned_unmerged: bool,
) -> Option<DeliverySelection> {
    if !is_safe_git_refname(parent) {
        return None;
    }
    let historical_receipt = tip.is_some() && window.supervisor_override_reason.is_some();
    let target = preferred_diff_target_ref(repo, parent);
    let released = released_trunk_ref(repo, parent);
    let tip = tip.unwrap_or("HEAD");
    let base = git_text(repo, &["merge-base", tip, &target])?;
    // GH #1382: an unmerged start base can carry the preceding task's UI.
    // Only unowned commits after the validated start belong to this cycle;
    // named/recorded earlier delivery commits keep their identity below.
    let start_exclusion = window.identity.start_base.as_ref().map(|base| format!("^{base}"));
    let unmerged_range = format!("{base}..{tip}");
    let mut unmerged_args = vec!["rev-list", "--first-parent", &unmerged_range];
    if let Some(exclusion) = start_exclusion.as_deref() {
        unmerged_args.push(exclusion);
    }
    let unmerged: std::collections::HashSet<String> = git_text(repo, &unmerged_args)?
        .lines()
        .map(str::to_owned)
        .collect();
    let mut history_args = vec![
        "log".to_string(),
        "--first-parent".into(),
        "--reverse".into(),
        "--format=%H%x1f%P%x1f%ct%x1f%B%x1e".into(),
    ];
    // An explicit supervisor override may adopt a delivery made before the
    // task existed. Keep that history visible when an identified receipt is
    // supplied; the receipt itself is still validated by the close gates.
    if !historical_receipt && let Some(since) = task_commit_receipt_since(window.task_floor) {
        history_args.push(format!("--since-as-filter={since}"));
    }
    history_args.push(tip.into());
    let history = git_text(
        repo,
        &history_args.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    struct Commit {
        sha: String,
        parent: String,
        epoch: i64,
        owned: bool,
        foreign: bool,
        merge: bool,
        /// Non-first parents of a merge commit.
        merged_parents: Vec<String>,
    }
    let commits: Vec<Commit> = history
        .split('\u{1e}')
        .filter_map(|record| {
            let fields: Vec<_> = record.trim().splitn(4, '\u{1f}').collect();
            if fields.len() != 4 {
                return None;
            }
            let sha = fields[0].to_string();
            let message = fields[3];
            let parents: Vec<&str> = fields[1].split_whitespace().collect();
            let owned = (historical_receipt && sha == tip)
                || window.identity.matches_known_commit(&sha)
                // A replacement can merge the recorded earlier delivery before
                // its latest lease. That merge still carries this task's work,
                // even when its subject only names the worker branches. Keep
                // the target-sync and foreign-import checks below (cas-2a80).
                || parents.iter().skip(1).any(|parent| window.identity.matches_known_commit(parent))
                || (window
                    .identity
                    .task_id
                    .as_deref()
                    .is_some_and(|id| message_references_task(message, id))
                    && !subject_claims_another_task(message, &window.identity));
            // Contextual mentions of a port's source task do not claim
            // ownership. Use the same subject/authorization fence as start.
            let foreign = !owned && claims_another_task(repo, &sha, message, &window.identity);
            Some(Commit {
                sha,
                parent: parents.first().copied().unwrap_or("").into(),
                epoch: fields[2].parse().ok()?,
                owned,
                foreign,
                merge: parents.len() > 1,
                merged_parents: parents.iter().skip(1).map(|parent| parent.to_string()).collect(),
            })
        })
        .collect();
    let floor = window
        .task_floor
        .timestamp()
        .saturating_sub(COMMIT_RECEIPT_CLOCK_SKEW_SECS);
    let mut excluded_target_sync = false;
    let mut selected: Vec<bool> = commits
        .iter()
        .map(|c| {
            let candidate = !c.parent.is_empty()
                && !c.foreign
                && (c.owned || (include_unowned_unmerged && unmerged.contains(&c.sha)))
                && (in_work_window(window, c.epoch, c.owned) || (historical_receipt && c.owned));
            // cas-2664 (7): a merge whose every non-first parent is already
            // on the target only brings the target into the lane; its tree
            // effect is other tasks' delivered content. Deselecting it also
            // splits the ranges, so no range spans the target content it
            // brought in. Only otherwise-selected merges cost a Git call.
            // cas-f2eb: likewise a merge that brings another task's work
            // (an epic tip the target does not hold yet, or main) imports
            // that work; only the task's own commits around it are delivery.
            let approved_import = c.merged_parents.iter()
                .any(|parent| window.identity.approved_merge_parents.contains(parent));
            if candidate
                && c.merge
                && ((!approved_import && is_target_sync_merge(repo, &c.merged_parents, &target))
                    || merge_brings_foreign_work(
                        repo,
                        &c.parent,
                        &c.merged_parents,
                        &target,
                        released.as_slice(),
                        &window.identity,
                    ))
            {
                excluded_target_sync = true;
                return false;
            }
            candidate
        })
        .collect();
    // The end of a delivery is an upper boundary, not its only commit.
    for i in (0..commits.len()).rev() {
        if !selected[i]
            || commits[i].merge
            || !window.identity.matches_known_commit(&commits[i].sha)
        {
            continue;
        }
        let mut j = i;
        while j > 0 {
            let previous = &commits[j - 1];
            if previous.parent.is_empty()
                || window.identity.start_base.as_deref() == Some(previous.sha.as_str())
                || previous.foreign
                || previous.merge
                || (!historical_receipt && previous.epoch < floor)
            {
                break;
            }
            selected[j - 1] = true;
            j -= 1;
        }
    }
    let mut ranges: Vec<DeliveryRange> = vec![];
    let mut contiguous = false;
    for (commit, selected) in commits.into_iter().zip(selected) {
        if selected {
            if contiguous {
                ranges.last_mut()?.tip = commit.sha;
            } else {
                ranges.push(DeliveryRange {
                    base: commit.parent,
                    tip: commit.sha,
                });
            }
        }
        contiguous = selected;
    }
    Some(DeliverySelection {
        ranges,
        excluded_target_sync,
    })
}

pub(super) fn reviewable(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
) -> Option<bool> {
    let ranges = task_delivery_ranges(repo, target, window, None)?;
    for range in ranges {
        let paths = git_text(
            repo,
            &["diff", "--name-only", &range.base, &range.tip, "--"],
        )?;
        if paths.lines().any(is_reviewable_path) {
            return Some(true);
        }
    }
    Some(false)
}

pub(super) fn violations(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    is_violation: &impl Fn(char) -> bool,
) -> Option<Vec<AdditiveOnlyViolation>> {
    let ranges = task_delivery_ranges(repo, target, window, None)?;
    let mut violations = vec![];
    for range in ranges {
        let statuses = git_text(
            repo,
            &["diff", "--name-status", &range.base, &range.tip, "--"],
        )?;
        violations.extend(retain_foreign_violations(
            repo,
            &range.base,
            &window.identity,
            parse_name_status_filtered(&statuses, is_violation),
        ));
    }
    Some(violations)
}

pub(super) fn diff_stat(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    receipt: Option<&str>,
) -> Option<TaskAttributedDiffStat> {
    let receipt = receipt
        .map(|receipt| resolve_task_commit_receipt_sha(repo, receipt))
        .transpose()
        .ok()?;
    let ranges = task_delivery_ranges(repo, target, window, receipt.as_deref())?;
    Some(TaskAttributedDiffStat {
        stat: ranges
            .iter()
            .map(|r| get_diff_stat_for_range(repo, &r.base, &r.tip))
            .filter(|stat| !stat.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        target_ref: preferred_diff_target_ref(repo, target),
        basis: "task delivery commits bounded by target and work window",
    })
}

/// Return the paths carried by the same task-attributed delivery ranges used
/// by the close diff stat. Risk proof must not fall back to an unrelated
/// branch-wide diff: a proof narrower than this set is a hard close failure.
pub(crate) fn paths(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    receipt: Option<&str>,
) -> Option<Vec<String>> {
    let ranges = range_bounds(repo, target, window, receipt)?;
    paths_from_ranges(repo, ranges.iter().map(|(base, tip)| (base.as_str(), tip.as_str())))
}

/// cas-2a65: the (base, tip) bounds of the same task-attributed delivery
/// ranges, so a gate can judge what this task's own segments introduced
/// (including a same-task predecessor merge) without crediting target-sync
/// or another task's merged work.
pub(crate) fn range_bounds(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    receipt: Option<&str>,
) -> Option<Vec<(String, String)>> {
    let receipt = receipt
        .map(|receipt| resolve_task_commit_receipt_sha(repo, receipt))
        .transpose()
        .ok()?;
    let ranges = task_delivery_ranges(repo, target, window, receipt.as_deref())?;
    Some(ranges.into_iter().map(|range| (range.base, range.tip)).collect())
}

/// cas-2d27: without a task delivery tip, a no-code supervisor close must
/// not adopt unclaimed work from the closing checkout merely because it is
/// unmerged and inside the task's clock window. Named/recorded task commits
/// remain visible, so a no-code declaration cannot erase real delivery.
pub(super) fn identified_paths(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
) -> Option<Vec<String>> {
    let selection = task_delivery_selection(repo, target, window, None, false)?;
    paths_from_ranges(repo, selection.ranges.iter().map(|range| (range.base.as_str(), range.tip.as_str())))
}

pub(super) fn paths_from_ranges<'a>(repo: &Path, ranges: impl IntoIterator<Item = (&'a str, &'a str)>) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    for (base, tip) in ranges {
        let changed = git_text(
            repo,
            &["diff", "--name-only", base, tip, "--"],
        )?;
        paths.extend(
            changed
                .lines()
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(ToOwned::to_owned),
        );
    }
    paths.sort();
    paths.dedup();
    Some(paths)
}

/// Reviewable paths from selected task ranges. An empty result is meaningful
/// when the task only merged history or changed whitespace/deletions.
pub(crate) fn qa_paths(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    receipt: Option<&str>,
) -> Option<Vec<String>> {
    let receipt = receipt
        .map(|receipt| resolve_task_commit_receipt_sha(repo, receipt))
        .transpose()
        .ok()?;
    let selection = task_delivery_selection(repo, target, window, receipt.as_deref(), true)?;
    let ranges = selection.ranges;
    if ranges.is_empty() {
        // GH #1037 / cas-2664: a task whose only candidate commit was a
        // target-sync merge delivered no reviewable content of its own. That
        // is an authoritative empty set; `None` would make the QA gate fall
        // back to the lane's whole range and charge the incoming files.
        return selection.excluded_target_sync.then(Vec::new);
    }
    let mut paths = Vec::new();
    for range in ranges {
        paths.extend(crate::qa_pass::delivery_content_paths(repo, &range.base, &range.tip).ok()?);
    }
    paths.sort();
    paths.dedup();
    Some(paths)
}

/// A creation timestamp alone cannot identify an integrated delivery's base:
/// the receipt clock-skew allowance may include an unrelated preceding commit.
/// Both QA gates retain multi-commit attribution only with a durable boundary.
pub(crate) fn has_recorded_delivery_boundary(
    task: &Task,
    history: &[cas_store::LeaseHistoryEntry],
) -> bool {
    task.deliverables.factory_branch_start.is_some()
        || task.deliverables.factory_branch_anchor.is_some()
        || !task.deliverables.historical_factory_branch_anchors.is_empty()
        || history.iter().any(|entry| {
            matches!(entry.event_type.as_str(), "claimed" | "transferred")
        })
}

/// The immutable baseline a scoped proof must be measured against: the first
/// parent of the earliest commit in this task's delivery.
///
/// This is deliberately the *same* selection that [`paths`] uses, because the
/// close gate derives the required proof targets from those paths. Computing
/// the base any other way lets the two disagree — which is exactly what
/// happened when the base came from `merge-base(HEAD, target)`: once the
/// supervisor merged the branch into the target before close, that merge-base
/// collapsed onto the delivery commit, the surface diff became empty, and the
/// receipt said `targets=none` while the gate still demanded real targets. No
/// honest run could satisfy both (cas-9c1e).
///
/// Unlike a merge-base against `HEAD`, this depends only on the target, the
/// task window and the receipt, so it does not move when the worktree is
/// rebased, when the branch is merged, or when the gate happens to inspect a
/// checkout parked on another branch.
pub(crate) fn delivery_base(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    receipt: Option<&str>,
) -> Option<String> {
    let receipt = receipt
        .map(|receipt| resolve_task_commit_receipt_sha(repo, receipt))
        .transpose()
        .ok()?;
    let ranges = task_delivery_ranges(repo, target, window, receipt.as_deref())?;
    let base = ranges.first()?.base.clone();
    (!base.is_empty()).then_some(base)
}

/// GH #1144: the delivery the QA gate judges when `receipt` is a batch squash.
///
/// Several tasks shipped as one squash give that commit every sibling's
/// files; its message also names this task, so attribution selected the whole
/// squash and charged a docs-only task for a sibling's UI. When the task has a
/// recorded delivery anchor that the receipt does not descend from, and the
/// receipt is a target-reachable single-parent commit whose own delta carries
/// every path of the anchor's attributed delivery, return the anchor. QA then
/// judges the task's own delivery, as the recorded integration-batch receipt
/// path already does. Anything else returns `None` and keeps the receipt.
pub(crate) fn squash_receipt_qa_anchor(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    task: &Task,
    receipt: Option<&str>,
) -> Option<String> {
    let receipt = resolve_task_commit_receipt_sha(repo, receipt?).ok()?;
    let anchor = task
        .deliverables
        .factory_branch_anchor
        .as_deref()
        .map(str::trim)
        .filter(|anchor| !anchor.is_empty())?;
    let anchor = resolve_task_commit_receipt_sha(repo, anchor).ok()?;
    if anchor == receipt
        || git_commit_is_ancestor(repo, &anchor, &receipt)
        || crate::git_evidence::git_commit_parent_count(repo, &receipt) != 1
        || !commit_is_merged_into_parent(repo, &receipt, target)
    {
        return None;
    }
    let own = paths(repo, target, window, Some(&anchor))?;
    let carried: HashSet<String> = git_text(
        repo,
        &["diff", "--name-only", &format!("{receipt}^1"), &receipt, "--"],
    )?
    .lines()
    .map(str::trim)
    .filter(|path| !path.is_empty())
    .map(ToOwned::to_owned)
    .collect();
    (!own.is_empty() && own.iter().all(|path| carried.contains(path))).then_some(anchor)
}

/// Snapshot proof can recover an integrated unnamed delivery from its recorded
/// sync anchor. Re-run the ordinary selection against that merge's immutable
/// target parent, before integration erased the off-target range. Keep the
/// same start/time/foreign-task fences and split ranges at imported baselines.
/// This is content evidence only; it does not broaden QA or receipt attribution.
fn final_snapshot_delivery_ranges(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    tip: &str,
) -> Option<Vec<DeliveryRange>> {
    let ranges = task_delivery_ranges(repo, target, window, Some(tip))?;
    if !ranges.is_empty() {
        return Some(ranges);
    }
    let tip = resolve_branch_sha(repo, &format!("{tip}^{{commit}}"))?;
    let target = preferred_diff_target_ref(repo, target);
    if !window.identity.matches_known_commit(&tip) || !git_commit_is_ancestor(repo, &tip, &target) {
        return Some(ranges);
    }
    let parents = git_text(repo, &["rev-list", "--parents", "-n", "1", &tip])?;
    let parents: Vec<_> = parents.split_whitespace().collect();
    let [_, first_parent, target_parent] = parents.as_slice() else {
        return Some(ranges);
    };
    // GH #2222/#2236: merging duplicate content can leave both parents
    // identical to the parked tree. Its target-parent delta is empty, but
    // the task's earlier content still lies after their common base. Require
    // both snapshots to match so a merge that drops one side's work cannot
    // claim this recovery. Ordinary range and content fences still apply.
    let comparison = if git_text(repo, &["diff", "--name-only", target_parent, &tip, "--"])?.is_empty() {
        if !git_text(repo, &["diff", "--name-only", first_parent, &tip, "--"])?.is_empty() {
            return Some(ranges);
        }
        git_text(repo, &["merge-base", first_parent, target_parent])?
    } else {
        target_parent.to_string()
    };
    // The recorded anchor binds the earlier cycle after a restart. Match the
    // merge-tip content proof's creation floor, keeping the immutable start
    // exclusion and foreign-task fences from ordinary range selection.
    let anchored_window = TaskCommitReceiptWindow {
        not_before: window.task_floor,
        ..window.clone()
    };
    task_delivery_ranges(repo, &comparison, &anchored_window, Some(&tip))
}

pub(super) fn final_snapshot_delivery_base(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    tip: &str,
) -> Option<String> {
    Some(
        final_snapshot_delivery_ranges(repo, target, window, tip)?
            .first()?
            .base
            .clone(),
    )
}

/// Shared candidate selection for whole-delivery and final-snapshot proof.
/// Preserve side-parent identity, foreign-subject and work-window rules.
fn attributed_content_commits(
    repo: &Path,
    tip: &str,
    window: &TaskCommitReceiptWindow,
    identity: &TaskCommitIdentity,
    ranges: &[DeliveryRange],
) -> Option<Vec<String>> {
    let mut commits = Vec::new();
    for range in ranges {
        let range = format!("{}..{}", range.base, range.tip);
        let range_commits = git_text(repo, &["rev-list", "--first-parent", "--reverse", &range])?;
        for commit in range_commits.lines().filter(|commit| !commit.is_empty()) {
            if !commits.iter().any(|known| known == commit) && !is_merge_commit(repo, commit) {
                commits.push(commit.to_string());
            }
        }
    }

    // A supervisor can put the task lane on the merge's second-parent
    // side. Its identified content still belongs to the task; restricting
    // attribution to first-parent history would silently omit that delivery.
    if let Some(id) = identity.task_id.as_deref() {
        let mut args = vec![
            "log".to_string(),
            "--no-merges".into(),
            "--reverse".into(),
            "--format=%H%x1f%ct%x1f%B%x1e".into(),
            "--fixed-strings".into(),
            format!("--grep={id}"),
        ];
        if let Some(since) = task_commit_receipt_since(window.task_floor) {
            args.push(format!("--since-as-filter={since}"));
        }
        args.push(tip.into());
        let history = git_text(repo, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
        for record in history.split('\u{1e}') {
            let fields: Vec<_> = record.trim().splitn(3, '\u{1f}').collect();
            if fields.len() != 3
                || !message_references_task(fields[2], id)
                || delivery_evolution::is_revert_message(fields[2])
            {
                continue;
            }
            // cas-f38ca: another lane's commit can mention this task as
            // context ("dep_add no longer strands cas-940f") and reach the
            // tip through a merge of the epic. Its subject names the task
            // that owns it; a body mention does not make its lines ours.
            if !identity.matches_known_commit(fields[0])
                && subject_claims_another_task(fields[2], identity)
            {
                continue;
            }
            let Ok(epoch) = fields[1].parse::<i64>() else {
                continue;
            };
            if in_work_window(window, epoch, true)
                && !commits.iter().any(|known| known == fields[0])
            {
                commits.push(fields[0].to_string());
            }
        }
    }

    Some(commits)
}

/// Exact snapshot recovery needs a surviving task-attributed path effect,
/// including side-parent authors, not an imported baseline. Delivery ranges
/// split at target-sync/foreign merges;
/// record their path baselines before crediting ordinary task-authored blobs.
/// Returning to any imported baseline removes the task effect even when that
/// baseline differs from the task's earliest spawn tree (cas-5f0b).
/// `None` is undecidable Git evidence and never authorizes recovery.
pub(super) fn final_path_snapshot_proven(
    repo: &Path,
    target: &str,
    window: &TaskCommitReceiptWindow,
    tip: &str,
    measured_target: &str,
    path: &str,
) -> Option<bool> {
    let snapshot = tree_path_blob(repo, tip, path)?;
    let ranges = final_snapshot_delivery_ranges(repo, target, window, tip)?;
    let mut authored_blobs = Vec::new();
    let mut imported_baselines = Vec::new();
    for range in &ranges {
        let history = git_text(repo, &["rev-list", "--first-parent", "--reverse", &format!("{}..{}", range.base, range.tip)])?;
        let mut path_commits = Vec::new();
        for commit in history.lines().filter(|commit| !commit.is_empty()) {
            if super::commit_changes_path(repo, commit, path).ok()? {
                path_commits.push(commit);
            }
        }
        if path_commits.is_empty() {
            continue;
        }
        let baseline = tree_path_blob(repo, &range.base, path)?;
        if !authored_blobs.contains(&baseline) && !imported_baselines.contains(&baseline) {
            imported_baselines.push(baseline);
        }
        for commit in path_commits {
            let message = git_text(repo, &["show", "-s", "--format=%B", commit])?;
            let ordinary_authored = !is_merge_commit(repo, commit)
                && !delivery_evolution::is_revert_message(&message);
            let blob = tree_path_blob(repo, commit, path)?;
            // Imported/reverted states never become task-owned baselines.
            if ordinary_authored && !imported_baselines.contains(&blob) && !authored_blobs.contains(&blob) {
                authored_blobs.push(blob.clone());
            }
        }
    }
    if imported_baselines.contains(&snapshot) {
        return Some(false);
    }
    // GH #1989: the current tree is authoritative for an authored final
    // snapshot. A dropping merge followed by restoration cannot make those
    // same bytes absent. Imported baselines and self-reverts still fail above.
    if authored_blobs.contains(&snapshot)
        && tree_path_blob(repo, measured_target, path)? == snapshot
    {
        return Some(true);
    }
    let mut commits = attributed_content_commits(repo, tip, window, &window.identity, &ranges)?;
    // A recorded sync can regenerate a bundle itself. Credit that new merge
    // output only for a task-authored artifact, never a parent/imported blob.
    // The normal ownership walk below must still prove it survives on target;
    // equality after an unrelated deletion/recreation cannot revive delivery.
    if snapshot.is_some()
        && !authored_blobs.is_empty()
        && super::regenerable_build_artifact(repo, path)
        && window.identity.matches_known_commit(tip)
    {
        let parents = git_text(repo, &["rev-list", "--parents", "-n", "1", tip])?;
        let parents: Vec<_> = parents.split_whitespace().collect();
        if let [_, first, second] = parents.as_slice()
            && tree_path_blob(repo, first, path)? != snapshot
            && tree_path_blob(repo, second, path)? != snapshot
        {
            commits.push(tip.to_string());
        }
    }
    for commit in commits {
        let message = git_text(repo, &["show", "-s", "--format=%B", &commit])?;
        if delivery_evolution::is_revert_message(&message)
            || !super::commit_changes_path(repo, &commit, path).ok()? {
            continue;
        }
        let parent = git_text(repo, &["rev-parse", &format!("{commit}^1")])?;
        let delivery_evolution::WalkProof { presence, target_path } =
            delivery_evolution::surviving_line_proof(repo, &parent, &commit, measured_target, path).ok()?;
        match presence {
            Some(DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. }) => return Some(true),
            None => {
                // Binary/deletion-only effects use the delivery identity's
                // effect proof, still bound to an attributed commit and final tree.
                if tree_path_blob(repo, &commit, path)? == snapshot
                    && crate::delivery_identity::effect_stands_at(repo, &parent, &commit, measured_target, path, &target_path).ok()? {
                    return Some(true);
                }
            }
            _ => {},
        }
    }
    Some(false)
}

/// Empty checkpoint commits preserve delivery history but supply no content
/// proof themselves. Unreadable trees remain unknown rather than empty.
pub(super) fn has_first_parent_tree_effect(repo: &Path, commit: &str) -> Option<bool> {
    if !is_safe_git_refname(commit) {
        return None;
    }
    if let Some(facts) = super::delivery_git::facts(repo, commit) {
        return (!facts.parents.is_empty()).then_some(!facts.paths.is_empty());
    }
    let trees = git_text(
        repo,
        &[
            "rev-parse",
            &format!("{commit}^{{tree}}"),
            &format!("{commit}^1^{{tree}}"),
        ],
    )?;
    let trees: Vec<_> = trees.lines().collect();
    match trees.as_slice() {
        [current, parent] => Some(current != parent),
        _ => None,
    }
}

/// Measure a parked delivery using only its own first-parent content commits.
/// Target-sync imports never become delivery obligations.
pub(super) fn first_parent_delivery_content_presence(
    repo: &Path, base: &str, anchor: &str, shipped: &str, target: &str, task_id: &str,
) -> Option<DeliveryContentPresence> {
    if !is_safe_git_refname(target) { return None; }
    let FirstParentDeliveryPlan { identity, ranges, clean, synced, synced_commits } =
        first_parent_delivery_plan(repo, base, anchor, shipped, task_id)?;
    if anchor != shipped {
        return Some(super::delivery_content_presence_on_target_for_paths(
            repo, shipped, target, ranges[0].1.as_deref(), false, &[task_id], ContentBoundary::Recorded(base.into()),
        ));
    }
    let clean_proof = (!clean.is_empty()).then(|| super::delivery_content_presence_on_target_for_paths(
        repo, anchor, target, Some(&clean), false, &[task_id], ContentBoundary::Recorded(base.into()),
    ));
    let synced_proof = if synced_commits.is_empty() { None } else {
        Some(merge_tip_content_presence_selected(
            repo, target, anchor, None, &identity, None, Some((synced_commits.as_slice(), synced.as_slice())),
        )?)
    };
    judge_presence(clean_proof, synced_proof, |paths| {
        paths.iter().all(|path| super::regenerable_build_artifact(repo, path))
            && super::delivery_source_paths(repo, anchor).is_some_and(|source| !source.is_empty())
    })
}

/// One immutable plan drives measurement and prewalk enumeration; synced or
/// foreign paths keep per-commit proof, while own-only paths use the net range.
struct FirstParentDeliveryPlan {
    identity: TaskCommitIdentity,
    ranges: Vec<(String, Option<Vec<String>>, ContentBoundary)>,
    clean: Vec<String>,
    synced: Vec<String>,
    synced_commits: Vec<String>,
}

pub(super) fn first_parent_delivery_ranges(
    repo: &Path, base: &str, anchor: &str, shipped: &str, task_id: &str,
) -> Option<Vec<(String, Option<Vec<String>>, ContentBoundary)>> {
    Some(first_parent_delivery_plan(repo, base, anchor, shipped, task_id)?.ranges)
}

fn first_parent_delivery_plan(
    repo: &Path, base: &str, anchor: &str, shipped: &str, task_id: &str,
) -> Option<FirstParentDeliveryPlan> {
    if [base, anchor, shipped].iter().any(|rev| !is_safe_git_refname(rev)) { return None; }
    let history = git_text(repo, &["rev-list", "--first-parent", "--no-merges", "--reverse", &format!("{base}..{anchor}")])?;
    super::delivery_git::prime(repo, &history.lines().map(str::to_string).collect::<Vec<_>>());
    let mut identity = TaskCommitIdentity {
        task_id: Some(task_id.into()), start_base: Some(base.into()), ..Default::default()
    };
    let (mut commits, mut foreign) = (Vec::new(), Vec::new());
    for commit in history.lines().filter(|commit| !commit.is_empty()) {
        let message = git_text(repo, &["show", "-s", "--format=%B", commit])?;
        let parent = git_text(repo, &["rev-parse", &format!("{commit}^1")])?;
        let has_content = match super::delivery_git::facts(repo, commit) {
            Some(facts) => facts.paths.iter().any(|path| path != ".cas" && !path.starts_with(".cas/")),
            None => !git_text(repo, &["diff", "--name-only", &parent, commit, "--", ".", ":(exclude).cas", ":(exclude).cas/**"])?.is_empty(),
        };
        if !has_content { continue; }
        if subject_claims_another_task(&message, &identity) { foreign.push(commit.to_string()); }
        else { commits.push(commit.to_string()); }
    }
    if commits.is_empty() { return None; }
    identity.known_commits = commits.clone();
    identity.known_commits.push(anchor.into());
    let mut paths = Vec::new();
    for commit in &commits {
        append_unique(&mut paths, changed_paths(repo, &format!("{commit}^1"), commit)?);
    }
    if anchor != shipped {
        // The squash has the exact source snapshot. Limit its comparison to
        // the task's own first-parent paths, excluding target-sync imports.
        return Some(FirstParentDeliveryPlan { identity, ranges: vec![
            (shipped.to_string(), Some(paths), ContentBoundary::Recorded(base.to_string())),
        ], clean: Vec::new(), synced: Vec::new(), synced_commits: Vec::new() });
    }
    // cas-2430: a path only the task's own commits touched is judged by its
    // net base..anchor effect, so a change the task itself reverted or
    // rewrote is not a loss. A path a target-sync merge also touched keeps
    // the per-commit proof: the sync's content is never the task's own
    // restoration (a delivery reverted on the target and re-merged by a
    // sync stays reverted).
    let mut synced = Vec::new();
    // A first-parent commit naming another task is not the task's own work
    // either, so the paths it touches keep the per-commit proof too.
    let merges = git_text(repo, &["rev-list", "--first-parent", "--merges", &format!("{base}..{anchor}")])?;
    for merge in merges.lines().filter(|merge| !merge.is_empty()).chain(foreign.iter().map(String::as_str)) {
        append_unique(&mut synced, changed_paths(repo, &format!("{merge}^1"), merge)?
            .into_iter().filter(|path| paths.contains(path)).collect());
    }
    let net = changed_paths(repo, base, anchor)?;
    let clean: Vec<String> = paths.iter()
        .filter(|path| !synced.contains(path) && net.contains(path)).cloned().collect();
    let synced_commits: Vec<String> = commits.iter().filter(|commit| {
        changed_paths(repo, &format!("{commit}^1"), commit)
            .is_some_and(|changed| changed.iter().any(|path| synced.contains(path)))
    }).cloned().collect();
    let mut ranges = Vec::new();
    if !clean.is_empty() {
        ranges.push((anchor.to_string(), Some(clean.clone()), ContentBoundary::Recorded(base.to_string())));
    }
    ranges.extend(synced_commits.iter().map(|commit| (commit.clone(), Some(synced.clone()), ContentBoundary::AttributedCommit)));
    Some(FirstParentDeliveryPlan { identity, ranges, clean, synced, synced_commits })
}

/// Join the net proof of the task's own-only paths with the per-commit proof
/// of synced paths. An unfinished proof leaves the delivery unknown. cas-baf7,
/// shared by close and release: rebuilt bundle output among the own-only
/// paths is not a revert when every other delivered path, and some source,
/// is proven (`rebuilt_bundles_only`).
fn judge_presence(
    clean: Option<DeliveryContentPresence>,
    synced: Option<DeliveryContentPresence>,
    rebuilt_bundles_only: impl Fn(&[String]) -> bool,
) -> Option<DeliveryContentPresence> {
    if clean.is_none() && synced.is_none() { return None; }
    if let Some(DeliveryContentPresence::Unknown { reason }) = [&clean, &synced].into_iter().flatten()
        .find(|proof| matches!(proof, DeliveryContentPresence::Unknown { .. }))
    {
        return Some(DeliveryContentPresence::Unknown { reason: reason.clone() });
    }
    // Per-commit drops of synced paths always stand.
    let clean = match clean {
        Some(DeliveryContentPresence::Dropped { paths }) if rebuilt_bundles_only(&paths) => {
            Some(DeliveryContentPresence::Present { paths: Vec::new() })
        }
        other => other,
    };
    Some(combine_presence(clean.into_iter().chain(synced).collect()))
}

fn changed_paths(repo: &Path, from: &str, to: &str) -> Option<Vec<String>> {
    if let Some(facts) = super::delivery_git::facts(repo, to)
        && facts.parents.first().is_some_and(|parent| parent == from) {
        return Some(facts.paths);
    }
    let changed = git_text(repo, &["diff", "--name-only", "--no-renames", "-z", from, to, "--"])?;
    Some(changed.split('\0').filter(|path| !path.is_empty()).map(str::to_string).collect())
}

/// Any drop wins, then any unknown, then any supersession.
fn combine_presence(proofs: Vec<DeliveryContentPresence>) -> DeliveryContentPresence {
    let (mut present, mut superseded, mut commits, mut dropped, mut unknown) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None);
    for proof in proofs {
        match proof {
            DeliveryContentPresence::Present { paths } => append_unique(&mut present, paths),
            DeliveryContentPresence::Superseded { paths, commits: by } => {
                append_unique(&mut superseded, paths);
                append_unique(&mut commits, by);
            }
            DeliveryContentPresence::Dropped { paths } => append_unique(&mut dropped, paths),
            DeliveryContentPresence::Unknown { reason } => { unknown.get_or_insert(reason); }
        }
    }
    if !dropped.is_empty() {
        DeliveryContentPresence::Dropped { paths: dropped }
    } else if let Some(reason) = unknown {
        DeliveryContentPresence::Unknown { reason }
    } else if !superseded.is_empty() {
        DeliveryContentPresence::Superseded { paths: superseded, commits }
    } else {
        DeliveryContentPresence::Present { paths: present }
    }
}

/// A rebound lane starts on the target and merges the old delivery as its
/// second parent. Find its fork with the target *before* integration: after
/// landing, merge-base(tip, target) is the tip itself. Only a target-first
/// merge qualifies; worker-first target-sync merges keep historical proof.
/// Returns the base and the immutable target used to establish it.
pub(super) fn rebound_delivery_base(repo: &Path, target: &str, tip: &str) -> Option<(String, String)> {
    let tip = resolve_branch_sha(repo, &format!("{tip}^{{commit}}"))?;
    let parents = git_text(repo, &["rev-list", "--parents", "-n", "1", &tip])?;
    let parents: Vec<_> = parents.split_whitespace().collect();
    let [_, first, _] = parents.as_slice() else { return None };
    let origin = format!("origin/{target}");
    let target = if git_ref_exists(repo, &origin) && git_commit_is_ancestor(repo, &tip, &origin) {
        origin
    } else { target.to_string() };
    let target = resolve_branch_sha(repo, &format!("{target}^{{commit}}"))?;
    let landings = git_text(repo, &[
        "rev-list", "--first-parent", "--ancestry-path", "--reverse", "--parents",
        &format!("{tip}..{target}"),
    ])?;
    let before = landings.lines().next()?.split_whitespace().nth(1)?;
    let base = git_text(repo, &["merge-base", &tip, before])?;
    (base == *first).then_some((base, target))
}

/// Prove a merge or empty checkpoint delivery from the task's attributed
/// content commits rather than from the tip itself.
///
/// A worker commonly merges the current integration target into its factory
/// branch before handing it back to the supervisor. That merge can have no
/// first-parent tree effect even though the worker's earlier task commits are
/// present on the merge's first-parent side. The merge tip is therefore an
/// attribution boundary, not delivery content. Reuse the task-window
/// selection above and validate every selected non-merge commit individually
/// against the authoritative target.
///
/// An explicit receipt is accepted as an additional candidate only when it is
/// a non-merge commit on the merge tip's first-parent history. The close path
/// validates that receipt's normal topology, timestamp, diff, and target
/// content predicates before calling this helper.
pub(super) fn merge_tip_content_presence(
    repo: &Path,
    target: &str,
    merge_tip: &str,
    window: Option<&TaskCommitReceiptWindow>,
    identity: &TaskCommitIdentity,
    validated_receipt: Option<&str>,
) -> Option<DeliveryContentPresence> {
    merge_tip_content_presence_selected(repo, target, merge_tip, window, identity, validated_receipt, None)
}

fn merge_tip_content_presence_selected(
    repo: &Path,
    target: &str,
    merge_tip: &str,
    window: Option<&TaskCommitReceiptWindow>,
    identity: &TaskCommitIdentity,
    validated_receipt: Option<&str>,
    explicit: Option<(&[String], &[String])>,
) -> Option<DeliveryContentPresence> {
    let explicit_commits = explicit.map(|(commits, _)| commits);
    let explicit_paths = explicit.map(|(_, paths)| paths);
    let full_tip = git_text(repo, &["rev-parse", &format!("{merge_tip}^{{commit}}")])?;
    let merge_tip = full_tip.as_str();
    let has_work_window = window.is_some();
    let fallback_window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::DateTime::from_timestamp(0, 0)?,
        task_floor: chrono::DateTime::from_timestamp(0, 0)?,
        basis: "task identity fallback",
        identity: identity.clone(),
    };
    let window = window.unwrap_or(&fallback_window);
    let first_parent_commits = git_text(
        repo,
        &["rev-list", "--first-parent", "--reverse", merge_tip],
    )?;
    let first_parent_commits = first_parent_commits
        .lines()
        .filter(|commit| !commit.is_empty())
        .collect::<Vec<_>>();

    let mut commits = match explicit_commits {
        Some(commits) => commits.to_vec(),
        None => {
            // Snapshot recovery needs a real work window: its anchored range
            // uses the window's creation floor, which the identity fallback
            // sets to the epoch, so it would claim any unnamed commit (cas-988f).
            let ranges = if has_work_window {
                final_snapshot_delivery_ranges(repo, target, window, merge_tip)?
            } else {
                task_delivery_ranges(repo, target, window, Some(merge_tip))?
            };
            attributed_content_commits(repo, merge_tip, window, identity, &ranges)?
        }
    };

    if let Some(receipt) = validated_receipt
        .and_then(|receipt| super::resolve_task_commit_receipt_sha(repo, receipt).ok())
        .filter(|receipt| {
            first_parent_commits
                .iter()
                .any(|commit| *commit == receipt.as_str())
        })
        .filter(|receipt| !is_merge_commit(repo, receipt))
        && !commits.iter().any(|commit| commit == &receipt)
    {
        commits.push(receipt);
    }

    // GH #1018: once the worker's target-sync merge lands, the ordinary
    // target-relative range is empty. An unnamed content commit on the
    // merge's first-parent side is still task work when it was made inside
    // this work cycle and contributes a path to the merge's tree beyond its
    // target-sync parent. The latter condition keeps an empty sync merge
    // from masquerading as delivery.
    if commits.is_empty() && has_work_window {
        let parents = git_text(repo, &["rev-list", "--parents", "-n", "1", merge_tip])?;
        let parents = parents.split_whitespace().collect::<Vec<_>>();
        if parents.len() >= 3 {
            let first = parents[1];
            let second = parents[2];
            let delivered_paths =
                git_text(repo, &["diff", "--name-only", second, merge_tip, "--"])?
                    .lines()
                    .map(str::to_owned)
                    .collect::<HashSet<_>>();
            if !delivered_paths.is_empty() {
                let base = git_text(repo, &["merge-base", first, second])?;
                let range = format!("{base}..{first}");
                let history = git_text(
                    repo,
                    &[
                        "log",
                        "--first-parent",
                        "--no-merges",
                        "--reverse",
                        "--format=%H%x1f%ct%x1e",
                        &range,
                    ],
                )?;
                for record in history.split('\u{1e}') {
                    let Some((sha, epoch)) = record.trim().split_once('\u{1f}') else {
                        continue;
                    };
                    let Ok(epoch) = epoch.trim().parse::<i64>() else {
                        continue;
                    };
                    // The recorded merge anchor binds this first-parent range
                    // to the task. A later administrative restart may move
                    // not_before past these unnamed commits, but cannot move
                    // the task's creation floor.
                    if epoch
                        < window
                            .task_floor
                            .timestamp()
                            .saturating_sub(COMMIT_RECEIPT_CLOCK_SKEW_SECS)
                    {
                        continue;
                    }
                    let parent = git_text(repo, &["rev-parse", &format!("{sha}^1")])?;
                    let paths = git_text(repo, &["diff", "--name-only", &parent, sha, "--"])?;
                    if paths.lines().any(|path| delivered_paths.contains(path)) {
                        commits.push(sha.to_string());
                    }
                }
            }
        }
    }

    let order = git_text(repo, &["rev-list", "--topo-order", "--reverse", merge_tip])?;
    let selected: HashSet<_> = commits.into_iter().collect();
    let commits: Vec<String> = order
        .lines()
        .filter(|commit| selected.contains(*commit))
        .map(str::to_owned)
        .collect();

    super::delivery_git::prime(repo, &commits);
    // Reverts are negative delivery evidence, never a later task delivery.
    // Apply the exclusion to every selection route, including known receipts.
    // Checkpoints carry the range but supply no positive tree evidence.
    let mut content_commits = Vec::new();
    for commit in commits {
        let message = git_text(repo, &["show", "-s", "--format=%B", &commit])?;
        if !delivery_evolution::is_revert_message(&message)
            && has_first_parent_tree_effect(repo, &commit)?
        {
            content_commits.push(commit);
        }
    }
    let commits = content_commits;
    // A worker may resolve a conflict before its final target-sync merge.
    // Bind unnamed earlier resolutions to selected task content on their
    // first-parent delivery side, rather than granting every merge ownership.
    let mut resolutions = Vec::new();
    let delivery_history: HashSet<_> = first_parent_commits
        .iter()
        .copied()
        .skip_while(|prior| !commits.iter().any(|owned| owned.as_str() == *prior))
        .collect();
    let merge_history = git_text(
        repo,
        &[
            "log",
            "--first-parent",
            "--merges",
            "--reverse",
            "--format=%H%x1f%P%x1f%ct%x1f%B%x1e",
            merge_tip,
        ],
    )?;
    for record in merge_history.split('\u{1e}') {
        let fields: Vec<_> = record.trim().splitn(4, '\u{1f}').collect();
        if fields.len() != 4 {
            continue;
        }
        let resolution = fields[0];
        let parents: Vec<_> = fields[1].split_whitespace().collect();
        let message = fields[3];
        let owned = identity.matches_known_commit(resolution)
            || identity
                .task_id
                .as_deref()
                .is_some_and(|id| message_references_task(message, id));
        let epoch = fields[2].parse::<i64>().ok()?;
        if parents.len() != 2
            || (!owned
                && (!delivery_history.contains(resolution)
                    || !in_work_window(window, epoch, false)))
            || delivery_evolution::is_revert_message(message)
            // An explicitly owned QA receipt can discuss other tasks whose
            // content it integrates. Foreign references only disqualify a
            // resolution inferred from an otherwise unnamed work window.
            || (!owned && references_foreign_task(message, identity))
        {
            continue;
        }
        let mut resolution_identity = identity.clone();
        if !owned {
            let base = git_text(repo, &["merge-base", parents[0], parents[1]])?;
            let delivery_side = git_text(
                repo,
                &[
                    "rev-list",
                    "--first-parent",
                    &format!("{base}..{}", parents[0]),
                ],
            )?;
            if delivery_side
                .lines()
                .any(|prior| commits.iter().any(|owned| owned == prior))
            {
                resolution_identity
                    .known_commits
                    .push(resolution.to_string());
            } else {
                continue;
            }
        }
        let paths = merge_resolution_paths(repo, resolution, &resolution_identity)?;
        if !paths.is_empty() {
            resolutions.push((resolution.to_string(), paths));
        }
    }
    // This task's own first-parent cycle ends at the handoff. Contextual
    // mentions do not disown explicit receipts; unnamed foreign work and
    // every revert remain outside the retirement window.
    let mut cycle = Vec::new();
    for commit in first_parent_commits
        .iter()
        .skip_while(|commit| !commits.iter().any(|owned| owned.as_str() == **commit))
    {
        let message = git_text(repo, &["show", "-s", "--format=%B", commit])?;
        let owned = identity.matches_known_commit(commit)
            || identity
                .task_id
                .as_deref()
                .is_some_and(|id| message_references_task(&message, id));
        let epoch = git_text(repo, &["show", "-s", "--format=%ct", commit])?
            .parse::<i64>()
            .ok()?;
        if !delivery_evolution::is_revert_message(&message)
            && (owned || !references_foreign_task(&message, identity))
            && in_work_window(window, epoch, owned)
        {
            cycle.push(commit.to_string());
        }
    }
    if commits.is_empty() && resolutions.is_empty() {
        return None;
    }
    let origin = format!("origin/{target}");
    let target_ref =
        if git_ref_exists(repo, &origin) && git_commit_is_ancestor(repo, merge_tip, &origin) {
            origin
        } else {
            target.to_string()
        };
    let mut present_paths = Vec::new();
    let mut superseded_paths = Vec::new();
    let mut superseding_commits = Vec::new();
    let mut dropped_paths = Vec::new();
    let mut unknown_reason = None;
    let mut proven_resolutions = Vec::new();
    let carries_source = std::cell::OnceCell::new();
    // Mixed proofs list only evolved paths in Superseded.paths. Measure
    // independently to preserve authorization for every Present path.
    let mut plan = Vec::new();
    for (resolution, resolution_paths) in resolutions {
        for path in resolution_paths {
            // cas-bdd2: as in the later-commit loop (cas-24d8), a regenerable
            // artifact is left to cas-baf7's rule instead of walking a
            // minified bundle through every rebuilt epic commit. In the
            // cas-cee5 replay this loop spent 295 bundle diffs and 77 blames
            // reaching the same "dropped" the rule decides on.
            let artifact = explicit_commits.is_none()
                && super::artifact_left_to_regeneration_rule(repo, merge_tip, &path, &carries_source);
            plan.push((resolution.clone(), path, artifact));
        }
    }
    // cas-bdd2: each path's proof is independent; measure them concurrently
    // and decide in the original order.
    let proofs = super::measure_in_parallel(&plan, |(resolution, path, artifact)| {
        (!artifact).then(|| {
            super::delivery_content_presence_in_parent_for_paths(
                repo,
                resolution,
                target,
                Some(std::slice::from_ref(path)),
                true,
                &identity.task_id.as_deref().into_iter().collect::<Vec<_>>(),
                ContentBoundary::AttributedCommit,
            )
        })
    });
    for ((resolution, path, _), proof) in plan.into_iter().zip(proofs) {
        match proof {
            None => append_unique(&mut dropped_paths, vec![path]),
            Some(DeliveryContentPresence::Present { paths }) => {
                proven_resolutions.push((resolution.clone(), paths.clone()));
                append_unique(&mut present_paths, paths);
            }
            Some(DeliveryContentPresence::Superseded { paths, commits }) => {
                proven_resolutions.push((resolution.clone(), paths.clone()));
                append_unique(&mut superseded_paths, paths);
                append_unique(&mut superseding_commits, commits);
            }
            Some(DeliveryContentPresence::Dropped { paths }) => {
                append_unique(&mut dropped_paths, paths)
            }
            Some(DeliveryContentPresence::Unknown { reason }) => {
                unknown_reason.get_or_insert(reason);
            }
        }
    }
    // cas-18aa: every commit is measured first, so an earlier draft can be
    // judged against the later task commit that replaced it.
    if explicit_commits.is_none() {
        super::prewalk_in_parent_deliveries(repo, &commits, target, merge_tip, &carries_source);
    }
    let measurements: Vec<_> = commits
        .iter()
        .map(|commit| {
            if explicit_commits.is_some() {
                // Measure this selected commit directly; the public task seam
                // may expand the release anchor into this same delivery range.
                return super::delivery_content_presence_on_target_for_paths(
                    repo, commit, target, explicit_paths, false,
                    &identity.task_id.as_deref().into_iter().collect::<Vec<_>>(), ContentBoundary::AttributedCommit,
                );
            }
            super::delivery_content_presence_in_parent_leaving_artifacts(
                repo,
                commit,
                target,
                merge_tip,
                &carries_source,
                &identity.task_id.as_deref().into_iter().collect::<Vec<_>>(),
            )
        })
        .collect();
    for (index, commit) in commits.iter().enumerate() {
        let measured = measurements[index].clone();
        match measured {
            DeliveryContentPresence::Present { paths } => append_unique(&mut present_paths, paths),
            DeliveryContentPresence::Superseded { paths, commits } => {
                append_unique(&mut superseded_paths, paths);
                append_unique(&mut superseding_commits, commits);
            }
            DeliveryContentPresence::Dropped { paths } => {
                for path in paths {
                    if explicit_commits.is_none() && super::artifact_left_to_regeneration_rule(
                        repo,
                        merge_tip,
                        &path,
                        &carries_source,
                    ) {
                        append_unique(&mut dropped_paths, vec![path]);
                        continue;
                    }
                    // cas-68d2 / GH #1404: a rename inside the anchor may
                    // also edit a migration ID. Prove the earlier task owns
                    // the source up to the merge, then measure the net
                    // base..anchor destination, not the obsolete source blob.
                    // The anchor-to-target walk still rejects a later loss,
                    // including deletion followed by identical recreation.
                    if let Some((first, renamed)) = anchor_rename(repo, merge_tip, &path)
                        && git_commit_is_ancestor(repo, commit, &first)
                        && git_diff_is_empty(repo, merge_tip, &target_ref, &renamed) == Some(true)
                        && matches!(
                            super::delivery_content_presence_in_parent_for_paths(
                                repo, commit, &first, Some(std::slice::from_ref(&path)), false,
                                &identity.task_id.as_deref().into_iter().collect::<Vec<_>>(),
                                ContentBoundary::AttributedCommit,
                            ),
                            DeliveryContentPresence::Present { .. }
                                | DeliveryContentPresence::Superseded { .. }
                        )
                        && let Some(base) = git_text(repo, &["rev-parse", &format!("{commit}^1")])
                        && match delivery_evolution::line_content_proof(
                            repo, &base, merge_tip, &target_ref, &renamed, &[], false,
                        ) {
                            Ok(delivery_evolution::WalkProof { presence, target_path }) => match presence {
                                Some(DeliveryContentPresence::Present { .. }
                                    | DeliveryContentPresence::Superseded { .. }) => true,
                                None => crate::delivery_identity::effect_stands_at(
                                    repo, &base, merge_tip, &target_ref, &renamed, &target_path,
                                ).unwrap_or(false),
                                _ => false,
                            },
                            _ => false,
                        }
                    {
                        append_unique(&mut superseded_paths, vec![path]);
                        append_unique(&mut superseding_commits, vec![merge_tip.to_string()]);
                        continue;
                    }
                    // cas-18aa: an earlier draft this delivery itself later
                    // replaced is judged by the delivery's own final tree,
                    // not by following each draft line through the target.
                    // Build bundles keep their exact-blob and regeneration
                    // rules (cas-5f0b, cas-baf7): lines of minified output say
                    // nothing about a replacement.
                    let replaced_later = !super::regenerable_build_artifact(repo, &path)
                        && commits[index + 1..]
                        .iter()
                        .zip(&measurements[index + 1..])
                        .any(|(later, measured)| {
                            !matches!(measured, DeliveryContentPresence::Unknown { .. })
                                && !matches!(measured, DeliveryContentPresence::Dropped { paths } if paths.contains(&path))
                                && adds_meaningful_lines(repo, later, &path)
                        });
                    match replaced_later
                        .then(|| draft_retired_by_delivery(repo, commit, merge_tip, &target_ref, &path))
                        .unwrap_or(Ok(false))
                    {
                        Ok(true) => {
                            append_unique(&mut superseded_paths, vec![path]);
                            append_unique(&mut superseding_commits, vec![merge_tip.to_string()]);
                            continue;
                        }
                        Ok(false) => {}
                        Err(reason) => {
                            unknown_reason.get_or_insert(reason);
                            continue;
                        }
                    }
                    // A resolution may replace only the owned lines in its
                    // novel hunks, on a path whose final effect was proven.
                    // It never enters the later-commit list for other paths.
                    let authorized: Vec<_> = proven_resolutions
                        .iter()
                        .filter(|(_, paths)| paths.contains(&path))
                        .map(|(resolution, _)| resolution.clone())
                        .collect();
                    // Retirement alone is never evidence. Bind it to this
                    // path's final task-authored handoff content, measured on
                    // target before replaying any obsolete draft owner.
                    let final_resolution_proven =
                        proven_resolutions.iter().any(|(resolution, paths)| {
                            resolution == merge_tip && paths.contains(&path)
                        });
                    let mut final_ordinary_proven = false;
                    if !final_resolution_proven {
                        for later in commits.iter().rev().filter(|later| cycle.contains(later)) {
                            let parent = git_text(repo, &["rev-parse", &format!("{later}^1")])?;
                            if git_diff_is_empty(repo, &parent, later, &path)? {
                                continue;
                            }
                            final_ordinary_proven = matches!(
                                delivery_evolution::line_content_presence(
                                    repo,
                                    &parent,
                                    later,
                                    &target_ref,
                                    &path
                                ),
                                Ok(Some(
                                    DeliveryContentPresence::Present { .. }
                                        | DeliveryContentPresence::Superseded { .. }
                                ))
                            );
                            break;
                        }
                    }
                    let proof = if !authorized.is_empty() || final_ordinary_proven {
                        let parent = git_text(repo, &["rev-parse", &format!("{commit}^1")])?;
                        if (final_resolution_proven || final_ordinary_proven)
                            && cycle.contains(commit)
                        {
                            delivery_evolution::line_content_presence_with_task_cycle(
                                repo,
                                &parent,
                                commit,
                                &target_ref,
                                &path,
                                &authorized,
                                &cycle,
                            )
                        } else {
                            delivery_evolution::line_content_presence_with_resolutions(
                                repo,
                                &parent,
                                commit,
                                &target_ref,
                                &path,
                                &authorized,
                            )
                        }
                    } else {
                        Ok(None)
                    };
                    match proof {
                        Ok(Some(DeliveryContentPresence::Superseded { paths, commits })) => {
                            append_unique(&mut superseded_paths, paths);
                            append_unique(&mut superseding_commits, commits);
                        }
                        Ok(Some(DeliveryContentPresence::Present { paths })) => {
                            append_unique(&mut present_paths, paths)
                        }
                        Err(reason) => {
                            unknown_reason.get_or_insert(reason);
                        }
                        _ => append_unique(&mut dropped_paths, vec![path]),
                    }
                }
            }
            DeliveryContentPresence::Unknown { reason } => {
                unknown_reason.get_or_insert(reason);
            }
        }
    }

    if !dropped_paths.is_empty() {
        Some(DeliveryContentPresence::Dropped {
            paths: dropped_paths,
        })
    } else if let Some(reason) = unknown_reason {
        Some(DeliveryContentPresence::Unknown { reason })
    } else if !superseded_paths.is_empty() {
        Some(DeliveryContentPresence::Superseded {
            paths: superseded_paths,
            commits: superseding_commits,
        })
    } else {
        Some(DeliveryContentPresence::Present {
            paths: present_paths,
        })
    }
}

/// Only a rename in the supplied anchor's first-parent diff can carry an
/// earlier path here. The caller proves attribution before the rename and
/// the net final content after it; similarity alone never proves delivery.
/// NUL-delimited records preserve unusual paths.
fn anchor_rename(repo: &Path, anchor: &str, path: &str) -> Option<(String, String)> {
    let parents = git_text(repo, &["rev-list", "--parents", "-n", "1", anchor])?;
    let parents: Vec<_> = parents.split_whitespace().collect();
    if parents.len() != 3 {
        return None;
    }
    let first = parents[1];
    let listing = git_text(repo, &[
        "diff", "--find-renames", "--diff-filter=R", "--name-status", "-z",
        first, anchor, "--",
    ])?;
    let fields: Vec<_> = listing.split('\0').collect();
    for entry in fields.chunks_exact(3) {
        if entry[0].starts_with('R') && entry[1] == path && !entry[2].is_empty() {
            return Some((first.to_string(), entry[2].to_string()));
        }
    }
    None
}

/// Indexed content lines of a unified patch, inside its `@@`
/// hunks. `---`/`+++` are file headers only before a file's first hunk; inside
/// one they are real content such as `++i;` or a removed `-- note` (cas-e594).
/// Original patch indices let metadata readers distinguish even identical
/// header/content text without duplicating the hunk-state parser.
pub(super) fn hunk_lines(patch: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut in_hunk = false;
    patch.lines().enumerate().filter(move |(_, line)| {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
            return false;
        }
        in_hunk
    })
}

/// cas-18aa: whether `commit` adds a line with a letter or digit to `path`:
/// a replacement, not only a deletion. Unreadable history is no.
fn adds_meaningful_lines(repo: &Path, commit: &str, path: &str) -> bool {
    git_text(repo, &["diff", "--unified=0", "--no-renames", &format!("{commit}^1"), commit, "--", path])
        .is_some_and(|patch| {
            hunk_lines(&patch)
                .any(|(_, line)| line.strip_prefix('+').is_some_and(|line| line.chars().any(char::is_alphanumeric)))
        })
}

/// cas-18aa: whether `commit`'s effect on `path`, missing from `target`, was
/// retired by the delivery itself. That holds when every line it added that
/// the target lacks is also absent from the delivery's final tree
/// (`merge_tip`), and every line it removed that the target has again is
/// also back in that final tree. The delivery's final content is measured
/// separately, so this never excuses a line the delivery still holds and the
/// target lost, nor a removal the target reintroduced on its own.
///
/// This is the cas-da9a shape: round one of a task landed a draft, round two
/// (started from the newer target) replaced it, and the target's own later
/// edits to the file kept the line walk from crediting the replacement. The
/// caller asks only when a later, non-revert task commit added replacement
/// lines to the path and was itself not dropped there.
fn draft_retired_by_delivery(
    repo: &Path,
    commit: &str,
    merge_tip: &str,
    target: &str,
    path: &str,
) -> Result<bool, String> {
    if commit == merge_tip {
        return Ok(false);
    }
    let patch = git_text(repo, &["diff", "--unified=0", "--no-renames", &format!("{commit}^1"), commit, "--", path])
        .ok_or_else(|| format!("Git could not render `{commit}`'s effect on `{path}`"))?;
    if patch.contains("Binary files ") || patch.contains("GIT binary patch") {
        return Ok(false);
    }
    let meaningful = |line: &str| line.trim().chars().any(char::is_alphanumeric);
    let mut added = Vec::new();
    let mut removed = Vec::new();
    for (_, line) in hunk_lines(&patch) {
        if let Some(line) = line.strip_prefix('+') {
            added.push(line);
        } else if let Some(line) = line.strip_prefix('-') {
            removed.push(line);
        }
    }
    // A file absent at a revision is empty; any other read failure is not
    // evidence, so the caller keeps the drop unproven.
    let lines_at = |revision: &str| -> Result<std::collections::HashMap<String, usize>, String> {
        let object = format!("{revision}:{path}");
        let exists = Command::new("git")
            .args(["cat-file", "-e", &object])
            .current_dir(repo)
            .stderr(std::process::Stdio::null())
            .measurement_status()
            .map_err(|error| format!("failed to inspect `{object}`: {error}"))?
            .success();
        let mut counts = std::collections::HashMap::new();
        if !exists {
            return Ok(counts);
        }
        let output = Command::new("git")
            .args(["cat-file", "blob", &object])
            .current_dir(repo)
            .measurement_output()
            .map_err(|error| format!("failed to read `{object}`: {error}"))?;
        if !output.status.success() {
            return Err(format!("Git could not read `{object}`"));
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            *counts.entry(line.to_string()).or_insert(0) += 1;
        }
        Ok(counts)
    };
    let (delivered, landed) = (lines_at(merge_tip)?, lines_at(target)?);
    let count = |counts: &std::collections::HashMap<String, usize>, line: &str| counts.get(line).copied().unwrap_or(0);
    let mut retired_any = false;
    for line in added.iter().copied().filter(|line| meaningful(line)) {
        let wanted = added.iter().filter(|other| **other == line).count();
        let kept = count(&delivered, line).min(wanted);
        if count(&landed, line) < kept {
            return Ok(false);
        }
        retired_any |= count(&delivered, line) < wanted;
    }
    for line in removed.iter().copied().filter(|line| meaningful(line)) {
        if count(&landed, line) > count(&delivered, line) {
            return Ok(false);
        }
    }
    Ok(retired_any)
}

/// A non-merge receipt can be integrated with a later task-owned QA
/// resolution. Credit each path independently; a foreign resolution cannot
/// enter this list and still requires the reviewed-drop exit.
pub(super) fn ordinary_anchor_content_presence(
    repo: &Path,
    target: &str,
    anchor: &str,
    identity: &TaskCommitIdentity,
) -> DeliveryContentPresence {
    // cas-bdd2: as in the per-path loop below, a regenerable artifact is left
    // to cas-baf7's rule instead of being walked through the epic history.
    let carries_source = std::cell::OnceCell::new();
    let original = super::delivery_content_presence_in_parent_leaving_artifacts(
        repo,
        anchor,
        target,
        anchor,
        &carries_source,
        &identity.task_id.as_deref().into_iter().collect::<Vec<_>>(),
    );
    let DeliveryContentPresence::Dropped { paths } = &original else {
        return original;
    };
    let target_ref = preferred_diff_target_ref(repo, target);
    let inspect = || -> Option<DeliveryContentPresence> {
        let anchor = git_text(repo, &["rev-parse", &format!("{anchor}^{{commit}}")])?;
        let history = git_text(
            repo,
            &[
                "log",
                "--ancestry-path",
                "--merges",
                "--reverse",
                "--format=%H%x1f%B%x1e",
                &format!("{anchor}..{target_ref}"),
            ],
        )?;
        let mut resolutions = Vec::new();
        for record in history.split('\u{1e}') {
            let Some((commit, message)) = record.trim().split_once('\u{1f}') else {
                continue;
            };
            let owned = identity.matches_known_commit(commit)
                || identity
                    .task_id
                    .as_deref()
                    .is_some_and(|id| message_references_task(message, id));
            if !owned || delivery_evolution::is_revert_message(message) {
                continue;
            }
            for path in merge_resolution_paths(repo, commit, identity)? {
                if !paths.contains(&path) {
                    continue;
                }
                let selected = vec![path.clone()];
                if matches!(
                    super::delivery_content_presence_in_parent_for_paths(
                        repo,
                        commit,
                        target,
                        Some(&selected),
                        true,
                        &identity.task_id.as_deref().into_iter().collect::<Vec<_>>(),
                        ContentBoundary::AttributedCommit,
                    ),
                    DeliveryContentPresence::Present { .. }
                        | DeliveryContentPresence::Superseded { .. }
                ) {
                    resolutions.push((commit.to_string(), path));
                }
            }
        }
        let parent = git_text(repo, &["rev-parse", &format!("{anchor}^1")])?;
        let mut dropped = Vec::new();
        let mut proven_paths = Vec::new();
        let mut commits = Vec::new();
        let mut plan = Vec::new();
        for path in paths {
            let artifact =
                super::artifact_left_to_regeneration_rule(repo, &anchor, path, &carries_source);
            let authorized: Vec<_> = resolutions
                .iter()
                .filter(|(_, resolved)| resolved == path)
                .map(|(commit, _)| commit.clone())
                .collect();
            plan.push((path.clone(), authorized, artifact));
        }
        // cas-bdd2: one ownership walk per path, each independent of the
        // others; run them concurrently, then decide in the original order.
        let walks = super::measure_in_parallel(&plan, |(path, authorized, artifact)| {
            (!artifact).then(|| {
                let delivery_evolution::WalkProof { presence, target_path } =
                    delivery_evolution::line_content_proof(
                        repo,
                        &parent,
                        &anchor,
                        &target_ref,
                        path,
                        authorized,
                        false,
                    )?;
                // cas-afbc: line ownership alone cannot re-accept a path the
                // first measurement dropped for a reverted delivered mode.
                match presence {
                    Some(proof @ (DeliveryContentPresence::Present { .. }
                    | DeliveryContentPresence::Superseded { .. })) => {
                        crate::delivery_identity::mode_effect_stands(
                            repo, &parent, &anchor, &target_ref, path, &target_path,
                        )
                        .map(|stands| stands.then_some(proof))
                    }
                    other => Ok(other),
                }
            })
        });
        for ((path, _, _), walk) in plan.into_iter().zip(walks) {
            let Some(walk) = walk else {
                dropped.push(path);
                continue;
            };
            match walk.ok()? {
                Some(DeliveryContentPresence::Superseded {
                    paths,
                    commits: authors,
                }) => {
                    append_unique(&mut proven_paths, paths);
                    append_unique(&mut commits, authors);
                }
                Some(DeliveryContentPresence::Present { paths }) => {
                    append_unique(&mut proven_paths, paths)
                }
                _ => dropped.push(path),
            }
        }
        Some(if dropped.is_empty() {
            DeliveryContentPresence::Superseded {
                paths: proven_paths,
                commits,
            }
        } else {
            DeliveryContentPresence::Dropped { paths: dropped }
        })
    };
    inspect().unwrap_or(original)
}

/// A task-owned merge may introduce a QA fix in its resolution itself.
/// Restrict its first-parent effect to paths changed on a contributing side,
/// and require a difference from that side too: merely importing the target
/// is not a resolution delivery. NUL paths preserve unusual filenames.
fn merge_resolution_paths(
    repo: &Path,
    merge_tip: &str,
    identity: &TaskCommitIdentity,
) -> Option<Vec<String>> {
    let message = git_text(repo, &["show", "-s", "--format=%B", merge_tip])?;
    let owned = identity.matches_known_commit(merge_tip)
        || identity
            .task_id
            .as_deref()
            .is_some_and(|id| message_references_task(&message, id));
    if !owned {
        return Some(vec![]);
    }
    let parents = git_text(repo, &["rev-list", "--parents", "-n", "1", merge_tip])?;
    let parents: Vec<_> = parents.split_whitespace().collect();
    if parents.len() != 3 {
        return Some(vec![]);
    }
    let remerge = git_text(
        repo,
        &[
            "show",
            "--remerge-diff",
            "--format=",
            "--name-only",
            "-z",
            merge_tip,
            "--",
        ],
    )?;
    let resolution_effect: HashSet<_> = remerge
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    let first = *parents.get(1)?;
    let first_effect = git_text(
        repo,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            first,
            merge_tip,
            "--",
        ],
    )?;
    let first_effect: HashSet<_> = first_effect
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    let mut paths = Vec::new();
    for second in parents.iter().skip(2) {
        let base = git_text(repo, &["merge-base", first, second])?;
        let side_effect = git_text(
            repo,
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                &base,
                second,
                "--",
            ],
        )?;
        for path in side_effect.split('\0').filter(|path| !path.is_empty()) {
            if first_effect.contains(path)
                && resolution_effect.contains(path)
                && !git_diff_is_empty(repo, second, merge_tip, path)?
                && resolution_has_novel_lines(repo, first, second, merge_tip, path)?
                && !paths.iter().any(|known| known == path)
            {
                paths.push(path.to_string());
            }
        }
    }
    Some(paths)
}

fn resolution_has_novel_lines(
    repo: &Path,
    first: &str,
    second: &str,
    tip: &str,
    path: &str,
) -> Option<bool> {
    let mut parent_lines = HashSet::new();
    for parent in [first, second] {
        let output = Command::new("git")
            .args(["show", &format!("{parent}:{path}")])
            .current_dir(repo)
            .measurement_output()
            .ok()?;
        if output.status.success() {
            let contents = String::from_utf8(output.stdout).ok()?;
            parent_lines.extend(contents.lines().map(|line| line.trim().to_string()));
        }
    }
    let patch = git_text(
        repo,
        &[
            "diff",
            "--unified=0",
            "--no-renames",
            first,
            tip,
            "--",
            path,
        ],
    )?;
    Some(
        hunk_lines(&patch)
            .filter_map(|(_, line)| line.strip_prefix('+'))
            .map(str::trim)
            .any(|line| line.chars().any(|c| c.is_alphanumeric()) && !parent_lines.contains(line)),
    )
}

fn is_merge_commit(repo: &Path, commit: &str) -> bool {
    git_text(repo, &["rev-list", "--parents", "-n", "1", commit])
        .is_some_and(|parents| parents.split_whitespace().count() > 2)
}

fn append_unique(values: &mut Vec<String>, additions: Vec<String>) {
    for value in additions {
        if !values.contains(&value) {
            values.push(value);
        }
    }
}

fn git_diff_is_empty(repo: &Path, left: &str, right: &str, path: &str) -> Option<bool> {
    let status = Command::new("git")
        .args(["diff", "--quiet", "--no-renames", left, right, "--", path])
        .current_dir(repo)
        .measurement_status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use crate::bounded_process::Command;


    #[test]
    fn rebuilt_bundle_drop_never_hides_an_unfinished_proof_cas_2430() {
        let bundle = DeliveryContentPresence::Dropped { paths: vec!["hub-web/dist/app.js".into()] };
        let unknown = DeliveryContentPresence::Unknown { reason: "ancestry not proven".into() };
        assert!(matches!(
            judge_presence(Some(bundle), Some(unknown), |_| true),
            Some(DeliveryContentPresence::Unknown { .. })
        ));
    }

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
            .env("GIT_COMMITTER_NAME", "fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
            .env("GIT_AUTHOR_DATE", "2026-09-01T12:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-09-01T12:00:00Z")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    fn commit(repo: &Path, file: &str, contents: &str, message: &str) -> String {
        std::fs::write(repo.join(file), contents).unwrap();
        git(repo, &["add", file]);
        git(repo, &["commit", "-qm", message]);
        git(repo, &["rev-parse", "HEAD"])
    }
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        commit(dir.path(), "copy.txt", "old\n", "baseline");
        git(dir.path(), &["checkout", "-qb", "factory/worker"]);
        dir
    }
    fn window() -> TaskCommitReceiptWindow {
        let floor = chrono::DateTime::parse_from_rfc3339("2026-09-01T11:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        TaskCommitReceiptWindow {
            supervisor_override_reason: None,
            not_before: floor,
            task_floor: floor,
            basis: "fixture",
            identity: TaskCommitIdentity {
                superseded_commits: Vec::new(),
                approved_merge_parents: Vec::new(),
                start_base: None,
                task_id: Some("cas-taskb".into()),
                known_commits: vec![],
            },
        }
    }

    fn parallel_merge_fixture(
        base: &str,
        delivered: &str,
        sibling: &str,
        merged: &str,
    ) -> (tempfile::TempDir, String) {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "copy.txt", base, "list baseline");
        git(repo, &["branch", "-f", "main", "HEAD"]);
        let delivery = commit(repo, "copy.txt", delivered, "cas-taskb: delivery list");
        git(repo, &["checkout", "main"]);
        commit(repo, "copy.txt", sibling, "sibling list");
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "--no-commit",
                "-s",
                "ours",
                "factory/worker",
            ],
        );
        commit(repo, "copy.txt", merged, "integrate list resolution");
        (dir, delivery)
    }

    fn draft_handoff_fixture(
        delete_draft: bool,
        foreign_delete: bool,
        lose_after: bool,
        restore_baseline: bool,
    ) -> (tempfile::TempDir, String) {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "copy.txt", "base();\nkept();\n", "baseline");
        git(repo, &["branch", "-f", "main", "HEAD"]);
        commit(
            repo,
            "copy.txt",
            "draft();\nkept();\n",
            "cas-taskb: initial draft",
        );
        if delete_draft {
            commit(
                repo,
                "copy.txt",
                "kept();\n",
                if foreign_delete {
                    "cas-aaaa: remove foreign work"
                } else {
                    "cas-taskb: retire obsolete draft"
                },
            );
        }
        commit(
            repo,
            "copy.txt",
            "final();\nkept();\n",
            "cas-taskb: revised delivery",
        );
        git(repo, &["checkout", "main"]);
        commit(repo, "copy.txt", "target();\nkept();\n", "target work");
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        let handoff = commit(
            repo,
            "copy.txt",
            if restore_baseline {
                "base();\nnovel_neighbor();\nkept();\n"
            } else {
                "handoff();\nkept();\n"
            },
            "cas-taskb: QA resolution",
        );
        git(repo, &["checkout", "main"]);
        if lose_after {
            git(
                repo,
                &[
                    "merge",
                    "--no-ff",
                    "-s",
                    "ours",
                    "factory/worker",
                    "-m",
                    "lose handoff",
                ],
            );
        } else {
            git(
                repo,
                &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
            );
        }
        (dir, handoff)
    }

    #[test]
    fn task_internal_replacement_proves_final_handoff_cas_0930() {
        let (dir, handoff) = draft_handoff_fixture(false, false, false, false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert!(
            matches!(merge_tip_content_presence(dir.path(), "main", &handoff,
            Some(&window), &window.identity, None), Some(DeliveryContentPresence::Superseded { commits, .. })
            if commits.contains(&handoff))
        );
    }

    fn mixed_handoff_fixture(drop_present_path: bool) -> (tempfile::TempDir, String, String) {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "copy.txt", "base();\n", "baseline copy");
        commit(repo, "other.txt", "base_other();\n", "baseline other");
        git(repo, &["branch", "-f", "main", "HEAD"]);
        commit(repo, "copy.txt", "draft();\n", "cas-taskb: draft copy");
        commit(
            repo,
            "other.txt",
            "draft_other();\n",
            "cas-taskb: draft other",
        );
        git(repo, &["checkout", "main"]);
        commit(repo, "copy.txt", "target();\n", "target copy");
        commit(repo, "other.txt", "target_other();\n", "target other");
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        std::fs::write(repo.join("copy.txt"), "handoff();\n").unwrap();
        git(repo, &["add", "copy.txt"]);
        let handoff = commit(
            repo,
            "other.txt",
            "handoff_other();\n",
            "cas-taskb: QA resolution",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        let evolution = commit(repo, "other.txt", "evolved_other();\n", "evolve other");
        if drop_present_path {
            commit(repo, "copy.txt", "", "delete copy after handoff");
        }
        (dir, handoff, evolution)
    }

    #[test]
    fn mixed_resolution_preserves_present_path_authorization_cas_0930() {
        let (dir, handoff, evolution) = mixed_handoff_fixture(false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        let measured = merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None,
        );
        assert!(
            matches!(&measured, Some(DeliveryContentPresence::Superseded { paths, commits })
            if paths.contains(&"copy.txt".to_string()) && paths.contains(&"other.txt".to_string())
            && commits.contains(&handoff) && commits.contains(&evolution)),
            "{measured:?}"
        );
    }

    #[test]
    fn mixed_resolution_cannot_authorize_dropped_neighbour_cas_0930() {
        let (dir, handoff, _) = mixed_handoff_fixture(true);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()],
            })
        );
    }

    #[test]
    fn deletion_of_baseline_is_not_retired_draft_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(
            repo,
            "copy.txt",
            "base();\nold_baseline();\nkept();\n",
            "baseline",
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        commit(
            repo,
            "copy.txt",
            "draft();\nold_baseline();\nkept();\n",
            "cas-taskb: draft",
        );
        commit(
            repo,
            "copy.txt",
            "draft();\nkept();\n",
            "cas-taskb: delete baseline",
        );
        git(repo, &["checkout", "main"]);
        commit(
            repo,
            "copy.txt",
            "target();\nold_baseline();\nkept();\n",
            "target",
        );
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        let handoff = commit(
            repo,
            "copy.txt",
            "handoff();\nkept();\n",
            "cas-taskb: QA resolution",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        commit(
            repo,
            "copy.txt",
            "handoff();\nold_baseline();\nkept();\n",
            "restore deleted baseline",
        );
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_tip_content_presence(
                repo,
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()],
            })
        );
    }

    #[test]
    fn retired_draft_requires_surviving_handoff_cas_0930() {
        let (dir, handoff) = draft_handoff_fixture(true, false, false, false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        let retirement = git(dir.path(), &["rev-parse", &format!("{handoff}^1^1")]);
        let observed = merge_tip_content_presence(
            dir.path(),
            "main",
            &handoff,
            Some(&window),
            &window.identity,
            None,
        );
        assert!(
            matches!(&observed, Some(DeliveryContentPresence::Superseded { commits, .. })
            if commits.contains(&retirement) && commits.contains(&handoff)),
            "retirement={retirement} handoff={handoff} observed={observed:?}"
        );
    }

    #[test]
    fn post_handoff_merge_loss_cannot_retire_draft_cas_0930() {
        let (dir, handoff) = draft_handoff_fixture(false, false, true, false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    #[test]
    fn draft_retirement_cannot_prove_missing_final_path_cas_0930() {
        let (dir, handoff) = draft_handoff_fixture(true, false, true, false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    #[test]
    fn foreign_pre_handoff_deletion_cannot_retire_owner_cas_0930() {
        let (dir, handoff) = draft_handoff_fixture(true, true, false, false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    #[test]
    fn retired_draft_baseline_restore_with_novel_neighbor_rejects_cas_0930() {
        let (dir, handoff) = draft_handoff_fixture(true, false, false, true);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    #[test]
    fn ordinary_anchor_gets_task_owned_integration_resolution_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "copy.txt", "6. original item\n", "baseline");
        git(repo, &["branch", "-f", "main", "HEAD"]);
        let delivery = commit(repo, "copy.txt", "6. delivered item\n", "cas-taskb: docs");
        git(repo, &["checkout", "main"]);
        commit(repo, "copy.txt", "6. other item\n", "target item");
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "--no-commit",
                "-s",
                "ours",
                "factory/worker",
            ],
        );
        let integration = commit(
            repo,
            "copy.txt",
            "6. other item\n7. delivered item\n",
            "cas-taskb: integrate docs",
        );
        assert_eq!(
            ordinary_anchor_content_presence(repo, "main", &delivery, &window().identity),
            DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![integration]
            }
        );
    }

    #[test]
    fn parallel_ordinary_edit_records_actual_side_commit_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "render(title, disabled);\n",
            "render(delivered_title, disabled);\n",
            "render(title, described);\n",
            "render(delivered_title, described);\n",
        );
        let side = git(dir.path(), &["rev-parse", "main^1"]);
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![side]
            }
        );
    }

    #[test]
    fn conflicting_parallel_edits_cannot_certify_merge_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "render(title, disabled);\n",
            "render(delivered_title, disabled);\n",
            "render(replaced_title, disabled);\n",
            "render(delivered_title, described);\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn parallel_import_union_preserves_every_parent_name_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "import { Alpha, Beta } from \"./api\";\n",
            "import { Beta, Delivery, Alpha } from \"./api\";\n",
            "import { Alpha, Side, Beta } from \"./api\";\n",
            "import { Beta, Delivery, Side, Alpha } from \"./api\";\n",
        );
        let side = git(dir.path(), &["rev-parse", "main^1"]);
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![side]
            }
        );
    }

    #[test]
    fn parallel_import_union_cannot_restore_removed_name_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "import { Alpha, ADMIN, Beta } from \"./api\";\n",
            "import { Alpha, Delivery, Beta } from \"./api\";\n",
            "import { Alpha, ADMIN, Side, Beta } from \"./api\";\n",
            "import { Alpha, Delivery, ADMIN, Side, Beta } from \"./api\";\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn parallel_edit_cannot_restore_removed_privilege_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "grant(user, ADMIN); render(title);\n",
            "grant(user); render(title);\n",
            "grant(user, ADMIN); render(described);\n",
            "grant(user, ADMIN); render(described);\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn parallel_edit_requires_final_survival_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "render(title, disabled);\n",
            "render(delivered_title, disabled);\n",
            "render(title, described);\n",
            "render(delivered_title, described);\n",
        );
        commit(dir.path(), "copy.txt", "", "delete combined delivery");
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn parallel_complete_block_evolution_records_side_commit_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "base();\ntimeout(10);\n",
            "delivered();\ntimeout(10);\n",
            "base();\ntimeout(30);\nretry();\n",
            "delivered();\ntimeout(30);\nretry();\n",
        );
        let side = git(dir.path(), &["rev-parse", "main^1"]);
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Present {
                paths: vec!["copy.txt".into()]
            }
        );
        // Anchor ownership in the timeout before the side fork, then force
        // its actual edit through a merge where the sibling route is lost.
        let base = git(dir.path(), &["rev-parse", &format!("{delivery}^1")]);
        assert_eq!(
            delivery_evolution::line_content_presence(
                dir.path(),
                &format!("{base}^1"),
                &base,
                "main",
                "copy.txt"
            )
            .unwrap(),
            Some(DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![delivery, side]
            })
        );
    }

    #[test]
    fn parallel_block_partial_deletion_rejects_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "base();\ntimeout(10);\n",
            "delivered();\ntimeout(10);\n",
            "base();\ntimeout(30);\nretry();\n",
            "delivered();\ntimeout(30);\nretry();\n",
        );
        let base = git(dir.path(), &["rev-parse", &format!("{delivery}^1")]);
        commit(
            dir.path(),
            "copy.txt",
            "delivered();\ntimeout(30);\n",
            "lose retry",
        );
        assert_eq!(
            delivery_evolution::line_content_presence(
                dir.path(),
                &format!("{base}^1"),
                &base,
                "main",
                "copy.txt"
            )
            .unwrap(),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    #[test]
    fn ordinary_loop_rewrite_spanning_closing_brace_supersedes_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(
            repo,
            "copy.txt",
            "function labels() {\nfor (const item of group) {\nprepare();\n}\nbase();\nreturn labels;\n}\n",
            "baseline",
        );
        let delivery = commit(
            repo,
            "copy.txt",
            "function labels() {\nfor (const item of group) {\nprepare();\n}\ngroup.forEach((item) => {\nlabels.set(item, oldTag);\n});\nreturn labels;\n}\n",
            "cas-taskb: labels",
        );
        let edit = commit(
            repo,
            "copy.txt",
            "function labels() {\nfor (const item of group) {\nlabels.set(item, newTag);\n}\nreturn labels;\n}\n",
            "ordinary labels rewrite",
        );
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "HEAD"),
            DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![edit]
            }
        );
        commit(
            repo,
            "copy.txt",
            "function labels() {\nfor (const item of group) {\n}\nreturn labels;\n}\n",
            "delete replacement",
        );
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "HEAD"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn merge_invention_without_ordinary_side_patch_rejects_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "render(title, disabled);\nneighbor();\n",
            "render(delivered_title, disabled);\nneighbor();\n",
            "render(title, disabled);\nother_neighbor();\n",
            "render(delivered_title, invented);\nother_neighbor();\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn resolution_owns_novel_lines_not_imported_side_lines_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(
            repo,
            "copy.txt",
            "base_owned();\nbase_inherited();\n",
            "baseline",
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        commit(
            repo,
            "copy.txt",
            "worker();\nbase_inherited();\n",
            "cas-taskb: delivery",
        );
        git(repo, &["checkout", "main"]);
        commit(
            repo,
            "copy.txt",
            "target();\ninherited();\n",
            "target changes",
        );
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        let tip = commit(
            repo,
            "copy.txt",
            "resolved();\ninherited();\n",
            "cas-taskb: QA resolution",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        commit(
            repo,
            "copy.txt",
            "resolved();\n",
            "delete unrelated imported side line",
        );
        let mut window = window();
        window.identity.known_commits.push(tip.clone());
        assert_eq!(
            merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
            Some(DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![tip]
            })
        );
    }

    #[test]
    fn explicit_resolution_receipt_may_discuss_other_tasks_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(
            repo,
            "copy.txt",
            "base_owned();\nbase_inherited();\n",
            "baseline",
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        commit(
            repo,
            "copy.txt",
            "worker();\nbase_inherited();\n",
            "cas-taskb: delivery",
        );
        git(repo, &["checkout", "main"]);
        commit(
            repo,
            "copy.txt",
            "target();\ninherited();\n",
            "target changes",
        );
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        let tip = commit(
            repo,
            "copy.txt",
            "resolved();\ninherited();\n",
            "cas-taskb: QA resolution\n\nIntegrates cas-aaaa and preserves cas-bbbb behaviour.",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        commit(
            repo,
            "copy.txt",
            "resolved();\n",
            "delete unrelated imported side line",
        );
        let mut window = window();
        window.identity.known_commits.push(tip.clone());
        assert_eq!(
            merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
            Some(DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![tip]
            })
        );
    }

    #[test]
    fn union_cannot_restore_removed_baseline_list_member_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "Alpha, ADMIN, Beta,\nneighbor();\n",
            "Alpha, DeliveryProbe, Beta,\nneighbor();\n",
            "Alpha, ADMIN, SiblingProbe, Beta,\nneighbor();\n",
            "Alpha, ADMIN, DeliveryProbe, SiblingProbe, Beta,\nnew_neighbor();\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn union_cannot_introduce_items_absent_from_both_parents_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "Alpha, Beta,\n",
            "Alpha, DeliveryProbe, Beta,\n",
            "Alpha, SiblingProbe, Beta,\n",
            "Alpha, DeliveryProbe, SiblingProbe, Invented, Beta,\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn union_cannot_ignore_sibling_removal_of_baseline_item_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "Alpha, Beta,\n",
            "Alpha, DeliveryProbe, Beta,\n",
            "Alpha, SiblingProbe,\n",
            "Alpha, DeliveryProbe, SiblingProbe, Beta,\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn union_transport_still_requires_later_line_survival_cas_0930() {
        let (dir, delivery) = parallel_merge_fixture(
            "Alpha, Beta,\n",
            "Alpha, DeliveryProbe, Beta,\n",
            "Alpha, SiblingProbe, Beta,\n",
            "Alpha, DeliveryProbe, SiblingProbe, Beta,\n",
        );
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Present {
                paths: vec!["copy.txt".into()]
            }
        );
        commit(dir.path(), "copy.txt", "", "delete union line");
        assert_eq!(
            delivery_content_presence_on_target(dir.path(), &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn earlier_worker_resolution_cannot_revive_deleted_content_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "copy.txt", "worker();\n", "cas-taskb: delivery");
        git(repo, &["checkout", "main"]);
        commit(repo, "copy.txt", "target();\n", "target edit");
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        commit(
            repo,
            "copy.txt",
            "resolved();\n",
            "unnamed worker resolution",
        );
        commit(
            repo,
            "follow-up.rs",
            "follow_up();\n",
            "cas-taskb: follow up",
        );
        git(repo, &["checkout", "main"]);
        commit(repo, "target.rs", "target();\n", "advance target");
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "main", "-m", "cas-taskb: target sync"],
        );
        let tip = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        commit(
            repo,
            "copy.txt",
            "",
            "delete resolution without replacement",
        );
        let mut window = window();
        window.identity.known_commits.push(tip.clone());
        assert_eq!(
            merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    #[test]
    fn stale_merge_restoring_pre_delivery_superset_rejects_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(
            repo,
            "copy.txt",
            "grant(user, ADMIN);\nneighbor();\n",
            "baseline authorization",
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        let delivery = commit(
            repo,
            "copy.txt",
            "grant(user);\nneighbor();\n",
            "cas-taskb: restrict grant",
        );
        git(repo, &["checkout", "main"]);
        commit(
            repo,
            "copy.txt",
            "grant(user, ADMIN);\nstale_neighbor();\n",
            "stale branch edit",
        );
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "-s",
                "ours",
                "factory/worker",
                "-m",
                "stale integration",
            ],
        );
        // The neighbor changes in the same hunk, defeating an exact inverse-block check.
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn task_owned_resolution_cannot_restore_stale_superset_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(
            repo,
            "copy.txt",
            "grant(user, ADMIN);\nneighbor();\n",
            "baseline authorization",
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        commit(
            repo,
            "copy.txt",
            "grant(user);\nneighbor();\n",
            "cas-taskb: restrict grant",
        );
        git(repo, &["checkout", "main"]);
        commit(
            repo,
            "copy.txt",
            "grant(user, ADMIN);\nstale_neighbor();\n",
            "stale branch edit",
        );
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        let tip = commit(
            repo,
            "copy.txt",
            "grant(user, ADMIN);\nnovel_neighbor();\n",
            "cas-taskb: stale resolution",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        let mut window = window();
        window.identity.known_commits.push(tip.clone());
        assert_eq!(
            merge_resolution_paths(repo, &tip, &window.identity).unwrap(),
            vec!["copy.txt"]
        );
        assert_eq!(
            merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    fn expanded_grant_resolution_fixture(
        adjacent: bool,
        novel_grant: bool,
    ) -> (tempfile::TempDir, String) {
        let dir = fixture();
        let repo = dir.path();
        let separation = if adjacent {
            ""
        } else {
            "kept_one();\nkept_two();\n"
        };
        commit(
            repo,
            "copy.txt",
            &format!("grant(user, ADMIN);\n{separation}old_qa();\n"),
            "baseline authorization",
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        commit(
            repo,
            "copy.txt",
            &format!("grant(user);\n{separation}old_qa();\n"),
            "cas-taskb: restrict grant",
        );
        git(repo, &["checkout", "main"]);
        commit(
            repo,
            "copy.txt",
            &format!("grant(user, ADMIN, audit);\n{separation}foreign_qa();\n"),
            "expand baseline grant",
        );
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        let grant = if novel_grant {
            "grant(user, audit);"
        } else {
            "grant(user, ADMIN, audit);"
        };
        let handoff = commit(
            repo,
            "copy.txt",
            &format!("{grant}\n{separation}novel_qa();\n"),
            "cas-taskb: QA resolution",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        (dir, handoff)
    }

    #[test]
    fn task_owned_resolution_cannot_import_expanded_stale_grant_cas_0930() {
        let (dir, handoff) = expanded_grant_resolution_fixture(false, false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_resolution_paths(dir.path(), &handoff, &window.identity).unwrap(),
            vec!["copy.txt"]
        );
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()],
            })
        );
    }

    #[test]
    fn adjacent_novel_resolution_cannot_own_imported_stale_grant_cas_0930() {
        let (dir, handoff) = expanded_grant_resolution_fixture(true, false);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_resolution_paths(dir.path(), &handoff, &window.identity).unwrap(),
            vec!["copy.txt"]
        );
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()],
            })
        );
    }

    #[test]
    fn task_owned_novel_grant_resolution_records_supersession_cas_0930() {
        let (dir, handoff) = expanded_grant_resolution_fixture(false, true);
        let mut window = window();
        window.identity.known_commits.push(handoff.clone());
        assert_eq!(
            merge_tip_content_presence(
                dir.path(),
                "main",
                &handoff,
                Some(&window),
                &window.identity,
                None
            ),
            Some(DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![handoff],
            })
        );
    }

    #[test]
    fn commented_out_delivered_line_records_superseding_commit_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        let delivery = commit(
            repo,
            "copy.txt",
            "check_auth(user)?;\n",
            "cas-taskb: check authorization",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        let commenting = commit(
            repo,
            "copy.txt",
            "// check_auth(user)?;\n",
            "disable authorization check",
        );
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "main"),
            DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![commenting],
            }
        );
    }

    #[test]
    fn ordinary_line_extension_records_superseding_commit_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        let delivery = commit(repo, "copy.txt", "grant(user);\n", "cas-taskb: grant");
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        let extension = commit(repo, "copy.txt", "grant(user, ADMIN);\n", "extend grant");
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "main"),
            DeliveryContentPresence::Superseded {
                paths: vec!["copy.txt".into()],
                commits: vec![extension],
            }
        );
    }

    #[test]
    fn revert_of_task_commit_rejects_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        let delivery = commit(repo, "copy.txt", "delivery\n", "cas-taskb: delivery");
        git(repo, &["revert", "--no-edit", &delivery]);
        git(repo, &["checkout", "main"]);
        commit(repo, "target.rs", "target();\n", "advance target");
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "main", "-m", "cas-taskb: target sync"],
        );
        let tip = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        let mut window = window();
        window.identity.known_commits.push(tip.clone());
        assert_eq!(
            merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }

    #[test]
    fn merge_tip_cannot_supersede_non_resolution_path_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "lost.rs", "delivered();\n", "cas-taskb: delivery");
        commit(repo, "qa.rs", "worker();\n", "cas-taskb: QA path");
        git(repo, &["checkout", "main"]);
        commit(repo, "qa.rs", "target();\n", "advance QA path");
        git(repo, &["checkout", "factory/worker"]);
        git(
            repo,
            &["merge", "--no-ff", "--no-commit", "-s", "ours", "main"],
        );
        std::fs::remove_file(repo.join("lost.rs")).unwrap();
        std::fs::write(repo.join("qa.rs"), "novel_resolution();\n").unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", "cas-taskb: QA resolution"]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        commit(
            repo,
            "lost.rs",
            "unrelated_later_edit();\n",
            "later main edit",
        );
        let mut window = window();
        window.identity.known_commits.push(tip.clone());
        assert_eq!(
            merge_resolution_paths(repo, &tip, &window.identity).unwrap(),
            vec!["qa.rs"]
        );
        assert_eq!(
            merge_tip_content_presence(repo, "main", &tip, Some(&window), &window.identity, None),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["lost.rs".into()]
            })
        );
    }

    #[test]
    fn clean_auto_merge_path_is_not_resolution_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "copy.txt", "worker\nold\n", "unnamed worker change");
        git(repo, &["checkout", "main"]);
        commit(repo, "copy.txt", "old\ntarget\n", "unnamed target change");
        git(repo, &["checkout", "factory/worker"]);
        git(repo, &["merge", "--no-ff", "main", "-m", "cas-taskb: sync"]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        let identity = TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-taskb".into()),
            known_commits: vec![tip.clone()],
        };
        assert!(
            merge_resolution_paths(repo, &tip, &identity)
                .unwrap()
                .is_empty()
        );
        assert!(merge_tip_content_presence(repo, "main", &tip, None, &identity, None).is_none());
    }

    #[test]
    fn revert_of_edit_then_delete_rejects_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        let delivery = commit(repo, "copy.txt", "delivered\nkeep\n", "cas-taskb: delivery");
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        let edit = commit(repo, "copy.txt", "edited\nkeep\n", "edit delivery");
        git(repo, &["revert", "--no-edit", &edit]);
        commit(repo, "copy.txt", "keep\n", "delete without replacement");
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn override_naming_dropping_merge_rejects_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        let delivery = commit(repo, "copy.txt", "delivery\n", "cas-taskb: delivery");
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "-s",
                "ours",
                "factory/worker",
                "-m",
                "drop delivery",
            ],
        );
        let dropping = git(repo, &["rev-parse", "HEAD"]);
        let review =
            format!("reviewed-drop: {dropping} -- should not count its second-parent diff");
        let error = validated_delivery_drop_review(
            repo,
            &delivery,
            "main",
            &["copy.txt".into()],
            Some(&review),
        )
        .unwrap_err();
    }

    #[test]
    fn deleting_one_duplicate_does_not_transfer_line_ownership_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(
            repo,
            "copy.txt",
            "duplicate();\nseparator();\n",
            "baseline duplicate",
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        let delivery = commit(
            repo,
            "copy.txt",
            "duplicate();\nseparator();\nduplicate();\n",
            "cas-taskb: second duplicate",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        commit(
            repo,
            "copy.txt",
            "duplicate();\nseparator();\n",
            "delete owned duplicate",
        );
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn unlabeled_inverse_patch_cannot_certify_supersession_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        let delivery = commit(
            repo,
            "copy.txt",
            "modern();\n",
            "cas-taskb: change existing line",
        );
        git(repo, &["checkout", "main"]);
        git(
            repo,
            &["merge", "--no-ff", "factory/worker", "-m", "integrate"],
        );
        commit(
            repo,
            "copy.txt",
            "old\n",
            "restore baseline with an ordinary subject",
        );
        assert_eq!(
            delivery_content_presence_on_target(repo, &delivery, "main"),
            DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            }
        );
    }

    #[test]
    fn merge_resolution_itself_is_task_content_cas_0930() {
        let dir = fixture();
        let repo = dir.path();
        commit(repo, "work.rs", "legacy();\n", "cas-taskb: delivery");
        git(repo, &["checkout", "main"]);
        git(repo, &["merge", "--no-ff", "--no-commit", "factory/worker"]);
        let merge = commit(repo, "work.rs", "modern();\n", "cas-taskb: QA resolution");
        let mut window = window();
        window.identity.known_commits.push(merge.clone());
        assert_eq!(
            merge_tip_content_presence(repo, "main", &merge, Some(&window), &window.identity, None),
            Some(DeliveryContentPresence::Superseded {
                paths: vec!["work.rs".into()],
                commits: vec![merge.clone()],
            })
        );
    }

    #[test]
    fn the_delivery_base_is_the_first_parent_of_the_earliest_task_commit() {
        let dir = fixture();
        let p = dir.path();
        let parent = git(p, &["rev-parse", "HEAD"]);
        let tip = commit(p, "work.rs", "own\n", "cas-taskb: the delivery");

        let base = delivery_base(p, "main", &window(), Some(&tip))
            .expect("an attributable delivery must yield a base");
        assert_eq!(
            base, parent,
            "the base is the commit the delivery is measured against, not the delivery itself"
        );
    }

    #[test]
    fn the_delivery_base_survives_a_merge_into_the_target_before_close() {
        // cas-9c1e: the exact shape that made the close gate unsatisfiable.
        // `merge-base(HEAD, main)` becomes the delivery commit once the
        // supervisor merges, which would leave an empty proof surface.
        let dir = fixture();
        let p = dir.path();
        let parent = git(p, &["rev-parse", "HEAD"]);
        let tip = commit(p, "work.rs", "own\n", "cas-taskb: the delivery");

        git(p, &["checkout", "-q", "main"]);
        git(
            p,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "merge worker",
                "factory/worker",
            ],
        );
        git(p, &["checkout", "-q", "factory/worker"]);

        assert_eq!(
            git(p, &["merge-base", "HEAD", "main"]),
            tip,
            "precondition: the old merge-base rule would have returned the delivery commit"
        );
        assert_eq!(
            delivery_base(p, "main", &window(), Some(&tip)).as_deref(),
            Some(parent.as_str()),
            "the base must still be the delivery's own first parent after the merge"
        );
        assert!(
            !paths(p, "main", &window(), Some(&tip))
                .expect("paths must resolve")
                .is_empty(),
            "the proof surface must not be empty: that is what made the gate unsatisfiable"
        );
    }

    #[test]
    fn qa_attribution_ignores_incoming_merge_and_whitespace_only_vue_gh_1037() {
        let dir = fixture();
        let repo = dir.path();
        assert_eq!(qa_paths(repo, "main", &window(), None), None);
        git(repo, &["checkout", "-q", "main"]);
        commit(
            repo,
            "incoming.vue",
            "<template><p>Incoming</p></template>\n",
            "staging UI",
        );
        git(repo, &["checkout", "-q", "factory/worker"]);
        git(
            repo,
            &["merge", "-q", "--no-ff", "-m", "sync staging", "main"],
        );
        let merge_tip = git(repo, &["rev-parse", "HEAD"]);
        // GH #1037 and cas-2664 (7) state the same fact from two gates:
        // `incoming.vue` reached the lane through a merge of the target, so
        // it is target content, not this task's delivery. QA must not demand
        // evidence for it (#1037), and proof/attribution must not charge it
        // to the task (cas-2664). This assertion used to pin the raw-path
        // behaviour that predates cas-2664; both views now exclude it.
        assert!(
            !paths(repo, "main", &window(), Some(&merge_tip))
                .unwrap()
                .contains(&"incoming.vue".into())
        );
        // The empty QA set stays authoritative (`Some`), not "unattributable"
        // (`None`), so the QA gate cannot fall back to the merge's whole diff.
        assert_eq!(
            qa_paths(repo, "main", &window(), Some(&merge_tip)),
            Some(vec![])
        );

        commit(
            repo,
            "app.vue",
            "<template><p>Hello</p></template>\n",
            "initial UI",
        );
        let base = git(repo, &["rev-parse", "HEAD"]);
        std::fs::write(
            repo.join("app.vue"),
            "<template> <p>Hello</p> </template>\n",
        )
        .unwrap();
        git(repo, &["add", "app.vue"]);
        git(repo, &["commit", "-qm", "format only"]);
        let formatted = git(repo, &["rev-parse", "HEAD"]);
        assert!(
            crate::qa_pass::delivery_content_paths(repo, &base, &formatted)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_delivery_base_does_not_move_when_the_checkout_does() {
        // The second observed failure: with the worker idle, the gate inspected
        // a checkout parked on another branch and demanded proof over that
        // branch's whole diff. The base must depend on the delivery, not on
        // whatever HEAD happens to be.
        let dir = fixture();
        let p = dir.path();
        let parent = git(p, &["rev-parse", "HEAD"]);
        let tip = commit(p, "work.rs", "own\n", "cas-taskb: the delivery");
        let from_worker = delivery_base(p, "main", &window(), Some(&tip));

        git(p, &["checkout", "-q", "main"]);
        assert_eq!(
            delivery_base(p, "main", &window(), Some(&tip)),
            from_worker,
            "the same delivery must resolve the same base from any checkout"
        );
        assert_eq!(from_worker.as_deref(), Some(parent.as_str()));
    }

    #[test]
    fn a_multi_commit_unmerged_delivery_still_bases_on_its_branch_point() {
        // Guards the unchanged case: the base spans the whole delivery, not
        // just its last commit.
        let dir = fixture();
        let p = dir.path();
        let branch_point = git(p, &["rev-parse", "HEAD"]);
        commit(p, "first.rs", "one\n", "cas-taskb: first");
        let tip = commit(p, "second.rs", "two\n", "cas-taskb: second");

        assert_eq!(
            delivery_base(p, "main", &window(), Some(&tip)).as_deref(),
            Some(branch_point.as_str()),
            "an unmerged multi-commit delivery is proven from its branch point"
        );
        let changed = paths(p, "main", &window(), Some(&tip)).unwrap();
        assert!(
            changed.contains(&"first.rs".to_string()) && changed.contains(&"second.rs".to_string()),
            "both commits are in the surface: {changed:?}"
        );
    }

    #[test]
    fn crate_names_are_not_foreign_task_ids() {
        let dir = fixture();
        let p = dir.path();
        commit(
            p,
            "crate_change.rs",
            "own\n",
            "fix cas-cli build and cas-core integration",
        );
        commit(p, "foreign.rs", "foreign\n", "cas-a1b2: unrelated task");
        // cas-26d0: squash PR numbers must not hide earlier trailing task tags.
        let squashed = commit(p, "squashed.rs", "foreign\n", "fix: unrelated delivery (cas-a1b2) (#123)");
        let bracketed = commit(p, "bracketed.rs", "foreign\n", "fix: unrelated delivery [cas-a1b2] (#124)");
        commit(
            p,
            "explicit.rs",
            "explicit\n",
            "cas-taskb: follow up on cas-a1b2",
        );
        let known = commit(p, "recorded.rs", "known\n", "cas-cafe: recorded delivery");
        let mut scope = window();
        scope.identity.known_commits.push(known);
        for sha in [squashed, bracketed] {
            assert!(commit_claims_another_task(p, &sha, &scope.identity),
                "trailing PR annotation must not hide task ownership: {sha}");
        }
        let stat = diff_stat(p, "main", &scope, None).unwrap().stat;
        assert!(
            stat.contains("crate_change.rs"),
            "crate wording must remain attributed: {stat}"
        );
        assert!(
            !stat.contains("foreign.rs") && !stat.contains("squashed.rs") && !stat.contains("bracketed.rs"),
            "other task IDs must remain excluded: {stat}"
        );
        assert!(
            stat.contains("explicit.rs") && stat.contains("recorded.rs"),
            "own task ID and known commit must take precedence: {stat}"
        );
    }

    #[test]
    fn historical_record_receipt_requires_audited_supervisor_exception() {
        let dir = fixture();
        let p = dir.path();
        commit(
            p,
            "hotfix.rs",
            "pub fn fixed() {}\n",
            "hotfix delivered before record task",
        );
        git(p, &["checkout", "main"]);
        git(
            p,
            &["merge", "--no-ff", "factory/worker", "-m", "hotfix merge"],
        );
        let receipt = git(p, &["rev-parse", "HEAD"]);
        let mut scope = window();
        scope.not_before += chrono::Duration::days(2);
        scope.task_floor = scope.not_before;
        let _ = validate_task_commit_receipt(p, &receipt, "main", &scope)
                .unwrap_err();
        scope.supervisor_override_reason = Some("record previously delivered hotfix".into());
        validate_task_commit_receipt(p, &receipt, "main", &scope).unwrap();
        let outcome = check_zero_commit_close(
            p,
            "main",
            "cas-taskb",
            &TaskType::Bug,
            None,
            false,
            None,
            Some(&receipt),
            Some(&scope),
        );
        assert!(
            matches!(outcome, ZeroCommitCloseOutcome::ProceedWithReceipt(_)),
            "{outcome:?}"
        );
        // An epoch exception does not authorize an unmerged receipt.
        git(p, &["checkout", "factory/worker"]);
        let unmerged = commit(p, "other.rs", "unmerged\n", "another change");
        let _ = validate_task_commit_receipt(p, &unmerged, "main", &scope)
                .unwrap_err();
    }

    /// cas-aacc: a cancelled delivery explicitly assigned to a successor can
    /// be re-landed unchanged, including a port whose subject names its sources.
    #[test]
    fn cancelled_delivery_transfers_only_to_its_successor_cas_aacc() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        for (status, successor, repo_selector, foreign_tail, integrated, allowed) in [
            (TaskStatus::Cancelled, Some("cas-bbbb"), "project:handoff", false, false, true),
            (TaskStatus::Cancelled, Some("cas-bbbc"), "project:handoff", false, false, false),
            (TaskStatus::Cancelled, Some("cas-bbbb5"), "project:handoff", false, false, false),
            (TaskStatus::Cancelled, None, "project:handoff", false, false, false),
            (TaskStatus::Open, Some("cas-bbbb"), "project:handoff", false, false, false),
            (TaskStatus::Cancelled, Some("cas-bbbb"), "project:another", false, false, false),
            (TaskStatus::Cancelled, Some("cas-bbbb"), "project:handoff", true, false, false),
            (TaskStatus::Cancelled, Some("cas-bbbb"), "project:handoff", false, true, true),
        ] {
            let dir = fixture();
            let repo = dir.path();
            std::fs::write(repo.join(".git/info/exclude"), ".cas/\n").unwrap();
            let root = crate::store::init_cas_dir(repo).unwrap();
            std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='handoff'\n").unwrap();
            let base = git(repo, &["rev-parse", "main"]);
            let first = commit(repo, "one.rs", "first\n", "fix(cas-aaaa): repair part one");
            let port = commit(repo, "two.rs", "second\n", "fix: reviewed port (cas-cccc)");
            git(repo, &["update-ref", "refs/remotes/origin/factory/old-cas-aaaa", &port]);
            if integrated {
                git(repo, &["branch", "-f", "main", &port]);
            }
            git(repo, &["update-ref", "refs/remotes/origin/main", "main"]);
            let target = cas_types::WorkTarget { repo_selector: "project:handoff".into(), target_branch: "main".into() };
            let mut previous = Task::new("cas-aaaa".into(), "Cancelled repair".into());
            previous.status = status;
            previous.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Cancelled {
                superseded_by: successor.map(str::to_owned),
            });
            previous.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: repo_selector.into(), target_branch: "main".into() });
            previous.deliverables.historical_factory_branch_anchors = vec![port.clone()];
            // The incident's invalid old start boundary cannot be reused as
            // the successor's boundary or prevent exact-receipt handoff.
            previous.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: target.clone(), assignee: "old".into(), branch: "factory/old-cas-aaaa".into(), base_sha: "a".repeat(40),
            });
            let store = crate::store::open_task_store(&root).unwrap();
            store.add(&previous).unwrap();
            let previous_snapshot = serde_json::to_value(store.get(&previous.id).unwrap()).unwrap();
            let mut task = Task::new("cas-bbbb".into(), "Successor repair".into());
            task.assignee = Some("worker".into());
            task.deliverables.work_target = Some(target.clone());
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: target, assignee: "worker".into(), branch: "factory/worker".into(),
                base_sha: if integrated { port.clone() } else { base },
            });
            if status == TaskStatus::Open {
                task.deliverables.factory_branch_anchor = Some(port.clone());
            }
            if foreign_tail {
                commit(repo, "foreign.rs", "foreign\n", "fix(cas-dddd): unrelated delivery");
            } else if integrated {
                commit(repo, "new.rs", "new\n", "fix(cas-bbbb): new successor work");
            }
            let result = task_commit_identity_in_repo(repo, &task, None);
            assert_eq!(result.is_ok(), allowed, "{status:?}, {successor:?}, foreign={foreign_tail}, integrated={integrated}: {result:?}");
            if let Ok(identity) = result {
                assert_eq!(identity.matches_known_commit(&first), !integrated);
                assert_eq!(identity.matches_known_commit(&port), !integrated);
            }
            assert_eq!(serde_json::to_value(store.get(&previous.id).unwrap()).unwrap(), previous_snapshot);
        }
    }

    #[tokio::test]
    async fn receipt_upper_boundary_excludes_later_sibling_commit() {
        use crate::mcp::CasService;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = fixture();
        let p = dir.path();
        commit(p, "first.md", "first\n", "first part");
        let receipt = commit(p, "second.md", "second\n", "second part");
        commit(p, "sibling.rs", "foreign\n", "cas-sibling: other task");
        let stat = render_close_diff_stat(p, "main", Some(&window()), Some(&receipt));
        assert!(
            stat.contains("first.md") && stat.contains("second.md") && !stat.contains("sibling.rs"),
            "{stat}"
        );

        git(p, &["reset", "--hard", &receipt]);
        git(p, &["checkout", "main"]);
        git(p, &["merge", "--no-ff", "-m", "merge delivered task", "factory/worker"]);
        git(p, &["update-ref", "refs/remotes/origin/main", "main"]);
        git(p, &["update-ref", "refs/remotes/origin/factory/worker", &receipt]);
        std::fs::write(p.join(".git/info/exclude"), ".cas/\n").unwrap();
        let root = crate::store::init_cas_dir(p).unwrap();
        std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = false\n[verification]\nenabled = false\n").unwrap();
        env.set("CAS_ROOT", &root);
        let wt = root.join("worktrees/worker");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        git(p, &["worktree", "add", "-q", "-b", "factory/worker-cas-next", wt.to_str().unwrap(), "main"]);
        let next_tip = commit(&wt, "next.md", "unrelated work\n", "follow-up on another task");
        let store = crate::store::open_task_store(&root).unwrap();
        let mut task = Task::new("cas-taskb".into(), "Delivered task".into());
        task.created_at = window().task_floor;
        task.depth = cas_types::TaskDepth::Light;
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.risk = vec![TaskRisk::None];
        task.deliverables.factory_branch_anchor = Some(receipt.clone());
        task.deliverables.parked_branch = Some("factory/worker".into());
        store.add(&task).unwrap();
        let mut next = Task::new("cas-next".into(), "Active next task".into());
        next.status = TaskStatus::InProgress;
        next.assignee = Some("worker".into());
        next.deliverables.factory_branch_anchor = Some(next_tip.clone());
        next.deliverables.parked_branch = Some("factory/worker-cas-next".into());
        store.add(&next).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        agents.register(&cas_types::Agent::new_with_role(
            "worker".into(), "worker".into(), cas_types::AgentRole::Worker,
        )).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("worker".into());
        let service = CasService::new(core, None);
        let request = serde_json::from_value(serde_json::json!({
            "action": "close", "id": task.id, "reason": "delivery already merged",
        })).unwrap();
        let result = service.task(Parameters(request)).await.unwrap();
        let text = result.content.into_iter().filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text), _ => None,
        }).collect::<Vec<_>>().join("\n");
        let detail = if let Some((_, reference)) = text.split_once("Details: ") {
            let path = reference.split_once(" (SHA-256 ").unwrap().0;
            std::fs::read_to_string(path).expect("close detail artifact exists")
        } else {
            text
        };
        assert!(detail.contains("first.md") && detail.contains("second.md"), "{detail}");
        assert!(
            !detail.contains("next.md"),
            "next task's diff was attributed to the old delivery: {detail}"
        );
        assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::Closed);
        assert_eq!(store.get(&next.id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), next_tip);
    }

    #[test]
    fn value_only_ignores_earlier_task_merged_on_remote_target() {
        let dir = fixture();
        let p = dir.path();
        let prior = commit(
            p,
            "prior.rs",
            "pub fn prior() {}\n",
            "cas-taska: prior delivery",
        );
        git(p, &["update-ref", "refs/remotes/origin/main", &prior]);
        commit(p, "copy.txt", "new\n", "cas-taskb: edit value");
        assert!(check_value_only_branch_violations(p, "main", None, &window().identity).is_empty());
        assert!(
            violations(p, "main", &window(), &|status| status != 'M')
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn receipt_diff_includes_unnamed_predecessor_of_two_commit_delivery() {
        let dir = fixture();
        let p = dir.path();
        commit(p, "first.md", "first\n", "first part");
        let receipt = commit(p, "second.md", "second\n", "second part");
        git(p, &["update-ref", "refs/remotes/origin/main", &receipt]);
        let stat = render_close_diff_stat(p, "main", Some(&window()), Some(&receipt));
        assert!(
            stat.contains("first.md") && stat.contains("second.md"),
            "{stat}"
        );
        let mut restarted = window();
        restarted.not_before += chrono::Duration::days(1);
        let stat = render_close_diff_stat(p, "main", Some(&restarted), Some(&receipt));
        assert!(
            stat.contains("first.md") && stat.contains("second.md"),
            "{stat}"
        );
    }
    #[test]
    fn no_code_after_reset_to_remote_trunk_ignores_inherited_code() {
        let dir = fixture();
        let p = dir.path();
        let release = commit(
            p,
            "release.rs",
            "pub fn released() {}\n",
            "merged epic release",
        );
        git(p, &["update-ref", "refs/remotes/origin/main", &release]);
        git(p, &["reset", "--hard", "origin/main"]);
        commit(p, "NOTES.md", "release notes\n", "cas-taskb: documentation");
        assert_eq!(
            has_task_attributable_reviewable_changes(p, "main", &window()),
            Some(false)
        );
    }

    /// GH #2163: a lane bound to an epic is told to merge the released trunk,
    /// whose unnamed commits changed other specs. Park and the capped runner
    /// must own only the task's spec edits, before and after that sync.
    #[test]
    fn released_trunk_merge_brings_no_stability_obligation_gh2163() {
        use crate::factory_worker_check::{PassingTests, diff_base, javascript, stability::{self, Identity, Proof}};
        let dir = fixture();
        let p = dir.path();
        let case = |name: &str| format!("test('{name}', () => {{}});\n");
        git(p, &["checkout", "-qb", "epic", "main"]);
        commit(p, "own.test.js", &case("kept"), "cas-taska: epic work");
        git(p, &["checkout", "-q", "main"]);
        commit(p, "qbo.test.js", &(case("kept") + &case("released")), "Update QBO sync spec (#412)");
        git(p, &["checkout", "-q", "-B", "factory/worker", "epic"]);
        commit(p, "own.test.js", &(case("kept") + &case("typed")), "cas-taskb: type the renderer spec");
        git(p, &["merge", "-q", "--no-ff", "main", "-m", "Merge remote-tracking branch 'origin/main'"]);
        let tip = commit(p, "own.test.js", &(case("kept") + &case("typed") + &case("synced")),
            "cas-taskb: retype after sync");
        let window = window();
        let paths = paths(p, "epic", &window, Some(&tip)).unwrap();
        assert_eq!(paths, ["own.test.js"]);
        let ranges = range_bounds(p, "epic", &window, Some(&tip)).unwrap();
        let (tests, widened) = stability::requirements(p, &tip, "epic", &paths, Some(&ranges)).unwrap();
        let owned = vec![Identity::exact("own.test.js", "synced"), Identity::exact("own.test.js", "typed")];
        assert_eq!((tests, widened), (owned.clone(), vec![]));
        // The runner selects the same tests from the file the worker names,
        // and its receipt alone satisfies park.
        let base = diff_base(p, Some("epic")).unwrap();
        assert_eq!(javascript::changed_tests(p, &base, &tip, &paths, None).unwrap(), owned);
        let root = tempfile::tempdir().unwrap();
        stability::record(root.path(), p, &tip, Proof { runner: "jest".into(), tests: owned.clone(),
            consecutive_passes: 5, elapsed_ms: 0, inactive: Vec::new() }).unwrap();
        let passing = PassingTests::new(root.path(), p, &tip).with_target("epic");
        assert!(stability::missing(&passing, &owned).is_empty());
    }

    /// cas-24d8: the ownership walk skips edges that leave the path's blob
    /// unchanged (a long run of unrelated commits, a side merge that never
    /// touches the file) without losing the edge that does change it.
    #[test]
    fn unrelated_history_is_skipped_but_a_later_deletion_is_still_caught_cas_24d8() {
        let dir = fixture();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "HEAD"]);
        let delivery = commit(
            repo,
            "copy.txt",
            "old\ndelivered();\n",
            "cas-taskb: delivery",
        );
        for index in 0..40 {
            commit(
                repo,
                "other.txt",
                &format!("{index}\n"),
                &format!("unrelated {index}"),
            );
        }
        git(repo, &["checkout", "-qb", "side"]);
        commit(repo, "side.txt", "side\n", "side work");
        git(repo, &["checkout", "-q", "factory/worker"]);
        git(
            repo,
            &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
        );
        git(repo, &["branch", "-f", "main", "HEAD"]);
        assert_eq!(
            delivery_evolution::line_content_presence(repo, &base, &delivery, "main", "copy.txt")
                .unwrap(),
            Some(DeliveryContentPresence::Present {
                paths: vec!["copy.txt".into()]
            })
        );
        commit(repo, "copy.txt", "old\n", "drop the delivered line");
        git(repo, &["branch", "-f", "main", "HEAD"]);
        assert_eq!(
            delivery_evolution::line_content_presence(repo, &base, &delivery, "main", "copy.txt")
                .unwrap(),
            Some(DeliveryContentPresence::Dropped {
                paths: vec!["copy.txt".into()]
            })
        );
    }
}
