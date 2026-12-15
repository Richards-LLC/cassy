//! Search-manifest gate and reviewable-change detection.
use super::*;

// ---------------------------------------------------------------------------
// cas-49f1: zero-hit search-manifest guardrail for investigation (Spike)
// task closes
// ---------------------------------------------------------------------------

/// Outcome of the investigation-task (`Spike`) search-manifest gate
/// (cas-49f1). This gate never rejects a close — it is a guardrail, not a
/// framework: the loudest it gets is a
/// warning note appended to the task's audit trail.
#[derive(Debug)]
pub(crate) enum SearchManifestGateOutcome {
    /// Close may proceed. No note to write.
    Proceed,
    /// Close may proceed, but the caller should append this warning note
    /// to the task first — either a malformed manifest, or one or more
    /// search steps that returned zero hits across all inputs.
    AppendWarningNote(String),
}

/// Run the cas-49f1 zero-hit search-manifest guardrail.
///
/// Only fires for `TaskType::Spike` (investigation/research) tasks that
/// supply a non-empty `search_manifest`. Ordinary code tasks, and Spike
/// tasks that omit the field entirely, are untouched — this is
/// deliberately opt-in, not a close-time requirement, per the cas-49f1
/// scope discipline ("do not build a general 'prove your investigation'
/// framework").
///
/// When a manifest is present: any entry reporting `hits == 0` is surfaced
/// as a loud warning note rather than allowed to blend into a "nothing
/// found" close narrative silently. A manifest that fails to parse is
/// itself treated as warning-worthy (the worker claimed to report
/// coverage and the claim is unreadable).
pub(crate) fn run_search_manifest_gate(
    task: &Task,
    req: &TaskCloseRequest,
) -> SearchManifestGateOutcome {
    if task.task_type != TaskType::Spike {
        return SearchManifestGateOutcome::Proceed;
    }
    let raw = match req
        .search_manifest
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(r) => r,
        None => return SearchManifestGateOutcome::Proceed,
    };
    let manifest = match cas_types::parse_search_manifest(raw) {
        Ok(m) => m,
        Err(e) => {
            let note = format!(
                "[{}] WARNING: search_manifest could not be parsed and was \
                 skipped for zero-hit checking: {e}",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
            );
            return SearchManifestGateOutcome::AppendWarningNote(note);
        }
    };
    let zero_hits = cas_types::zero_hit_entries(&manifest);
    if zero_hits.is_empty() {
        return SearchManifestGateOutcome::Proceed;
    }
    let commands = zero_hits
        .iter()
        .map(|e| format!("  - `{}` -> 0 hits", e.command))
        .collect::<Vec<_>>()
        .join("\n");
    let note = format!(
        "[{}] ⚠️ ZERO_HIT_SEARCH_WARNING: {} of {} search step(s) in this \
         investigation's search_manifest returned 0 hits across all inputs:\n\
         {commands}\n\n\
         A search that matches nothing anywhere is far more often a broken \
         pattern than a clean corpus (cas-49f1). Verify these patterns \
         against a known-positive input before trusting this close's \
         conclusion.",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        zero_hits.len(),
        manifest.len(),
    );
    SearchManifestGateOutcome::AppendWarningNote(note)
}

/// Return `true` if `project_root` has any staged, unstaged, or
/// committed-since-base changes in files that are worth asking the
/// multi-persona reviewer about. Returns `false` for docs-only
/// (`*.md`, anything under `docs/`) and test-only diffs, and for
/// non-git directories where we cannot reason about the diff.
///
/// The classification is deliberately *loose*: when we cannot tell
/// whether a change is reviewable, we assume it is, and the worker
/// runs the review. False positives waste latency; false negatives
/// silently skip the gate.
pub(crate) fn has_reviewable_changes(project_root: &std::path::Path) -> bool {
    use crate::bounded_process::Command;

    // Collect changed paths from both the index/working-tree diff and
    // the HEAD diff. Union handles in-flight edits on top of the
    // already-committed task work.
    let mut changed: Vec<String> = Vec::new();

    for args in [
        &["diff", "--name-only", "HEAD"][..],
        &["diff", "--name-only", "--cached"][..],
    ] {
        if let Ok(output) = Command::new("git")
            .args(args)
            .current_dir(project_root)
            .output()
        {
            if !output.status.success() {
                // Not a git repo, or HEAD doesn't exist — we cannot
                // reason about the diff, so the gate should not block.
                // Per the "not a SPOF" rule, treat as no-reviewable.
                return false;
            }
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    changed.push(trimmed.to_string());
                }
            }
        } else {
            return false;
        }
    }

    changed.sort();
    changed.dedup();

    changed.iter().any(|path| is_reviewable_path(path))
}

