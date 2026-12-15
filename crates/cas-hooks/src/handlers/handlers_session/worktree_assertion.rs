// ── Worker worktree assertion (cas-bea2, LAYER 3) ─────────────────────────

/// Prepend a critical warning to `context` if the session cwd of an isolated
/// factory worker is:
/// - outside the assigned worktree (`CAS_CLONE_PATH`), OR
/// - NOT on a `factory/<name>` branch (allowlist semantics: main, master,
///   staging, epic/*, arbitrary branches, and detached HEAD are all denied —
///   fail-closed).
///
/// Only fires when `CAS_AGENT_ROLE=worker` AND `CAS_CLONE_PATH` is set.
/// Non-factory sessions and non-isolated workers are silent pass-through.
/// Best-effort: git failures and absent env vars are treated as "no mismatch".
pub(crate) fn build_worker_worktree_assertion(cwd: &str, context: String) -> String {
    let role = std::env::var("CAS_AGENT_ROLE").unwrap_or_default();
    if !role.eq_ignore_ascii_case("worker") {
        return context;
    }
    let clone_path = match std::env::var("CAS_CLONE_PATH") {
        Ok(p) if !p.is_empty() => p,
        _ => return context,
    };

    let mut warnings: Vec<String> = Vec::new();

    // Check 1: session cwd is inside the assigned worktree
    let cwd_path = std::path::Path::new(cwd);
    let worktree_path = std::path::Path::new(&clone_path);
    if !cwd_path.starts_with(worktree_path) {
        let change_dir =
            crate::worktree::GitOperations::shell_remedies([("cd", &[clone_path.as_str()][..])])
                .map(|[command]| command)
                .unwrap_or_else(|refusal| refusal);
        let cwd = crate::worktree::GitOperations::visible_git_label(cwd);
        let clone_path = crate::worktree::GitOperations::visible_git_label(&clone_path);
        warnings.push(format!(
            "⚠️  CWD MISMATCH: Session cwd ({cwd}) is outside your assigned worktree \
            ({clone_path}).\n   Run: {change_dir}"
        ));
    }

    // Check 2: HEAD must be on a factory/<name> branch (allowlist).
    // Detached HEAD is also warned — fail-closed.
    let worker_name =
        std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "<worker-name>".to_string());
    let branch_result = crate::bounded_process::Command::new("git")
        .args(["-C", cwd, "symbolic-ref", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
    let lane = format!("factory/{worker_name}");
    let switch =
        crate::worktree::GitOperations::git_remedies([&["switch", &lane]]).map(|[switch]| switch);
    match branch_result {
        None => {
            let switch = switch.clone().unwrap_or_else(|refusal| refusal);
            warnings.push(format!(
                "⚠️  DETACHED HEAD: Cannot determine current branch.\n   \
                Switch first: {switch}"
            ));
        }
        Some(ref branch) if !branch.starts_with("factory/") => {
            let switch = switch.unwrap_or_else(|refusal| refusal);
            let branch = crate::worktree::GitOperations::visible_git_label(branch);
            warnings.push(format!(
                "⚠️  WRONG BRANCH: HEAD is on '{branch}', not your factory branch. \
                Switch first:\n   {switch}"
            ));
        }
        // cas-dc08: a factory branch is allowed only when the one ownership
        // resolver calls it this worker's own; a sibling's or an unrecognized
        // suffix warns like any other wrong branch.
        Some(ref branch) => {
            let registered = crate::store::find_cas_root_ignoring_env(cwd_path)
                .map(|root| crate::factory_isolation::registered_factory_names(&root))
                .unwrap_or_default();
            use crate::factory_isolation::BranchOwnership;
            let owner = match crate::factory_isolation::branch_ownership(
                &worker_name,
                Some(branch),
                &registered,
            ) {
                ownership if ownership.is_own() => None,
                BranchOwnership::Sibling { owner } => Some(format!("worker {owner}'s branch")),
                _ => Some("not one of your factory branches".to_string()),
            };
            if let Some(owner) = owner {
                let switch = switch.unwrap_or_else(|refusal| refusal);
                let branch = crate::worktree::GitOperations::visible_git_label(branch);
                warnings.push(format!(
                    "⚠️  WRONG BRANCH: HEAD is on '{branch}' ({owner}).\n   \
                    Workers may only commit on factory/{worker_name} or \
                    factory/{worker_name}-<task-id>. Switch first:\n   {switch}"
                ));
            }
        }
    }

    if warnings.is_empty() {
        return context;
    }

    let banner = format!(
        "<worker-worktree-alert severity=\"critical\">\n{}\n</worker-worktree-alert>",
        warnings.join("\n\n")
    );

    // Prepend: critical alerts must appear before other context
    if context.is_empty() {
        banner
    } else {
        format!("{banner}\n{context}")
    }
}
