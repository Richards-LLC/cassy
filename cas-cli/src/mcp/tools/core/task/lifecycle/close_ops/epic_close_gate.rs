//! Branch content direction and the epic close merge gate.
use super::*;

/// Which way does a factory branch's content point relative to the integration
/// target, restricted to the paths that branch actually delivers? (cas-b192)
///
/// The epic close guard reasoned purely about REACHABILITY: commits in
/// `target..branch` meant "unmerged", and the printed remediation said
/// `git merge --no-ff <branch>`. That collapses two opposite situations into
/// one confident verdict. A lane whose work landed via an epic squash and was
/// then refactored by later lanes is *behind* the target, and merging it
/// re-opens the pre-refactor files. Measured against the real
/// `factory/young-jaguar-27` and `origin/main`: the plain merge stops with 11
/// conflicts, and resolving them the way an operator who was just told "this
/// must be merged" naturally would (accept incoming) exits 0 — a clean,
/// committable, successful-looking merge that deletes 2,700 shipped lines.
///
/// So this asks a containment question rather than a reachability one, and it
/// is deliberately THREE-valued. "Cannot tell" is a real answer here: an older
/// version of a line and a newly written line are indistinguishable by text
/// alone, and a guard that silently picks a side when it cannot tell is how
/// this defect class gets rebuilt in a new shape.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum BranchContentDirection {
    /// Every path this branch delivers is byte-identical on the target. Its
    /// content has landed — by whatever route — so merging gains nothing and
    /// only pollutes history. This is the `noble-octopus-51` shape: one commit
    /// unreachable from main, yet `git diff main..branch` over that commit's
    /// own three files is empty.
    ContentPresent { paths: Vec<String> },
    /// The branch differs from the target on paths the TARGET has moved since
    /// their merge base. The branch is behind on exactly the files it would
    /// bring, so merging is at best a conflict storm and at worst a revert.
    /// `candidate_paths` are the delivery paths the target has NOT touched and
    /// which still differ: possible genuinely unlanded work that a human must
    /// look at. Naming them is what keeps a refusal from silently discarding
    /// real work stranded in a stale lane.
    BehindTarget {
        stale_paths: Vec<String>,
        candidate_paths: Vec<String>,
    },
    /// The branch differs and the target has not touched those paths at all.
    /// This is genuine unmerged work and a merge instruction is legitimate.
    ContentAbsent { paths: Vec<String> },
    /// Measurement failed. Say so rather than guess in either direction.
    Unknown { reason: String },
}

impl BranchContentDirection {
    /// Is it safe to print a `git merge` instruction for this branch?
    ///
    /// Only [`Self::ContentAbsent`] qualifies. Both `ContentPresent` and
    /// `BehindTarget` describe branches whose merge is useless or destructive,
    /// and `Unknown` means we do not know — none of which may produce a
    /// confident destructive instruction.
    pub(crate) fn merge_instruction_is_safe(&self) -> bool {
        matches!(self, Self::ContentAbsent { .. })
    }
}

/// Run `git` in `repo_path`, returning trimmed stdout on success.
/// cas-43d2: subjects of the commits a worker added to its plain lane
/// between `recorded` and `tip`. A worker that merges its target (or the
/// default branch) mid-task brings in commits that are not its own, so
/// commits reachable from those branches and the merge commits are left out.
pub(super) fn own_lane_subjects(
    repo_path: &std::path::Path,
    task: &Task,
    recorded: &str,
    tip: &str,
) -> Result<Vec<String>, String> {
    let mut excluded: Vec<String> = task.deliverables.work_target.as_ref()
        .map(|target| preferred_live_target_ref_for_delivery(repo_path, &target.target_branch, task.delivery_mode).0)
        .into_iter()
        .collect();
    if git_ref_exists(repo_path, "refs/remotes/origin/HEAD") {
        excluded.push("refs/remotes/origin/HEAD".to_string());
    }
    let range = format!("{recorded}..{tip}");
    let mut args = vec!["log", "--no-merges", "--format=%H%x1f%s", range.as_str()];
    let negated: Vec<String> = excluded.iter().map(|target| format!("^{target}")).collect();
    args.extend(negated.iter().map(String::as_str));
    let upstream = task.deliverables.work_target.as_ref()
        .map(|target| task_attribution::upstream_refs(repo_path, &target.target_branch, task))
        .unwrap_or_default();
    args.extend(upstream.iter().map(String::as_str));
    args.push("--");
    let mut subjects = Vec::new();
    for record in git_stdout_lines(repo_path, &args)? {
        let (commit, subject) = record.split_once('\u{1f}')
            .ok_or_else(|| "cannot read authored commit subject".to_string())?;
        if subject == REFERENCE_HISTORY_REGEN_SUBJECT
            && is_reference_history_regeneration(repo_path, commit)
        {
            continue;
        }
        subjects.push(subject.to_string());
    }
    Ok(subjects)
}

