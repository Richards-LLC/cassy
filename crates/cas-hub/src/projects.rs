//! Host project discovery and launch-target resolution for Commander.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use crate::bounded_process::{Command, Deadline, run_command};

use anyhow::{Context, Result, bail, ensure};
use cas_store::{KnownRepo, KnownRepoStore};
use chrono::{DateTime, Utc};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{DaemonLiveness, HubSession};
use cas_project::cloud::{
    CanonicalIdSource, LocalRootIdentity, detect_canonical_id_collisions,
    normalized_git_remote_for_push, resolve_canonical_id_with_source,
};
use crate::config::Config;
use crate::store::known_repos::{
    bounded_registry_read, host_cas_dir, open_host_known_repo_store, privacy_protected, registry_skip,
};

const LIST_BUDGET: Duration = Duration::from_secs(4);
const ROW_BUDGET: Duration = Duration::from_millis(500);
const MAX_BROWSE_DEPTH: usize = 6;
const MAX_BROWSE_ENTRIES: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchTarget {
    Project { id: String },
    Browse { root_id: String, path: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRoot {
    pub path: PathBuf,
}

/// Resolve a UI selection against current host state. IDs never authorize a
/// path by themselves: both target kinds are revalidated on every use.
pub fn resolve_launch_target(target: &LaunchTarget) -> Result<LaunchRoot> {
    let path = match target {
        LaunchTarget::Project { id } => known_project_path(id)?,
        LaunchTarget::Browse { root_id, path } => {
            let roots = configured_launch_roots()?;
            let root = roots
                .into_iter()
                .find(|root| &root.id == root_id)
                .context("browse root is not available")?;
            resolve_browse_path(&root.path, path)?
        }
    };
    let main = canonical_main_repo(&path).context("launch target is not a repository")?;
    ensure!(main == path, "linked worktrees are not launchable");
    Ok(LaunchRoot { path: main })
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectEntry {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub last_touched_at: DateTime<Utc>,
    pub touch_count: u64,
    pub running_session: Option<String>,
    pub target: LaunchTarget,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowseRoot {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    pub launchable: bool,
    pub project_id: Option<String>,
    pub target: Option<LaunchTarget>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowseResult {
    pub root: BrowseRoot,
    pub path: String,
    pub entries: Vec<BrowseEntry>,
    pub truncated: bool,
}

fn stable_id(prefix: &str, path: &Path) -> String {
    let digest = Sha256::digest(path.to_string_lossy().as_bytes());
    format!("{prefix}-{}", hex::encode(&digest[..16]))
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
fn canonical_main_repo(path: &Path) -> Option<PathBuf> {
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

fn main_checkout_from_git_entries(path: &Path) -> Option<PathBuf> {
    let candidate = path.canonicalize().ok()?;
    let dot_git = candidate.join(".git");
    // A linked checkout's `.git` is a file `gitdir: <main>/.git/worktrees/<name>`
    // whose `commondir` names the main `.git`.
    let common = if dot_git.is_dir() {
        dot_git
    } else {
        let pointer = fs::read_to_string(&dot_git).ok()?;
        let gitdir = pointer.lines().find_map(|l| l.strip_prefix("gitdir:"))?;
        let gitdir = candidate.join(gitdir.trim());
        gitdir.join(fs::read_to_string(gitdir.join("commondir")).ok()?.trim())
    };
    let common = common.canonicalize().ok()?;
    (common.file_name()? == ".git").then(|| common.parent().map(Path::to_path_buf))?
}

fn known_project_path(id: &str) -> Result<PathBuf> {
    find_known_project(&registry_rows()?, id, |main| !is_disposable(main))
}

fn registry_pool(rows: usize, sessions: usize) -> Result<(rayon::ThreadPool, Duration)> {
    const READERS: usize = 8;
    let parallelism = (rows + sessions).clamp(1, READERS);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(parallelism)
        .build()?;
    let batches = rows.div_ceil(READERS - 1).max(1) as u32;
    Ok((pool, ROW_BUDGET.min((LIST_BUDGET - ROW_BUDGET) / batches)))
}

fn find_known_project(
    rows: &[KnownRepo],
    id: &str,
    mut listed: impl FnMut(&Path) -> bool,
) -> Result<PathBuf> {
    let (pool, budget) = registry_pool(rows.len(), 0)?;
    let deadline = Instant::now() + LIST_BUDGET;
    pool.install(|| {
        rows.par_iter()
            .filter_map(|row| {
                let until = deadline.min(Instant::now() + budget);
                bounded_registry_read(&row.path, until, main_checkout_from_git_entries)?
            })
            .find_any(|main| stable_id("project", main) == id)
    })
    .filter(|main| listed(main.as_path()))
    .context("project is not available")
}

fn is_disposable(main: &Path) -> bool {
    if privacy_protected(&main.join(".cas/config.toml"))
        || privacy_protected(&main.join(".cas/config.yaml"))
    {
        return true;
    }
    registry_skip(main).is_some_and(|skip| {
        !matches!(
            skip,
            crate::store::known_repos::RegistrySkip::BareFolderIdentity(_)
        )
    })
}

fn registry_rows() -> Result<Vec<KnownRepo>> {
    if !host_cas_dir().join("cas.db").exists() {
        return Ok(Vec::new());
    }
    open_host_known_repo_store()?.list().map_err(Into::into)
}

pub fn list_projects(sessions: &[HubSession]) -> Result<Vec<ProjectEntry>> {
    projects_from_rows(registry_rows()?, sessions, true)
}

/// A registered project addressed by its canonical Cassy key. The root stays
/// on the host: Commander sends keys, never paths.
#[derive(Debug, Clone)]
pub struct KeyedProject {
    pub key: String,
    pub name: String,
    pub root: PathBuf,
    /// Different repositories on this host claim this key.
    pub ambiguous: bool,
}

/// Registered projects by canonical key. Clones of one repository share a key,
/// and the most recently used clone answers for it.
pub fn keyed_projects() -> Result<Vec<KeyedProject>> {
    let identities: Vec<_> = list_projects(&[])?
        .into_par_iter()
        .filter_map(|project| {
            let cas_root = project.path.join(".cas");
            let (key, source) = resolve_canonical_id_with_source(&cas_root)?;
            if source == CanonicalIdSource::PathHash {
                return None;
            }
            Some((project.name, LocalRootIdentity {
                git_remote: normalized_git_remote_for_push(&cas_root),
                canonical_id: key,
                project_root: project.path,
            }))
        })
        .collect();
    let roots: Vec<_> = identities.iter().map(|(_, identity)| identity.clone()).collect();
    let collisions = detect_canonical_id_collisions(&roots);
    let mut seen = std::collections::HashSet::new();
    Ok(identities
        .into_iter()
        .filter(|(_, identity)| seen.insert(identity.canonical_id.clone()))
        .map(|(name, identity)| KeyedProject {
            ambiguous: collisions.iter().any(|c| c.canonical_id == identity.canonical_id),
            key: identity.canonical_id,
            root: identity.project_root,
            name,
        })
        .collect())
}

fn project_entry(main: &Path, last_touched_at: DateTime<Utc>) -> ProjectEntry {
    let id = stable_id("project", main);
    ProjectEntry {
        id: id.clone(),
        name: main
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        path: main.to_path_buf(),
        last_touched_at,
        touch_count: 0,
        running_session: None,
        target: LaunchTarget::Project { id },
    }
}

// gate-audit[skip_disposable]: selector Filters disposable projects from a read-only listing; no admission decision.
fn projects_from_rows(
    rows: Vec<KnownRepo>,
    sessions: &[HubSession],
    skip_disposable: bool,
) -> Result<Vec<ProjectEntry>> {
    let (pool, registry_budget) = registry_pool(rows.len(), sessions.len())?;
    let deadline = Instant::now() + LIST_BUDGET;
    let until = |budget| deadline.min(Instant::now() + budget);
    let (live, registered) = pool.install(|| rayon::join(
        || sessions.par_iter()
            .filter(|session| session.worker_host.is_none() && session.liveness == DaemonLiveness::Live)
            .filter_map(|session| {
                let path = Path::new(session.project_dir.as_deref()?);
                let main = bounded_registry_read(path, until(ROW_BUDGET), |path| {
                    canonical_main_repo(path).or_else(|| path.canonicalize().ok())
                })??;
                Some((session, main))
            })
            .collect::<Vec<_>>(),
        || rows.into_par_iter()
            .filter_map(|row| {
                let main = bounded_registry_read(&row.path, until(registry_budget), move |path| {
                    canonical_main_repo(path).filter(|main| !skip_disposable || !is_disposable(main))
                })??;
                Some((row, main))
            })
            .collect::<Vec<_>>(),
    ));

    let mut projects = BTreeMap::new();
    for (row, main) in registered {
        let entry = projects
            .entry(main.clone())
            .or_insert_with(|| project_entry(&main, row.last_touched_at));
        entry.last_touched_at = entry.last_touched_at.max(row.last_touched_at);
        entry.touch_count = entry.touch_count.saturating_add(row.touch_count);
    }
    for (session, main) in live {
        let touched = [&session.last_activity_at, &session.started_at]
            .into_iter()
            .flatten()
            .find_map(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        projects
            .entry(main.clone())
            .or_insert_with(|| project_entry(&main, touched))
            .running_session
            .get_or_insert_with(|| session.name.clone());
    }
    let mut result: Vec<_> = projects.into_values().collect();
    result.sort_by(|a, b| {
        b.last_touched_at
            .cmp(&a.last_touched_at)
            .then_with(|| b.touch_count.cmp(&a.touch_count))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(result)
}

/// Host-scoped configuration. An absent key defaults to ~/Petrastella only
/// when it exists; an explicit empty list disables browsing.
pub fn configured_launch_roots() -> Result<Vec<BrowseRoot>> {
    let home = dirs::home_dir().context("home directory unavailable")?;
    let config = match Config::load(&host_cas_dir()) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "host config unavailable; Commander browsing disabled");
            return Ok(Vec::new());
        }
    };
    let paths = config.hub.and_then(|hub| hub.launch_roots)
        .unwrap_or_else(|| vec!["~/Petrastella".into()]);
    Ok(launch_roots_from_paths(&home, paths))
}

fn launch_roots_from_paths(home: &Path, paths: Vec<String>) -> Vec<BrowseRoot> {
    let mut roots = BTreeMap::new();
    let deadline = Instant::now() + LIST_BUDGET;
    for raw in paths {
        let path = if raw == "~" {
            home.to_path_buf()
        } else if let Some(tail) = raw.strip_prefix("~/") {
            home.join(tail)
        } else {
            PathBuf::from(raw)
        };
        let until = deadline.min(Instant::now() + ROW_BUDGET);
        let Some(Some(path)) = bounded_registry_read(&path, until, |path| {
            let canonical = path.canonicalize().ok()?;
            (!privacy_protected(&canonical) && canonical.is_dir()).then_some(canonical)
        }) else {
            tracing::debug!(path = %path.display(), "launch root unavailable");
            continue;
        };
        roots.entry(path.clone()).or_insert_with(|| BrowseRoot {
            id: stable_id("root", &path),
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            path,
        });
    }
    roots.into_values().collect()
}

fn resolve_browse_path(root: &Path, relative: &str) -> Result<PathBuf> {
    ensure!(
        !Path::new(relative).is_absolute(),
        "browse path must be relative"
    );
    let mut depth = 0;
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            _ => bail!("browse path contains traversal"),
        }
    }
    ensure!(depth <= MAX_BROWSE_DEPTH, "browse depth exceeded");
    let path = root
        .join(relative)
        .canonicalize()
        .context("browse path is unavailable")?;
    ensure!(
        path.starts_with(root),
        "browse path escapes configured root"
    );
    ensure!(path.is_dir(), "browse path is not a directory");
    Ok(path)
}

pub fn browse(root_id: &str, path: &str) -> Result<BrowseResult> {
    let root = configured_launch_roots()?
        .into_iter()
        .find(|root| root.id == root_id)
        .context("browse root is not available")?;
    browse_in(root, path)
}

fn browse_in(root: BrowseRoot, path: &str) -> Result<BrowseResult> {
    let current = resolve_browse_path(&root.path, path)?;
    let mut entries = Vec::new();
    const MAX_SCAN_ENTRIES: usize = 5_000;
    let mut scanned = 0;
    let mut scan_limited = false;
    for item in fs::read_dir(&current)? {
        if scanned == MAX_SCAN_ENTRIES {
            scan_limited = true;
            break;
        }
        scanned += 1;
        let Ok(item) = item else { continue };
        let Ok(file_type) = item.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let child = match item.path().canonicalize() {
            Ok(path) => path,
            Err(_) => continue,
        };
        if !child.starts_with(&root.path) {
            continue;
        }
        let relative = child
            .strip_prefix(&root.path)?
            .to_string_lossy()
            .into_owned();
        if relative.split(std::path::MAIN_SEPARATOR).count() > MAX_BROWSE_DEPTH {
            continue;
        }
        let launchable = canonical_main_repo(&child).is_some_and(|main| main == child);
        entries.push(BrowseEntry {
            name: item.file_name().to_string_lossy().into_owned(),
            path: relative.clone(),
            launchable,
            project_id: launchable.then(|| stable_id("project", &child)),
            target: launchable.then(|| LaunchTarget::Browse {
                root_id: root.id.clone(),
                path: relative.clone(),
            }),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let truncated = scan_limited || entries.len() > MAX_BROWSE_ENTRIES;
    entries.truncate(MAX_BROWSE_ENTRIES);
    let relative = current
        .strip_prefix(&root.path)?
        .to_string_lossy()
        .into_owned();
    Ok(BrowseResult {
        root,
        path: relative,
        entries,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn git(dir: &Path, args: &[&str]) {
        let result = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
        let main = temp.path().join("main");
        let linked = temp.path().join("linked");
        fs::create_dir(&main).unwrap();
        git(&main, &["init"]);
        git(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        git(
            &main,
            &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
        );
        (temp, main, linked)
    }

    #[test]
    fn registered_worktrees_collapse_to_one_main_project_and_bind_live_session() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, main, linked) = fixture();
        let now = Utc::now();
        let mut rows = vec![
            KnownRepo {
                path: linked.clone(),
                first_seen_at: now,
                last_touched_at: now,
                touch_count: 2,
            },
            KnownRepo {
                path: main.clone(),
                first_seen_at: now,
                last_touched_at: now + Duration::seconds(1),
                touch_count: 3,
            },
            KnownRepo {
                path: main.join("MISSING"),
                first_seen_at: now,
                last_touched_at: now,
                touch_count: 99,
            },
        ];
        if cfg!(target_os = "macos") {
            let protected = env.home().join("Documents/old");
            fs::create_dir_all(&protected).unwrap();
            git(&protected, &["init"]);
            rows.insert(0, KnownRepo { path: protected, ..rows[0].clone() });
        }
        let sessions = vec![HubSession {
            project_dir: Some(linked.to_string_lossy().into_owned()),
            ..crate::hub::fixture_session("factory-main")
        }];
        let mut releases = Vec::new();
        for n in 0..24 {
            let stalled = temp.path().join(format!("stalled-{n}"));
            fs::create_dir(&stalled).unwrap();
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let until = Instant::now() + std::time::Duration::from_millis(20);
            assert_eq!(bounded_registry_read(&stalled, until, move |_| blocked.recv().ok()), None);
            releases.push(release);
        }
        let projects = projects_from_rows(rows, &sessions, false).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].path, main);
        assert_eq!(projects[0].touch_count, 5);
        assert_eq!(projects[0].running_session.as_deref(), Some("factory-main"));

        // cas-0273: a project running a live session is offered for Attach
        // even when the host registry never recorded it; a stale one is not.
        let unregistered = temp.path().join("unregistered");
        fs::create_dir(&unregistered).unwrap();
        git(&unregistered, &["init"]);
        let mut sessions = vec![sessions[0].clone(), sessions[0].clone()];
        sessions[0].name = "live-unregistered".into();
        sessions[0].project_dir = Some(unregistered.to_string_lossy().into_owned());
        sessions[1].name = "stale-unregistered".into();
        sessions[1].project_dir = Some(unregistered.join("..").join("main").to_string_lossy().into_owned());
        sessions[1].liveness = DaemonLiveness::StaleMetadata;
        let mut host = sessions[1].clone();
        host.liveness = DaemonLiveness::Live;
        host.worker_host = Some(crate::hub::WorkerHostOwner {
            machine: "Mac".into(), name: "supervisor".into(), session: "owner".into(),
        });
        sessions.push(host);
        let projects = projects_from_rows(Vec::new(), &sessions, true).unwrap();
        let listed: Vec<_> = projects.iter().map(|p| (p.path.clone(), p.running_session.as_deref())).collect();
        assert_eq!(listed, vec![(unregistered.canonicalize().unwrap(), Some("live-unregistered"))]);
        let roots = launch_roots_from_paths(env.home(), vec![main.to_string_lossy().into_owned()]);
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path, main);
        for release in releases {
            release.send(()).expect("every stalled reader was admitted");
        }
    }

    #[test]
    fn slow_first_rows_do_not_hide_healthy_projects_or_live_sessions_on_repeat() {
        use crate::store::known_repos::with_stalled_registry_reads;

        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, main, _) = fixture();
        let live = temp.path().join("unregistered");
        fs::create_dir(&live).unwrap();
        let sessions = [HubSession {
            project_dir: Some(live.to_string_lossy().into_owned()),
            ..crate::hub::fixture_session("live-only")
        }];
        let now = Utc::now();
        let row = |path| KnownRepo { path, first_seen_at: now, last_touched_at: now, touch_count: 1 };
        let mut rows: Vec<_> = (0..8).map(|i| row(temp.path().join(format!("slow-{i}")))).collect();
        rows.push(row(main.clone()));

        for _ in 0..2 {
            with_stalled_registry_reads(rows[..8].iter().map(|row| row.path.clone()), || {
                let list = projects_from_rows(rows.clone(), &sessions, false).unwrap();
                let selected = find_known_project(&rows, &stable_id("project", &main), |_| true);
                assert_eq!(selected.unwrap(), main);
                assert!(list.iter().any(|p| p.path == main && p.touch_count == 1));
                assert!(list.iter().any(|p| p.path == live && p.running_session.as_deref() == Some("live-only")));
            });
        }
    }

    #[test]
    fn launch_checks_only_the_target_among_many_known_repos() {
        let (temp, main, _linked) = fixture();
        let now = Utc::now();
        let mut paths = Vec::new();
        for index in 0..3 {
            let repo = temp.path().join(format!("other-{index}"));
            fs::create_dir(&repo).unwrap();
            git(&repo, &["init"]);
            paths.push(repo);
        }
        paths.push(main.clone());
        let rows: Vec<_> = paths
            .into_iter()
            .map(|path| KnownRepo {
                path,
                first_seen_at: now,
                last_touched_at: now,
                touch_count: 1,
            })
            .collect();
        let main = main.canonicalize().unwrap();
        let mut checked = Vec::new();
        let found = find_known_project(&rows, &stable_id("project", &main), |project| {
            checked.push(project.to_path_buf());
            true
        })
        .unwrap();
        assert_eq!(found, main);
        assert_eq!(checked, vec![main]);
    }

    #[test]
    fn launch_rejects_a_target_git_cannot_read() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_temp, main, _linked) = fixture();
        fs::create_dir(main.join(".cas")).unwrap();
        fs::write(
            main.join(".cas/config.toml"),
            "[project]\ncanonical_id = \"launch-fixture\"\n",
        )
        .unwrap();
        crate::store::known_repos::ensure_host_schema().unwrap();
        crate::store::known_repos::register_repo_strict(&main).unwrap();

        let main = main.canonicalize().unwrap();
        let target = LaunchTarget::Project {
            id: stable_id("project", &main),
        };
        assert_eq!(resolve_launch_target(&target).unwrap().path, main);
        fs::write(main.join(".git/HEAD"), "not a ref\n").unwrap();
        assert!(resolve_launch_target(&target).is_err());
    }

    #[test]
    fn browse_is_bounded_and_only_main_checkout_is_launchable() {
        let (temp, main, linked) = fixture();
        let root = BrowseRoot {
            id: stable_id("root", temp.path()),
            name: "root".into(),
            path: temp.path().to_path_buf(),
        };
        let output = browse_in(root.clone(), "").unwrap();
        let main_entry = output
            .entries
            .iter()
            .find(|entry| entry.name == "main")
            .unwrap();
        assert!(main_entry.launchable);
        assert_eq!(
            main_entry.target,
            Some(LaunchTarget::Browse {
                root_id: root.id.clone(),
                path: "main".into()
            })
        );
        assert!(
            !output
                .entries
                .iter()
                .find(|entry| entry.name == "linked")
                .unwrap()
                .launchable
        );
        assert_eq!(
            resolve_browse_path(&root.path, "../")
                .unwrap_err()
                .to_string(),
            "browse path contains traversal"
        );
        assert_eq!(canonical_main_repo(&linked), Some(main));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/", temp.path().join("escape")).unwrap();
            assert!(resolve_browse_path(&root.path, "escape").is_err());
        }
    }

    #[test]
    fn launch_target_wire_shape_and_explicit_browse_disable() {
        let project = LaunchTarget::Project {
            id: "project-123".into(),
        };
        assert_eq!(
            serde_json::to_value(&project).unwrap(),
            serde_json::json!({
                "kind": "project", "id": "project-123"
            })
        );
        let browse: LaunchTarget = serde_json::from_value(serde_json::json!({
            "kind": "browse", "root_id": "root-123", "path": "team/repo"
        }))
        .unwrap();
        assert_eq!(
            browse,
            LaunchTarget::Browse {
                root_id: "root-123".into(),
                path: "team/repo".into()
            }
        );
        assert!(
            serde_json::from_value::<LaunchTarget>(serde_json::json!({
                "kind": "browse", "root_id": "root-123", "path": "repo", "extra": true
            }))
            .is_err()
        );
        let config: Config = toml::from_str("[hub]\nlaunch_roots = []\n").unwrap();
        assert_eq!(config.hub.unwrap().launch_roots, Some(vec![]));
    }

    #[test]
    fn missing_configured_root_is_skipped_and_known_projects_remain() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, main, _linked) = fixture();
        let protected = env.home().join("Documents/old");
        fs::create_dir_all(&protected).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&protected, env.home().join("Petrastella")).unwrap();
            assert_eq!(configured_launch_roots().unwrap().is_empty(), cfg!(target_os = "macos"));
        }
        let missing = temp.path().join("MISSING");
        let roots = launch_roots_from_paths(
            env.home(),
            vec![
                "~/Documents/old".into(),
                missing.to_string_lossy().into_owned(),
                temp.path().to_string_lossy().into_owned(),
            ],
        );
        assert_eq!(roots.iter().any(|root| root.path == protected), !cfg!(target_os = "macos"));
        assert!(roots.iter().any(|root| root.path == temp.path()));
        assert!(!roots.iter().any(|root| root.path == missing));
        let now = Utc::now();
        let projects = projects_from_rows(
            vec![KnownRepo {
                path: main.clone(),
                first_seen_at: now,
                last_touched_at: now,
                touch_count: 1,
            }],
            &[],
            false,
        ).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].path, main);
    }

    #[test]
    fn browse_filters_files_before_sorting_and_truncating_directories() {
        let temp = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
        for index in 0..150 {
            fs::write(temp.path().join(format!("file-{index:03}")), b"fixture").unwrap();
        }
        let repo = temp.path().join("repo-after-files");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init"]);
        let root = BrowseRoot {
            id: stable_id("root", temp.path()),
            name: "root".into(),
            path: temp.path().to_path_buf(),
        };
        let result = browse_in(root, "").unwrap();
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].name, "repo-after-files");
        assert!(result.entries[0].launchable);
        assert!(!result.truncated);
    }

    #[test]
    fn unreadable_host_config_disables_browse_without_an_error() {
        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            let host = home.join(".cas");
            fs::create_dir_all(&host).unwrap();
            fs::write(host.join("config.toml"), "[hub\ninvalid toml").unwrap();
            assert!(configured_launch_roots().unwrap().is_empty());
        });
    }
}
