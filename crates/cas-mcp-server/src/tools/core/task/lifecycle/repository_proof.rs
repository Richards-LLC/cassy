use cas_types::RepositoryProofBoundary;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use super::TaskLifecycleGateError;

fn git_output(worktree: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(args)
        .output()
        .map_err(|error| format!("repository proof could not run git: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "repository proof git command failed: {}",
            stderr.trim()
        ));
    }
    Ok(output.stdout)
}

fn canonical(path: &Path, label: &str) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|error| format!("repository proof cannot resolve {label}: {error}"))
}

/// Authoritative check for whether `path` is a live git worktree root (B8).
///
/// Requires both a `.git` entry at `path` (fast-fail and rejects arbitrary
/// subdirectories inside a parent repo) and a live `git rev-parse
/// --is-inside-work-tree` check (rejects pruned linked worktrees whose `.git`
/// file points at a deleted admin dir and empty decoy `.git` directories).
pub(crate) fn is_git_worktree(path: &Path) -> bool {
    path.join(".git").exists()
        && Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--is-inside-work-tree"])
            .output()
            .is_ok_and(|output| output.status.success() && output.stdout.starts_with(b"true"))
}

/// Capture the exact Git/worktree state a legacy task verifier is asked to inspect.
///
/// Cassy metadata is excluded because verifier lifecycle writes update `.cas/cas.db`
/// themselves. Tracked changes (staged and unstaged) and untracked file contents
/// are all included, so any operator-authored repository mutation changes the proof.
/// `anchor_commits` binds the delivered commit identity this cycle is about.
/// cas-5c33: without anchors the proof is pinned to the branch tip, so a
/// worker that fast-forwards to the epic tip for its next task invalidates the
/// verdict on work that is already merged and unchanged. Pass an empty list to
/// keep the strict whole-boundary contract.
pub fn capture_repository_proof_with_anchors(
    repository_root: &Path,
    worktree_root: &Path,
    anchor_commits: Vec<String>,
) -> Result<RepositoryProofBoundary, String> {
    let repository_root = canonical(repository_root, "repository root")?;
    let worktree_root = canonical(worktree_root, "worktree root")?;
    let actual_worktree = git_output(&worktree_root, &["rev-parse", "--show-toplevel"])?;
    let actual_worktree = PathBuf::from(
        String::from_utf8(actual_worktree)
            .map_err(|_| "repository proof worktree path is not UTF-8".to_string())?
            .trim(),
    );
    if canonical(&actual_worktree, "Git worktree")? != worktree_root {
        return Err("repository proof path is not the Git worktree root".to_string());
    }

    let head = git_output(&worktree_root, &["rev-parse", "--verify", "HEAD"])?;
    let head_commit = String::from_utf8(head)
        .map_err(|_| "repository proof HEAD is not UTF-8".to_string())?
        .trim()
        .to_string();
    let tracked = git_output(
        &worktree_root,
        &[
            "diff",
            "--no-ext-diff",
            "--binary",
            "--full-index",
            "HEAD",
            "--",
            ".",
            ":(exclude).cas",
            ":(exclude).cas/**",
        ],
    )?;
    let untracked = git_output(
        &worktree_root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
            ":(exclude).cas",
            ":(exclude).cas/**",
        ],
    )?;

    let mut hasher = Sha256::new();
    hasher.update(b"cas-verification-repository-proof-v1\0");
    hasher.update(head_commit.as_bytes());
    hasher.update(b"\0tracked\0");
    hasher.update(&tracked);
    hasher.update(b"\0untracked\0");
    for raw_path in untracked
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let relative = std::str::from_utf8(raw_path)
            .map_err(|_| "repository proof cannot bind a non-UTF-8 untracked path".to_string())?;
        let path = worktree_root.join(relative);
        hasher.update((raw_path.len() as u64).to_le_bytes());
        hasher.update(raw_path);
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            format!("repository proof cannot inspect untracked file {relative}: {error}")
        })?;
        if metadata.file_type().is_symlink() {
            hasher.update(b"symlink\0");
            let target = std::fs::read_link(&path).map_err(|error| {
                format!("repository proof cannot read symlink {relative}: {error}")
            })?;
            hasher.update(target.to_string_lossy().as_bytes());
        } else if metadata.is_file() {
            hasher.update(b"file\0");
            let contents = std::fs::read(&path).map_err(|error| {
                format!("repository proof cannot read untracked file {relative}: {error}")
            })?;
            hasher.update((contents.len() as u64).to_le_bytes());
            hasher.update(contents);
        } else if metadata.is_dir() {
            return Err(format!(
                "repository proof refuses untracked directory {relative}: it is an untracked nested Git checkout; move it outside this worktree, or add it as a submodule"
            ));
        } else {
            return Err(format!(
                "repository proof does not support untracked special file {relative}"
            ));
        }
    }

    Ok(RepositoryProofBoundary {
        peer_premerge: None,
        repository_root: repository_root.to_string_lossy().into_owned(),
        worktree_root: worktree_root.to_string_lossy().into_owned(),
        head_commit,
        state_digest: format!("{:x}", hasher.finalize()),
        target_branch: None,
        anchor_commits,
    })
}

/// Resolve a declared integration branch to the live ref that currently
/// exists in the target repository.
///
/// The primary checkout can be parked on an unrelated branch while a target
/// branch is checked out in a linked worktree. Resolve the named branch from
/// the repository object database, then fall back to its remote-tracking ref;
/// never use that checkout's incidental `HEAD` for a declared WorkTarget.
fn resolve_target_branch_ref(
    repository_root: &Path,
    target_branch: &str,
) -> Result<(String, String), String> {
    let target_branch = target_branch.trim();
    if target_branch.is_empty() || target_branch.starts_with('-') {
        return Err(format!(
            "repository proof target branch `{target_branch}` is not a safe Git ref"
        ));
    }
    let resolve = |target_ref: String| {
        let revision = format!("{target_ref}^{{commit}}");
        git_output(
            repository_root,
            &["rev-parse", "--verify", revision.as_str()],
        )
        .ok()
        .map(|output| String::from_utf8_lossy(&output).trim().to_string())
        .filter(|head| !head.is_empty())
        .map(|head| (target_ref, head))
    };
    // Released epic close binds to a full commit ID so subsequent pushes do
    // not widen the reviewed tree. Resolve the same immutable ID at capture
    // and evaluation; arbitrary revision expressions remain unsupported.
    let immutable_commit = matches!(target_branch.len(), 40 | 64)
        && target_branch.bytes().all(|byte| byte.is_ascii_hexdigit());
    // Epic close selects a qualified remote ref explicitly so an unrelated
    // or divergent local branch cannot replace the published epic boundary.
    if immutable_commit
        || target_branch.starts_with("refs/heads/")
        || target_branch.starts_with("refs/remotes/origin/")
    {
        return resolve(target_branch.to_string()).ok_or_else(|| {
            format!("repository proof target ref `{target_branch}` does not resolve")
        });
    }
    let local = resolve(format!("refs/heads/{target_branch}"));
    let origin = resolve(format!("refs/remotes/origin/{target_branch}"));
    match (local, origin) {
        // cas-a06c (GH #1137): a local target strictly behind origin is a
        // stale view (a primary checkout that cannot fast-forward). Binding it
        // pointed the verifier at a tree without the delivery already on
        // origin. A local target equal to, ahead of, or diverged from origin
        // (a local merge not yet pushed) stays authoritative.
        (Some(local), Some(origin))
            if local.1 != origin.1
                && git_output(
                    repository_root,
                    &["merge-base", "--is-ancestor", &local.1, &origin.1],
                )
                .is_ok() =>
        {
            Ok(origin)
        }
        (Some(local), _) => Ok(local),
        (None, Some(origin)) => Ok(origin),
        (None, None) => Err(format!(
            "repository proof target branch `{target_branch}` does not resolve locally or as `origin/{target_branch}`"
        )),
    }
}

