//! Close proofs: platform and assembly risk, epic build proof, delivered tips, close flags, overrides and skip reasons.
use super::*;

/// File kinds that are web or documentation content. A delivery made only
/// of these cannot need a macOS native-command platform proof (cas-b4cc).
pub(super) const WEB_ONLY_EXTENSIONS: &[&str] = &[
    "css", "scss", "sass", "less", "html", "htm", "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts",
    "cts", "vue", "svelte", "astro", "json", "svg", "png", "jpg", "jpeg", "gif", "webp", "avif",
    "ico", "woff", "woff2", "md", "mdx", "rst", "adoc", "txt", "snap",
];

pub(super) fn is_web_only_path(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    file.rsplit_once('.')
        .is_some_and(|(_, extension)| WEB_ONLY_EXTENSIONS.contains(&extension))
}

/// cas-b4cc (GH #1023 finding 5): `risk=platform` declared on a delivery
/// whose every changed path is web or documentation content. cas-7d62, a web
/// CSS test, was asked for a macOS native-command receipt. The declared risk
/// is kept; this only says it looks wrong and names the logged supervisor
/// correction (cas-8d38). `None` when the risk is not platform, the diff is
/// unknown, or any path could be native.
pub(crate) fn platform_risk_implausibility(
    task: &Task,
    changed_paths: &[String],
) -> Option<String> {
    if !task.risk.contains(&TaskRisk::Platform)
        || changed_paths.is_empty()
        || !changed_paths.iter().all(|path| is_web_only_path(path))
    {
        return None;
    }
    let shown = changed_paths
        .iter()
        .take(3)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let more = changed_paths.len().saturating_sub(3);
    Some(format!(
        "⚠️ PLATFORM RISK LOOKS IMPLAUSIBLE: task {id} declares risk=platform, but every one of its \
         {count} changed path(s) is web or documentation content ({shown}{more}). A platform proof is a \
         macOS native-command receipt and does not apply to web-only work. The declared risk stays in \
         force until a supervisor corrects it: `{supervisor}task action=update id={id} risk=none \
         proof_scope_fix=true reason=\"web-only delivery; platform risk declared in error\"`.",
        id = task.id,
        count = changed_paths.len(),
        more = if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        },
        supervisor = crate::tools::core::guidance::supervisor_prefix(),
    ))
}

pub(super) fn declared_risk_close_gaps(
    task: &Task,
    changed_paths: &[String],
    proof_repo: &std::path::Path,
    required_platform: &str,
) -> Vec<String> {
    let mut gaps = Vec::new();
    if task.risk.contains(&TaskRisk::Platform)
        && let Some(missing) = platform_proof_missing_evidence(&task.deliverables.platform_proofs, required_platform)
    {
        gaps.push(format!(
            "platform_proof missing evidence: {}",
            missing.join(", ")
        ));
    }
    if task.risk.contains(&TaskRisk::Concurrency) && !has_loaded_proof_note(&task.notes) {
        gaps.push(format!(
            "loaded_proof missing evidence: {}",
            loaded_proof_missing_evidence(&task.notes)
        ));
    }
    if task.risk.contains(&TaskRisk::BlastRadius) {
        let (uncovered, notice) =
            uncovered_blast_radius_scope(proof_repo, changed_paths, &task.proof_targets);
        if !uncovered.is_empty() {
            gaps.push(format!(
                "blast-radius uncovered source modules: {}{}",
                uncovered.join(", "),
                notice,
            ));
        }
    }
    gaps
}

pub(super) fn matching_assembly_proof(
    notes: &str,
    repo: &std::path::Path,
    delivered: Option<&str>,
) -> Option<String> {
    let line = assembly_proof_line(notes)?;
    let head = scoped_proof_receipt_field(&line, "head=")?;
    git_commit_is_ancestor(repo, delivered?, &head).then_some(line)
}

/// cas-74cb: the tip an epic close answers for. A supplied commit receipt
/// wins; otherwise use the published epic branch, with a local fallback for
/// unpublished lanes and local_merge deliveries.
pub(super) fn epic_close_tip(task: &Task, commit_receipt: Option<&str>, repo: &std::path::Path) -> Option<String> {
    if let Some(receipt) = commit_receipt.filter(|receipt| is_safe_git_refname(receipt)) {
        return resolve_branch_sha(repo, &format!("{receipt}^{{commit}}"));
    }
    let branch = task
        .branch
        .as_deref()
        .map(str::to_string)
        .or_else(|| {
            task.is_tracking_only_epic().then(|| {
                task.deliverables
                    .work_target
                    .as_ref()
                    .map(|target| target.target_branch.clone())
                    .or_else(|| resolve_close_gate_default_branch(repo).ok())
            })?
        })
        .filter(|branch| is_safe_git_refname(branch))?;
    if task.delivery_mode != cas_types::DeliveryMode::LocalMerge {
        fetch_parent_branch_best_effort(repo, &branch);
    }
    let reference = preferred_live_target_ref_for_delivery(repo, &branch, task.delivery_mode).0;
    resolve_branch_sha(repo, &format!("{reference}^{{commit}}"))
}

/// Default-branch commits [`epic_ci_candidates`] searches for the landing.
pub(super) const EPIC_CI_WINDOW: usize = 50;
/// Candidate SHAs whose CI one epic close reads, each a bounded API call.
pub(super) const EPIC_CI_READS: usize = 4;