pub(super) fn git_stdout_lines(repo_path: &std::path::Path, args: &[&str]) -> Result<Vec<String>, String> {
    use crate::bounded_process::Command;

    let out = Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .measurement_output()
        .map_err(|error| format!("failed to run git {}: {error}", args.join(" ")))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed (exit {})",
            args.join(" "),
            out.status
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect())
}

/// Classify `branch_ref` against the integration target named by `target_ref`,
/// reading BOTH the local ref and its remote-tracking counterpart (cas-69f0).
///
/// A checkout whose local `main` trails `origin/main` otherwise measures every
/// lane against stale main. Measured on the real repo: with local main two
/// merges behind, `factory/steady-kestrel-84` read ContentAbsent and the guard
/// offered a merge command for content that was already on `origin/main`,
/// where the same lane read ContentPresent. Same code, same lane, opposite
/// verdict, differing only in which ref the name resolved to.
///
/// This deliberately reuses the local-or-remote pattern the squash-content
/// reconciliation already applies, rather than inventing a third resolution
/// strategy: a second, subtly different notion of "which ref is the target"
/// would itself be the next defect.
///
/// Combining rule, chosen to fail safe in the direction that matters: content
/// PRESENT on either reading wins, because merging is then unnecessary under
/// any plausible reading; a merge instruction is emitted only when EVERY
/// reading says the content is absent.
pub(crate) fn branch_content_direction(
    repo_path: &std::path::Path,
    branch_ref: &str,
    target_ref: &str,
) -> BranchContentDirection {
    // `origin/main` passed explicitly needs no second reading, and a ref that
    // does not resolve locally is already handled by the remote candidate.
    let mut candidates: Vec<String> = vec![target_ref.to_string()];
    if !target_ref.starts_with("origin/") {
        candidates.push(format!("origin/{target_ref}"));
    }
    let readings: Vec<BranchContentDirection> = candidates
        .iter()
        .filter(|candidate| git_ref_exists(repo_path, candidate))
        .map(|candidate| branch_content_direction_against_ref(repo_path, branch_ref, candidate))
        .collect();

    if readings.is_empty() {
        // Preserve the single-ref function's own diagnostics (unsafe name,
        // missing target, ...) instead of inventing a vaguer message here.
        return branch_content_direction_against_ref(repo_path, branch_ref, target_ref);
    }
    if let Some(present) = readings
        .iter()
        .find(|r| matches!(r, BranchContentDirection::ContentPresent { .. }))
    {
        return present.clone();
    }
    if let Some(behind) = readings
        .iter()
        .find(|r| matches!(r, BranchContentDirection::BehindTarget { .. }))
    {
        return behind.clone();
    }
    if let Some(absent) = readings
        .iter()
        .find(|r| matches!(r, BranchContentDirection::ContentAbsent { .. }))
        && readings
            .iter()
            .all(|r| matches!(r, BranchContentDirection::ContentAbsent { .. }))
    {
        return absent.clone();
    }
    readings
        .into_iter()
        .find(|r| matches!(r, BranchContentDirection::Unknown { .. }))
        .unwrap_or(BranchContentDirection::Unknown {
            reason: format!("no usable reading of target `{target_ref}`"),
        })
}

