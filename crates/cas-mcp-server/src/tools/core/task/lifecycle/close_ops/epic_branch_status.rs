//! Epic child branch status collection and its report.
use super::*;

/// Captures everything the supervisor needs to see at a glance: which
/// child task this is, who owns it, whether that task's recorded work has
/// stranded commits relative to the parent epic, and (for unmerged rows)
/// when that recorded work was last touched.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EpicChildBranchStatus {
    pub task_id: String,
    pub task_status: TaskStatus,
    pub assignee: Option<String>,
    pub dead_or_stale_assignee: bool,
    /// Task-specific commit receipt recorded when the child was parked/closed.
    pub recorded_anchor: Option<String>,
    /// Primary branch checked when the task-specific anchor is unavailable.
    /// This is the historical parked branch when present, otherwise the
    /// current assignee-derived branch.
    pub factory_branch: Option<String>,
    /// Other branches checked for the same task. A reassigned task can retain
    /// a historical `parked_branch` while its current assignee has live work
    /// on a different factory branch; both must remain visible to the gate.
    pub additional_factory_branches: Vec<String>,
    pub unmerged_count: u32,
    /// Unix epoch seconds of the most recent commit across the checked
    /// commit-ish values. `None` when none resolve or `git log` fails.
    pub last_commit_unix: Option<i64>,
    /// Audit note emitted when a non-ancestral recorded anchor is reconciled
    /// by task-specific content proof on the parent.
    pub merge_evidence_note: Option<String>,
    /// Audit note emitted when a later ordinary first-parent commit
    /// intentionally evolved delivery paths after their integration.
    pub content_evolution_note: Option<String>,
    /// cas-b278: paths whose anchor hunks no longer reverse-apply to the exact
    /// parent tree even though the anchor remains reachable from its history.
    pub dropped_paths: Vec<String>,
    /// A fail-closed content-proof error distinct from an unreadable ref.
    pub content_check_error: Option<String>,
    /// cas-2a99 (GH #131): which ref each checked commit-ish was actually
    /// read from — the local ref, the `origin/` fallback, or neither.
    pub checked_ref_reads: Vec<CheckedRefRead>,
    /// True when this row checked at least one commit-ish and NONE of them
    /// resolved locally or on `origin/`. [`Self::unmerged_count`] is then
    /// not a measurement and must never be rendered as a count.
    pub refs_unresolved: bool,
    /// Content direction measurements made while collecting this row. The
    /// close gate reuses these for remediation guidance instead of running
    /// the same branch-vs-parent Git proofs a second time.
    pub content_directions: Vec<(String, BranchContentDirection)>,
}

/// The read-only epic-status action has its own wall-clock budget. The close
/// gate uses a shorter budget so task-store mutation and the MCP response have
/// headroom; both routes surface partial work explicitly and fail closed.
pub(crate) const EPIC_STATUS_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

/// Close must leave headroom for the task-store mutation and MCP response.
/// A partial branch evaluation is a structured, fail-closed rejection; it is
/// safer than allowing an unbounded content proof to become an MCP timeout
/// with an unknown mutation outcome.
pub(crate) const EPIC_CLOSE_GATE_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

/// One complete child proof may exceed the soft collection budget, so retries
/// make progress under load. Metadata is capped at 8 s separately; a bounded
/// close/status collection thus takes at most 8 + max(budget, 20) s, leaving
/// headroom below the 55 s MCP deadline. A hung proof still stays unchecked.
pub(super) const EPIC_CHILD_PROOF_CAP: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Debug, Clone, Copy)]
pub struct EpicStatusOptions {
    pub offset: usize,
    pub limit: Option<usize>,
    pub summary: bool,
    pub budget: std::time::Duration,
}

impl EpicStatusOptions {
    #[cfg(any(test, feature = "test-support"))] // cas-38e7: test-only delegate to the live gate
    pub(crate) const fn full_unbounded() -> Self {
        Self {
            offset: 0,
            limit: None,
            summary: false,
            budget: std::time::Duration::MAX,
        }
    }
}

#[derive(Debug)]
pub struct EpicStatusCollection {
    pub statuses: Vec<EpicChildBranchStatus>,
    pub total_children: usize,
    pub offset: usize,
    pub requested_limit: Option<usize>,
    pub summary: bool,
    pub budget_exhausted: bool,
    /// cas-b412: children whose verdict was reused from a previous
    /// collection with identical Git inputs instead of being re-proven.
    pub reused_verdicts: usize,
}

#[derive(Debug, Clone)]
pub(super) struct EpicGitRefSnapshot {
    pub(super) commit: String,
    pub(super) last_commit_unix: Option<i64>,
}

/// Immutable Git inputs shared by every child in one epic-close evaluation.
/// The old collector asked Git to resolve the same factory and parent refs for
/// every child, then repeated those lookups inside each count/content helper.
/// Snapshotting the refs once makes the per-child work deterministic and keeps
/// branch guidance from observing a mixed ref state while workers are active.
#[derive(Debug, Default)]
pub(super) struct EpicGitSnapshot {
    pub(super) refs: std::collections::HashMap<String, EpicGitRefSnapshot>,
    pub(super) resolved_anchors: std::collections::HashSet<String>,
}

impl EpicGitSnapshot {
    pub(super) fn collect(
        repo_path: &std::path::Path,
        parent_branch: &str,
        subtasks: &[Task],
    ) -> Self {
        use crate::bounded_process::Command;

        let mut snapshot = Self::default();
        let mut patterns = vec![
            "refs/heads/factory/*".to_string(),
            "refs/remotes/origin/factory/*".to_string(),
        ];
        if is_safe_git_refname(parent_branch) {
            patterns.push(format!("refs/heads/{parent_branch}"));
            patterns.push(format!("refs/remotes/origin/{parent_branch}"));
        }
        for child in subtasks {
            let target = child_delivery_target(child, parent_branch);
            if target != parent_branch && is_safe_git_refname(target) {
                patterns.push(format!("refs/heads/{target}"));
                patterns.push(format!("refs/remotes/origin/{target}"));
            }
        }
        let mut args = vec![
            "for-each-ref".to_string(),
            "--format=%(refname) %(objectname) %(committerdate:unix)".to_string(),
        ];
        args.extend(patterns);
        if let Ok(output) = Command::new("git").args(&args).current_dir(repo_path).measurement_output()
            && output.status.success()
        {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let mut fields = line.split_whitespace();
                let Some(refname) = fields.next() else {
                    continue;
                };
                let Some(commit) = fields.next() else {
                    continue;
                };
                let Some(requested) = Self::canonical_refname(refname) else {
                    continue;
                };
                snapshot.refs.insert(
                    requested,
                    EpicGitRefSnapshot {
                        commit: commit.to_string(),
                        last_commit_unix: fields.next().and_then(|value| value.parse().ok()),
                    },
                );
            }
        }

        let anchors = subtasks
            .iter()
            .filter_map(|task| task.deliverables.factory_branch_anchor.as_deref())
            .filter(|anchor| is_safe_git_refname(anchor))
            .map(str::to_string)
            .collect::<std::collections::BTreeSet<_>>();
        snapshot.resolved_anchors =
            existing_commits(repo_path, anchors.iter().map(String::as_str));

        snapshot
    }

    pub(super) fn canonical_refname(refname: &str) -> Option<String> {
        if let Some(rest) = refname.strip_prefix("refs/heads/") {
            return Some(rest.to_string());
        }
        refname
            .strip_prefix("refs/remotes/")
            .map(str::to_string)
    }

    pub(super) fn ref_info(&self, refname: &str) -> Option<&EpicGitRefSnapshot> {
        self.refs.get(refname)
    }

    pub(super) fn ref_exists(&self, refname: &str) -> bool {
        self.refs.contains_key(refname)
    }

    pub(super) fn commit_exists(&self, commit: &str) -> bool {
        self.resolved_anchors.contains(commit)
            || self.refs.values().any(|info| info.commit == commit)
    }

    pub(super) fn read_ref(&self, requested: &str) -> CheckedRefRead {
        if self.ref_exists(requested) {
            return CheckedRefRead::Local {
                requested: requested.to_string(),
            };
        }
        let origin = format!("origin/{requested}");
        if self.ref_exists(&origin) {
            return CheckedRefRead::Origin {
                requested: requested.to_string(),
                read: origin,
            };
        }
        CheckedRefRead::Missing {
            requested: requested.to_string(),
        }
    }

    pub(super) fn count_unmerged(
        &self,
        repo_path: &std::path::Path,
        requested: &str,
        parent_branch: &str,
    ) -> Option<u32> {
        use crate::bounded_process::Command;

        if !is_safe_git_refname(requested) || !is_safe_git_refname(parent_branch) {
            return None;
        }
        // Summary rows can measure an already-validated receipt SHA directly.
        let commit_ref = if self.resolved_anchors.contains(requested) {
            requested.to_string()
        } else {
            self.read_ref(requested).read_ref()?.to_string()
        };
        let parent_ref = if self.ref_exists(parent_branch) {
            parent_branch.to_string()
        } else {
            let origin_parent = format!("origin/{parent_branch}");
            self.ref_exists(&origin_parent).then_some(origin_parent)?
        };
        let origin_parent = format!("origin/{parent_branch}");
        let range = format!("{parent_ref}..{commit_ref}");
        let mut args = vec!["rev-list", "--count", range.as_str()];
        if self.ref_exists(&origin_parent) && origin_parent != parent_ref {
            args.extend(["--not", origin_parent.as_str()]);
        }
        let output = Command::new("git")
            .args(args)
            .current_dir(repo_path)
            .measurement_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    pub(super) fn last_commit_unix(&self, requested: &str) -> Option<i64> {
        self.read_ref(requested)
            .read_ref()
            .and_then(|refname| self.ref_info(refname))
            .and_then(|info| info.last_commit_unix)
    }
}