/// cas-c46f: the default-branch commits that may prove an epic's CI, as
/// `[landing, newest, .., landing + 1]`. `landing` is the first-parent commit
/// of `head` where the last of `deliveries` landed. Containment only grows
/// along first parents, so a binary search over a bounded window finds it.
/// Empty when no window commit contains every delivery.
pub(super) fn epic_ci_candidates(repo: &std::path::Path, head: &str, deliveries: &[String]) -> Vec<String> {
    let is_sha = |commit: &String| {
        matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    if deliveries.is_empty() || !deliveries.iter().all(is_sha) {
        return Vec::new();
    }
    let window = format!("--max-count={EPIC_CI_WINDOW}");
    let Ok(mut candidates) = git_stdout_lines(repo, &["rev-list", "--first-parent", &window, head])
    else {
        return Vec::new();
    };
    let landed = candidates.partition_point(|commit| {
        let exclude = format!("^{commit}");
        let mut args = vec!["rev-list", "--max-count=1", exclude.as_str()];
        args.extend(deliveries.iter().map(String::as_str));
        args.push("--");
        git_stdout_lines(repo, &args).is_ok_and(|missing| missing.is_empty())
    });
    candidates.truncate(landed);
    if let Some(landing) = candidates.pop() {
        candidates.insert(0, landing);
    }
    candidates
}

/// One integration proof for every code epic, including non-Rust deliveries.
/// Enforce CI only for confirmed no-queue GitHub repositories; otherwise keep
/// the existing containment policy. Without a queue, read successful CI or a
/// supervisor receipt on a landed default-branch commit containing the tip,
/// or every one of `deliveries` when the tip only stands in for them.
pub(super) fn epic_build_proof_basis(
    task: &Task,
    tip: Option<&str>,
    deliveries: &[String],
    repo: &std::path::Path,
    squash_target: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(tip) = tip else {
        return Ok(None);
    };
    let short = &tip[..tip.len().min(12)];
    let landed = squash_target.map(str::to_owned)
        .or_else(|| resolve_close_gate_default_branch(repo).ok())
        .and_then(|default| {
            let target = preferred_diff_target_ref(repo, &default);
            (git_ref_exists(repo, &target) && git_commit_is_ancestor(repo, tip, &target))
                .then_some((default, target))
        });
    if let Some((default, target)) = landed {
        let proof = (|| -> Result<String, String> {
            let timeout = std::time::Duration::from_secs(2);
            let binary = crate::github_repo::gh_binary();
            let queue =
                crate::github_repo::resolve_origin(repo, &binary, timeout).and_then(|github| {
                    crate::github_repo::merge_queue_enabled(
                        &github.canonical,
                        &default,
                        repo,
                        &binary,
                        timeout,
                    )
                });
            match queue {
                Ok(true) => {
                    return Ok(format!(
                        "its tip {short} is already contained in {target}, whose merge queue proved the landed tree"
                    ));
                }
                // Preserve the pre-existing containment path outside confirmed
                // no-queue GitHub repositories: local/non-GitHub projects and
                // unavailable queue metadata do not opt into this CI policy.
                Err(reason) => {
                    return Ok(format!(
                        "its tip {short} is already contained in {target}; merge queue state is unconfirmed ({reason}), so the existing containment proof is retained"
                    ));
                }
                Ok(false) => {}
            }
            // A cached/local main must not borrow CI while the remote main
            // has advanced. Read one current default SHA; no test is run.
            if crate::git_evidence::fetch_parent_branch_result(repo, &default)
                != BoundedFetch::Succeeded
            {
                return Err(format!(
                    "cannot refresh origin/{default} to read its exact SHA"
                ));
            }
            let target = format!("origin/{default}");
            let sha =
                resolve_branch_sha(repo, &target).ok_or("default branch SHA is unresolved")?;
            if !git_commit_is_ancestor(repo, tip, &sha) {
                return Err(format!(
                    "epic tip {tip} is not contained in refreshed {target} at {sha}"
                ));
            }
            // cas-c46f: main's tip moves with every factory merge while its
            // CI still runs, so proof binds to where the deliveries landed.
            let mut candidates = epic_ci_candidates(repo, &sha, deliveries);
            if candidates.is_empty() {
                candidates = epic_ci_candidates(repo, &sha, &[tip.to_string()]);
            }
            if candidates.is_empty() {
                candidates.push(sha.clone());
            }
            let landing = candidates[0].clone();
            if let Some(line) = assembly_proof_line(&task.notes)
                && let Some(head) = scoped_proof_receipt_field(&line, "head=")
                && candidates.contains(&head)
            {
                return Ok(format!(
                    "its tip {short} is already contained in {target}; the supervisor's {line} proves default-branch SHA {head}, which contains every epic delivery"
                ));
            }
            let read = &candidates[..candidates.len().min(EPIC_CI_READS)];
            let ci = crate::tools::core::workflow::epic_tip_ci_proof(read, &default, repo)
                .map_err(|reason| {
                    // GH #2825: name the SHA and receipt the gate would accept,
                    // and where a recorded proof covers a different SHA, say so.
                    let recorded = assembly_proof_line(&task.notes)
                        .and_then(|line| scoped_proof_receipt_field(&line, "head="))
                        .map(|head| format!("; the latest passing ASSEMBLY_PROOF on the epic covers {head}"))
                        .unwrap_or_default();
                    let later = match read.len() - 1 {
                        0 => String::new(),
                        count => format!("; {count} later {target} commit(s) also lack green CI"),
                    };
                    format!(
                        "{reason} (exact SHA {landing}: the earliest {target} commit found that contains every epic delivery{later}; ASSEMBLY_PROOF format: `ASSEMBLY_PROOF: head={landing} result=PASS command=<cmd> log=<path>`{recorded})"
                    )
                })?;
            Ok(format!(
                "its tip {short} is already contained in {target}; {ci}"
            ))
        })();
        return proof.map(Some).map_err(|reason| format!(
            "EPIC CI REQUIRED: refusing close of {}: {reason}. A GitHub repository confirmed to have no merge queue needs successful CI on the exact SHA of a default-branch commit that contains every epic delivery, or an ASSEMBLY_PROOF for that SHA recorded on the epic. Rerun failed infrastructure checks or repair the failure; do not rerun a passing check.", task.id
        ));
    }
    Ok(matching_assembly_proof(&task.notes, repo, Some(tip))
        .map(|line| format!("the epic's own {line} covers its tip {short}")))
}

/// cas-74cb: appended when an epic without an assembly basis is refused by
/// the scoped-proof gate, naming the proof an epic is expected to carry.
pub(super) fn epic_assembly_proof_instruction(epic_id: &str) -> String {
    format!(
        "An epic's build proof is its integration proof (CONTRIBUTING): land the epic on the default branch through the merge queue, which proves the exact merged tree, then retry close. An opt-in local assembly also counts: run the full build and suite on the epic tip and record `ASSEMBLY_PROOF: head=<epic tip sha> result=PASS command=<cmd> log=<path>` as a note on {epic_id}. Without a merge queue, a landed epic needs successful CI or an ASSEMBLY_PROOF on the exact SHA of a default-branch commit that contains it. Epic {epic_id} has no accepted integration proof."
    )
}

/// The Git range the snapshot-approval gate measures for one close.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SnapshotGateRange {
    pub(super) base: Option<String>,
    pub(super) tip: Option<String>,
}