/// Capture the committed tree at a task's declared integration branch.
///
/// Unlike [`capture_repository_proof_with_anchors`], this intentionally does
/// not inspect the current checkout's files: the target branch may be checked
/// out in a different linked worktree while the primary checkout remains on a
/// supervisor or staging branch. The tree listing is content-addressed and
/// excludes Cassy's mutable `.cas` metadata just like the worktree proof.
pub fn capture_repository_proof_at_target(
    repository_root: &Path,
    target_branch: &str,
    anchor_commits: Vec<String>,
) -> Result<RepositoryProofBoundary, String> {
    let repository_root = canonical(repository_root, "repository root")?;
    let (target_ref, head_commit) = resolve_target_branch_ref(&repository_root, target_branch)?;
    let tree = git_output(
        &repository_root,
        &[
            "ls-tree",
            "-r",
            "-z",
            target_ref.as_str(),
            "--",
            ".",
        ],
    )?;
    // `ls-tree` does not support the `:(exclude)` pathspec magic on all Git
    // versions Cassy supports. Filter its NUL-delimited records instead; the
    // path begins after the mode/type/object prefix's tab separator.
    let tree = tree
        .split(|byte| *byte == 0)
        .filter(|entry| {
            let Some(separator) = entry.iter().position(|byte| *byte == b'\t') else {
                return true;
            };
            let path = &entry[separator + 1..];
            path != b".cas" && !path.starts_with(b".cas/")
        })
        .flat_map(|entry| entry.iter().copied().chain(std::iter::once(0)))
        .collect::<Vec<_>>();

    let mut hasher = Sha256::new();
    hasher.update(b"cas-verification-repository-proof-v1\0");
    hasher.update(head_commit.as_bytes());
    hasher.update(b"\0target-tree\0");
    hasher.update(tree);

    Ok(RepositoryProofBoundary {
        peer_premerge: None,
        repository_root: repository_root.to_string_lossy().into_owned(),
        // Keep the owning repository root here. Evaluation resolves
        // `target_branch` again, so a later primary-checkout move or linked
        // worktree removal cannot make it silently fall back to HEAD.
        worktree_root: repository_root.to_string_lossy().into_owned(),
        head_commit,
        state_digest: format!("{:x}", hasher.finalize()),
        target_branch: Some(target_branch.trim().to_string()),
        anchor_commits,
    })
}

/// Pin a captured proof to the exact commit it observed (cas-defb).
///
/// A no-code delivery is its validated external proof, so no later commit on
/// the epic or the worker's lane can change what was reviewed. Re-binding at
/// the immutable head keeps the record of that tree without letting a sibling
/// merge or the worker's next task end the verification cycle.
pub fn pin_repository_proof_to_head(
    proof: &RepositoryProofBoundary,
) -> Result<RepositoryProofBoundary, String> {
    // Prefer the durable repository root; a checkout that does not share its
    // object store is the only place that commit is known.
    capture_repository_proof_at_target(
        Path::new(&proof.repository_root),
        &proof.head_commit,
        Vec::new(),
    )
    .or_else(|_| {
        capture_repository_proof_at_target(
            Path::new(&proof.worktree_root),
            &proof.head_commit,
            Vec::new(),
        )
    })
}

/// Commits whose content this close is really delivering.
///
/// The resolved commit receipt always counts, and so does the task's parked
/// delivery anchor (the factory-branch tip recorded when an earlier close was
/// parked for merge). The worktree tip counts only when it carries work beyond
/// the integration base — a close with nothing delivered returns an empty list
/// and keeps the strict whole-boundary contract, which is what pins "the
/// verifier looked at exactly this tree".
///
/// GH #1022: the normal factory flow merges the lane *before* the close that
/// mints the dispatch, so HEAD is no longer ahead of the base. Without the
/// parked anchor the list was empty and any sibling merge moving the epic head
/// invalidated the dispatch (three times in one epic on 2026-09-25).
pub(crate) fn delivered_anchor_commits(
    worktree_root: &Path,
    parent_branch: Option<&str>,
    commit_receipt: Option<&str>,
    parked_anchor: Option<&str>,
) -> Vec<String> {
    let mut anchors: Vec<String> = Vec::new();
    for revision in [commit_receipt, parked_anchor]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|revision| !revision.is_empty() && !revision.starts_with('-'))
    {
        if let Ok(sha) = rev_parse(worktree_root, revision)
            && !anchors.iter().any(|anchor| anchor == &sha)
        {
            anchors.push(sha);
        }
    }
    if let Ok(head) = rev_parse(worktree_root, "HEAD")
        && head_is_ahead_of_integration_base(worktree_root, parent_branch, &head)
        && !anchors.iter().any(|anchor| anchor == &head)
    {
        anchors.push(head);
    }
    anchors
}

fn rev_parse(worktree_root: &Path, revision: &str) -> Result<String, String> {
    let output = git_output(worktree_root, &["rev-parse", "--verify", revision])?;
    Ok(String::from_utf8_lossy(&output).trim().to_string())
}