/// Which ref an epic-status row's unmerged count was actually read from
/// (cas-2a99 / GH #131).
///
/// A worker's worktree cleanup deletes the local `factory/<worker>` ref, so a
/// fully merged child can present with no local ref at all while
/// `origin/factory/<worker>` still names the exact merged tip. Reading only
/// the local ref makes that row's number arithmetic about a ref that no longer
/// exists; reading neither and reporting `0` makes a vanished branch look
/// merged. Both are recorded explicitly so the table can name its source.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum CheckedRefRead {
    /// The requested commit-ish resolved directly (local branch ref, or a raw
    /// commit id such as a recorded `factory_branch_anchor`).
    Local { requested: String },
    /// The local ref was gone; `origin/<requested>` was read instead.
    Origin { requested: String, read: String },
    /// Neither the local ref nor `origin/<requested>` resolves. No unmerged
    /// count is derivable from this ref.
    Missing { requested: String },
}

impl CheckedRefRead {
    /// The ref every merge-base/rev-list for this entry should be run
    /// against, or `None` when nothing resolved.
    pub(crate) fn read_ref(&self) -> Option<&str> {
        match self {
            Self::Local { requested } => Some(requested),
            Self::Origin { read, .. } => Some(read),
            Self::Missing { .. } => None,
        }
    }

    /// Supervisor-facing label naming the ref actually read.
    pub(super) fn label(&self) -> String {
        match self {
            Self::Local { requested } => requested.clone(),
            Self::Origin { requested, read } => format!("{read} (local {requested} missing)"),
            Self::Missing { requested } => format!("{requested} missing (local + origin)"),
        }
    }
}

impl EpicChildBranchStatus {
    /// The branch count is a live Git measurement. Content failures are kept
    /// separate so an ancestor branch is never rendered as carrying a
    /// fabricated unmerged commit merely because its historical anchor was
    /// dropped from the target tree.
    pub fn blocks_epic_close(&self) -> bool {
        self.unmerged_count > 0
            || !self.dropped_paths.is_empty()
            || self.content_check_error.is_some()
    }

    pub(super) fn factory_branches_label(&self) -> String {
        let branches = self
            .factory_branch
            .iter()
            .chain(self.additional_factory_branches.iter())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        if branches.is_empty() {
            "—".to_string()
        } else {
            branches
        }
    }

    /// Names the ref(s) this row's unmerged count was actually read from
    /// (cas-2a99 / GH #131), so a supervisor can tell a local read from an
    /// `origin/` fallback from a ref that resolves nowhere.
    pub fn checked_refs_label(&self) -> String {
        if self.checked_ref_reads.is_empty() {
            return "—".to_string();
        }
        self.checked_ref_reads
            .iter()
            .map(CheckedRefRead::label)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Resolve every distinct live tip for `branch` (local and `origin/`) and
/// classify its merge state without mapping Git failures to zero.
///
/// `None` means neither ref exists. When both refs resolve to the same commit,
/// evaluate that tip once but retain both ref names in the audit summary.
pub(super) fn live_branch_merge_evidence(
    repo_path: &std::path::Path,
    branch: &str,
    parent_branch: &str,
) -> Option<(KnownUnmergedCount, Vec<String>)> {
    let refnames = [branch.to_string(), format!("origin/{branch}")];
    let mut tips: Vec<(String, String)> = Vec::new();
    for refname in refnames {
        let Some(tip) = resolve_branch_sha(repo_path, &refname) else {
            continue;
        };
        if let Some((names, _)) = tips.iter_mut().find(|(_, known_tip)| *known_tip == tip) {
            names.push_str(&format!(", {refname}"));
        } else {
            tips.push((refname, tip));
        }
    }
    if tips.is_empty() {
        return None;
    }

    let mut max_positive = 0;
    let mut summaries = Vec::new();
    for (refnames, tip) in tips {
        match known_unmerged_factory_commits(repo_path, &tip, parent_branch) {
            KnownUnmergedCount::KnownZero => {}
            KnownUnmergedCount::KnownPositive(count) => {
                max_positive = max_positive.max(count);
            }
            KnownUnmergedCount::Unknown => {
                return Some((KnownUnmergedCount::Unknown, summaries));
            }
        }
        summaries.push(format!("{refnames} tip {tip}"));
    }
    let state = if max_positive == 0 {
        KnownUnmergedCount::KnownZero
    } else {
        KnownUnmergedCount::KnownPositive(max_positive)
    };
    Some((state, summaries))
}

/// A target-history commit which proves that a non-ancestral child anchor was
/// accepted by an earlier squash/integration, plus the child-close content
/// verdict for that accepted commit at the current target tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReanchoredDeliveryContent {
    Present {
        integration: String,
    },
    Superseded {
        integration: String,
        paths: Vec<String>,
        commits: Vec<String>,
    },
}

/// Reconcile a child anchor that GitHub rewrote in a squash and whose original
/// patch has since been evolved by later first-parent work.
///
/// The first proof is deliberately task-specific: an anchor's own effect must
/// survive at some commit on the target's first-parent history. That commit is
/// the accepted re-anchor. We then run the existing child-close delivery
/// checker from that immutable point to the live target, preserving its
/// cas-fe81 hunk-survival and fail-closed dropped-content distinctions.
///
/// A scan failure or no affirmative re-anchor is intentionally `None`; this
/// helper must never turn missing Git evidence into an all-clear.
pub fn reanchored_delivery_content_in_parent(
    repo_path: &std::path::Path,
    anchor: &str,
    parent_branch: &str,
) -> Option<ReanchoredDeliveryContent> {
    let target = preferred_diff_target_ref(repo_path, parent_branch);
    if !git_ref_exists(repo_path, anchor) || !git_ref_exists(repo_path, &target) {
        return None;
    }
    let merge_base = git_stdout_lines(repo_path, &["merge-base", anchor, &target])
        .ok()?
        .into_iter()
        .next()?;
    let range = format!("{merge_base}..{target}");
    let candidates = git_stdout_lines(
        repo_path,
        &["rev-list", "--first-parent", "--reverse", &range],
    )
    .ok()?;

    let delivery_parent = resolve_branch_sha(repo_path, &format!("{anchor}^1"))?;
    for integration in candidates {
        epic_measurement::check().ok()?;
        // The source anchor need not be an ancestor of its squash commit, so
        // require its complete exact patch to reverse-apply at the accepted
        // integration. The ancestry tracer is valid only AFTER re-anchoring.
        // No file-wide text/token containment fallback can authorize this.
        if !reverse_delivery_patch_applies_to_tree(
            repo_path,
            &delivery_parent,
            anchor,
            &integration,
            &[],
        )
        .ok()?
        {
            continue;
        }
        match delivery_content_presence_on_target(repo_path, &integration, &target) {
            DeliveryContentPresence::Present { .. } => {
                return Some(ReanchoredDeliveryContent::Present { integration });
            }
            DeliveryContentPresence::Superseded { paths, commits } => {
                return Some(ReanchoredDeliveryContent::Superseded {
                    integration,
                    paths,
                    commits,
                });
            }
            DeliveryContentPresence::Dropped { .. } | DeliveryContentPresence::Unknown { .. } => {
                // This particular integration cannot authorize the child at
                // the current tip. Keep scanning only for a later first-parent
                // integration whose full effect still survives.
            }
        }
    }
    None
}

/// Walk an epic's children and report whether each child task's own recorded
/// work is merged into `parent_branch`.
///
/// A parked `factory_branch_anchor` is the authoritative commit-ish. It is
/// task-specific and remains stable when a worker later reuses the same
/// factory branch for another epic. When that anchor is absent or no longer
/// resolves, all existing per-task branches (local or origin) are measured,
/// excluding shared worker branches that can carry other tasks' history. Without a per-task
/// branch, both the historical `parked_branch` and a distinct current
/// assignee-derived live branch are checked. Taking the maximum unmerged count
/// avoids double-counting shared history while ensuring reassignment cannot
/// hide either worker's stranded commits.
///
/// A resolvable anchor that is not an ancestor of `parent_branch` is
/// reconciled when that anchor has task-specific content proof on the local or
/// remote-tracking parent (an identical tip tree or cherry-equivalent patches).
/// The live branch is supporting audit context, not an additional ancestry
/// requirement: a normal squash merge deliberately leaves the source ref at
/// its non-ancestral pre-squash tip. A zero-ahead live branch alone is never
/// proof, so recycled/reset branches cannot hide genuinely absent content.
///
/// cas-2a99 (GH #131) narrows what "cherry-equivalent patches" must cover:
/// commits the anchor inherited from its spawn base (reachable from trunk) are
/// excluded from the required-equivalence set, because they are not this
/// task's work. Commits the task actually produced are never trunk-reachable,
/// so a dropped work commit still fails the proof and still blocks.
///
/// Every commit-ish is read local-first with an `origin/<branch>` fallback, and
/// a commit-ish that resolves neither way is recorded as unresolved rather than
/// counted as `0` — see [`CheckedRefRead`].
///
/// This unbounded compatibility wrapper is used by existing internal status
/// consumers and focused tests. The close gate calls the options-based form
/// directly so it can enforce [`EPIC_CLOSE_GATE_BUDGET`].
///
/// Children without any recorded branch or assignee are still represented in
/// the output so the report is complete; the gate filters only on
/// `blocks_epic_close()` so a valid anchor still blocks when its content proof
/// reports a real drop or an unknown result even if the live branch count is
/// zero.
#[cfg(any(test, feature = "test-support"))] // cas-38e7: test-only delegate to the live gate
pub fn collect_epic_branch_statuses(
    subtasks: &[Task],
    parent_branch: &str,
    repo_path: &std::path::Path,
) -> Vec<EpicChildBranchStatus> {
    collect_epic_branch_statuses_with_options(
        subtasks,
        parent_branch,
        repo_path,
        EpicStatusOptions::full_unbounded(),
    )
    .statuses
}

pub(super) fn child_delivery_target<'a>(child: &'a Task, epic_target: &'a str) -> &'a str {
    child
        .deliverables
        .work_target
        .as_ref()
        .map(|target| target.target_branch.trim())
        .filter(|branch| !branch.is_empty() && is_safe_git_refname(branch))
        .unwrap_or(epic_target)
}

/// Branch tips under `refs/heads` and `refs/remotes/origin`, keyed like
/// `main` or `origin/main`. One `git for-each-ref` serves every epic of a
/// status refresh. A deleted branch is simply absent, so nothing asks git
/// about a name that no longer resolves.
#[derive(Debug, Default, Clone)]
pub struct RefTips {
    pub(super) tips: std::collections::HashMap<String, String>,
    pub(super) fingerprint: u64,
}

impl RefTips {
    pub fn read(repo_path: &std::path::Path, budget: std::time::Duration) -> Option<Self> {
        use std::hash::{Hash, Hasher};
        let _scope = epic_measurement::Scope::new(budget);
        let output = crate::bounded_process::Command::new("git")
            .args(["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads", "refs/remotes/origin"])
            .current_dir(repo_path)
            .measurement_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        output.stdout.hash(&mut hasher);
        let tips = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (refname, commit) = line.split_once(' ')?;
                Some((EpicGitSnapshot::canonical_refname(refname)?, commit.to_string()))
            })
            .collect();
        Some(Self { tips, fingerprint: hasher.finish() })
    }

    pub(crate) fn tip(&self, name: &str) -> Option<&str> {
        self.tips.get(name).map(String::as_str)
    }

    /// Changes whenever any listed ref moves, appears or disappears.
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }
}