/// cas-f0a6: choose the range whose snapshot changes this task must approve.
///
/// The task's attributed delivery range is authoritative when it exists.
/// Without one, the gate must still measure only what the delivered tip
/// itself adds to the target: `merge-base(tip, target)..tip`, against the
/// refreshed `origin/<target>` when present. The old fallback paired the
/// delivered tip with `merge-base(checkout HEAD, target)`, which for a
/// supervisor closing a merged anchor diffed the target's newer snapshots
/// backwards onto the old anchor, and against a stale local `main` swept in
/// a thousand unrelated commits; with no attributed paths the gate then
/// demanded approval for every snapshot in that range. A merged tip adds
/// nothing beyond the target, so it has nothing unattributed to approve.
///
/// No diff is attributed (`None`, gate skipped) when the close has no
/// delivery of its own: a no-code task declares that it delivers no code,
/// and a close with no commit receipt, no merged anchor and no worker
/// checkout would otherwise measure whatever the closing checkout's HEAD
/// happens to carry (for example a supervisor on the epic branch closing an
/// ops chore whose target is `main`).
pub(super) fn snapshot_gate_range(
    repo: &std::path::Path,
    target_branch: &str,
    attributed_base: Option<&str>,
    delivered_tip: Option<&str>,
    no_code: bool,
    tip_is_task_delivery: bool,
) -> Option<SnapshotGateRange> {
    if no_code || !tip_is_task_delivery {
        return None;
    }
    if let Some(base) = attributed_base {
        return Some(SnapshotGateRange {
            base: Some(base.to_string()),
            tip: delivered_tip.map(str::to_string),
        });
    }
    let base = delivered_tip.and_then(|tip| {
        let target = preferred_diff_target_ref(repo, target_branch);
        git_merge_base(repo, tip, &target)
    });
    Some(SnapshotGateRange {
        base,
        tip: delivered_tip.map(str::to_string),
    })
}

pub(super) fn close_delivered_tip(
    repo: &std::path::Path,
    receipt: Option<&str>,
    merged_anchor: Option<&str>,
) -> Option<String> {
    receipt
        .and_then(|receipt| resolve_branch_sha(repo, receipt))
        .or_else(|| merged_anchor.map(str::to_string))
        .or_else(|| resolve_branch_sha(repo, "HEAD"))
}

/// GH #2384: an operations-only epic has no structural range for the declared
/// pre-close hook to lint. Neither it nor any child records a code delivery,
/// every child is terminal and its epic verification is approved. Returns the
/// audit note naming that verdict; any code delivery keeps the hook.
pub(super) fn ops_only_epic_close_note(
    epic: &Task,
    children: &[Task],
    approved_epic_verdict: Option<&str>,
) -> Option<String> {
    let verdict = approved_epic_verdict?;
    (epic.task_type == TaskType::Epic
        && !epic.deliverables.has_recorded_delivery()
        && !children.is_empty()
        && children.iter().all(|child| child.is_terminal() && !child.deliverables.has_recorded_delivery()))
    .then(|| format!(
        "decision: operations-only epic `{}`: {} child task(s) are terminal with no code \
         delivery and epic verification {verdict} is approved. It has no structural range \
         or delivered tip, so neither the pre-close structural lint nor exact-SHA CI applied.",
        epic.id,
        children.len(),
    ))
}