pub(super) fn branch_content_direction_with_snapshot(
    repo_path: &std::path::Path,
    branch_ref: &str,
    target_ref: &str,
    snapshot: &EpicGitSnapshot,
) -> BranchContentDirection {
    let mut candidates: Vec<String> = vec![target_ref.to_string()];
    if !target_ref.starts_with("origin/") {
        candidates.push(format!("origin/{target_ref}"));
    }
    let readings: Vec<BranchContentDirection> = candidates
        .iter()
        .filter(|candidate| snapshot.ref_exists(candidate))
        .map(|candidate| {
            branch_content_direction_against_ref_with_snapshot(
                repo_path,
                branch_ref,
                candidate,
                Some(snapshot),
            )
        })
        .collect();
    if readings.is_empty() {
        return branch_content_direction_against_ref_with_snapshot(
            repo_path,
            branch_ref,
            target_ref,
            Some(snapshot),
        );
    }
    if let Some(present) = readings
        .iter()
        .find(|r| matches!(r, BranchContentDirection::ContentPresent { .. }))
    {
        return present.clone();
    }
    if let Some(behind) = readings
        .iter()
        .find(|r| matches!(r, BranchContentDirection::BehindTarget { .. }))
    {
        return behind.clone();
    }
    if let Some(absent) = readings
        .iter()
        .find(|r| matches!(r, BranchContentDirection::ContentAbsent { .. }))
        && readings
            .iter()
            .all(|r| matches!(r, BranchContentDirection::ContentAbsent { .. }))
    {
        return absent.clone();
    }
    readings
        .into_iter()
        .find(|r| matches!(r, BranchContentDirection::Unknown { .. }))
        .unwrap_or(BranchContentDirection::Unknown {
            reason: format!("no usable reading of target `{target_ref}`"),
        })
}

/// Single-ref core of [`branch_content_direction`].
///
/// Paths are chunked before being handed to `git` so a lane touching thousands
/// of files cannot blow the argv limit and silently degrade the measurement
/// into a wrong answer.
pub(super) fn branch_content_direction_against_ref(
    repo_path: &std::path::Path,
    branch_ref: &str,
    target_ref: &str,
) -> BranchContentDirection {
    branch_content_direction_against_ref_with_snapshot(repo_path, branch_ref, target_ref, None)
}