/// Answers that depend only on commit ids, kept across status refreshes:
/// they cannot change, so a refresh over unchanged refs asks git nothing.
#[derive(Default)]
pub(super) struct CommitFacts {
    pub(super) existing: std::collections::HashSet<(std::path::PathBuf, String)>,
    pub(super) uncontained: std::collections::HashMap<(std::path::PathBuf, Vec<String>, Vec<String>), std::collections::HashSet<String>>,
    pub(super) ancestor: std::collections::HashMap<(std::path::PathBuf, String, String), bool>,
    pub(super) committed_at: std::collections::HashMap<(std::path::PathBuf, String), i64>,
}

pub(super) const COMMIT_FACTS_CAP: usize = 16_384;

pub(super) fn commit_facts() -> std::sync::MutexGuard<'static, CommitFacts> {
    static FACTS: std::sync::LazyLock<std::sync::Mutex<CommitFacts>> =
        std::sync::LazyLock::new(Default::default);
    let mut facts = FACTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if facts.existing.len() + facts.uncontained.len() + facts.ancestor.len() + facts.committed_at.len()
        > COMMIT_FACTS_CAP
    {
        *facts = CommitFacts::default();
    }
    facts
}

#[cfg(any(test, feature = "test-support"))]
pub fn forget_commit_facts() {
    *commit_facts() = CommitFacts::default();
}

pub(super) fn is_commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The ids in `ids` that name commits, from one batched `git cat-file`.
pub(super) fn existing_commits<'a>(
    repo_path: &std::path::Path,
    ids: impl IntoIterator<Item = &'a str>,
) -> std::collections::HashSet<String> {
    // A file-fed batch avoids pipe backpressure and lets the shared bounded
    // runner reap Git and descendants on the same deadline.
    use std::io::{Seek, Write};
    let ids: Vec<&str> = ids.into_iter().collect();
    let mut found = std::collections::HashSet::new();
    if ids.is_empty() {
        return found;
    }
    let Ok(mut input) = tempfile::tempfile() else { return found };
    if ids.iter().try_for_each(|id| writeln!(input, "{id}")).is_err() || input.rewind().is_err() {
        return found;
    }
    if let Ok(output) = crate::bounded_process::Command::new("git")
        .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
        .current_dir(repo_path)
        .measurement_output_with_stdin(std::process::Stdio::from(input))
        && output.status.success()
    {
        for (id, line) in ids.iter().zip(String::from_utf8_lossy(&output.stdout).lines()) {
            if line.split_whitespace().nth(1) == Some("commit") {
                found.insert((*id).to_string());
            }
        }
    }
    found
}

/// Whether every id names a commit: tips and earlier answers first, git only
/// for ids not seen before.
pub(super) fn commits_exist(repo_path: &std::path::Path, ids: &std::collections::BTreeSet<&str>, tips: &RefTips) -> bool {
    let tip_ids: std::collections::HashSet<&str> = tips.tips.values().map(String::as_str).collect();
    let unknown: Vec<&str> = {
        let facts = commit_facts();
        ids.iter()
            .copied()
            .filter(|id| !tip_ids.contains(id) && !facts.existing.contains(&(repo_path.to_path_buf(), id.to_string())))
            .collect()
    };
    if unknown.is_empty() {
        return true;
    }
    let found = existing_commits(repo_path, unknown.iter().copied());
    let all = unknown.iter().all(|id| found.contains(*id));
    commit_facts().existing.extend(found.into_iter().map(|id| (repo_path.to_path_buf(), id)));
    all
}

/// The anchors not reachable from any target id; one `git rev-list` per
/// distinct (anchors, targets) pair.
pub(super) fn uncontained_anchors(
    repo_path: &std::path::Path,
    anchors: &std::collections::BTreeSet<&str>,
    targets: &std::collections::BTreeSet<&str>,
) -> Option<std::collections::HashSet<String>> {
    let key = (
        repo_path.to_path_buf(),
        anchors.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
        targets.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
    );
    if let Some(known) = commit_facts().uncontained.get(&key) {
        return Some(known.clone());
    }
    let output = crate::bounded_process::Command::new("git")
        .arg("rev-list").args(anchors).arg("--not").args(targets)
        .current_dir(repo_path).measurement_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let uncontained: std::collections::HashSet<String> =
        std::str::from_utf8(&output.stdout).ok()?.lines().map(str::to_string).collect();
    commit_facts().uncontained.insert(key, uncontained.clone());
    Some(uncontained)
}

/// Whether `commit` is on `target` or `origin/<target>`, read from `tips`.
pub fn commit_landed(repo_path: &std::path::Path, tips: &RefTips, commit: &str, target: &str) -> bool {
    if !is_commit_id(commit) {
        return false;
    }
    [tips.tip(target), tips.tip(&format!("origin/{target}"))].into_iter().flatten().any(|tip| {
        let key = (repo_path.to_path_buf(), commit.to_string(), tip.to_string());
        if let Some(&known) = commit_facts().ancestor.get(&key) {
            return known;
        }
        let answer = crate::bounded_process::Command::new("git")
            .args(["merge-base", "--is-ancestor", commit, tip])
            .current_dir(repo_path)
            .measurement_status()
            .ok()
            .and_then(|status| match status.code() {
                Some(0) => Some(true),
                Some(1) => Some(false),
                _ => None,
            });
        if let Some(answer) = answer {
            commit_facts().ancestor.insert(key, answer);
        }
        answer.unwrap_or(false)
    })
}

/// Committer time of a commit id, asked of git once.
pub fn commit_time(repo_path: &std::path::Path, commit: &str) -> Option<i64> {
    if !is_commit_id(commit) {
        return None;
    }
    let key = (repo_path.to_path_buf(), commit.to_string());
    if let Some(&known) = commit_facts().committed_at.get(&key) {
        return Some(known);
    }
    let unix = last_commit_unix(repo_path, commit)?;
    commit_facts().committed_at.insert(key, unix);
    Some(unix)
}