/// A supervisor's artifact-only scope correction retires measured evidence,
/// never an unmeasured code delivery. The caller persists this atomically with
/// invalidating the prior proof cycle; no Git ref is moved.
pub(crate) fn retire_no_code_delivery_scope(
    repo: &std::path::Path,
    task: &mut Task,
    target: &str,
) -> Result<String, String> {
    if task.deliverables.integration_batch.is_some() {
        return Err("retained integration batch must be settled before artifact-only correction".into());
    }
    let mut tips: Vec<String> = task.deliverables.factory_branch_anchor.iter()
        .chain(&task.deliverables.historical_factory_branch_anchors)
        .chain(task.deliverables.commit_hash.iter())
        .chain(task.deliverables.merge_commit.iter())
        .chain(task.deliverables.delivery_pr_merge_commit.iter()).cloned().collect();
    tips.sort();
    tips.dedup();
    if !no_code_task_without_own_commits_judged(repo, task, target, None, true) {
        no_code_close_proof(&task.id, task.execution_note.as_deref(), task.external_ref.as_deref(), false)?;
        let start = task.deliverables.factory_branch_start.as_ref()
            .ok_or("retained delivery has no recorded start; reconcile its source before artifact-only correction")?;
        if tips.is_empty() {
            tips.push(resolve_branch_sha(repo, &start.branch)
                .ok_or("cannot resolve the retained delivery source")?);
        }
        for tip in &tips {
            if !git_commit_is_ancestor(repo, &start.base_sha, tip) {
                return Err(format!("retained delivery {tip} is not descended from recorded start {}", start.base_sha));
            }
            evidence_only::measure_paths(repo, &[(start.base_sha.clone(), tip.clone())], false)?;
        }
    }
    let audit = format!("Retired source records after no-code evidence checks: tips {tips:?}, start {:?}; no Git refs changed.", task.deliverables.factory_branch_start);
    let delivery = &mut task.deliverables;
    delivery.factory_branch_anchor = None;
    delivery.historical_factory_branch_anchors.clear();
    delivery.declined_factory_branch_anchors = Some(Vec::new());
    delivery.factory_branch_start = None;
    delivery.parked_branch = None;
    delivery.handoff_branches.clear();
    delivery.authorized_merge_sources.clear();
    delivery.files_changed.clear();
    delivery.commit_hash = None;
    delivery.merge_commit = None;
    delivery.delivery_pr_number = None;
    delivery.delivery_pr_merge_commit = None;
    delivery.delivery_pr_merged_at = None;
    delivery.green_merge_commit = None;
    delivery.merge_ci_admission = None;
    delivery.merge_conflicted = false;
    delivery.parked_close_reason = None;
    delivery.no_delivery_close_intent = None;
    Ok(audit)
}

/// Releasing a lease retires its assignee, not its recorded delivery.
/// A legacy worktree_id alone only locates the checkout for dirty-work and
/// methodology checks; it does not identify a recorded factory delivery.
pub(super) fn has_delivery_to_measure(task: &Task) -> bool {
    task.assignee.is_some()
        || task.deliverables.has_recorded_delivery()
        || task.deliverables.parked_branch.is_some()
        || !task.deliverables.handoff_branches.is_empty()
}

/// Select one tip for the path, proof-base and snapshot consumers of close.
// gate-audit[epic_has_recorded_delivery]: selector Selects planning-only absence of a Git delivery window; any recorded delivery still resolves a tip.
// gate-audit[ops_only_epic]: selector Approved operations-only epic has no code delivery window; code epics still resolve a tip.
pub(super) fn close_task_delivery_tip(
    task: &Task,
    repo: &std::path::Path,
    receipt: Option<&str>,
    merged_anchor: Option<&str>,
    epic_has_recorded_delivery: bool,
    ops_only_epic: bool,
) -> Result<Option<String>, String> {
    if task.task_type == TaskType::Epic {
        // cas-04c6: planning/ops epics have no Git delivery window. A
        // declared branch, receipt or durable parent/child delivery must
        // still resolve; absence is never permission to measure HEAD.
        // GH #2411: an approved operations-only epic (GH #2384) keeps its
        // branch but delivers nothing, so the branch is no delivery claim.
        if (task.branch.is_none() || ops_only_epic)
            && receipt.is_none()
            && merged_anchor.is_none()
            && !epic_has_recorded_delivery
            && !task.deliverables.has_recorded_delivery()
        {
            return Ok(None);
        }
        return epic_close_tip(task, receipt, repo)
            .map(Some)
            .ok_or_else(|| {
                let (kind, branch_name) = if let Some(branch) = task.branch.as_deref() {
                    ("epic branch", branch)
                } else if task.is_tracking_only_epic() {
                    (
                        "tracking-only epic target branch",
                        task.deliverables
                            .work_target
                            .as_ref()
                            .map(|target| target.target_branch.as_str())
                            .unwrap_or("<none>"),
                    )
                } else {
                    ("epic branch", "<none>")
                };
                format!(
                    "EPIC DELIVERY TIP REQUIRED: cannot resolve the delivery of {} from commit_receipt={} or {kind} {branch_name} (local or origin). Restore the {kind} or supply a resolvable commit_receipt. Checkout HEAD is not epic delivery evidence.",
                    task.id,
                    receipt.unwrap_or("<none>"),
                )
            });
    }
    Ok(close_delivered_tip(repo, receipt, merged_anchor))
}

/// Whether a close must carry its own Rust build proofs (cas-4cbb).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BuildProofs {
    /// Scoped `--proof` receipt and, for concurrency risk, a loaded proof.
    Required,
    /// Successful merge-group CI already proved a landed tree containing the
    /// delivery. Only the mandatory scoped suite is covered; declared risks
    /// still require their ordinary evidence.
    ScopedByMergeQueue,
    /// A factory worker's close: checks are separate evidence. The supervisor's
    /// ASSEMBLY_PROOF on the epic, one build and test of the epic tip, stands
    /// for it.
    DeferredToAssembly,
}