pub(super) fn branch_content_direction_against_ref_with_snapshot(
    repo_path: &std::path::Path,
    branch_ref: &str,
    target_ref: &str,
    snapshot: Option<&EpicGitSnapshot>,
) -> BranchContentDirection {
    const PATH_CHUNK: usize = 64;

    if !is_safe_git_refname(branch_ref) || !is_safe_git_refname(target_ref) {
        return BranchContentDirection::Unknown {
            reason: format!("unsafe ref name in `{branch_ref}` or `{target_ref}`"),
        };
    }
    let snapshot_branch_ref = snapshot.and_then(|snapshot| {
        snapshot
            .read_ref(branch_ref)
            .read_ref()
            .map(str::to_string)
    });
    let branch_ref = snapshot_branch_ref.as_deref().unwrap_or(branch_ref);
    let ref_exists = |refname: &str| {
        snapshot.map_or_else(
            || git_ref_exists(repo_path, refname),
            |snapshot| snapshot.ref_exists(refname),
        )
    };
    if !ref_exists(branch_ref) {
        return BranchContentDirection::Unknown {
            reason: format!("branch ref `{branch_ref}` does not resolve"),
        };
    }
    if !ref_exists(target_ref) {
        return BranchContentDirection::Unknown {
            reason: format!("target ref `{target_ref}` does not resolve"),
        };
    }

    let merge_base = match git_stdout_lines(repo_path, &["merge-base", target_ref, branch_ref]) {
        Ok(lines) => match lines.into_iter().next() {
            Some(base) => base,
            None => {
                return BranchContentDirection::Unknown {
                    reason: format!(
                        "`{branch_ref}` and `{target_ref}` share no merge base (unrelated histories)"
                    ),
                };
            }
        },
        Err(reason) => return BranchContentDirection::Unknown { reason },
    };

    // The paths this branch actually delivers, i.e. what its own commits
    // touched since diverging. Comparing whole trees instead would drown the
    // signal in every unrelated file the target has moved on.
    let delivery_paths =
        match git_stdout_lines(repo_path, &["diff", "--name-only", &merge_base, branch_ref]) {
            Ok(paths) => paths,
            Err(reason) => return BranchContentDirection::Unknown { reason },
        };
    if delivery_paths.is_empty() {
        return BranchContentDirection::ContentPresent { paths: Vec::new() };
    }

    let mut differing: Vec<String> = Vec::new();
    for chunk in delivery_paths.chunks(PATH_CHUNK) {
        let mut args: Vec<&str> = vec!["diff", "--name-only", target_ref, branch_ref, "--"];
        args.extend(chunk.iter().map(String::as_str));
        match git_stdout_lines(repo_path, &args) {
            Ok(paths) => differing.extend(paths),
            Err(reason) => return BranchContentDirection::Unknown { reason },
        }
    }
    if differing.is_empty() {
        return BranchContentDirection::ContentPresent {
            paths: delivery_paths,
        };
    }

    // For each still-differing delivery path: has the TARGET moved it since the
    // merge base? If so the branch holds an older version of a file that has
    // since shipped, and merging re-opens it. If not, the branch may hold work
    // the target has never seen. Ask Git once for the complete set of paths
    // touched in the target range instead of starting one rev-list process per
    // path (a 50-file child otherwise costs 50 extra subprocesses).
    let range = format!("{merge_base}..{target_ref}");
    let mut target_touched_paths = std::collections::HashSet::new();
    for chunk in differing.chunks(PATH_CHUNK) {
        let mut args: Vec<&str> = vec![
            "log",
            "--format=",
            "--name-only",
            "--no-renames",
            &range,
            "--",
        ];
        args.extend(chunk.iter().map(String::as_str));
        match git_stdout_lines(repo_path, &args) {
            Ok(paths) => target_touched_paths.extend(paths),
            Err(reason) => return BranchContentDirection::Unknown { reason },
        }
    }

    let mut stale_paths = Vec::new();
    let mut candidate_paths = Vec::new();
    for path in differing {
        if target_touched_paths.contains(&path) {
            stale_paths.push(path);
        } else {
            candidate_paths.push(path);
        }
    }

    if stale_paths.is_empty() {
        BranchContentDirection::ContentAbsent {
            paths: candidate_paths,
        }
    } else {
        BranchContentDirection::BehindTarget {
            stale_paths,
            candidate_paths,
        }
    }
}

/// Per-epic close-time guard: reject Epic-task close when ANY child
/// task's own recorded factory anchor is not merged into the epic branch.
///
/// The sole non-ancestry exception is a rewritten/superseded anchor whose
/// task-specific content is proven on the local or remote-tracking parent by
/// an identical tip tree or cherry-equivalent patches. Live branch ancestry
/// is not required after that affirmative proof because squash merges leave
/// their source refs non-ancestral by design. A recycled or reset-to-parent
/// branch being zero-ahead remains insufficient without anchor content proof.
///
/// Runs IN ADDITION to (and AFTER) the existing
/// [`check_unmerged_epic_branches`] which only validates the epic's
/// own branch namespace. cas-8f8f extends the principle from "epic
/// branch" to "every child task's factory work".
///
/// Bypass-immune for the same reasons as cas-95ce
/// [`run_factory_branch_merge_gate`]: this is a data-state guard,
/// not a review gate. The close route is selected from the epic's persisted
/// delivery mode.
// gate[G-125 epic-close integrity]: Per-child epic merge gate (EPIC CLOSE CHECK INCOMPLETE / BLOCKED)
pub(crate) fn run_epic_close_merge_gate(
    task: &Task,
    req: &TaskCloseRequest,
    parent_branch: &str,
    repo_path: &std::path::Path,
    subtasks: &[Task],
) -> EpicCloseGateOutcome {
    run_epic_close_merge_gate_with_budget(
        task,
        req,
        parent_branch,
        repo_path,
        subtasks,
        EPIC_CLOSE_GATE_BUDGET,
    )
}