/// Ancestry-based display only: immutable task delivery anchors reachable
/// from their recorded targets count as historical merges. Targets come from
/// the refresh's shared `tips`, and every git answer is kept by commit id, so
/// unchanged refs cost no git at all. This produces no reusable close verdict;
/// close gates and squash reconciliation keep their full content/lost-work
/// checks below. Unreadable or timed-out input is None.
pub fn collect_epic_ancestry_merges(
    subtasks: &[Task],
    parent_branch: &str,
    repo_path: &std::path::Path,
    tips: &RefTips,
    budget: std::time::Duration,
) -> Option<std::collections::HashSet<String>> {
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    let mut groups: BTreeMap<&str, Vec<&Task>> = BTreeMap::new();
    for child in subtasks {
        if child.has_delivery_to_integrate() && child.deliverables.factory_branch_anchor.is_some() {
            groups.entry(child_delivery_target(child, parent_branch)).or_default().push(child);
        }
    }
    let mut merged = HashSet::new();
    if groups.is_empty() {
        return Some(merged);
    }
    let _scope = epic_measurement::Scope::new(budget);
    let all_anchors: BTreeSet<&str> = groups.values().flatten()
        .filter_map(|child| child.deliverables.factory_branch_anchor.as_deref())
        .collect();
    if !all_anchors.iter().all(|anchor| anchor.len() == 40 && is_commit_id(anchor))
        || !commits_exist(repo_path, &all_anchors, tips)
    {
        return None;
    }
    for (target, children) in groups {
        // Captured immutable target ids, so ref movement cannot mix two
        // repository states within this display measurement.
        let targets: BTreeSet<&str> = [tips.tip(target), tips.tip(&format!("origin/{target}"))]
            .into_iter().flatten().collect();
        if targets.is_empty() {
            return None;
        }
        let anchors: BTreeSet<&str> = children.iter()
            .filter_map(|child| child.deliverables.factory_branch_anchor.as_deref())
            .collect();
        let uncontained = uncontained_anchors(repo_path, &anchors, &targets)?;
        for child in children {
            if !uncontained.contains(child.deliverables.factory_branch_anchor.as_deref()?) {
                merged.insert(child.id.clone());
            }
        }
    }
    (!epic_measurement::expired()).then_some(merged)
}