/// cas-4cbb / cas-2664: which closes carry their own Rust build proofs.
///
/// cas-74cb: an epic's own close defers only with an assembly basis from
/// [`epic_build_proof_basis`]: its own ASSEMBLY_PROOF covers the epic tip, or
/// the tip has an accepted default-branch integration proof. Otherwise it still
/// owes the scoped proof.
pub(super) fn close_build_proofs(
    is_factory_worker: bool,
    epic_assembly_proof_covers_delivery: bool,
    merged_epic_child: bool,
    epic_has_assembly_basis: bool,
) -> BuildProofs {
    if is_factory_worker
        || epic_assembly_proof_covers_delivery
        || merged_epic_child
        || epic_has_assembly_basis
    {
        BuildProofs::DeferredToAssembly
    } else {
        BuildProofs::Required
    }
}

#[cfg(test)] // cas-38e7: test-only delegate to the live gate
pub(super) fn validate_risk_close_proofs(
    task: &Task,
    changed_paths: &[String],
    proof_repo: &std::path::Path,
) -> Result<(), String> {
    let mut scoped_proof_cache = ScopedProofTargetCache::default();
    validate_risk_close_proofs_with_base_and_target_and_cache(
        task,
        changed_paths,
        proof_repo,
        proof_repo,
        None,
        None,
        BuildProofs::Required,
        "macOS",
        &mut scoped_proof_cache,
    )
}

#[cfg(test)] // cas-38e7: test-only delegate to the live gate
pub(super) fn validate_risk_close_proofs_with_base(
    task: &Task,
    changed_paths: &[String],
    proof_repo: &std::path::Path,
    expected_base: Option<&str>,
) -> Result<(), String> {
    validate_risk_close_proofs_with_base_and_head(
        task,
        changed_paths,
        proof_repo,
        expected_base,
        None,
    )
}

#[cfg(test)] // cas-38e7: test-only delegate to the live gate
pub(super) fn validate_risk_close_proofs_with_base_and_head(
    task: &Task,
    changed_paths: &[String],
    proof_repo: &std::path::Path,
    expected_base: Option<&str>,
    delivery_head: Option<&str>,
) -> Result<(), String> {
    let mut scoped_proof_cache = ScopedProofTargetCache::default();
    validate_risk_close_proofs_with_base_and_target_and_cache(
        task,
        changed_paths,
        proof_repo,
        proof_repo,
        expected_base,
        delivery_head,
        BuildProofs::Required,
        "macOS",
        &mut scoped_proof_cache,
    )
}

pub(super) fn validate_loaded_proof(task: &Task) -> Result<(), String> {
    // gate[G-76 park as-of]: Loaded proof for risk=concurrency
    if task.risk.contains(&TaskRisk::Concurrency) && !has_loaded_proof_note(&task.notes) {
        return Err(crate::gates::tag("G-76", loaded_proof_missing_evidence(&task.notes)));
    }
    Ok(())
}

pub(super) fn validate_risk_close_proofs_with_base_and_target_and_cache(
    task: &Task,
    changed_paths: &[String],
    proof_repo: &std::path::Path,
    target_repo: &std::path::Path,
    expected_base: Option<&str>,
    delivery_head: Option<&str>,
    build_proofs: BuildProofs,
    required_platform: &str,
    scoped_proof_cache: &mut ScopedProofTargetCache,
) -> Result<(), String> {
    if build_proofs == BuildProofs::DeferredToAssembly {
        return Ok(());
    }
    // gate[G-78 park as-of]: Platform proof and platform-risk plausibility
    if task.risk.contains(&TaskRisk::Platform)
        && let Some(missing) = platform_proof_missing_evidence(&task.deliverables.platform_proofs, required_platform)
    {
        let missing = missing.join(", ");
        let marker = if required_platform == "Linux" { "platform=linux" } else { "macOS" };
        let host_only_hint = if required_platform == "macOS" && task.execution_note.as_deref() == Some("no-code") {
            " For Linux-only work with no attributed code delivery, set the `proof-platform:linux` task label and use `platform=linux` in the receipt."
        } else {
            ""
        };
        let caller = crate::tools::core::guidance::caller_prefix();
        let supervisor = crate::tools::core::guidance::supervisor_prefix();
        let correction = format!(
            "If platform risk was declared in error, a live registered supervisor may run \
             `{supervisor}task action=update id={id} risk=none proof_scope_fix=true reason=\"correct erroneous platform risk\"` \
             on a merged delivery, or close with \
             `{supervisor}task action=close id={id} supervisor_override=true reason=\"reviewed the platform-risk mismatch\"`; \
             the missing evidence is recorded on the task.",
            id = task.id,
        );
        // cas-b4cc: lead with the mismatch when the diff is web-only, so the
        // correction is read before anyone chases a macOS receipt.
        let implausible = platform_risk_implausibility(task, changed_paths)
            .map(|warning| format!("{warning}\n\n"))
            .unwrap_or_default();
        return Err(crate::gates::tag("G-78", format!(
            "{implausible}TASK CLOSE REJECTED: task {id} declares risk=platform but its platform_proof receipt is incomplete (missing evidence: {missing}). \
             Add one with `{caller}task action=notes id={id} note_type=platform_proof notes=\"...\"` containing {marker}, a platform command, and a passing result, \
             then retry `{caller}task action=close id={id}`.{host_only_hint} {correction}",
            id = task.id,
        )));
    }
    if build_proofs == BuildProofs::ScopedByMergeQueue {
        return Ok(());
    }
    // gate[G-79 park as-of]: Scoped integration-test proof (targets, base, surface)
    let required_targets = required_scoped_proof_targets(
        proof_repo,
        target_repo,
        changed_paths,
        scoped_proof_cache,
    )
    .map_err(|unresolved| {
        crate::gates::tag("G-79", format!("TASK CLOSE REJECTED: task {}: {unresolved}", task.id))
    })?;
    if !required_targets.is_empty() {
        if let Some(expected_base) = expected_base {
            let actual_base = scoped_proof_note_base(&task.notes);
            // cas-a9a1: the gate's base comes from the task's attributed
            // delivery window, which a worker cannot see and which can take in
            // a neighbour's commit, so honest receipts from another base were
            // refused ("base None" / a different SHA). A receipt that names
            // the exact delivered tip and covers every target the gate's own
            // diff requires proves the same thing, whatever base it measured.
            let proves_delivered_tip = delivery_head.is_some_and(|delivered| {
                scoped_proof_note_head(&task.notes)
                    .as_deref()
                    .is_some_and(|head| scoped_proof_base_matches(proof_repo, head, delivered))
            }) && scoped_proof_note_covers(&task.notes, &required_targets).is_empty();
            if !proves_delivered_tip
                && !actual_base
                    .as_deref()
                    .is_some_and(|base| scoped_proof_base_matches(proof_repo, base, expected_base))
            {
                return Err(crate::gates::tag("G-79", format!(
                    "TASK CLOSE REJECTED: task {} scoped proof receipt has base {:?}, but this delivery must be proven against SCOPED_PROOF_BASE={expected_base} — the first parent of its earliest commit, which is the diff the required targets were derived from. Run `{}` and add the resulting passing receipt to a progress note.",
                    task.id,
                    actual_base.as_deref(),
                    suggested_scoped_proof_command(
                        &required_targets,
                        proof_repo,
                        target_repo,
                        Some(expected_base),
                    ),
                )));
            }
        }
        let missing = scoped_proof_note_covers(&task.notes, &required_targets);
        if !missing.is_empty() {
            return Err(crate::gates::tag("G-79", format!(
                "TASK CLOSE REJECTED: task {} changed a module with integration-test proof targets that were not run or recorded as passing; missing targets: {}. Run `{}` and add its `SCOPED_PROOF: targets=<complete target set> result=PASS base=<sha> head=<sha>` line (or, when that exceeds the note limit, the short `SCOPED_PROOF_RECEIPT: id=… path=…` line it prints) to a progress note before retrying close. If the scoped command cannot run, a registered supervisor may record an equivalent full `cargo nextest run -p cas` receipt with its durable log path in the note; every real required target must be covered.",
                task.id,
                missing.join(", "),
                suggested_scoped_proof_command(
                    &required_targets,
                    proof_repo,
                    target_repo,
                    expected_base,
                ),
            )));
        }
    }
    Ok(())
}

