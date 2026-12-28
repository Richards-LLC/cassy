//! Registered main checkouts and their canonical Cassy keys.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use cas_store::{KnownRepo, KnownRepoStore};
use rayon::prelude::*;

use crate::bounded_process::{Command, Deadline, run_command};
use crate::cloud::{
    CanonicalIdSource, LocalRootIdentity, detect_canonical_id_collisions,
    normalized_git_remote_for_push, resolve_canonical_id_with_source,
};
use crate::store::known_repos::{
    RegistrySkip, bounded_registry_read, host_cas_dir, open_host_known_repo_store,
    privacy_protected, registry_skip,
};

const LIST_BUDGET: Duration = Duration::from_secs(4);
const ROW_BUDGET: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub struct KeyedProject {
    pub key: String,
    /// Normalized origin, accepted as an alias of `key`.
    pub remote: Option<String>,
    pub name: String,
    pub root: PathBuf,
    pub ambiguous: bool,
}

/// Clones of one repository share a key; the most recently used clone wins.
/// `ambiguous` marks a key claimed by different repositories.
pub fn keyed_projects() -> Result<Vec<KeyedProject>> {
    let mut rows = registry_rows()?;
    rows.sort_by(|a, b| b.last_touched_at.cmp(&a.last_touched_at));
    let deadline = Instant::now() + LIST_BUDGET;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(rows.len().clamp(1, 8)).build()?;
    let identities: Vec<_> = pool.install(|| {
        rows.par_iter()
            .filter_map(|row| bounded_registry_read(&row.path, deadline, identity)?)
            .collect()
    });
    let collisions = detect_canonical_id_collisions(&identities);
    let mut seen = HashSet::new();
    Ok(identities
        .into_iter()
        .filter(|identity| seen.insert(identity.canonical_id.clone()))
        .map(|identity| KeyedProject {
            ambiguous: collisions.iter().any(|c| c.canonical_id == identity.canonical_id),
            name: identity
                .project_root
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            key: identity.canonical_id,
            remote: identity.git_remote,
            root: identity.project_root,
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyRefusal {
    #[error("this project is not registered with Cassy on this machine")]
    Unknown,
    #[error("more than one project on this machine matches this ID")]
    Conflict,
}

/// The one registered project whose key or origin is `id`.
pub fn resolve_project<'a>(projects: &'a [KeyedProject], id: &str) -> Result<&'a KeyedProject, KeyRefusal> {
    let mut matches = projects
        .iter()
        .filter(|project| project.key == id || project.remote.as_deref() == Some(id));
    let project = matches.next().ok_or(KeyRefusal::Unknown)?;
    if project.ambiguous || matches.next().is_some() {
        return Err(KeyRefusal::Conflict);
    }
    Ok(project)
}

fn identity(path: &Path) -> Option<LocalRootIdentity> {
    let project_root = canonical_main_repo(path).filter(|main| !is_disposable(main))?;
    let cas_root = project_root.join(".cas");
    let (canonical_id, source) = resolve_canonical_id_with_source(&cas_root)?;
    (source != CanonicalIdSource::PathHash).then(|| LocalRootIdentity {
        git_remote: normalized_git_remote_for_push(&cas_root),
        canonical_id,
        project_root,
    })
}

fn git_output(path: &Path, args: &[&str]) -> Option<PathBuf> {
    let output = run_command(
        Command::new("git").arg("-C").arg(path).args(args),
        Deadline::after(ROW_BUDGET),
        ROW_BUDGET,
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = std::str::from_utf8(&output.stdout).ok()?.trim();
    if value.is_empty() {
        return None;
    }
    Some(PathBuf::from(value))
}

/// A registered linked checkout resolves to its main root. A nested folder,
/// bare repository, missing path, or separate gitdir layout is not selectable.
pub fn canonical_main_repo(path: &Path) -> Option<PathBuf> {
    let candidate = path.canonicalize().ok()?;
    if !candidate.is_dir() {
        return None;
    }
    let checkout = git_output(&candidate, &["rev-parse", "--show-toplevel"])?
        .canonicalize()
        .ok()?;
    if checkout != candidate {
        return None;
    }
    let common = git_output(&candidate, &["rev-parse", "--git-common-dir"])?;
    let common = if common.is_absolute() {
        common
    } else {
        candidate.join(common)
    };
    let common = common.canonicalize().ok()?;
    if common.file_name()? != ".git" {
        return None;
    }
    let main = common.parent()?.canonicalize().ok()?;
    if !main.join(".git").is_dir() || main.join(".git").canonicalize().ok()? != common {
        return None;
    }
    Some(main)
}

pub fn is_disposable(main: &Path) -> bool {
    if privacy_protected(&main.join(".cas/config.toml"))
        || privacy_protected(&main.join(".cas/config.yaml"))
    {
        return true;
    }
    registry_skip(main).is_some_and(|skip| {
        !matches!(
            skip,
            RegistrySkip::BareFolderIdentity(_)
        )
    })
}

pub fn registry_rows() -> Result<Vec<KnownRepo>> {
    if !host_cas_dir().join("cas.db").exists() {
        return Ok(Vec::new());
    }
    open_host_known_repo_store()?.list().map_err(Into::into)
}