pub(super) fn run_epic_close_merge_gate_with_budget(
    task: &Task,
    _req: &TaskCloseRequest,
    parent_branch: &str,
    repo_path: &std::path::Path,
    subtasks: &[Task],
    budget: std::time::Duration,
) -> EpicCloseGateOutcome {
    if task.task_type != TaskType::Epic {
        return EpicCloseGateOutcome::Proceed;
    }
    let collection = collect_epic_branch_statuses_with_options(
        subtasks,
        parent_branch,
        repo_path,
        EpicStatusOptions {
            offset: 0,
            limit: None,
            summary: false,
            budget,
        },
    );
    if collection.budget_exhausted
        && !collection
            .statuses
            .iter()
            .any(EpicChildBranchStatus::blocks_epic_close)
    {
        let checked = collection.statuses.len();
        let unchecked = subtasks
            .iter()
            .skip(collection.offset + checked)
            .map(|child| format!("  - {}", child.id))
            .collect::<Vec<_>>();
        let reused = collection.reused_verdicts;
        let proven = checked.saturating_sub(reused);
        return EpicCloseGateOutcome::Incomplete(format!(
            "⚠️ EPIC CLOSE CHECK INCOMPLETE\n\n\
             Partial evaluation: checked {checked} of {total} child task(s) in the \
             {budget:?} soft close-gate budget ({reused} verdict(s) reused from earlier \
             attempts, {proven} proven now). The gate did not proceed and no close \
             mutation was attempted.\n\n\
             Child task(s) not checked:\n{unchecked}\n\n\
             The check is resumable: verdicts for closed children are saved, so \
             retrying the same close continues from the first unchecked child. \
             Retry until it completes, or run `epic_status` for a paged \
             diagnostic. When every child is terminal, a live registered \
             supervisor may instead close with supervisor_override=true and a \
             reason naming what was inspected; the unchecked children are \
             recorded in the decision note. This is a bounded fail-closed \
             result, not an unknown mutation outcome.",
            total = collection.total_children,
            budget = budget,
            unchecked = unchecked.join("\n"),
        ));
    }
    let unchecked_note = if collection.budget_exhausted {
        format!(
            "\n\nPartial evaluation: checked {} of {} child task(s). Child task(s) not checked:\n{}",
            collection.statuses.len(), collection.total_children,
            subtasks.iter().skip(collection.offset + collection.statuses.len())
                .map(|child| format!("  - {}", child.id)).collect::<Vec<_>>().join("\n"),
        )
    } else { String::new() };
    let statuses = collection.statuses;
    // cas-7f60 (GH #1232): a lane the epic branch lacks is not stranded when
    // the default branch already carries it, by ancestry or by patch.
    let landed_on_default =
        epic_autoclose::landed_on_default_notes(&statuses, parent_branch, repo_path);
    let stranded: Vec<&EpicChildBranchStatus> = statuses
        .iter()
        .filter(|s| s.blocks_epic_close() && !landed_on_default.contains_key(&s.task_id))
        .collect();
    if stranded.is_empty() {
        let notes = statuses
            .iter()
            .filter_map(|s| {
                landed_on_default
                    .get(&s.task_id)
                    .map(String::as_str)
                    .or(s.merge_evidence_note.as_deref())
                    .or(s.content_evolution_note.as_deref())
            })
            .collect::<Vec<_>>();
        if !notes.is_empty() {
            return EpicCloseGateOutcome::ProceedWithNote(notes.join("\n"));
        }
        return EpicCloseGateOutcome::Proceed;
    }
    let mut detail = String::new();
    let mut cleaned_worktree_guidance = String::new();
    let mut any_merge_withheld = false;
    for s in &stranded {
        let child_target = subtasks
            .iter()
            .find(|child| child.id == s.task_id)
            .map(|child| child_delivery_target(child, parent_branch))
            .unwrap_or(parent_branch);
        // Round-1 cas-code-review autofix: use idiomatic `writeln!`
        // rather than the explicit `Write::write_fmt(format_args!(...))`
        // desugaring. `writeln!` returns Result; the surrounding
        // String backing cannot fail, so the discard is intentional.
        use std::fmt::Write as _;
        let recorded_anchor = s
            .recorded_anchor
            .as_deref()
            .map(|anchor| format!("; recorded anchor {anchor}"))
            .unwrap_or_default();
        if !s.dropped_paths.is_empty() {
            let _ = writeln!(
                detail,
                "  - {task} ({branch}): anchor is reachable from {parent}, but delivery content is absent from path(s): {paths}{recorded_anchor}",
                task = s.task_id,
                branch = s.factory_branches_label(),
                parent = child_target,
                paths = s.dropped_paths.join(", "),
                recorded_anchor = recorded_anchor,
            );
        } else if let Some(reason) = s.content_check_error.as_deref() {
            let _ = writeln!(
                detail,
                "  - {task} ({branch}): delivery content could not be proven on {parent}: {reason}{recorded_anchor}",
                task = s.task_id,
                branch = s.factory_branches_label(),
                parent = child_target,
                recorded_anchor = recorded_anchor,
            );
        } else {
            let _ = writeln!(
                detail,
                "  - {task} ({branch}): {n} commit(s) not on {parent}{recorded_anchor}",
                task = s.task_id,
                branch = s.factory_branches_label(),
                n = s.unmerged_count,
                parent = child_target,
                recorded_anchor = recorded_anchor,
            );
        }
        for branch in s
            .factory_branch
            .iter()
            .chain(s.additional_factory_branches.iter())
        {
            // cas-b192: NEVER print a merge instruction without first asking
            // which way the branch's content points. A lane that is behind the
            // target holds pre-refactor versions of files that have already
            // shipped; merging it is a revert wearing a merge's clothes, and
            // the operator reading this text is being told it is mandatory.
            let direction = s
                .content_directions
                .iter()
                .find(|(measured_branch, _)| measured_branch == branch)
                .map(|(_, direction)| direction.clone())
                .unwrap_or_else(|| branch_content_direction(repo_path, branch, child_target));
            match &direction {
                BranchContentDirection::ContentAbsent { .. } => {
                    let refspec = format!("{branch}:refs/remotes/origin/{branch}");
                    let remote = format!("origin/{branch}");
                    let [fetch, merge, remote_merge, _switch] =
                        match crate::worktree::GitOperations::git_remedies([
                            &["fetch", "origin", &refspec],
                            &["merge", "--no-ff", branch],
                            &["merge", "--no-ff", &remote],
                            &["switch", child_target],
                        ]) {
                            Ok(commands) => commands,
                            Err(refusal) => return EpicCloseGateOutcome::Reject(refusal),
                        };
                    let _ = writeln!(
                        cleaned_worktree_guidance,
                        "  - {task}: `{fetch}` then \
                         `{merge}` (or `{remote_merge}` when only the \
                         remote-tracking ref remains) — content measured as absent from \
                         {parent}, so this merge delivers work rather than reverting it",
                        task = s.task_id,
                        parent = child_target,
                    );
                }
                BranchContentDirection::ContentPresent { .. } => {
                    let _ = writeln!(
                        cleaned_worktree_guidance,
                        "  - {task}: DO NOT MERGE {branch} — every path it delivers is already \
                         byte-identical on {parent}. Its content has landed (squash or \
                         cherry-pick loses ancestry, not content); merging would only pollute \
                         history. Nothing to do for this child.",
                        task = s.task_id,
                        parent = child_target,
                    );
                }
                BranchContentDirection::BehindTarget {
                    stale_paths,
                    candidate_paths,
                } => {
                    let rescue = if candidate_paths.is_empty() {
                        "No delivery path looks unlanded.".to_string()
                    } else {
                        format!(
                            "Inspect these path(s) by hand before discarding the branch — they \
                             differ and {parent} has NOT touched them, so they may hold real \
                             unlanded work: {paths}.",
                            parent = child_target,
                            paths = candidate_paths.join(", "),
                        )
                    };
                    let _ = writeln!(
                        cleaned_worktree_guidance,
                        "  - {task}: DO NOT MERGE {branch} — it is BEHIND {parent}. {n} \
                         delivered path(s) differ because {parent} moved them after this lane \
                         branched ({sample}), so merging re-opens superseded content. {rescue}",
                        task = s.task_id,
                        parent = child_target,
                        n = stale_paths.len(),
                        sample = stale_paths
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", "),
                        rescue = rescue,
                    );
                }
                BranchContentDirection::Unknown { reason } => {
                    let _ = writeln!(
                        cleaned_worktree_guidance,
                        "  - {task}: cannot determine whether {branch}'s content is already on \
                         {parent}: {reason}. No merge instruction is offered, because a merge \
                         that cannot be measured may revert integrated work. Resolve by hand.",
                        task = s.task_id,
                        parent = child_target,
                    );
                }
            }
            if !direction.merge_instruction_is_safe() {
                any_merge_withheld = true;
            }
        }
    }
    // cas-b192: the headline and the per-child guidance must agree. When any
    // branch's content was measured as already-landed or behind, telling the
    // operator "each branch must be merged" is the destructive instruction
    // itself — a supervisor at 05:45 follows the headline, not the footnotes.
    let (headline, closing_instruction, guidance_heading) = if any_merge_withheld {
        (
            "⚠️ EPIC CLOSE BLOCKED — DO NOT BLIND-MERGE",
            "At least one branch below was measured as already landed or BEHIND \
             {parent}. Merging those is a revert, not an integration: it re-opens \
             files whose changes are already on the integration target. Follow the per-child guidance \
             literally and merge only what is marked as delivering absent content.",
            "Per-child guidance, measured by content rather than by ancestry:",
        )
    } else if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
        (
            "⚠️ MERGE REQUIRED",
            "Each child's factory branch below was measured as carrying content absent from {parent}, so the supervisor must merge each local factory branch before the epic can close. Do NOT push origin.",
            "Await supervisor local merge. If cleanup already removed the worktree, the supervisor merges the surviving branch directly from the epic checkout:",
        )
    } else {
        (
            "⚠️ MERGE REQUIRED",
            "Each child's factory branch below was measured as carrying content \
             absent from {parent}, so each must be merged before the epic can close.",
            // Unchanged wording for the all-clear-to-merge case: this sentence
            // is the documented cue for the worktree-already-cleaned path.
            "If cleanup already removed the worktree, merge the surviving branch \
             directly from the epic checkout (the branch, not the stale recorded SHA):",
        )
    };
    let delivery_route = if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
        "Delivery mode is local_merge: await supervisor local merge — the supervisor merges your local branch; do NOT push origin."
    } else {
        ""
    };
    EpicCloseGateOutcome::Reject(format!(
        "{headline}\n\n\
         {delivery_route}\n\n\
         Epic {epic_id} cannot close — {n} child task(s) have factory branches \
         whose delivery is not accounted for on {parent}:\n{detail}\n\
         {closing_instruction}\n\
         supervisor_override=true does not skip this check — it is a data-state \
         guard, not a review gate.\n\n\
         If you have inspected these lanes and they are genuinely stale — content \
         shipped by another route and since refactored — a live registered \
         supervisor may close with \
         `stranded_branch_override=\"<what you inspected and found>\"`. The \
         narrative and every measurement above are recorded as a decision note. \
         Use that rather than improvising a workaround; do NOT reach for \
         execution_note=no-code, which blocks the honest path and needs \
         proof_scope_fix to unwind.\n\n\
         Remediation when the worker worktree still exists:\n\
         - `{tool_prefix}factory action=worktree_merge id=<factory-branch> \
           task_id=<child-task-id>`\n\n\
         {guidance_heading}\n\
         {cleaned_worktree_guidance}\n\
         Diagnostic: run `{tool_prefix}factory action=epic_status id={epic_id}` \
         for a per-child report.{unchecked_note}",
        headline = headline,
        guidance_heading = guidance_heading,
        epic_id = task.id,
        n = stranded.len(),
        detail = detail,
        closing_instruction = closing_instruction.replace("{parent}", parent_branch),
        cleaned_worktree_guidance = cleaned_worktree_guidance,
        parent = parent_branch,
        tool_prefix = crate::mcp::tools::core::guidance::caller_prefix()
    ))
}