/// cas-c202: persist one close-transition flag change (pending verification,
/// pending worktree merge, assignee) without rewriting the rest of the row.
///
/// A close reads its task snapshot before slow proof capture. Writing that
/// snapshot back would silently revert anything committed meanwhile, such as
/// a supervisor proof_scope_fix (status, proof_targets, notes). Apply only the
/// flag edit to the current row, guarded by its clock, and retry if another
/// write wins between the read and the write. The snapshot names the task.
pub fn persist_close_flags(
    task_store: &dyn cas_store::TaskStore,
    snapshot: &Task,
    edit: impl Fn(&mut Task),
) -> cas_store::Result<()> {
    let mut attempts = 0;
    loop {
        let current = task_store.get(&snapshot.id)?;
        let mut next = current.clone();
        edit(&mut next);
        next.updated_at = chrono::Utc::now();
        match task_store.update_if_current(&next, &current) {
            Ok(_) => return Ok(()),
            Err(cas_store::StoreError::Other(_)) if attempts < 3 => attempts += 1,
            Err(cas_store::StoreError::Other(_)) => {
                return Err(cas_store::StoreError::Other(format!(
                    "task {} kept changing while close recorded its transition; reload the task and retry close",
                    snapshot.id
                )));
            }
            Err(error) => return Err(error),
        }
    }
}

/// cas-c202: what another actor changed since the close loaded `start`, if
/// anything that invalidates its gates: a reopen to Open, or a corrected proof
/// scope. A field counts only when the stored row differs from both the load
/// and this close's own in-memory copy, so the close's own edits never trip it.
pub(super) fn concurrent_close_change(start: &Task, closing: &Task, current: &Task) -> Option<&'static str> {
    fn changed<T: PartialEq>(start: &T, closing: &T, current: &T) -> bool {
        current != start && current != closing
    }
    if current.status == TaskStatus::Open && start.status != TaskStatus::Open {
        return Some("it was reopened");
    }
    let scope_changed = changed(&start.proof_targets, &closing.proof_targets, &current.proof_targets)
        || changed(&start.risk, &closing.risk, &current.risk)
        || changed(&start.execution_note, &closing.execution_note, &current.execution_note)
        || changed(
            &start.deliverables.work_target,
            &closing.deliverables.work_target,
            &current.deliverables.work_target,
        );
    scope_changed.then_some("its proof scope was corrected")
}

/// A final-write conflict may be retried once only for a note-only edit.
/// Comparing the serialized row also protects fields outside the close gates.
pub(super) fn only_notes_changed(before: &Task, after: &Task) -> bool {
    before.notes != after.notes && same_except_close_audit(before, after)
}

/// Close-owned projections or a replay can advance only the store clock.
/// Refreshing that clock is safe only when every non-audit field agrees.
pub(super) fn same_except_close_audit(before: &Task, after: &Task) -> bool {
    let (Ok(mut before), Ok(mut after)) = (
        serde_json::to_value(before),
        serde_json::to_value(after),
    ) else {
        return false;
    };
    for row in [&mut before, &mut after] {
        let Some(fields) = row.as_object_mut() else {
            return false;
        };
        fields.remove("notes");
        fields.remove("updated_at");
    }
    before == after
}