/// True when HEAD carries commits the integration branch does not already
/// have. Without a resolvable parent branch we answer false: an unknown
/// integration point must not silently widen the proof's tolerance.
fn head_is_ahead_of_integration_base(
    worktree_root: &Path,
    parent_branch: Option<&str>,
    head: &str,
) -> bool {
    let Some(parent_branch) = parent_branch.map(str::trim).filter(|name| !name.is_empty()) else {
        return false;
    };
    // Mirror close_ops' refname guard: a leading dash would be parsed as a
    // git option, so an unsafe name fails closed (no anchor, strict proof).
    if parent_branch.starts_with('-') {
        return false;
    }
    // Use the same target selection as repository proofs: start may have
    // reset HEAD to origin while the local target remains behind. Preserve
    // directly resolvable revision inputs when no named target is found.
    let target = resolve_target_branch_ref(worktree_root, parent_branch)
        .map(|(_, target_head)| target_head)
        .unwrap_or_else(|_| parent_branch.to_string());
    let Ok(base) = git_output(worktree_root, &["merge-base", &target, head]) else {
        return false;
    };
    let base = String::from_utf8_lossy(&base).trim().to_string();
    !base.is_empty() && base != head
}

/// Bound on the first-parent walk that finds where a delivery joined the target.
const DELIVERY_BASE_WALK_LIMIT: &str = "500";