/// Collect an epic-status view with an explicit page and deadline. The close
/// gate uses the full-fidelity mode with its own bounded deadline, while the
/// public status action selects its page and summary mode independently.
pub fn collect_epic_branch_statuses_with_options(
    subtasks: &[Task],
    parent_branch: &str,
    repo_path: &std::path::Path,
    options: EpicStatusOptions,
) -> EpicStatusCollection {
    // Ref/cache metadata has its own bound; host load during this prelude must
    // not consume the entire proof budget before any child can start.
    let _measurement_scope = epic_measurement::Scope::new(if options.summary {
        options.budget
    } else if options.budget == std::time::Duration::MAX {
        std::time::Duration::MAX
    } else {
        EPIC_CLOSE_GATE_BUDGET
    });
    let total_children = subtasks.len();
    let git_snapshot = EpicGitSnapshot::collect(repo_path, parent_branch, subtasks);
    let offset = options.offset.min(total_children);
    let page_len = options
        .limit
        .unwrap_or(total_children.saturating_sub(offset));
    let mut statuses = Vec::with_capacity(page_len.min(total_children.saturating_sub(offset)));
    let mut budget_exhausted = false;
    // cas-b412: full-fidelity verdicts persist across calls, so a large epic
    // resumes where the previous budget ran out instead of restarting at the
    // first child. Summary rows are ancestry-only and are never cached.
    let mut verdict_cache = if options.summary || total_children == 0 {
        epic_verdict_cache::EpicVerdictCache::disabled()
    } else {
        epic_verdict_cache::EpicVerdictCache::load(repo_path)
    };
    if epic_measurement::expired() {
        // Incomplete metadata must not become a reusable proof input.
        return EpicStatusCollection {
            statuses, total_children, offset, requested_limit: options.limit,
            summary: options.summary, budget_exhausted: true, reused_verdicts: 0,
        };
    }
    let _proof_scope = (!options.summary)
        .then(|| epic_measurement::Scope::new(options.budget));
    let mut reused_verdicts = 0;
    let mut proven_now = 0;
    // Children assigned to the same worker share one live lane. Within one
    // collection the ref snapshot is fixed, so each (branch, target) content
    // direction is measured once rather than once per child.
    let mut direction_memo: std::collections::HashMap<(String, String), BranchContentDirection> =
        std::collections::HashMap::new();
    // cas-0a27: whether each delivery lane is already released (contained in
    // the default branch), measured once per lane rather than per child.
    let mut released_lanes: std::collections::HashMap<String, Option<ReleasedLane>> =
        std::collections::HashMap::new();
    let mut contained_anchors: std::collections::HashMap<String, std::collections::HashSet<String>> =
        std::collections::HashMap::new();

    for t in subtasks.iter().skip(offset).take(page_len) {
        // GH #1038: retargeting the epic for a follow-up does not retarget
        // children already delivered to their own recorded WorkTarget.
        let parent_branch = child_delivery_target(t, parent_branch);
        // cas-6c50: a measured negative result deliberately has no
        // delivery to integrate. Its structured supervisor receipt is
        // durable close evidence, so neither the historical parked branch
        // nor the assignee's reusable live lane belongs in parent-epic
        // delivery accounting for this child.
        let has_delivery = t.has_delivery_to_integrate();
        let parked_branch = has_delivery
            .then(|| t.deliverables.parked_branch.clone())
            .flatten();
        let live_factory_branch = has_delivery
            .then(|| {
                t.assignee
                    .as_ref()
                    .map(|assignee| format!("factory/{assignee}"))
            })
            .flatten();
        let recorded_anchor = has_delivery
            .then_some(t.deliverables.factory_branch_anchor.as_deref())
            .flatten();
        // cas-ba4a: a recorded anchor this checkout lacks (the worker lane
        // was force-pushed or deleted) is fetched by SHA before the gate
        // falls back to measuring live lanes that no longer hold it.
        let mut resolved_anchor =
            recorded_anchor.filter(|anchor| git_snapshot.commit_exists(anchor));

        // cas-6d70: per-task lanes isolate this delivery from the worker's
        // reused bare branch. Resolve against the same local/origin snapshot
        // as measurement, including a parked task lane after reassignment.
        let task_branch_suffix = format!("-{}", t.id);
        let mut fallback_branches = if has_delivery {
            task_delivery_branch_candidates(t)
                .into_iter()
                .filter(|branch| {
                    branch.starts_with("factory/")
                        && branch.ends_with(&task_branch_suffix)
                        && git_snapshot.read_ref(branch).read_ref().is_some()
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        // cas-2b10: a reset retires a dead holder's old-style shared lane into
        // handoff history (cas-47a2); it is still a lane this child may have
        // stranded work on, judged by the same cas-dbbf attribution below.
        let handoff_shared_lanes: Vec<&str> = if has_delivery {
            t.deliverables
                .handoff_branches
                .iter()
                .map(String::as_str)
                .filter(|branch| {
                    branch.starts_with("factory/")
                        && !branch.ends_with(&task_branch_suffix)
                        && git_snapshot.read_ref(branch).read_ref().is_some()
                })
                .collect()
        } else {
            Vec::new()
        };
        // cas-b28c: reassignment can leave work on multiple task lanes.
        // Measure them all; the loop below takes the highest unmerged count.
        if fallback_branches.is_empty() {
            if let Some(branch) = parked_branch.as_ref() {
                fallback_branches.push(branch.clone());
            }
            for branch in live_factory_branch.iter().map(String::as_str).chain(handoff_shared_lanes.iter().copied()) {
                if !fallback_branches.iter().any(|known| known == branch) {
                    fallback_branches.push(branch.to_string());
                }
            }
        }
        let factory_branch = fallback_branches.first().cloned().or(parked_branch);
        let additional_factory_branches: Vec<String> =
            fallback_branches.into_iter().skip(1).collect();

        let fallback_branches = factory_branch
            .iter()
            .chain(additional_factory_branches.iter())
            .cloned()
            .collect::<Vec<_>>();
        // cas-0a27: once a closed child's lane is released (contained in the
        // default branch) and the child's recorded anchor is contained there
        // too, its delivery is shipped. The lane check runs once per lane
        // and every anchor is checked in one batched `rev-list`, so a
        // 41-child released epic costs two Git calls instead of re-running
        // each child's content proof. A child whose anchor is not contained
        // (a squash, or a rebase that dropped work) keeps the full proof.
        if !options.summary && t.status == TaskStatus::Closed && has_delivery {
            let released = released_lanes
                .entry(parent_branch.to_string())
                .or_insert_with(|| released_lane_evidence(repo_path, parent_branch, &git_snapshot))
                .clone();
            let anchor_shipped = released.as_ref().zip(resolved_anchor).is_some_and(|(lane, anchor)| {
                contained_anchors
                    .entry(lane.default_ref.clone())
                    .or_insert_with(|| {
                        anchors_contained_in(repo_path, subtasks, &git_snapshot, &lane.default_ref)
                    })
                    .contains(anchor)
            });
            if let Some(evidence) = released.filter(|_| anchor_shipped).map(|lane| lane.evidence) {
                let checked_ref_reads = fallback_branches
                    .iter()
                    .map(|branch| git_snapshot.read_ref(branch))
                    .collect();
                statuses.push(EpicChildBranchStatus {
                    task_id: t.id.clone(),
                    task_status: t.status,
                    assignee: t.assignee.clone(),
                    dead_or_stale_assignee: false,
                    recorded_anchor: recorded_anchor.map(str::to_string),
                    factory_branch,
                    additional_factory_branches,
                    unmerged_count: 0,
                    last_commit_unix: None,
                    merge_evidence_note: Some(format!(
                        "decision: child task `{}` is closed, its delivery lane \
                         `{parent_branch}` is released ({evidence}) and its recorded \
                         anchor is contained in the same branch, so its delivery is integrated \
                         and was not re-proven.",
                        t.id
                    )),
                    content_evolution_note: None,
                    dropped_paths: Vec::new(),
                    content_check_error: None,
                    checked_ref_reads,
                    refs_unresolved: false,
                    content_directions: Vec::new(),
                });
                continue;
            }
        }
        let mut cache_key = (!options.summary).then(|| {
            epic_verdict_cache::verdict_key(
                t,
                parent_branch,
                has_delivery,
                recorded_anchor,
                resolved_anchor.is_some(),
                &fallback_branches,
                &git_snapshot,
                subtasks,
            )
        });
        if let Some(cached) = cache_key.as_deref().and_then(|key| verdict_cache.get(key)) {
            statuses.push(cached);
            reused_verdicts += 1;
            continue;
        }
        // The deadline bounds proof work only; a reused verdict costs no Git
        // subprocess, so it is taken even after the budget is spent.
        let first_proof = proven_now == 0 && !options.summary
            && !options.budget.is_zero() && options.budget != std::time::Duration::MAX;
        if epic_measurement::expired() && !first_proof {
            budget_exhausted = true;
            break;
        }
        if resolved_anchor.is_none() && recorded_anchor.is_some() && !options.summary {
            if epic_measurement::expired() {
                budget_exhausted = true;
                break;
            }
            resolved_anchor =
                recorded_anchor.filter(|anchor| resolve_or_fetch_commit(repo_path, anchor).is_ok());
            if resolved_anchor.is_some() {
                cache_key = Some(epic_verdict_cache::verdict_key(
                    t,
                    parent_branch,
                    has_delivery,
                    recorded_anchor,
                    true,
                    &fallback_branches,
                    &git_snapshot,
                    subtasks,
                ));
            }
            if epic_measurement::expired() {
                budget_exhausted = true;
                break;
            }
        }
        // cas-4151: killing the first proof at the soft call deadline causes
        // every retry to discard the same child. Finish one unchecked child
        // under a separate hard cap; all later children retain the call
        // deadline. Fetch above stays on the original budget. Zero-budget
        // requests and summary views never opt into this progress allowance.
        let _child_scope = first_proof.then(|| {
            #[cfg(test)]
            let cap = epic_measurement::test_load::child_cap();
            #[cfg(not(test))]
            let cap = EPIC_CHILD_PROOF_CAP;
            epic_measurement::Scope::new(cap)
        });
        // A closed child's ancestry-only summary measures its immutable
        // receipt, so a reused lane's later work cannot re-strand it.
        // The full view's stranded count is a live Git measurement of the
        // current lane tip, never a historical count from the task's
        // recorded anchor. An anchor is delivery evidence below; it is
        // not a substitute for the branch state the operator needs to
        // act on now. Fall back to an anchor only when there is no live
        // branch receipt at all.
        #[cfg(test)]
        epic_measurement::test_load::delay();
        let checked_refs: Vec<&str> = if options.summary
            && t.status == TaskStatus::Closed
            && resolved_anchor.is_some()
        {
            resolved_anchor.into_iter().collect()
        } else if fallback_branches.is_empty() {
            resolved_anchor.into_iter().collect()
        } else {
            fallback_branches.iter().map(String::as_str).collect()
        };
        // cas-2a99 (GH #131): resolve each commit-ish through the dual-ref
        // read before measuring anything. A merged child whose worker
        // shutdown deleted the local `factory/<worker>` ref must be counted
        // against `origin/factory/<worker>`, and a commit-ish that resolves
        // NOWHERE must not fail open to `0` — that reported a vanished
        // branch as merged.
        let mut unmerged_count = 0;
        let mut latest_commit_unix = None;
        let mut checked_ref_reads = Vec::new();
        let mut any_ref_resolved = false;
        for commit in checked_refs {
            let read = if options.summary && resolved_anchor == Some(commit) {
                CheckedRefRead::Local {
                    requested: commit.to_string(),
                }
            } else {
                git_snapshot.read_ref(commit)
            };
            if let Some(refname) = read.read_ref() {
                any_ref_resolved = true;
                let count = git_snapshot
                    .count_unmerged(repo_path, refname, parent_branch)
                    .or_else(|| count_unmerged_against_targets(repo_path, refname, parent_branch))
                    .unwrap_or_else(|| {
                        count_unmerged_factory_commits(repo_path, refname, parent_branch)
                    });
                // cas-dbbf: the assignee's bare `factory/<assignee>` lane (or a
                // retired holder's, cas-2b10) is
                // reused for later tasks. When every commit it holds beyond
                // the target claims another task, none of them is this
                // child's work, so they strand nothing here (cas-73b8 and
                // cas-93db applied the same rule to a single task's close).
                // An unnamed commit, or one naming this child, still counts.
                let count = if count > 0
                    && (live_factory_branch.as_deref() == Some(commit)
                        || handoff_shared_lanes.contains(&commit))
                    && task_attribution::lane_commits_all_claim_other_tasks(
                        repo_path,
                        refname,
                        parent_branch,
                        &TaskCommitIdentity {
                            superseded_commits: Vec::new(),
                            approved_merge_parents: Vec::new(),
                            start_base: None,
                            task_id: Some(t.id.clone()),
                            known_commits: recorded_anchor.map(str::to_string).into_iter().collect(),
                        },
                        None,
                    ) == Some(true)
                {
                    0
                } else {
                    count
                };
                unmerged_count = unmerged_count.max(count);
                latest_commit_unix = latest_commit_unix.max(
                    git_snapshot
                        .last_commit_unix(refname)
                        .or_else(|| last_commit_unix(repo_path, refname)),
                );
            }
            checked_ref_reads.push(read);
        }
        let mut refs_unresolved = !checked_ref_reads.is_empty() && !any_ref_resolved;

        // Summary mode intentionally stops after the cheap ancestry
        // measurement. Delivery-content reconciliation is the dominant
        // cost on large epics and remains available in the paged full
        // view when an operator needs it for a specific child range.
        if options.summary {
            if epic_measurement::expired() {
                budget_exhausted = true;
                break;
            }
            statuses.push(EpicChildBranchStatus {
                task_id: t.id.clone(),
                task_status: t.status,
                assignee: t.assignee.clone(),
                dead_or_stale_assignee: false,
                recorded_anchor: recorded_anchor.map(str::to_string),
                factory_branch,
                additional_factory_branches,
                unmerged_count,
                last_commit_unix: latest_commit_unix,
                merge_evidence_note: None,
                content_evolution_note: None,
                dropped_paths: Vec::new(),
                content_check_error: None,
                checked_ref_reads,
                refs_unresolved,
                content_directions: Vec::new(),
            });
            continue;
        }

        let mut merge_evidence_note = has_delivery.then(|| super::super::super::integration_batch::landed_batch_squash(
            t, repo_path, parent_branch, None,
        )).flatten().map(|squash| format!(
            "decision: child {} delivery is contained in target-reachable integration batch squash {}; original reviewed anchor retained.", t.id, squash
        ));
        if merge_evidence_note.is_some() { unmerged_count = 0; refs_unresolved = false; }
        let mut content_evolution_note = None;
        let mut dropped_paths = Vec::new();
        let mut content_check_error = t.deliverables.integration_batch.as_ref().filter(|batch|
            has_delivery && merge_evidence_note.is_none() && !commit_is_merged_into_parent(repo_path, &batch.tip, parent_branch)
        ).map(|batch| format!("integration batch {}@{} is staged but its complete delta is not proven on {}", batch.branch, batch.tip, parent_branch));
        let mut content_directions = Vec::new();
        // A stranded live lane is the common close-gate case. Measure each
        // distinct branch once before attempting anchor reconciliation so the
        // close gate can reuse the result for guidance. Do not clear the row
        // here: a task-specific anchor is authoritative when a worker lane
        // has been reused, superseded, or reset after delivery.
        if unmerged_count > 0 && !fallback_branches.is_empty() {
            content_directions = fallback_branches
                .iter()
                .map(|branch| {
                    (
                        branch.clone(),
                        memoized_branch_content_direction(
                            &mut direction_memo,
                            repo_path,
                            branch,
                            parent_branch,
                            &git_snapshot,
                        ),
                    )
                })
                .collect();
        }
        if let Some(anchor) = resolved_anchor
            && commit_is_merged_into_parent(repo_path, anchor, parent_branch)
            && dropped_paths.is_empty()
            && content_check_error.is_none()
            && merge_evidence_note.is_none()
        {
            let (presence, snapshot_note) = epic_anchor_content_presence(t, subtasks, repo_path, anchor, parent_branch);
            if let Some(note) = snapshot_note {
                content_evolution_note = Some(format!(
                    "decision: recorded factory_branch_anchor `{anchor}` for child task `{}`: {note}.",
                    t.id,
                ));
            }
            match presence {
                DeliveryContentPresence::Present { .. } => {
                    if unmerged_count > 0 {
                        unmerged_count = 0;
                        merge_evidence_note = Some(format!(
                            "decision: recorded factory_branch_anchor `{anchor}` for child task \
                             `{}` is merged into `{parent_branch}`. Later commits on the \
                             reusable live lane are outside this child's delivery receipt and \
                             were excluded from its epic-close accounting.",
                            t.id,
                        ));
                    }
                }
                DeliveryContentPresence::Superseded { paths, commits } => {
                    // cas-ba4a: a merged, intentionally evolved delivery is
                    // integrated exactly like a present one; later commits on
                    // the reusable live lane are another task's work.
                    unmerged_count = 0;
                    content_evolution_note.get_or_insert_with(|| format!(
                        "decision: recorded factory_branch_anchor `{anchor}` for child task `{}` \
                             is merged and its delivered path(s) {} were intentionally evolved by \
                             later first-parent commit(s) {}. The original byte-identical patch no \
                             longer reverse-applies, but this is explicit post-integration \
                             supersession rather than merge-resolution loss.",
                        t.id,
                        paths.join(", "),
                        commits.join(", "),
                    ));
                }
                DeliveryContentPresence::Dropped { paths } => {
                    if let Some(note) = regenerated_artifact_drop_note(repo_path, anchor, &paths) {
                        // cas-baf7: rebuilt bundle output, source present.
                        unmerged_count = 0;
                        content_evolution_note = Some(format!(
                            "decision: recorded factory_branch_anchor `{anchor}` for child task `{}`: {note}.",
                            t.id,
                        ));
                    } else {
                        // Keep the live branch count honest: history can be
                        // fully integrated while content proof independently
                        // rejects the delivery. `blocks_epic_close()` carries
                        // the fail-closed dropped-content verdict.
                        dropped_paths = paths;
                    }
                }
                DeliveryContentPresence::Unknown { reason } => {
                    // Unknown content evidence is fail-closed through
                    // `blocks_epic_close()`, not by manufacturing a Git
                    // commit count that the branch does not have.
                    content_check_error = Some(reason);
                }
            }
        }
        if let Some(anchor) = resolved_anchor
            && unmerged_count > 0
            && dropped_paths.is_empty()
            && content_check_error.is_none()
        {
            let mut live_summaries = Vec::new();
            for branch in &fallback_branches {
                match live_branch_merge_evidence(repo_path, branch, parent_branch) {
                    Some((state, summaries)) => live_summaries.extend(
                        summaries
                            .into_iter()
                            .map(|summary| format!("{summary} ({state:?})")),
                    ),
                    None => live_summaries.push(format!("{branch} unresolved")),
                }
            }
            // cas-2a99 / cas-65e0 (GH #288): apply the existing
            // task-specific content proof to every stranded anchor before
            // emitting hard-block wording. A squash leaves the source ref
            // non-ancestral by design, so requiring that ref to become
            // KnownZero recreated ancestry loss after content was already
            // proven. The cherry arm still excludes only inherited
            // trunk-reachable commits; a dropped WORK commit remains a
            // positive `+` and poisons the proof.
            let origin_parent = format!("origin/{parent_branch}");
            let content_parent = [parent_branch, origin_parent.as_str()]
                .into_iter()
                .filter(|candidate| git_ref_exists(repo_path, candidate))
                .find(|candidate| {
                    commit_tip_tree_reachable_from(repo_path, anchor, candidate)
                        || anchor_work_patches_equivalent_on_parent(repo_path, anchor, candidate)
                });
            if let Some(content_parent) = content_parent {
                unmerged_count = 0;
                merge_evidence_note = Some(format!(
                    "decision: recorded factory_branch_anchor `{anchor}` for child task `{}` \
                         is merged (squash, ancestry lost): it is not an ancestor of \
                         `{parent_branch}`, but its task-specific content is proven on \
                         `{content_parent}`. Live branch evidence: {}. Treated the recorded \
                         anchor as superseded rather than requiring history pollution.",
                    t.id,
                    if live_summaries.is_empty() {
                        "none recorded".to_string()
                    } else {
                        live_summaries.join("; ")
                    },
                ));
            }
        }
        // A GitHub squash loses the original anchor's ancestry. If a
        // later first-parent commit then evolves the same files, neither
        // an exact anchor tree nor cherry patch remains on the current
        // target. Re-anchor the child at the earliest target commit where
        // its own effect is proven, then reuse the child-close content
        // checker from that accepted integration point. That checker
        // includes cas-fe81's zero-context hunk-survival proof and its
        // fail-closed distinction between ordinary evolution and a merge
        // resolution that dropped delivery content.
        if let Some(anchor) = resolved_anchor
            && !commit_is_merged_into_parent(repo_path, anchor, parent_branch)
            && unmerged_count == 0
            && dropped_paths.is_empty()
            && content_check_error.is_none()
            && merge_evidence_note.is_none()
        {
            match reanchored_delivery_content_in_parent(repo_path, anchor, parent_branch) {
                Some(ReanchoredDeliveryContent::Present { integration }) => {
                    unmerged_count = 0;
                    merge_evidence_note = Some(format!(
                        "decision: recorded factory_branch_anchor `{anchor}` for child task `{}` \
                             is integrated through accepted squash re-anchor `{integration}`. Its \
                             task-specific effect survives on `{parent_branch}` under the same \
                             hunk-survival proof used by child close.",
                        t.id,
                    ));
                }
                Some(ReanchoredDeliveryContent::Superseded {
                    integration,
                    paths,
                    commits,
                }) => {
                    unmerged_count = 0;
                    content_evolution_note = Some(format!(
                        "decision: recorded factory_branch_anchor `{anchor}` for child task `{}` \
                             is integrated through accepted squash re-anchor `{integration}` and \
                             its delivered path(s) {} were intentionally evolved by later \
                             first-parent commit(s) {}. The child close content proof (including \
                             hunk survival) accepts this as post-integration evolution, not \
                             stranded work.",
                        t.id,
                        paths.join(", "),
                        commits.join(", "),
                    ));
                }
                None => {}
            }
        }
        // cas-edba: the current worker lane is useful operational context,
        // but a reset/reused lane at the parent tip cannot prove that this
        // child's *recorded* delivery landed.  cas-32ee deliberately
        // measures the live lane for the status count, then reconciles a
        // non-ancestral anchor through task-specific direct or re-anchored
        // content proof above.  If neither proof succeeds, preserve a
        // positive sentinel for the close gate instead of allowing the
        // lane's zero-ahead count to erase a dropped child delivery.
        if let Some(anchor) = resolved_anchor
            && !commit_is_merged_into_parent(repo_path, anchor, parent_branch)
            && dropped_paths.is_empty()
            && content_check_error.is_none()
            && merge_evidence_note.is_none()
            && content_evolution_note.is_none()
        {
            unmerged_count = unmerged_count.max(1);
        }
        // cas-b192: the reconciliation above proves content only through
        // BYTE-IDENTICAL patch equivalence against a recorded anchor. That
        // fails the moment later lanes refactor the same files, which is
        // the normal shape of an epic that squash-landed and then evolved —
        // and it never runs at all for a child with no resolvable anchor.
        // Both cases then read as "stranded" purely because ancestry was
        // lost, which is what produced a hard block plus a destructive
        // merge instruction on five live lanes.
        //
        // So fall back to the same question one level down: does the branch
        // still deliver anything the target does not already have? Only a
        // positive CONTENT-PRESENT answer clears the child. BehindTarget
        // and Unknown deliberately keep blocking — being behind is not
        // proof that nothing was lost, and this guard must stay fail-closed
        // even while it stops issuing destructive advice.
        if unmerged_count > 0
            && dropped_paths.is_empty()
            && content_check_error.is_none()
            && merge_evidence_note.is_none()
            && !fallback_branches.is_empty()
        {
            if content_directions.is_empty() {
                let directions: Vec<BranchContentDirection> = fallback_branches
                    .iter()
                    .map(|branch| {
                        memoized_branch_content_direction(
                            &mut direction_memo,
                            repo_path,
                            branch,
                            parent_branch,
                            &git_snapshot,
                        )
                    })
                    .collect();
                content_directions = fallback_branches.iter().cloned().zip(directions).collect();
            }
            let directions: Vec<BranchContentDirection> = content_directions
                .iter()
                .map(|(_, direction)| direction.clone())
                .collect();
            let delivered: Vec<String> = directions
                .iter()
                .flat_map(|d| match d {
                    BranchContentDirection::ContentPresent { paths } => paths.clone(),
                    _ => Vec::new(),
                })
                .collect();
            // A branch that delivers NO paths at all proves nothing about
            // this child. That is the recycled/reset-to-parent shape: the
            // branch was reused for other work and no longer represents the
            // task, so "nothing to merge from it" must not be read as "the
            // task's delivery landed". Withholding a merge instruction for
            // such a branch is still correct — that is the guidance layer's
            // job — but clearing the gate needs positive evidence, so this
            // path requires at least one compared delivery path.
            if !delivered.is_empty()
                && directions
                    .iter()
                    .all(|d| matches!(d, BranchContentDirection::ContentPresent { .. }))
            {
                unmerged_count = 0;
                merge_evidence_note = Some(format!(
                    "decision: child task `{}` branch(es) {} are merged (squash, ancestry \
                         lost): every path they deliver is already byte-identical on \
                         `{parent_branch}`, so there is nothing left to integrate. Delivered \
                         path(s) checked: {}. Requiring a merge here would only pollute history \
                         — and where the branch is additionally behind, revert integrated work.",
                    t.id,
                    fallback_branches.join(", "),
                    delivered.join(", "),
                ));
            }
        }
        // Guidance for content-proof failures needs the same measurement as
        // the status row. Compute it once here so the close gate can reuse it
        // instead of spawning the same Git probes a second time.
        if (unmerged_count > 0 || !dropped_paths.is_empty() || content_check_error.is_some())
            && content_directions.is_empty()
            && !fallback_branches.is_empty()
        {
            content_directions = fallback_branches
                .iter()
                .map(|branch| {
                    (
                        branch.clone(),
                        memoized_branch_content_direction(
                            &mut direction_memo,
                            repo_path,
                            branch,
                            parent_branch,
                            &git_snapshot,
                        ),
                    )
                })
                .collect();
        }
        if epic_measurement::expired() {
            budget_exhausted = true;
            break;
        }
        let status = EpicChildBranchStatus {
            task_id: t.id.clone(),
            task_status: t.status,
            assignee: t.assignee.clone(),
            dead_or_stale_assignee: false,
            recorded_anchor: recorded_anchor.map(str::to_string),
            factory_branch,
            additional_factory_branches,
            unmerged_count,
            last_commit_unix: latest_commit_unix,
            merge_evidence_note,
            content_evolution_note,
            dropped_paths,
            content_check_error,
            checked_ref_reads,
            refs_unresolved,
            content_directions,
        };
        if let Some(key) = cache_key {
            verdict_cache.record(key, t, &status);
        }
        statuses.push(status);
        proven_now += 1;
    }
    verdict_cache.persist();

    EpicStatusCollection {
        statuses,
        total_children,
        offset,
        requested_limit: options.limit,
        summary: options.summary,
        budget_exhausted,
        reused_verdicts,
    }
}

/// cas-0a27: how `lane` is contained in the repository's default branch
/// (`[factory] epic_base_branch`, else the detected default), or `None` when
/// it is not, is the default branch itself, or cannot be read. Containment
/// is ancestry of the lane tip (a merge release) or, for a squash release,
/// the lane tip's tree on the default branch's history.
#[derive(Debug, Clone)]
pub(super) struct ReleasedLane {
    /// How the lane is contained, for the decision note.
    pub(super) evidence: String,
    /// The default-branch ref that contains it.
    pub(super) default_ref: String,
}

/// The recorded anchors of `subtasks` that `default_ref` contains, from one
/// `git rev-list <anchors> --not <default_ref>`: an anchor in its output is
/// not contained. Anchors this checkout lacks are never contained.
pub(super) fn anchors_contained_in(
    repo_path: &std::path::Path,
    subtasks: &[Task],
    snapshot: &EpicGitSnapshot,
    default_ref: &str,
) -> std::collections::HashSet<String> {
    use crate::bounded_process::Command;
    let anchors: Vec<&str> = subtasks
        .iter()
        .filter_map(|task| task.deliverables.factory_branch_anchor.as_deref())
        .filter(|anchor| is_safe_git_refname(anchor) && snapshot.commit_exists(anchor))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if anchors.is_empty() || !is_safe_git_refname(default_ref) {
        return std::collections::HashSet::new();
    }
    let output = Command::new("git")
        .arg("rev-list")
        .args(&anchors)
        .args(["--not", default_ref])
        .current_dir(repo_path)
        .measurement_output();
    let Ok(output) = output else {
        return std::collections::HashSet::new();
    };
    if !output.status.success() {
        return std::collections::HashSet::new();
    }
    let uncontained: std::collections::HashSet<&str> =
        std::str::from_utf8(&output.stdout).unwrap_or("").lines().collect();
    anchors
        .into_iter()
        .filter(|anchor| !uncontained.iter().any(|commit| commit.starts_with(anchor)))
        .map(str::to_string)
        .collect()
}

pub(super) fn released_lane_evidence(
    repo_path: &std::path::Path,
    lane: &str,
    snapshot: &EpicGitSnapshot,
) -> Option<ReleasedLane> {
    let default = resolve_standalone_merge_target(repo_path).ok()?;
    if default == lane || !is_safe_git_refname(lane) || !is_safe_git_refname(&default) {
        return None;
    }
    let lane_read = snapshot.read_ref(lane);
    let lane_ref = lane_read.read_ref()?.to_string();
    let candidates: Vec<String> = [format!("origin/{default}"), default]
        .into_iter()
        .filter(|candidate| git_ref_exists(repo_path, candidate))
        .collect();
    let lane_sha = snapshot
        .ref_info(&lane_ref)
        .map(|info| info.commit.chars().take(10).collect::<String>())
        .unwrap_or_default();
    if let Some(candidate) = candidates
        .iter()
        .find(|candidate| git_commit_is_ancestor(repo_path, &lane_ref, candidate))
    {
        return Some(ReleasedLane {
            evidence: format!("`{lane_ref}` @ {lane_sha} is an ancestor of `{candidate}`"),
            default_ref: candidate.clone(),
        });
    }
    candidates
        .iter()
        .find(|candidate| commit_tip_tree_reachable_from(repo_path, &lane_ref, candidate))
        .map(|candidate| ReleasedLane {
            evidence: format!("the tree of `{lane_ref}` @ {lane_sha} is on `{candidate}`'s history"),
            default_ref: candidate.clone(),
        })
}

pub(super) fn memoized_branch_content_direction(
    memo: &mut std::collections::HashMap<(String, String), BranchContentDirection>,
    repo_path: &std::path::Path,
    branch: &str,
    target: &str,
    snapshot: &EpicGitSnapshot,
) -> BranchContentDirection {
    memo.entry((branch.to_string(), target.to_string()))
        .or_insert_with(|| {
            branch_content_direction_with_snapshot(repo_path, branch, target, snapshot)
        })
        .clone()
}

/// Render the per-child branch statuses as a Markdown report for the
/// supervisor-facing `factory_epic_status` action. Stable shape; the
/// snapshot test in `epic_status_gate_tests` pins the exact layout.
#[cfg(any(test, feature = "test-support"))] // cas-38e7: test-only delegate to the live gate
pub fn render_epic_status_report(
    epic_id: &str,
    parent_branch: &str,
    statuses: &[EpicChildBranchStatus],
) -> String {
    render_epic_status_report_with_stack(epic_id, parent_branch, statuses, &[])
}

/// Render an epic-status report, naming the unlanded epic branches this epic
/// is stacked on (cas-aae6 / GH #110).
///
/// `stacked_on` is trunk-first, so the landing order is that list followed by
/// this epic's own branch. An empty slice renders exactly the pre-existing
/// report, which is why the plain [`render_epic_status_report`] delegates here.
#[cfg(any(test, feature = "test-support"))] // cas-38e7: test-only delegate to the live gate
pub(crate) fn render_epic_status_report_with_stack(
    epic_id: &str,
    parent_branch: &str,
    statuses: &[EpicChildBranchStatus],
    stacked_on: &[String],
) -> String {
    render_epic_status_report_with_stack_and_view(
        epic_id,
        parent_branch,
        statuses,
        stacked_on,
        None,
        &[],
        false,
    )
}

/// Render a budgeted or paged read-only epic-status collection. The view
/// banner is intentionally omitted by the legacy renderer above so existing
/// snapshots and close-gate diagnostics remain byte-stable.
pub(crate) fn render_epic_status_collection(
    epic_id: &str,
    parent_branch: &str,
    collection: &EpicStatusCollection,
    stacked_on: &[String],
    retained_tasks: &[String],
    retained_inventory_partial: bool,
) -> String {
    render_epic_status_report_with_stack_and_view(
        epic_id,
        parent_branch,
        &collection.statuses,
        stacked_on,
        Some(collection),
        retained_tasks,
        retained_inventory_partial,
    )
}

pub(super) fn render_epic_status_report_with_stack_and_view(
    epic_id: &str,
    parent_branch: &str,
    statuses: &[EpicChildBranchStatus],
    stacked_on: &[String],
    view: Option<&EpicStatusCollection>,
    retained_tasks: &[String],
    retained_inventory_partial: bool,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Epic {epic_id} — factory branch status\n\
         Parent branch: {parent_branch}\n",
    ));
    if let Some(view) = view {
        if view.summary {
            out.push_str("View: summary (ancestry-only; delivery-content proofs omitted)\n");
        }
        let page_start = view.offset.saturating_add(1);
        let page_end = view.offset.saturating_add(statuses.len());
        let omitted_before = view.offset.min(view.total_children);
        let omitted_after = view
            .total_children
            .saturating_sub(view.offset.saturating_add(statuses.len()));
        if view.requested_limit.is_some() || view.offset > 0 {
            out.push_str(&format!(
                "Page: children {page_start}–{page_end} of {} ({} before, {} after not shown)\n",
                view.total_children, omitted_before, omitted_after
            ));
        }
        if view.budget_exhausted {
            let checked = view.offset.saturating_add(statuses.len());
            let not_checked = view.total_children.saturating_sub(checked);
            out.push_str(&format!(
                "⚠️ Partial result: budget guard stopped after {} child task(s); {} child task(s) not checked.\n\
                 Proven verdicts are saved ({} reused this run); re-run to resume from the first unchecked child.\n",
                checked, not_checked, view.reused_verdicts
            ));
        }
    }
    if !stacked_on.is_empty() {
        let quoted: Vec<String> = stacked_on.iter().map(|b| format!("'{b}'")).collect();
        let mut order = quoted.clone();
        order.push(format!("'{parent_branch}'"));
        // Deliberately does NOT claim each entry contains the previous one:
        // when an epic branch merges two independent unlanded epics, both are
        // ancestors of it while neither contains the other. What is always
        // true — and what the supervisor needs — is that this epic contains
        // all of them, so none can be left behind.
        out.push_str(&format!(
            "Stacked on: {} unlanded epic branch(es) — {}\n\
             Landing order: {} (this epic contains all of them; merging it merges them)\n",
            stacked_on.len(),
            quoted.join(" → "),
            order.join(" → "),
        ));
    }
    out.push('\n');
    if statuses.is_empty() {
        if view.is_some_and(|v| v.total_children > 0) {
            out.push_str("No children checked on this page. Review the full epic before closing.\n");
        } else {
            out.push_str("(no child tasks)\n");
        }
        return out;
    }
    out.push_str(
        "| Task | Status | Assignee | Factory branch | Checked ref | Unmerged | Last commit |\n",
    );
    out.push_str(
        "|------|--------|----------|----------------|-------------|----------|-------------|\n",
    );
    for s in statuses {
        // Use Display (snake_case: in_progress, closed) rather than
        // Debug (PascalCase: InProgress, Closed) so the supervisor-
        // facing column matches the rest of the CLI's status rendering
        // (e.g., `task list`). Round-1 cas-code-review fix.
        let status_str = s.task_status.to_string();
        let assignee = match s.assignee.as_deref() {
            Some(name) if s.dead_or_stale_assignee => format!("{name} ⚠ dead/stale"),
            Some(name) => name.to_string(),
            None => "—".to_string(),
        };
        let branch = s.factory_branches_label();
        // cas-2a99 (GH #131): a row whose refs resolve nowhere has no
        // measurement to report. Saying so beats printing `0`, which reads as
        // "merged" and previously produced a false all-clear.
        let unmerged = if !s.dropped_paths.is_empty() || s.content_check_error.is_some() {
            let count = if s.refs_unresolved {
                "?".to_string()
            } else {
                s.unmerged_count.to_string()
            };
            let content = if s.dropped_paths.is_empty() {
                "unknown"
            } else {
                "dropped"
            };
            format!("{count} (content {content})")
        } else if s.content_evolution_note.is_some() {
            "merged (content evolved)".to_string()
        } else if s.merge_evidence_note.is_some() {
            "merged (squash, ancestry lost)".to_string()
        } else if retained_tasks.contains(&s.task_id) {
            // Historical delivery proof and later local work are independent.
            // Keep unproven retained work visible without hiding proven delivery.
            "retained local work".to_string()
        } else if s.refs_unresolved {
            "? (no ref)".to_string()
        } else if s.factory_branch.is_some() {
            s.unmerged_count.to_string()
        } else {
            "—".to_string()
        };
        let last_commit = match s.last_commit_unix {
            Some(ts) => format_unix_timestamp(ts),
            None => "—".to_string(),
        };
        out.push_str(&format!(
            "| {task} | {status} | {assignee} | {branch} | {checked} | {unmerged} | {last} |\n",
            task = s.task_id,
            status = status_str,
            assignee = assignee,
            branch = branch,
            checked = s.checked_refs_label(),
            unmerged = unmerged,
            last = last_commit,
        ));
    }
    let reconciled = statuses
        .iter()
        .filter_map(|s| s.merge_evidence_note.as_deref())
        .collect::<Vec<_>>();
    if !reconciled.is_empty() {
        out.push_str("\nℹ️  Recorded/live merge-evidence reconciliation:\n");
        for note in reconciled {
            out.push_str(&format!("- {note}\n"));
        }
    }
    let evolved = statuses
        .iter()
        .filter_map(|s| s.content_evolution_note.as_deref())
        .collect::<Vec<_>>();
    if !evolved.is_empty() {
        out.push_str("\nℹ️  Post-integration content evolution:\n");
        for note in evolved {
            out.push_str(&format!("- {note}\n"));
        }
    }
    let stranded = statuses.iter().filter(|s| s.unmerged_count > 0).count();
    let content_failures = statuses
        .iter()
        .filter(|status| !status.dropped_paths.is_empty() || status.content_check_error.is_some())
        .collect::<Vec<_>>();
    if !content_failures.is_empty() {
        out.push_str(&format!(
            "\n⚠️  Delivery content verification failures block epic close.\n\
             Unmerged: {stranded} | content issues: {}\n",
            content_failures.len(),
        ));
        for status in &content_failures {
            if !status.dropped_paths.is_empty() {
                out.push_str(&format!(
                    "- {}: reachable anchor content is absent from path(s): {} (anchor {})\n",
                    status.task_id,
                    status.dropped_paths.join(", "),
                    status.recorded_anchor.as_deref().unwrap_or("unknown"),
                ));
            } else if let Some(reason) = status.content_check_error.as_deref() {
                out.push_str(&format!(
                    "- {}: content proof failed: {reason}\n",
                    status.task_id
                ));
            }
        }
        if content_failures.iter().any(|s| !s.dropped_paths.is_empty()) {
            out.push_str(
                "Review each listed path against its delivery anchor and later target commits. \
                 Restore any lost changes.\n",
            );
        }
    }
    // cas-2a99 (GH #131): unresolved-ref rows are reported separately. They
    // are not stranded (no measurement says so) and they are not proven merged
    // either, so they must not be folded into the all-clear.
    let unresolved: Vec<&EpicChildBranchStatus> =
        statuses.iter().filter(|s| s.refs_unresolved).collect();
    if !unresolved.is_empty() {
        out.push_str(&format!(
            "\nℹ️  {} child task(s) have no readable branch ref (neither the local ref \
             nor `origin/<branch>` resolves), so their merge state is unknown rather \
             than zero:\n",
            unresolved.len(),
        ));
        for s in &unresolved {
            out.push_str(&format!(
                "- {task}: {refs}\n",
                task = s.task_id,
                refs = s.checked_refs_label(),
            ));
        }
    }
    if stranded > 0 {
        out.push_str(&format!(
            "\n⚠️  {stranded} child task(s) carry stranded factory commits. \
             Epic close will be hard-blocked until they are merged.\n",
        ));
    }
    // An epic override covers every child, including work outside the displayed page.
    // One readable lane can also mask a missing ref on a reassigned child.
    let incomplete_view = view.is_some_and(|v| {
        v.summary || v.budget_exhausted || v.offset != 0 || statuses.len() != v.total_children
    });
    let missing_ref = statuses
        .iter()
        .flat_map(|s| &s.checked_ref_reads)
        .any(|r| r.read_ref().is_none());
    if !retained_tasks.is_empty() {
        out.push_str("\n⚠️ Retained worker local work needs review; historical delivery proofs do not account for it.\n");
    }
    if incomplete_view || retained_inventory_partial || !unresolved.is_empty() || missing_ref {
        out.push_str(&format!(
            "\n⚠️ Review incomplete. Resolve any unreadable refs and check retained work. \
             Review all children with `factory action=epic_status id={epic_id} full=true` \
             without paging before closing.\n",
        ));
    } else if stranded == 0 && retained_tasks.is_empty() {
        if content_failures.is_empty() {
            out.push_str("\n✓ All child factory branches are merged into the parent epic branch.\n");
        } else if view.is_some()
            && content_failures.iter().all(|s| {
                s.task_status == TaskStatus::Closed && s.content_check_error.is_none()
            })
        {
            out.push_str(
                "For closed children, verify that every flagged change landed and was intentionally \
                 superseded. Only then may a live registered supervisor record the paths and \
                 superseding commits in `stranded_branch_override` on epic close.\n",
            );
        }
    }
    out
}

/// Format a Unix epoch second as ISO-8601 UTC. Pure helper used only
/// by [`render_epic_status_report`] in this module; tests in the
/// same file can call private helpers directly. (Round-1 cas-code-review
/// fix: was previously `pub(crate)` for no good reason.)
pub(super) fn format_unix_timestamp(ts: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| format!("ts={ts}"))
}