/// A close holds edits it has not saved yet (the inline no-code pair), so the
/// stored row legitimately differs from its in-memory copy until the park
/// write. Besides audit notes, a retried park may find only values the close
/// loaded or holds itself; any other value is another actor's change.
pub(super) fn only_close_owned_changes(loaded: &Task, closing: &Task, current: &Task) -> bool {
    let (Ok(loaded), Ok(closing), Ok(current)) = (
        serde_json::to_value(loaded),
        serde_json::to_value(closing),
        serde_json::to_value(current),
    ) else {
        return false;
    };
    let (Some(loaded), Some(closing), Some(current)) =
        (loaded.as_object(), closing.as_object(), current.as_object())
    else {
        return false;
    };
    current.iter().all(|(field, value)| {
        matches!(field.as_str(), "notes" | "updated_at")
            || closing.get(field) == Some(value)
            || loaded.get(field) == Some(value)
    })
}

// gate-audit[negative_result]: input Validates declaration/receipt completeness before measuring a negative result.
pub(super) fn negative_result_missing_receipts(
    req: &TaskCloseRequest,
    negative_result: &NegativeResultCloseRequest,
) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if negative_result
        .artifact_path
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
    {
        missing.push("negative_result_artifact_path");
    }
    if negative_result
        .reference
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
    {
        missing.push("negative_result_reference");
    }
    if req
        .reason
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
    {
        missing.push("reason (the supervisor decision rationale)");
    }
    missing
}

pub(super) fn validate_negative_result_reference(reference: &str) -> Result<(), TaskLifecycleGateError> {
    let reject = |message: String| TaskLifecycleGateError::NegativeResultReference { message };
    let reference = reference.trim();
    if reference.is_empty() || reference.len() > 512 {
        return Err(reject(
            "negative_result_reference must be a non-empty PR/branch reference no longer than 512 bytes."
                .to_string(),
        ));
    }
    if !delivery_audit_text_is_portable(reference) {
        return Err(reject(
            "negative_result_reference must be portable audit text without local absolute paths, control characters, or secret-shaped values."
                .to_string(),
        ));
    }
    let branch = reference.strip_prefix("branch:").unwrap_or(reference);
    let looks_like_pr = (reference.starts_with("https://") || reference.starts_with("http://"))
        && reference.contains("/pull/");
    let looks_like_branch = is_safe_git_refname(branch)
        && crate::bounded_process::Command::new("git")
            .args(["check-ref-format", "--branch", branch])
            .output()
            .is_ok_and(|output| output.status.success());
    if !looks_like_pr && !looks_like_branch {
        return Err(reject(
            "negative_result_reference must identify a closed-unmerged PR URL or a valid branch name (optionally prefixed with `branch:`)."
                .to_string(),
        ));
    }
    Ok(())
}

// gate[G-88 close-after-merge integrity]: request_changes role gate (supervisor only)
// gate-audit[is_supervisor]: input Derived authenticated role enforcing G-128, not an optional bypass.
pub(super) fn request_changes_role_gate(
    is_supervisor: bool,
    task_id: &str,
) -> Result<(), TaskLifecycleGateError> {
    if is_supervisor {
        Ok(())
    } else {
        Err(TaskLifecycleGateError::SupervisorOnly {
            message: crate::gates::tag("G-88", format!(
                "task request_changes rejected: only supervisors may decline an AwaitingMerge delivery. Task {task_id} stays parked; a worker cannot reject its own work to escape the delivery proof boundary."
            )),
        })
    }
}

// gate[G-22 park integrity]: supervisor_override authority and non-empty reason
// gate-audit[is_supervisor]: input Validates that a requested waiver has live supervisor authority.
// gate-audit[requested]: input Validates waiver authority/reason; the final close separately records each check actually waived.
pub(crate) fn validate_supervisor_override(
    requested: bool,
    reason: Option<&str>,
    is_supervisor: bool,
) -> Result<(), String> {
    if !requested {
        return Ok(());
    }
    if !is_supervisor {
        return Err(crate::gates::tag("G-22",
            "SUPERVISOR OVERRIDE REJECTED: supervisor_override=true is only available to a registered supervisor.",
        ));
    }
    if reason
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none()
    {
        return Err(crate::gates::tag("G-22",
            "SUPERVISOR OVERRIDE REJECTED: supervisor_override=true requires a non-empty close reason.",
        ));
    }
    Ok(())
}

/// Close-time identity state and explicit verification exemptions.
/// Unavailable implementers remain useful recovery evidence, never authority
/// to waive review. Resolve display names through task leases before falling
/// back to the registry's id/name lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationSkipReason {
    /// The assignee is alive and no bypass flag was set. Verification
    /// runs normally; this is *not* a skip.
    None,
    /// No implementer is recorded; this does not waive required review.
    NoAssignee,
    /// The assignee exists and is registered, but their heartbeat or
    /// lease is stale. `minutes_stale` is the observed staleness if we
    /// could measure it.
    AssigneeInactive { minutes_stale: Option<i64> },
    /// A named implementer is no longer in the agent registry.
    AssigneeUnregistered { assignee: String },
    /// A live registered supervisor explicitly requested a verification waiver.
    SupervisorBypass,
    /// A live registered supervisor accepted a measured negative result with
    /// durable evidence and a closed-unmerged PR/branch receipt. No delivery
    /// is being approved, so delivery review/verification gates do not apply.
    SupervisorNegativeResult,
    SupervisorEvidenceOnly,
    /// A live registered supervisor closed a Gate after recording the
    /// decision in the task timeline. No code delivery is being approved.
    SupervisorDecision,
    AlreadyShipped,
}