fn changed_paths(root: &Path, from: &str, to: &str) -> Result<std::collections::BTreeSet<String>, String> {
    // Rename detection would report only the new path of a renamed delivered
    // file, letting a sibling that moves and edits it pass unnoticed.
    let output = git_output(
        root,
        &["diff", "--name-only", "--no-renames", "-z", from, to, "--"],
    )?;
    Ok(output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

/// Share cas-a32c's overlap rule between landed and pre-merge proofs.
pub(crate) fn delivery_paths_changed(root: &Path, base: &str, head: &str, from: &str, to: &str) -> Result<Vec<String>, String> {
    Ok(reviewed_overlap(&changed_paths(root, base, head)?, &changed_paths(root, from, to)?))
}

fn reviewed_overlap(delivered: &std::collections::BTreeSet<String>, moved: &std::collections::BTreeSet<String>) -> Vec<String> {
    delivered.intersection(moved)
        .filter(|path| !crate::factory_worker_check::append_only_or_generated(path))
        .cloned().collect()
}

/// cas-a32c: the delivered files that changed between the bound and current
/// target heads. Each delivery's files are what it changed relative to the
/// target as it stood just before the delivery joined it: the first commit on
/// the bound head's first-parent line that does not contain the anchor.
/// Known limit: when the bound head is the anchor itself (a parked-branch
/// proof), that commit is the anchor's parent, so only the tip commit's files
/// count.
fn delivered_files_changed_since(
    root: &Path,
    bound_head: &str,
    current_head: &str,
    anchors: &[&String],
) -> Result<Vec<String>, String> {
    let moved = changed_paths(root, bound_head, current_head)
        .map_err(|error| format!("cannot compare the bound and current heads: {error}"))?;
    if moved.is_empty() {
        return Ok(Vec::new());
    }
    let line = git_output(
        root,
        &["rev-list", "--first-parent", "--max-count", DELIVERY_BASE_WALK_LIMIT, bound_head],
    )
    .map_err(|error| format!("cannot walk the bound head: {error}"))?;
    let line = String::from_utf8_lossy(&line).into_owned();
    let mut touched = std::collections::BTreeSet::new();
    for anchor in anchors {
        let before = line
            .lines()
            .map(str::trim)
            .find(|commit| !commit.is_empty() && !commit_is_reachable_from(root, anchor, commit))
            .ok_or_else(|| {
                format!(
                    "cannot find where delivered commit {anchor} joined the target within \
                     {DELIVERY_BASE_WALK_LIMIT} first-parent commits"
                )
            })?;
        let base = git_output(root, &["merge-base", before, anchor])
            .map(|base| String::from_utf8_lossy(&base).trim().to_string())
            .map_err(|error| format!("cannot find delivered commit {anchor}'s base: {error}"))?;
        let delivered = changed_paths(root, &base, anchor)
            .map_err(|error| format!("cannot list delivered commit {anchor}'s files: {error}"))?;
        // Supervisor decision (cas-a32c): concurrent deliveries all append to
        // the changelog and regenerate bundles; only reviewed code counts.
        touched.extend(reviewed_overlap(&delivered, &moved));
    }
    Ok(touched.into_iter().collect())
}

fn commit_exists(worktree_root: &Path, commit: &str) -> bool {
    git_output(worktree_root, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_ok()
}

fn commit_is_reachable_from(worktree_root: &Path, commit: &str, head: &str) -> bool {
    commit == head
        || git_output(
            worktree_root,
            &["merge-base", "--is-ancestor", commit, head],
        )
        .is_ok()
}

/// Recover a parked review only from its immutable delivery, never incidental
/// supervisor HEAD. A moved worker branch is usable only through the declared
/// integration branch once that branch actually contains the delivery.
pub(crate) fn capture_parked_delivery_proof(
    repository_root: &Path,
    task: &cas_types::Task,
    target_branch: Option<&str>,
) -> Result<RepositoryProofBoundary, String> {
    let anchor = task
        .deliverables
        .factory_branch_anchor
        .as_deref()
        .filter(|anchor| !anchor.is_empty() && !anchor.starts_with('-'))
        .ok_or("parked verification requires an immutable delivery anchor")?;
    let anchor = rev_parse(repository_root, anchor)?;
    if let Some(branch) = task.deliverables.parked_branch.as_deref()
        && let Ok(proof) =
            capture_repository_proof_at_target(repository_root, branch, vec![anchor.clone()])
        && proof.head_commit == anchor
    {
        return Ok(proof);
    }
    if let Some(branch) = target_branch {
        let proof =
            capture_repository_proof_at_target(repository_root, branch, vec![anchor.clone()])?;
        if commit_is_reachable_from(repository_root, &anchor, &proof.head_commit) {
            return Ok(proof);
        }
    }
    Err("parked delivery tip no longer matches its recorded anchor or declared target; name a fresh dispatch after reviewing the current delivery".into())
}

/// Ref namespaces that hold a parked delivery after its implementer moves on:
/// the worker's published factory branch, and the local `parked/<task>` branch
/// a reused lane keeps when it starts the next task (see `lifecycle.rs`).
const PARKED_ANCHOR_REF_PREFIXES: [&str; 2] = ["refs/remotes/origin/factory", "refs/heads/parked"];

/// The parked-anchor refs that still contain `commit`, if any.
///
/// cas-94e0: a worker that parks a delivery and then moves its worktree to QA
/// another delivery or start its next lane leaves the delivered commit out of
/// the live HEAD's history, yet the delivery is unchanged on its origin factory
/// branch or `parked/<task>`. Those refs answer for the parked delivery, as
/// they do at close (cas-ba4a) and for a merged receipt (cas-5200).
fn parked_refs_containing(root: &Path, commit: &str) -> Vec<String> {
    let mut args = vec!["for-each-ref", "--format=%(refname)", "--contains", commit];
    args.extend(PARKED_ANCHOR_REF_PREFIXES);
    git_output(root, &args)
        .map(|output| {
            String::from_utf8_lossy(&output)
                .lines()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// What a bound proof looks like against the repository right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RepositoryProofStatus {
    /// The boundary is byte-for-byte what the verifier was handed.
    Unchanged,
    /// Every delivered anchor is still reachable, but the working tree moved
    /// (new commits for the next task, a merge, a fast-forward, or local WIP).
    /// Reported, not fatal — the delivered content is pinned by commit id.
    DeliveredContentIntact {
        bound_head: String,
        current_head: String,
        bound_digest: String,
        current_digest: String,
        /// Parked-anchor refs that answer for delivered commits the live HEAD
        /// no longer reaches (cas-94e0). Empty when HEAD reaches them all.
        parked_refs: Vec<String>,
    },
}

impl RepositoryProofStatus {
    /// One line naming both digests, for the verdict record (cas-5c33).
    pub(crate) fn drift_note(&self) -> Option<String> {
        match self {
            Self::Unchanged => None,
            Self::DeliveredContentIntact {
                bound_head,
                current_head,
                bound_digest,
                current_digest,
                parked_refs,
            } => {
                let mut note = format!(
                    "Repository moved after dispatch but every delivered commit is still reachable: \
                     bound head {bound_head} digest {bound_digest}; current head {current_head} \
                     digest {current_digest}."
                );
                if !parked_refs.is_empty() {
                    note.push_str(&format!(
                        " The current head no longer reaches the delivery; it is held by the \
                         parked anchor {}.",
                        parked_refs.join(", ")
                    ));
                }
                Some(note)
            }
        }
    }
}

/// Evaluate a bound proof against the repository as it stands now.
pub(crate) fn evaluate_repository_proof(
    proof: &RepositoryProofBoundary,
) -> Result<RepositoryProofStatus, TaskLifecycleGateError> {
    let worktree_root = PathBuf::from(&proof.worktree_root);
    let repository_root = Path::new(&proof.repository_root);
    let (current, validation_root) = if let Some(target_branch) = proof.target_branch.as_deref() {
        // A declared WorkTarget is authoritative at every proof check. In
        // particular, never recover by reading the primary checkout's HEAD
        // when the target branch is missing or moved.
        let current = capture_repository_proof_at_target(
            repository_root,
            target_branch,
            proof.anchor_commits.clone(),
        )
        .map_err(|message| TaskLifecycleGateError::RepositoryProof { message })?;
        (current, repository_root.to_path_buf())
    } else {
        match capture_repository_proof_with_anchors(
            repository_root,
            &worktree_root,
            proof.anchor_commits.clone(),
        ) {
            Ok(current) => (current, worktree_root),
            Err(original) => {
                // A successful post-merge cleanup removes the worker checkout
                // that supplied this proof. The declared repository root is
                // the durable target checkout, so it is the only safe fallback
                // for a delivered task proof; keep all other missing-worktree
                // errors strict.
                if repository_root != worktree_root.as_path() && is_git_worktree(repository_root) {
                    let current = capture_repository_proof_with_anchors(
                        repository_root,
                        repository_root,
                        proof.anchor_commits.clone(),
                    )
                    .map_err(|fallback| TaskLifecycleGateError::RepositoryProof {
                        message: format!(
                            "{original}; target checkout fallback also failed: {fallback}"
                        ),
                    })?;
                    (current, repository_root.to_path_buf())
                } else {
                    return Err(TaskLifecycleGateError::RepositoryProof { message: original });
                }
            }
        }
    };
    // cas-defb: the same commit and content digest is the same reviewed
    // tree, even when a post-merge cleanup made the repository root supply it.
    if &current == proof
        || (current.head_commit == proof.head_commit && current.state_digest == proof.state_digest)
    {
        return Ok(RepositoryProofStatus::Unchanged);
    }

    // Nothing delivered was bound, so the whole boundary is the proof and any
    // change ends this cycle — the pre-cas-5c33 contract, unchanged.
    if proof.anchor_commits.is_empty() {
        let changed = if current.head_commit == proof.head_commit {
            // cas-defb: "bound head X, current head X" named no cause.
            format!(
                "; head unchanged, uncommitted working-tree content changed (state digest {} -> {})",
                proof.state_digest, current.state_digest
            )
        } else {
            String::new()
        };
        return Err(TaskLifecycleGateError::RepositoryProof {
            message: format!(
                "repository proof changed after dispatch; request a fresh verification cycle \
                 (dispatch bound head {bound}, current head {current_head}{changed})",
                bound = proof.head_commit,
                current_head = current.head_commit,
            ),
        });
    }

    // An anchor the live HEAD no longer reaches still counts while a parked
    // anchor ref holds it (cas-94e0): the implementer moved on after parking.
    // A rewritten or dropped delivery is held by neither and is refused.
    let mut parked_refs: Vec<String> = Vec::new();
    let mut missing: Vec<&String> = Vec::new();
    let mut delivered: Vec<&String> = Vec::new();
    for anchor in &proof.anchor_commits {
        if !commit_exists(&validation_root, anchor) {
            missing.push(anchor);
            continue;
        }
        // cas-a32c: a target-bound proof reviewed the target tree at its
        // bound head. An anchor that head never contained (an older dispatch
        // bound the supervisor checkout's HEAD) was not part of that review.
        if proof.target_branch.is_some()
            && !commit_is_reachable_from(&validation_root, anchor, &proof.head_commit)
        {
            continue;
        }
        delivered.push(anchor);
        if commit_is_reachable_from(&validation_root, anchor, &current.head_commit) {
            continue;
        }
        let holders = parked_refs_containing(&validation_root, anchor);
        if holders.is_empty() {
            missing.push(anchor);
            continue;
        }
        for holder in holders {
            if !parked_refs.contains(&holder) {
                parked_refs.push(holder);
            }
        }
    }
    if !missing.is_empty() {
        let names = missing
            .iter()
            .map(|anchor| anchor.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(TaskLifecycleGateError::RepositoryProof {
            message: format!(
                "repository proof changed after dispatch; request a fresh verification cycle \
                 (dispatch bound head {bound}, current head {current_head}, delivered commit(s) \
                 no longer reachable: {names})",
                bound = proof.head_commit,
                current_head = current.head_commit,
            ),
        });
    }

    if proof.target_branch.is_some() {
        if delivered.is_empty() {
            return Err(TaskLifecycleGateError::RepositoryProof {
                message: format!(
                    "repository proof changed after dispatch; request a fresh verification cycle \
                     (dispatch bound head {bound}, current head {current_head}; the bound head \
                     contains none of the delivered commits)",
                    bound = proof.head_commit,
                    current_head = current.head_commit,
                ),
            });
        }
        // cas-a32c: later merges into the target may land beside the delivery,
        // never on top of it. A change to a delivered file needs a fresh review.
        let touched =
            delivered_files_changed_since(&validation_root, &proof.head_commit, &current.head_commit, &delivered)
                .map_err(|message| TaskLifecycleGateError::RepositoryProof {
                    message: format!(
                        "repository proof changed after dispatch; request a fresh verification cycle \
                         (dispatch bound head {bound}, current head {current_head}; {message})",
                        bound = proof.head_commit,
                        current_head = current.head_commit,
                    ),
                })?;
        if !touched.is_empty() {
            return Err(TaskLifecycleGateError::RepositoryProof {
                message: format!(
                    "repository proof changed after dispatch; request a fresh verification cycle \
                     (dispatch bound head {bound}, current head {current_head}; later merges changed \
                     delivered file(s): {files})",
                    bound = proof.head_commit,
                    current_head = current.head_commit,
                    files = touched.join(", "),
                ),
            });
        }
    }

    Ok(RepositoryProofStatus::DeliveredContentIntact {
        bound_head: proof.head_commit.clone(),
        current_head: current.head_commit,
        bound_digest: proof.state_digest.clone(),
        current_digest: current.state_digest,
        parked_refs,
    })
}

/// Boolean form for call sites that only need "may this cycle continue".
pub fn verify_repository_proof(
    proof: &RepositoryProofBoundary,
) -> Result<(), TaskLifecycleGateError> {
    evaluate_repository_proof(proof).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(path: &Path, args: &[&str]) {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(path)
            .env("GIT_AUTHOR_NAME", "CAS Test")
            .env("GIT_AUTHOR_EMAIL", "cas@example.test")
            .env("GIT_COMMITTER_NAME", "CAS Test")
            .env("GIT_COMMITTER_EMAIL", "cas@example.test")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A repo on `main` with one seed commit, plus a `factory/worker` branch
    /// carrying one delivered commit checked out in the working tree.
    fn delivered_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp repo");
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"]);
        std::fs::write(path.join("seed.txt"), "seed\n").unwrap();
        git(path, &["add", "seed.txt"]);
        git(path, &["commit", "-q", "-m", "seed"]);
        git(path, &["checkout", "-q", "-b", "factory/worker"]);
        std::fs::write(path.join("delivered.txt"), "delivered\n").unwrap();
        git(path, &["add", "delivered.txt"]);
        git(path, &["commit", "-q", "-m", "deliver the work"]);
        dir
    }

    fn head(path: &Path) -> String {
        rev_parse(path, "HEAD").expect("HEAD")
    }

    #[test]
    fn delivered_proof_rechecks_published_target_after_source_worktree_cleanup() {
        let repo = tempfile::tempdir().expect("repository");
        let worker = tempfile::tempdir().expect("worker worktree");
        git(repo.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(repo.path().join("seed.txt"), "seed\n").expect("seed");
        git(repo.path(), &["add", "seed.txt"]);
        git(repo.path(), &["commit", "-q", "-m", "seed"]);
        git(repo.path(), &["branch", "factory/worker"]);
        git(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                worker.path().to_str().expect("worker path"),
                "factory/worker",
            ],
        );
        std::fs::write(worker.path().join("delivered.txt"), "delivered\n")
            .expect("delivered file");
        git(worker.path(), &["add", "delivered.txt"]);
        git(worker.path(), &["commit", "-q", "-m", "deliver"]);
        let delivered = head(worker.path());
        let proof = capture_repository_proof_with_anchors(
            repo.path(),
            worker.path(),
            vec![delivered],
        )
        .expect("capture worker proof");

        git(
            repo.path(),
            &["merge", "--no-ff", "factory/worker", "-m", "merge delivery"],
        );
        git(
            repo.path(),
            &[
                "worktree",
                "remove",
                "--force",
                worker.path().to_str().expect("worker path"),
            ],
        );

        assert!(
            matches!(
                evaluate_repository_proof(&proof).expect("published target proof"),
                RepositoryProofStatus::DeliveredContentIntact { .. }
            ),
            "merged delivery should remain valid after source cleanup"
        );
    }

    #[test]
    fn anchors_name_the_delivered_tip_only_when_it_is_ahead_of_the_base() {
        let repo = delivered_repo();
        let path = repo.path();

        let anchors = delivered_anchor_commits(path, Some("main"), None, None);
        assert_eq!(
            anchors,
            vec![head(path)],
            "a branch with work beyond main delivers its tip"
        );

        git(path, &["checkout", "-q", "main"]);
        assert!(
            delivered_anchor_commits(path, Some("main"), None, None).is_empty(),
            "nothing delivered beyond the integration base means no anchor"
        );
        assert!(
            delivered_anchor_commits(path, None, None, None).is_empty(),
            "an unresolvable integration branch must not widen tolerance"
        );
    }

    #[test]
    fn commit_receipt_is_bound_as_an_anchor() {
        let repo = delivered_repo();
        let path = repo.path();
        let delivered = head(path);
        git(path, &["checkout", "-q", "main"]);

        let anchors = delivered_anchor_commits(path, Some("main"), Some(&delivered), None);
        assert_eq!(anchors, vec![delivered]);
    }

    /// GH #1022: the lane is merged before the close that mints the dispatch,
    /// so HEAD is no longer ahead of the base. The parked delivery anchor must
    /// still bind, so a sibling merge moving the target keeps the verdict.
    #[test]
    fn parked_anchor_binds_after_the_lane_is_merged() {
        let repo = delivered_repo();
        let path = repo.path();
        let delivered = head(path);
        git(path, &["checkout", "-q", "main"]);
        git(
            path,
            &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge lane"],
        );
        git(path, &["checkout", "-q", "factory/worker"]);

        assert!(
            delivered_anchor_commits(path, Some("main"), None, None).is_empty(),
            "a merged lane with no receipt used to bind nothing"
        );
        let anchors = delivered_anchor_commits(path, Some("main"), None, Some(&delivered));
        assert_eq!(anchors, vec![delivered.clone()]);
        assert_eq!(
            delivered_anchor_commits(path, Some("main"), Some(&delivered), Some(&delivered)),
            vec![delivered],
            "a receipt equal to the parked anchor is bound once"
        );

        let proof = capture_repository_proof_at_target(path, "main", anchors).expect("capture");
        git(path, &["checkout", "-q", "-b", "factory/sibling", "main"]);
        std::fs::write(path.join("sibling.txt"), "sibling\n").unwrap();
        git(path, &["add", "sibling.txt"]);
        git(path, &["commit", "-q", "-m", "sibling lane"]);
        git(path, &["checkout", "-q", "main"]);
        git(
            path,
            &["merge", "-q", "--no-ff", "factory/sibling", "-m", "merge sibling"],
        );

        assert!(
            matches!(
                evaluate_repository_proof(&proof).expect("sibling merge keeps the proof"),
                RepositoryProofStatus::DeliveredContentIntact { .. }
            ),
            "a sibling merge must not invalidate a dispatch anchored on a merged delivery"
        );
    }

    /// The wedge from GH cas-5c33: the worker fast-forwards its branch to the
    /// integration tip to start the next task. The delivered commit is still
    /// there, so the verdict must survive.
    #[test]
    fn branch_advance_keeps_the_proof_when_delivered_commits_stay_reachable() {
        let repo = delivered_repo();
        let path = repo.path();
        let anchors = delivered_anchor_commits(path, Some("main"), None, None);
        let proof = capture_repository_proof_with_anchors(path, path, anchors).expect("capture");

        // The supervisor merges the work, the worker moves on: new commits on
        // top, none of which touch the delivered commit.
        std::fs::write(path.join("next-task.txt"), "next\n").unwrap();
        git(path, &["add", "next-task.txt"]);
        git(path, &["commit", "-q", "-m", "start the next task"]);

        let status = evaluate_repository_proof(&proof).expect("delivered content is intact");
        let RepositoryProofStatus::DeliveredContentIntact {
            bound_head,
            current_head,
            bound_digest,
            current_digest,
            parked_refs,
        } = &status
        else {
            panic!("expected a reported move, got {status:?}");
        };
        assert_eq!(bound_head, &proof.head_commit);
        assert_ne!(bound_head, current_head, "the tip really did move");
        assert_ne!(bound_digest, current_digest);
        assert!(parked_refs.is_empty(), "HEAD still reaches the delivery");
        let note = status.drift_note().expect("a moved tree must be reported");
        assert!(note.contains(bound_digest), "{note}");
        assert!(note.contains(current_digest), "{note}");
    }

    /// Uncommitted work for the next task is reported, not fatal, once
    /// delivered commits are bound (supervisor ruling on cas-5c33).
    #[test]
    fn uncommitted_work_is_reported_when_anchors_are_bound() {
        let repo = delivered_repo();
        let path = repo.path();
        let anchors = delivered_anchor_commits(path, Some("main"), None, None);
        let proof = capture_repository_proof_with_anchors(path, path, anchors).expect("capture");

        std::fs::write(path.join("scratch.txt"), "wip for the next task\n").unwrap();

        let status = evaluate_repository_proof(&proof).expect("uncommitted WIP is not fatal");
        assert!(matches!(
            status,
            RepositoryProofStatus::DeliveredContentIntact { .. }
        ));
        assert!(status.drift_note().is_some());
    }

    /// Rewriting or dropping the delivered commit is the case the gate exists
    /// for, and it must still fail — naming both tips and the lost commit.
    #[test]
    fn rewritten_delivery_is_rejected_and_names_both_tips() {
        let repo = delivered_repo();
        let path = repo.path();
        let delivered = head(path);
        let anchors = delivered_anchor_commits(path, Some("main"), None, None);
        let proof = capture_repository_proof_with_anchors(path, path, anchors).expect("capture");

        git(path, &["reset", "-q", "--hard", "main"]);
        std::fs::write(path.join("replacement.txt"), "different work\n").unwrap();
        git(path, &["add", "replacement.txt"]);
        git(path, &["commit", "-q", "-m", "rewritten delivery"]);

        let error = evaluate_repository_proof(&proof).expect_err("a rewritten delivery must fail");
        let TaskLifecycleGateError::RepositoryProof { message } = error else {
            panic!("expected a repository-proof refusal");
        };
        assert!(message.contains(&proof.head_commit), "bound tip: {message}");
        assert!(message.contains(&head(path)), "current tip: {message}");
        assert!(message.contains(&delivered), "lost delivery: {message}");
    }

    /// cas-94e0: the worker parks the delivery (kept as `parked/<task>` and
    /// published on its origin factory branch), then moves its worktree to QA
    /// another delivery. HEAD no longer reaches the delivered commit, but the
    /// parked anchor still holds it, so the pending verdict must survive.
    #[test]
    fn parked_anchor_keeps_the_proof_after_the_worktree_moves_on() {
        for holder in ["refs/heads/parked/cas-park", "refs/remotes/origin/factory/worker"] {
            let repo = delivered_repo();
            let path = repo.path();
            let delivered = head(path);
            let anchors = delivered_anchor_commits(path, Some("main"), None, None);
            assert_eq!(anchors, vec![delivered.clone()]);
            let proof =
                capture_repository_proof_with_anchors(path, path, anchors).expect("capture");
            git(path, &["update-ref", holder, &delivered]);

            // The lane moves to the target for its next assignment, and the
            // worktree then checks out someone else's delivery to QA it.
            git(path, &["reset", "-q", "--hard", "main"]);
            git(path, &["checkout", "-q", "-b", "factory/other", "main"]);
            std::fs::write(path.join("other.txt"), "another delivery\n").unwrap();
            git(path, &["add", "other.txt"]);
            git(path, &["commit", "-q", "-m", "another worker's delivery"]);
            git(path, &["checkout", "-q", "--detach", "factory/other"]);
            assert!(!commit_is_reachable_from(path, &delivered, &head(path)));

            let status = evaluate_repository_proof(&proof)
                .unwrap_or_else(|error| panic!("{holder} holds the delivery: {error:?}"));
            let RepositoryProofStatus::DeliveredContentIntact { parked_refs, .. } = &status else {
                panic!("expected a reported move, got {status:?}");
            };
            assert_eq!(parked_refs, &vec![holder.to_string()]);
            let note = status.drift_note().expect("the move is reported");
            assert!(note.contains(holder), "{note}");
        }
    }

    /// The parked-anchor tolerance is for an unchanged delivery only: once the
    /// origin factory branch is force-pushed to different work and no parked
    /// ref keeps the old tip, the dispatch is refused as before, even with
    /// unrelated parked refs around.
    #[test]
    fn rewritten_parked_delivery_is_still_rejected() {
        let repo = delivered_repo();
        let path = repo.path();
        let delivered = head(path);
        let anchors = delivered_anchor_commits(path, Some("main"), None, None);
        let proof = capture_repository_proof_with_anchors(path, path, anchors).expect("capture");

        git(path, &["reset", "-q", "--hard", "main"]);
        std::fs::write(path.join("replacement.txt"), "different work\n").unwrap();
        git(path, &["add", "replacement.txt"]);
        git(path, &["commit", "-q", "-m", "rewritten delivery"]);
        let rewritten = head(path);
        git(path, &["update-ref", "refs/remotes/origin/factory/worker", &rewritten]);
        git(path, &["update-ref", "refs/heads/parked/cas-other", &rewritten]);
        git(path, &["checkout", "-q", "--detach", "main"]);

        let error = evaluate_repository_proof(&proof).expect_err("a rewritten delivery must fail");
        let TaskLifecycleGateError::RepositoryProof { message } = error else {
            panic!("expected a repository-proof refusal");
        };
        assert!(message.contains(&delivered), "lost delivery: {message}");
    }

    /// With nothing delivered, the pre-cas-5c33 contract is unchanged: any
    /// change to the reviewed tree ends the cycle.
    #[test]
    fn without_anchors_any_change_still_ends_the_cycle() {
        let repo = delivered_repo();
        let path = repo.path();
        git(path, &["checkout", "-q", "main"]);
        let anchors = delivered_anchor_commits(path, Some("main"), None, None);
        assert!(anchors.is_empty());
        let proof = capture_repository_proof_with_anchors(path, path, anchors).expect("capture");

        assert_eq!(
            evaluate_repository_proof(&proof).expect("unchanged tree"),
            RepositoryProofStatus::Unchanged
        );

        std::fs::write(path.join("seed.txt"), "mutated during review\n").unwrap();
        let error = evaluate_repository_proof(&proof).expect_err("strict mode still rejects");
        let TaskLifecycleGateError::RepositoryProof { message } = error else {
            panic!("expected a repository-proof refusal");
        };
        assert!(message.contains(&proof.head_commit), "{message}");
        // cas-defb: the head did not move, so the refusal must name what did.
        assert!(message.contains("uncommitted working-tree content changed"), "{message}");
    }

    #[test]
    fn legacy_rows_without_anchors_deserialize_into_strict_mode() {
        let legacy = serde_json::json!({
            "repository_root": "/repo",
            "worktree_root": "/repo",
            "head_commit": "abc123",
            "state_digest": "digest",
        });
        let proof: RepositoryProofBoundary =
            serde_json::from_value(legacy).expect("pre-cas-5c33 dispatch rows still parse");
        assert!(proof.anchor_commits.is_empty());
    }

    /// cas-a32c: a target-bound proof survives sibling merges beside the
    /// delivery, including another entry in a shared changelog, ignores an
    /// anchor its bound head never contained (the old checkout-HEAD anchor),
    /// and refuses a later merge that renames and edits a delivered file.
    #[test]
    fn target_proof_keeps_sibling_merges_and_refuses_changes_to_delivered_files() {
        let repo = tempfile::tempdir().expect("repository");
        let path = repo.path();
        let commit = |file: &str, body: &str| {
            std::fs::write(path.join(file), body).expect("write");
            git(path, &["add", "-A"]);
            git(path, &["commit", "-q", "-m", file]);
        };
        let log = |entries: &[&str]| format!("# Changelog\n\n## Unreleased\n\n{}\n## 1.0\n\n- first\n", entries.join(""));
        git(path, &["init", "-q", "-b", "main"]);
        commit("CHANGELOG.md", &log(&[]));
        git(path, &["branch", "epic"]);
        commit("upstream.txt", "main moves on\n");
        let stray = head(path);
        git(path, &["checkout", "-q", "-b", "lane", "epic"]);
        commit("delivered.txt", "one\ntwo\nthree\nfour\nfive\nsix\n");
        commit("CHANGELOG.md", &log(&["- delivered\n"]));
        let tip = head(path);
        git(path, &["checkout", "-q", "epic"]);
        git(path, &["merge", "-q", "--no-ff", "lane", "-m", "merge lane"]);
        let proof = capture_repository_proof_at_target(path, "epic", vec![tip, stray])
            .expect("target proof");

        commit("sibling.txt", "sibling\n");
        commit("CHANGELOG.md", &log(&["- sibling\n", "- delivered\n"]));
        assert!(
            matches!(
                evaluate_repository_proof(&proof).expect("siblings beside the delivery"),
                RepositoryProofStatus::DeliveredContentIntact { .. }
            ),
            "unrelated sibling merges, even in the shared changelog, keep the verdict"
        );

        git(path, &["mv", "delivered.txt", "moved.txt"]);
        commit("moved.txt", "one\ntwo\nthree\nfour\nfive\nsix, edited\n");
        let refused = evaluate_repository_proof(&proof).expect_err("delivered file renamed and edited");
        let TaskLifecycleGateError::RepositoryProof { message } = refused else {
            panic!("repository proof refusal expected");
        };
        assert!(message.contains("delivered.txt"), "{message}");
    }

    /// cas-a32c replay: the two refused verdicts, on their real commits. Each
    /// bound the supervisor checkout's HEAD (e896d6d0, main's merge of PR
    /// #1465) beside its delivery; the siblings that moved the epic touched
    /// only CHANGELOG.md among the delivered files. Needs this repository's
    /// history, so a clone without those commits has nothing to replay.
    #[test]
    fn real_cas_3388_and_cas_7a33_verdicts_survive_their_sibling_merges() {
        let workspace = crate::test_paths::workspace_root();
        let root = workspace.as_path();
        let checkout_head = "e896d6d0185ca1d75056418d2e270034b999497c";
        let cases = [
            ("cas-3388", "cfaeba1bb00d0b689230abb1a515102ec9ed1bb8", "d0290d7d2e69958d5251e1756dcda5df90a99f19", "517f8dc284a5c921f59670bb4c9594e2c08d8601"),
            ("cas-7a33", "de145cde07f7ec07cd6f2446637c5b7b6a36c28a", "e2df73ce25ca54c25766b41b96484cb9e9ac913a", "21fa02f0ad08f8f489b93e6d618f5ab9a950e207"),
        ];
        let needed = cases.iter().flat_map(|(_, bound, current, anchor)| [*bound, *current, *anchor]);
        if !needed.chain([checkout_head]).all(|commit| commit_exists(root, commit)) {
            eprintln!("SKIP cas-a32c replay: this clone lacks the recorded commits");
            return;
        }
        for (task, bound, current, anchor) in cases {
            let mut proof = capture_repository_proof_at_target(
                root,
                bound,
                vec![anchor.to_string(), checkout_head.to_string()],
            )
            .unwrap_or_else(|error| panic!("{task}: {error}"));
            proof.target_branch = Some(current.to_string());
            assert!(
                matches!(
                    evaluate_repository_proof(&proof).unwrap_or_else(|error| panic!("{task}: {error}")),
                    RepositoryProofStatus::DeliveredContentIntact { .. }
                ),
                "{task}"
            );
        }
    }

    #[test]
    fn target_proof_binds_declared_branch_when_primary_head_differs() {
        let repo = tempfile::tempdir().expect("repository");
        let worker = tempfile::tempdir().expect("target worktree");
        let path = repo.path();
        git(path, &["init", "-q", "-b", "primary"]);
        std::fs::write(path.join("seed.txt"), "seed\n").expect("seed");
        git(path, &["add", "seed.txt"]);
        git(path, &["commit", "-q", "-m", "seed"]);
        git(path, &["branch", "target"]);
        git(
            path,
            &[
                "worktree",
                "add",
                "-q",
                worker.path().to_str().expect("target worktree path"),
                "target",
            ],
        );
        std::fs::write(worker.path().join("delivered.txt"), "delivered\n")
            .expect("delivered");
        git(worker.path(), &["add", "delivered.txt"]);
        git(worker.path(), &["commit", "-q", "-m", "deliver target work"]);
        let target_tip = head(worker.path());
        std::fs::write(path.join("primary.txt"), "primary\n").expect("primary");
        git(path, &["add", "primary.txt"]);
        git(path, &["commit", "-q", "-m", "advance primary"]);
        let primary_tip = head(path);

        let proof = capture_repository_proof_at_target(path, "target", Vec::new())
            .expect("declared target proof");

        assert_eq!(proof.head_commit, target_tip);
        assert_ne!(proof.head_commit, primary_tip);
        assert_eq!(proof.target_branch.as_deref(), Some("target"));
        assert_eq!(
            evaluate_repository_proof(&proof).expect("unchanged target proof"),
            RepositoryProofStatus::Unchanged
        );
    }

    #[test]
    fn target_proof_falls_back_to_origin_branch_when_local_ref_is_missing() {
        let origin = tempfile::tempdir().expect("origin");
        git(origin.path(), &["init", "-q", "--bare", "-b", "primary"]);
        let repo = tempfile::tempdir().expect("repository");
        let path = repo.path();
        git(path, &["init", "-q", "-b", "primary"]);
        std::fs::write(path.join("seed.txt"), "seed\n").expect("seed");
        git(path, &["add", "seed.txt"]);
        git(path, &["commit", "-q", "-m", "seed"]);
        git(path, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
        git(path, &["push", "-q", "origin", "primary"]);
        git(path, &["branch", "target"]);
        git(path, &["checkout", "-q", "target"]);
        std::fs::write(path.join("target.txt"), "target\n").expect("target");
        git(path, &["add", "target.txt"]);
        git(path, &["commit", "-q", "-m", "target delivery"]);
        let target_tip = head(path);
        git(path, &["push", "-q", "origin", "target"]);
        git(path, &["checkout", "-q", "primary"]);
        git(path, &["branch", "-D", "target"]);
        git(path, &["fetch", "-q", "origin"]);

        let proof = capture_repository_proof_at_target(path, "target", Vec::new())
            .expect("origin target proof");

        assert_eq!(proof.head_commit, target_tip);
        assert_eq!(proof.target_branch.as_deref(), Some("target"));
        assert_eq!(
            evaluate_repository_proof(&proof).expect("unchanged origin target proof"),
            RepositoryProofStatus::Unchanged
        );
    }
    /// cas-a06c (GH #1137): gabber's verification dispatches bound the main
    /// checkout's local `staging` (e446dd4dd), ~1000 commits behind
    /// `origin/staging`, which already carried the squashed delivery. The
    /// verifier was pointed at a tree without the delivery. A local target
    /// that is strictly behind origin is stale; bind origin's tip instead.
    #[test]
    fn target_proof_binds_origin_when_the_local_target_is_behind_cas_a06c() {
        let repo = tempfile::tempdir().expect("repository");
        let path = repo.path();
        git(path, &["init", "-q", "-b", "primary"]);
        std::fs::write(path.join("seed.txt"), "seed\n").expect("seed");
        git(path, &["add", "seed.txt"]);
        git(path, &["commit", "-q", "-m", "seed"]);
        git(path, &["branch", "target"]);
        let stale = head(path);
        git(path, &["checkout", "-q", "-b", "delivery"]);
        std::fs::write(path.join("delivered.txt"), "delivered\n").expect("delivered");
        git(path, &["add", "delivered.txt"]);
        git(path, &["commit", "-q", "-m", "squashed delivery on origin"]);
        let origin_tip = head(path);
        git(
            path,
            &["update-ref", "refs/remotes/origin/target", &origin_tip],
        );
        git(path, &["checkout", "-q", "primary"]);
        assert_eq!(
            rev_parse(path, "target").expect("target"),
            stale,
            "local target stays stale"
        );

        let proof = capture_repository_proof_at_target(path, "target", vec![origin_tip.clone()])
            .expect("target proof");

        assert_eq!(
            proof.head_commit, origin_tip,
            "bound the stale local target"
        );
        assert_eq!(
            evaluate_repository_proof(&proof).expect("unchanged origin target proof"),
            RepositoryProofStatus::Unchanged
        );

        // A local target ahead of origin (merged here, not yet pushed) is
        // the fresher view and stays bound.
        git(path, &["checkout", "-q", "target"]);
        git(path, &["merge", "-q", "--ff-only", "delivery"]);
        std::fs::write(path.join("local.txt"), "local merge\n").expect("local");
        git(path, &["add", "local.txt"]);
        git(path, &["commit", "-q", "-m", "local merge not pushed"]);
        let local_tip = head(path);
        git(path, &["checkout", "-q", "primary"]);
        let proof = capture_repository_proof_at_target(path, "target", Vec::new())
            .expect("local-ahead proof");
        assert_eq!(proof.head_commit, local_tip);
    }

    /// cas-5d675: an untracked directory that is itself a Git checkout used to
    /// hit the special-file refusal. It must be named as a nested checkout with
    /// a way forward, and the nested work must be left untouched.
    #[test]
    fn untracked_nested_git_checkout_is_refused_with_guidance() {
        let repo = delivered_repo();
        let path = repo.path();
        let nested = path.join("nested-checkout");
        std::fs::create_dir(&nested).expect("nested dir");
        git(&nested, &["init", "-q", "-b", "main"]);
        std::fs::write(nested.join("inner.txt"), "nested work\n").expect("nested file");

        let message = capture_repository_proof_with_anchors(path, path, Vec::new())
            .expect_err("a nested checkout must be refused");
        assert!(message.contains("nested-checkout"), "{message}");
        assert!(message.contains("nested Git checkout"), "{message}");
        assert!(message.contains("move it outside this worktree"), "{message}");
        assert!(message.contains("submodule"), "{message}");
        assert_eq!(
            std::fs::read(nested.join("inner.txt")).expect("nested file still readable"),
            b"nested work\n"
        );
    }
}
