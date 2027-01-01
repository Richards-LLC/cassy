//! Operator-granted write roots for the factory workspace contract (cas-3147,
//! GH #1169, GH #1182).
//!
//! The contract normally sanctions only the worktree, the task artifacts root,
//! the scratch root and the harness scratchpad. An operator may add directories
//! outside them: project-wide roots (`[factory] write_roots` in the project's
//! `.cas/config.toml`, each permitting create, edit and delete), or a one-off
//! grant bound to one task with its own modes. This module only matches a
//! resolved path against the policy; who may write the policy is decided
//! elsewhere.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// One kind of filesystem change, judged separately under a write root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WriteMode {
    /// A file or directory that does not exist yet.
    Create,
    /// An existing file changed in place, overwritten, or renamed.
    Edit,
    /// An existing file or directory removed.
    Delete,
}

impl WriteMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            WriteMode::Create => "create",
            WriteMode::Edit => "edit",
            WriteMode::Delete => "delete",
        }
    }
}

/// The paths of a project that no agent may write : the operator policy directory and the config
/// files that hold the write roots.
pub(crate) fn protected_policy_paths(cas_root: &Path) -> Vec<PathBuf> {
    vec![
        cas_root.join("operator"),
        cas_root.join("config.toml"),
        cas_root.join("config.yaml"),
    ]
}

/// Whether `path` is any project's Cassy config or operator policy:
/// `…/.cas/config.toml`, `…/.cas/config.yaml` or under `…/.cas/operator/`.
pub(crate) fn is_cas_policy_path(path: &Path) -> bool {
    let components: Vec<_> = path.components().map(|component| component.as_os_str()).collect();
    components.windows(2).any(|pair| {
        pair[0] == ".cas"
            && (pair[1] == "config.toml" || pair[1] == "config.yaml" || pair[1] == "operator")
    })
}

/// A directory outside the default sanctioned set, with its permitted modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteRoot {
    pub path: PathBuf,
    pub modes: BTreeSet<WriteMode>,
    /// `Some(task)` for a one-off operator grant bound to that task.
    pub task_id: Option<String>,
    /// A built-in root the first write may create (a Claude memory folder,
    /// cas-2d9a): while it does not exist, it resolves beneath its existing
    /// parent. Configured roots that are missing still admit nothing.
    pub creatable: bool,
}

/// The operator's write roots and grants in effect for one hook call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WritePolicy {
    pub roots: Vec<WriteRoot>,
    /// Paths no agent may write, whatever the roots say: the operator policy
    /// (`.cas/operator/`) and the project config that holds the roots
    /// (`.cas/config.toml`, and the legacy `.cas/config.yaml` it merges).
    pub protected: Vec<PathBuf>,
    /// Project write roots are configured, or the operator policy file exists. Only then are in-place edits
    /// (`sed -i`, `perl -i`) and rename sources judged under the contract;
    /// without it the default contract is exactly as before (cas-3147).
    pub configured: bool,
}

/// A creatable root that does not exist yet, resolved beneath its existing
/// parent. Anything already at the path (a dangling symlink, a file) is refused.
fn missing_root(path: &Path) -> Option<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
        }
        _ => None,
    }
}

impl WriteRoot {
    /// The directory this root covers, or `None` while it admits nothing
    /// (missing, dangling symlink).
    fn resolved(&self) -> Option<PathBuf> {
        self.path
            .canonicalize()
            .ok()
            .or_else(|| self.creatable.then(|| missing_root(&self.path)).flatten())
    }
}

impl WritePolicy {
    pub(crate) fn is_empty(&self) -> bool {
        self.roots.is_empty() && self.protected.is_empty()
    }

    /// The root under which an agent working on `task_ids` may perform `mode`
    /// on `resolved` (already canonicalized for containment), if any.
    pub(crate) fn matching(
        &self,
        resolved: &Path,
        mode: WriteMode,
        task_ids: &HashSet<String>,
    ) -> Option<&WriteRoot> {
        // No root ever admits a Cassy policy file, including another
        // project's, so one project's roots cannot widen another's.
        if is_cas_policy_path(resolved) {
            return None;
        }
        self.in_effect(task_ids).find(|root| {
            root.modes.contains(&mode)
                // A root that cannot be resolved (missing, dangling symlink)
                // admits nothing. Containment is judged on resolved paths, so
                // `..` and symlinks inside the root cannot escape it.
                // Directory sinks may create children at the root. Editing,
                // deleting or renaming the root itself remains separate.
                && root
                    .resolved()
                    .is_some_and(|canonical| resolved.starts_with(&canonical)
                        && (resolved != canonical || mode == WriteMode::Create && resolved.is_dir()))
        })
    }

    /// Roots that apply to an agent working on `task_ids`: every project root
    /// and the grants bound to those tasks.
    fn in_effect<'a, 'b>(
        &'a self,
        task_ids: &'b HashSet<String>,
    ) -> impl Iterator<Item = &'a WriteRoot> + use<'a, 'b> {
        self.roots.iter().filter(move |root| {
            root.task_id
                .as_ref()
                .is_none_or(|task| task_ids.contains(task))
        })
    }

    /// The roots in effect with one entry per directory: entries for the same
    /// directory pool their modes, and roots that admit nothing are left out.
    /// Modes pooled from different sources name no task.
    pub(crate) fn effective_roots(&self, task_ids: &HashSet<String>) -> Vec<WriteRoot> {
        let mut roots: Vec<WriteRoot> = Vec::new();
        for root in self.in_effect(task_ids) {
            let Some(path) = root.resolved() else { continue };
            match roots.iter_mut().find(|seen| seen.path == path) {
                Some(seen) => {
                    seen.modes.extend(&root.modes);
                    if seen.task_id != root.task_id {
                        seen.task_id = None;
                    }
                }
                None => roots.push(WriteRoot { path, ..root.clone() }),
            }
        }
        roots
    }
}

/// For denial messages: `path (create, edit)`.
impl std::fmt::Display for WriteRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let modes = self.modes.iter().map(|mode| mode.as_str()).collect::<Vec<_>>().join(", ");
        match &self.task_id {
            Some(task) => write!(f, "{} ({modes}; grant for {task})", self.path.display()),
            None => write!(f, "{} ({modes})", self.path.display()),
        }
    }
}