impl VerificationSkipReason {
    /// Whether this reason short-circuits the verification gate.
    pub fn is_skip(&self) -> bool {
        matches!(self,
            Self::SupervisorBypass | Self::SupervisorNegativeResult
                | Self::SupervisorEvidenceOnly | Self::SupervisorDecision | Self::AlreadyShipped
        )
    }

    /// Short human-readable suffix appended to the `Closed task:` line.
    /// Must start with a leading space so it slots cleanly into the
    /// format string.
    pub(crate) fn response_suffix(&self, verification_enabled: bool) -> String {
        match self {
            VerificationSkipReason::None
                | VerificationSkipReason::NoAssignee
                | VerificationSkipReason::AssigneeInactive { .. }
                | VerificationSkipReason::AssigneeUnregistered { .. } => {
                if verification_enabled {
                    " (verified)".to_string()
                } else {
                    String::new()
                }
            }
            VerificationSkipReason::SupervisorBypass => {
                " (verification skipped — supervisor override via supervisor_override=true)"
                    .to_string()
            }
            VerificationSkipReason::SupervisorEvidenceOnly => {
                " (successful evidence-only — supervisor-authorized, not for integration)".to_string()
            }
            VerificationSkipReason::SupervisorNegativeResult => {
                " (measured negative result — supervisor-authorized, delivery intentionally unmerged)"
                    .to_string()
            }
            VerificationSkipReason::SupervisorDecision => {
                " (decision recorded — supervisor-authorized gate)".to_string()
            }
            VerificationSkipReason::AlreadyShipped => {
                " (already shipped — recorded main-ancestry proof)".to_string()
            }
        }
    }

    pub(super) fn assignee_suffix(&self) -> String {
        match self {
            Self::NoAssignee => " (no assignee recorded)".into(),
            Self::AssigneeInactive { minutes_stale: Some(minutes) } =>
                format!(" (assignee inactive for {minutes}m)"),
            Self::AssigneeInactive { minutes_stale: None } => " (assignee lease expired)".into(),
            Self::AssigneeUnregistered { assignee } =>
                format!(" (assignee `{assignee}` is no longer registered)"),
            _ => String::new(),
        }
    }

    /// Reason text written to the `Skipped` verification row so the
    /// audit trail records the accurate reason alongside the row, not
    /// just in the response text.
    pub(crate) fn audit_reason(&self) -> String {
        match self {
            VerificationSkipReason::AlreadyShipped => {
                "The task's active parked delivery is already on origin's default branch; this close records shipment and approves no new code.".to_string()
            }
            VerificationSkipReason::None
                | VerificationSkipReason::NoAssignee
                | VerificationSkipReason::AssigneeInactive { .. }
                | VerificationSkipReason::AssigneeUnregistered { .. } => String::new(),
            VerificationSkipReason::SupervisorBypass => {
                "Closed via supervisor override — supervisor_override=true explicitly set by \
                 supervisor with a recorded close reason."
                    .to_string()
            }
            VerificationSkipReason::SupervisorEvidenceOnly => {
                "Successful evidence-only close authorized by a registered supervisor after measuring docs/artifacts-only history; no code integration required.".to_string()
            }
            VerificationSkipReason::SupervisorNegativeResult => {
                "Closed as a measured negative result by a registered supervisor after durable \
                 evidence and a closed-unmerged PR/branch receipt were validated; no delivery \
                 was approved or merged."
                    .to_string()
            }
            VerificationSkipReason::SupervisorDecision => {
                "Closed as a decision by a registered supervisor after a non-empty DECISION note \
                 was recorded; no code delivery was required or approved."
                    .to_string()
            }
        }
    }
}

/// cas-1932 (GH #62 symptom 2): inputs for the shared-checkout
/// reviewable-change routing decision.
///
/// `attributable_reviewable_changes` is `Some(true|false)` when git could
/// answer whether this task's own work cycle produced reviewable commits, and
/// `None` when it could not.
pub(crate) struct SharedCheckoutReviewScope<'a> {
    pub task_type: TaskType,
    pub execution_note: Option<&'a str>,
    pub attributable_reviewable_changes: Option<bool>,
    pub checkout_has_reviewable_changes: bool,
}

/// Decide whether a non-isolated (shared-checkout) close has reviewable
/// changes *of its own*.
///
/// A shared worker's checkout is not a task diff: in the GH #62 incident it
/// carried ~64 files of prior-factory WIP, which the gate read as the spike's
/// output and answered with `CODE_REVIEW_REQUIRED` on a task that produced
/// nothing. Commits this task made in its work cycle always count. When it
/// made none AND the task's own spec declares no-code work (Spike/Chore, or
/// any `execution_note`), the checkout's dirty state is not attributed to it.
/// Every other shape keeps the previous signal, so no code task silently
/// escapes review, and unknowable git state falls back to the old behavior.
pub(crate) fn shared_checkout_has_reviewable_changes(scope: SharedCheckoutReviewScope<'_>) -> bool {
    match scope.attributable_reviewable_changes {
        Some(true) => true,
        Some(false) => {
            let declares_no_code_work =
                matches!(scope.task_type, TaskType::Spike | TaskType::Chore)
                    || scope
                        .execution_note
                        .is_some_and(|note| !note.trim().is_empty());
            if declares_no_code_work {
                false
            } else {
                scope.checkout_has_reviewable_changes
            }
        }
        None => scope.checkout_has_reviewable_changes,
    }
}