/// Classify a single path as "worth running the multi-persona
/// reviewer on". Docs (`*.md`, anything under `docs/`) and tests
/// (anything under `tests/`, `test/`, or a file ending in
/// `_test.rs` / `.test.ts`) are excluded.
pub(crate) fn is_reviewable_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();

    // Docs
    if lower.ends_with(".md") {
        return false;
    }
    if lower.starts_with("docs/") || lower.contains("/docs/") {
        return false;
    }

    // Tests
    if lower.starts_with("tests/") || lower.contains("/tests/") {
        return false;
    }
    if lower.starts_with("test/") || lower.contains("/test/") {
        return false;
    }
    if lower.ends_with("_test.rs")
        || lower.ends_with(".test.ts")
        || lower.ends_with(".test.tsx")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".spec.tsx")
        || lower.ends_with("_test.py")
        || lower.ends_with("_test.go")
    {
        return false;
    }

    true
}

/// cas-ee2b: return `true` if the worker's committed history
/// (`merge-base..HEAD` inside `worker_worktree_path`) contains any files
/// that qualify as reviewable by [`is_reviewable_path`].
///
/// This is the isolated-worker-aware replacement for the
/// `has_reviewable_changes(close_project_root)` call that was checking
/// the **main repo's working tree** state. For a worker with an isolated
/// worktree, the main repo's dirty files are irrelevant — what matters is
/// what the worker actually committed on their branch.
///
/// Examples of cases where the old check gave a wrong answer:
/// - Researcher closes a spike task (zero code commits). Main repo has
///   a dirty `Cargo.lock` or in-flight edit. Old: true (wrong) → CODE_REVIEW_REQUIRED.
///   New: false (correct) → gate skipped.
/// - Worker committed only `*.md` docs. Old: depends on main repo state.
///   New: false (correct) → gate skipped.
///
/// Returns `false` on any git failure (graceful degradation — avoids
/// false-requiring review when history is unknowable, consistent with
/// `has_reviewable_changes` returning false for non-git dirs).
pub(crate) fn has_worker_committed_reviewable_changes(
    worker_worktree_path: &std::path::Path,
    parent_branch: &str,
) -> bool {
    use crate::bounded_process::Command;

    let merge_base_out = Command::new("git")
        .args(["merge-base", "HEAD", parent_branch])
        .current_dir(worker_worktree_path)
        .output();
    let merge_base = match merge_base_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return false,
    };
    if merge_base.is_empty() {
        return false;
    }

    let diff_out = Command::new("git")
        .args(["diff", "--name-only", &format!("{merge_base}..HEAD")])
        .current_dir(worker_worktree_path)
        .output();
    match diff_out {
        Ok(o) if o.status.success() => {
            let output = String::from_utf8_lossy(&o.stdout);
            output.lines().any(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty() && is_reviewable_path(trimmed)
            })
        }
        _ => false,
    }
}

/// cas-1932 (GH #62 symptom 2): do the commits this task made during its own
/// work cycle touch reviewable code?
///
/// Scoped exactly like the cas-e74c merge guard: commits reachable from HEAD
/// but not from `parent_branch`, whose committer date falls at or after the
/// work-cycle start (same clock-skew allowance). Uncommitted working-tree
/// state is deliberately ignored — in a shared checkout it belongs to whoever
/// left it there, not to the closing task.
///
/// `None` means git could not answer (no repo, no merge-base, failed log);
/// callers fall back to the unscoped checkout signal rather than treating an
/// unknown as "nothing to review".
pub(crate) fn has_task_attributable_reviewable_changes(
    repo_path: &std::path::Path,
    parent_branch: &str,
    window: &TaskCommitReceiptWindow,
) -> Option<bool> {
    task_attribution::reviewable(repo_path, parent_branch, window)
}

/// Parse name-status rows and retain exactly the statuses a constrained
/// execution-note gate rejects.
pub(super) fn parse_name_status_filtered(
    output: &str,
    is_violation: &impl Fn(char) -> bool,
) -> Vec<AdditiveOnlyViolation> {
    let mut violations = Vec::new();
    for line in output.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        // Format: "<STATUS>\t<PATH>" or for renames "R100\t<OLD>\t<NEW>"
        let mut parts = line.splitn(3, '\t');
        let Some(status) = parts.next() else {
            continue;
        };
        let Some(first_path) = parts.next() else {
            continue;
        };
        let second_path = parts.next();
        let first_char = status.chars().next().unwrap_or(' ');
        if is_violation(first_char) {
            let path = if matches!(first_char, 'R' | 'C') {
                second_path.unwrap_or(first_path).to_string()
            } else {
                first_path.to_string()
            };
            violations.push(AdditiveOnlyViolation {
                status: status.to_string(),
                path,
            });
        }
    }
    violations
}