/// Last-commit timestamp on `branch` (Unix epoch seconds), or `None`
/// when the branch ref doesn't resolve or `git log` fails. Mirrors
/// the shell-out style of [`count_unmerged_factory_commits`].
pub(crate) fn last_commit_unix(repo_path: &std::path::Path, branch: &str) -> Option<i64> {
    use crate::bounded_process::Command;
    let out = Command::new("git")
        .args(["log", "-1", "--format=%ct", branch])
        .current_dir(repo_path)
        .measurement_output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<i64>()
        .ok()
}


/// Outcome of the cas-8f8f epic-close per-child merge-state gate.
///
/// Symmetric to [`MergeStateGateOutcome`] but at the epic scope.
/// Bypass-immune by construction (no bypass parameter on the gate).
#[derive(Debug)]
pub enum EpicCloseGateOutcome {
    Proceed,
    ProceedWithNote(String),
    Reject(String),
    /// cas-b412: the budget ran out before every child was proven. Nothing
    /// measured blocks the close, but unchecked children remain. Retrying
    /// resumes from saved verdicts; a live supervisor may instead waive the
    /// remainder once the task store shows every child terminal.
    Incomplete(String),
}

/// Validate the narrative supplied with a stranded-branch override (cas-b192).
///
/// The point of the override is the audit trail, so a contentless value is
/// rejected: the note must say what was inspected, not merely that someone
/// waved it through. Anything substantive is accepted verbatim — judging the
/// QUALITY of a supervisor's reasoning is not this function's job, recording it
/// faithfully is.
pub(crate) fn validate_stranded_branch_override_reason(reason: &str) -> Result<String, String> {
    const CONTENTLESS: &[&str] = &[
        "ok",
        "okay",
        "fine",
        "yes",
        "y",
        "done",
        "n/a",
        "na",
        "-",
        "override",
        "force",
        "looks fine",
        "lgtm",
        "trust me",
    ];
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return Err(
            "stranded_branch_override requires a non-empty narrative describing what you \
             inspected before waiving the gate."
                .to_string(),
        );
    }
    if CONTENTLESS.contains(&trimmed.to_ascii_lowercase().as_str()) {
        return Err(format!(
            "stranded_branch_override narrative `{trimmed}` records nothing that can be \
             audited later. State what you checked — for example which branches and paths \
             you diffed against the target, and what you found."
        ));
    }
    Ok(trimmed.to_string())
}
