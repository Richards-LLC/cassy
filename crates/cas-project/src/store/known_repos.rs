//! Host-scoped repo registry helpers.
//!
//! Thin glue between callers (`cas init`, factory daemon startup, MCP server
//! startup, the `cas known-repos ...` subcommand) and [`SqliteKnownRepoStore`]
//! in `cas-store`. Resolves the host `~/.cas/` directory and exposes
//! non-fatal `register_repo` + a fallible bootstrap that callers on the
//! init path can invoke once to install the schema via the migration
//! machinery.
//!
//! **Schema install is single-site.** Only [`ensure_host_schema`] runs
//! DDL, and it records the m199 migration in `cas_migrations` so the
//! runner stays in sync. Hot-path callers (factory daemon boot, MCP serve
//! boot) open the store without DDL; if the host was never `cas init`'d,
//! the upsert fails silently and the registry stays empty — intended,
//! because a host that has never run `cas init` has nothing to sweep.
//!
//! **Why `dirs::home_dir().join(".cas")` instead of `global_cas_dir()`:**
//! the latter resolves to `~/.config/cas` on Linux / `Application Support`
//! on macOS, which is **not** where the live host Cassy state actually lives
//! (sessions, logs, the factory sockets — all under `~/.cas`). Spike A
//! deferred reconciling that inconsistency; this module picks the de-facto
//! root per `ui/factory/session.rs:22-26`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use crate::bounded_process::Command;

use rusqlite::params;
use tracing::{debug, warn};

use crate::migration::ensure_migrations_table;
use crate::migration::migrations::{m199_known_repos, m214_known_repo_bindings};
use crate::store::{KnownRepoStore, SqliteKnownRepoStore};

/// Resolve the host-level `~/.cas/` directory. Falls back to `.cas/` under
/// the current directory if the user's home directory cannot be determined,
/// which should only happen in severely sandboxed test environments.
pub fn host_cas_dir() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    if let Some(protected_home) = std::env::var_os("CAS_TEST_PROTECTED_HOME")
        && home == PathBuf::from(&protected_home)
    {
        panic!(
            "test subprocess resolved the protected host HOME at {}; configure the spawned cas command with an isolated HOME",
            home.display()
        );
    }
    home.join(".cas")
}

/// `~/.cas/scratch` — the disk-backed home for disposable roots.
pub fn scratch_root_base() -> PathBuf {
    host_cas_dir().join("scratch")
}

/// The on-disk state of one path registered in the host known-repos registry.
///
/// A live directory without `.cas/` is not a missing root: it is a path that
/// an operator can initialize or explicitly forget. Keeping this distinction
/// in one predicate prevents doctor and `known-repos prune-missing` from
/// disagreeing about what is safe to remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownRepoState {
    /// The registered root is a directory with a Cassy store directory.
    Ready,
    /// The registered root is gone (or is no longer a directory).
    MissingRoot,
    /// The registered root is still a directory, but has no `.cas/` store.
    MissingStore,
}

/// Classify a registered root for host diagnostics and safe pruning.
pub fn classify_known_repo(path: &Path) -> KnownRepoState {
    if !path.is_dir() {
        KnownRepoState::MissingRoot
    } else if !path.join(".cas").is_dir() {
        KnownRepoState::MissingStore
    } else {
        KnownRepoState::Ready
    }
}

/// Install the known-repo registry and host-local binding schemas on
/// `~/.cas/cas.db`, recording both migrations so the normal runner does not
/// see them as pending on the next run.
///
/// This is the **only** code path that issues DDL against the host DB. Safe to
/// call multiple times — both migrations use idempotent table/index creation,
/// and already-recorded migration IDs are skipped.
///
/// Intended callers: `cas init` (once per repo, via `init_cas_dir`), the
/// `cas known-repos` subcommand itself, and release delivery's root listing
/// (`cas release installed` and `published`, cas-6b73). Hot startup paths (MCP serve,
/// factory daemon boot) MUST NOT call this — those only upsert.
pub fn ensure_host_schema() -> anyhow::Result<()> {
    let cas_dir = host_cas_dir();
    std::fs::create_dir_all(&cas_dir)?;
    let db_path = cas_dir.join("cas.db");
    let conn = cas_store::shared_db::shared_connection(&db_path)?;
    let conn = conn.lock().unwrap_or_else(|p| p.into_inner());

    ensure_migrations_table(&conn)?;

    for migration in [
        &m199_known_repos::MIGRATION,
        &m214_known_repo_bindings::MIGRATION,
    ] {
        let already_recorded: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cas_migrations WHERE id = ?1",
                params![migration.id],
                |row| row.get(0),
            )
            .unwrap_or(0);
        if already_recorded > 0 {
            continue;
        }

        // Detect whether the table already exists (legacy installs created
        // m199 directly before this helper existed). If so, backfill the
        // migration record; otherwise apply the migration properly.
        let detect_query = migration
            .detect
            .expect("host known-repo migrations must have detect queries");
        let schema_exists: i64 = conn
            .query_row(detect_query, [], |row| row.get(0))
            .unwrap_or(0);
        if schema_exists == 0 {
            for sql in migration.up {
                conn.execute(sql, [])?;
            }
        }

        let ts = if schema_exists > 0 {
            "BOOTSTRAP".to_string()
        } else {
            chrono::Utc::now().to_rfc3339()
        };
        conn.execute(
            "INSERT OR IGNORE INTO cas_migrations (id, name, subsystem, applied_at) \
             VALUES (?1, ?2, ?3, ?4)",
            params![
                migration.id,
                migration.name,
                migration.subsystem.as_str(),
                ts
            ],
        )?;
    }
    Ok(())
}

/// Open the host-scoped [`SqliteKnownRepoStore`] **without** running DDL.
///
/// Intended for hot startup paths and read-only callers. On a host that has
/// never been `cas init`'d, the `known_repos` table will be absent and any
/// subsequent `upsert`/`list` call will fail. Callers use the non-fatal
/// [`register_repo`] wrapper which swallows those errors; strict callers
/// (the `cas known-repos` subcommand) run [`ensure_host_schema`] first.
pub fn open_host_known_repo_store() -> anyhow::Result<SqliteKnownRepoStore> {
    let cas_dir = host_cas_dir();
    // Create dir even for the no-DDL path so the DB file has a place to
    // live the first time a factory worker tries to register. If the dir
    // already exists this is a no-op.
    std::fs::create_dir_all(&cas_dir)?;
    let store = SqliteKnownRepoStore::open(&cas_dir)?;
    Ok(store)
}

/// Delete one stored spelling without canonicalizing it first. Legacy rows can
/// contain symlink aliases that `KnownRepoStore::forget` would resolve to the
/// keeper's path instead of deleting the alias itself.
pub fn forget_known_repo_row_exact(path: &Path) -> anyhow::Result<usize> {
    let db_path = host_cas_dir().join("cas.db");
    let conn = cas_store::shared_db::shared_connection(&db_path)?;
    let conn = conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok(conn.execute(
        "DELETE FROM known_repos WHERE path = ?1",
        params![path.to_string_lossy().to_string()],
    )?)
}

/// Why a path is disposable by construction for host-wide discovery.
///
/// These paths may still be registered because local startup and explicit
/// bindings need a complete host registry. Update discovery and cloud-facing
/// sweeps apply this classification before acting on registered roots.
///
/// ROOT CAUSE this exists for (cas-647c): every registry row is treated as a
/// live host project by the sweep and doctor surfaces. A closed violet
/// task copied a whole CAS root to `~/.cas/artifacts/cas-1bfb/fresh-proxy` as
/// an isolated proxy-health fixture and ran `cas serve` inside it, which
/// auto-registered the copy. `cas doctor` then opened the fixture's 10-table
/// database, found no `tasks`, and reported a project DB that "could NOT be
/// read" — an amber row with no command that cleared it, because the path
/// still existed so `prune-missing` would not remove it.
///
/// All three classes below are normally *copies* of a project created and
/// abandoned by tooling, not checkouts an operator works in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrySkip {
    /// A container, subdirectory of a repository, or unpinned ordinary folder.
    NotProjectRoot(PathBuf),
    /// Archived projects are never part of the live host registry.
    Archive(PathBuf),
    /// Under the resolved `[factory] artifacts_root`.
    Artifacts(PathBuf),
    /// Under `~/.cas/scratch`, the sanctioned home for disposable roots.
    Scratch(PathBuf),
    /// Any initialized project root below a system temporary directory.
    Temp(PathBuf),
    /// A `.cas` below another registered project's durable artifact tree.
    NestedArtifacts {
        project: PathBuf,
        artifacts: PathBuf,
    },
    /// An initialized store whose identity would be derived only from its
    /// containing folder. Such roots are usually container directories or
    /// copied fixtures, not operator-owned projects.
    BareFolderIdentity(PathBuf),
}

impl RegistrySkip {
    /// The disposable root the path was matched against.
    pub fn base(&self) -> &Path {
        match self {
            Self::Artifacts(base)
            | Self::Scratch(base)
            | Self::Temp(base)
            | Self::NotProjectRoot(base)
            | Self::Archive(base) => base,
            Self::NestedArtifacts { artifacts, .. } => artifacts,
            Self::BareFolderIdentity(path) => path,
        }
    }

    /// Operator-readable justification, always naming the base it matched so
    /// the decision can be checked rather than trusted.
    pub fn reason(&self) -> String {
        match self {
            Self::NotProjectRoot(path) => format!(
                "{} is neither a git top level nor pinned by .cas/config.toml [project] canonical_id",
                path.display()
            ),
            Self::Archive(path) => format!("{} is below ~/Archive", path.display()),
            Self::Artifacts(base) => format!(
                "below the configured [factory] artifacts_root {}",
                base.display()
            ),
            Self::Scratch(base) => format!("below the scratch root {}", base.display()),
            Self::Temp(base) => format!("a disposable temp root at {}", base.display()),
            Self::NestedArtifacts { project, artifacts } => format!(
                "below registered project {}'s artifacts directory {}",
                project.display(),
                artifacts.display()
            ),
            Self::BareFolderIdentity(path) => format!(
                "{} has no [project] canonical_id pin and no git origin remote, so its cloud identity would be a bare folder name",
                path.display()
            ),
        }
    }
}

/// Classify `repo_path` against the disposable roots. `None` means it is an
/// ordinary project checkout and may be registered.
///
/// Paths are compared in both their literal and canonical spellings, in both
/// directions, so a symlinked platform temp dir (macOS `/var` ->
/// `/private/var`) and a not-yet-created path both classify correctly.
pub fn registry_skip(repo_path: &Path) -> Option<RegistrySkip> {
    let candidates = path_spellings(repo_path);

    if let Some(home) = dirs::home_dir()
        && let Some(base) = matching_base(&candidates, &home.join("Archive"))
    {
        return Some(RegistrySkip::Archive(base));
    }

    for root in artifacts_roots(repo_path) {
        if let Some(base) = matching_base(&candidates, &root) {
            return Some(RegistrySkip::Artifacts(base));
        }
    }
    if let Some(base) = matching_base(&candidates, &scratch_root_base()) {
        return Some(RegistrySkip::Scratch(base));
    }
    if let Some(skip) = temp_root(&candidates) {
        return Some(skip);
    }
    if !is_project_root(repo_path) {
        return Some(RegistrySkip::NotProjectRoot(repo_path.to_path_buf()));
    }
    None
}

/// A project is an exact Git worktree root or has an explicit local identity
/// pin. `git -C` alone is insufficient: it also succeeds in ordinary folders
/// inside a parent checkout.
pub fn is_project_root(dir: &Path) -> bool {
    if !dir.is_dir() || is_under_home_archive(dir) {
        return false;
    }
    if crate::cloud::canonical_id_from_config_toml(&dir.join(".cas")).is_some() {
        return true;
    }
    git_project_root(dir)
}

/// Local repository probes never need the host's tokens, agent socket or Git overrides.
pub(crate) fn local_git_probe(dir: &Path) -> Command {
    let mut git = Command::new("git");
    git.env_clear()
        .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["-c", "core.fsmonitor=false", "-C"]).arg(dir);
    if let Some(home) = dirs::home_dir() {
        git.env("HOME", home);
    }
    git
}

/// Discovery must not leave an unbounded Git child behind a timed-out read.
pub fn git_project_root(dir: &Path) -> bool {
    use crate::bounded_process::{Deadline, run_command};
    use std::time::Duration;
    let budget = Duration::from_secs(1);
    let Ok(output) = run_command(
        local_git_probe(dir).args(["rev-parse", "--show-toplevel"]),
        Deadline::after(budget),
        budget,
    ) else {
        return false;
    };
    output.status.success()
        && String::from_utf8(output.stdout)
            .ok()
            .map(|root| canonical_path(Path::new(root.trim())) == canonical_path(dir))
            .unwrap_or(false)
}

fn is_under_home_archive(dir: &Path) -> bool {
    dirs::home_dir().is_some_and(|home| {
        let candidates = path_spellings(dir);
        matching_base(&candidates, &home.join("Archive")).is_some()
    })
}

/// Classify a registry path with the additional rule that an initialized
/// `.cas` below another registered project's artifact directory is not itself
/// a project. The parent list is supplied by the caller so this remains
/// deterministic and does not recursively read the host registry.
pub fn registry_skip_for_known_roots(
    repo_path: &Path,
    known_roots: &[PathBuf],
) -> Option<RegistrySkip> {
    let skip = registry_skip(repo_path);
    if skip.is_some() && !matches!(&skip, Some(RegistrySkip::NotProjectRoot(_))) {
        return skip;
    }
    let roots = known_roots
        .iter()
        .map(|project| {
            let project = canonical_path(project);
            let artifacts = path_spellings(&project.join(".cas/artifacts"));
            (project, artifacts)
        })
        .collect::<Vec<_>>();
    registry_skip_for_observed_roots(skip, &path_spellings(repo_path), &roots)
}

/// The same ownership rule, using already-observed path spellings. Host-wide
/// discovery must not reopen every other known root while inspecting one.
pub fn registry_skip_for_observed_roots(
    skip: Option<RegistrySkip>,
    candidate: &[PathBuf],
    roots: &[(PathBuf, Vec<PathBuf>)],
) -> Option<RegistrySkip> {
    if skip.is_some() && !matches!(&skip, Some(RegistrySkip::NotProjectRoot(_))) {
        return skip;
    }
    for (project, artifacts) in roots {
        if candidate.iter().any(|path| {
            artifacts
                .iter()
                .any(|base| path.starts_with(base) && path != base)
        }) {
            return Some(RegistrySkip::NestedArtifacts {
                project: project.clone(),
                artifacts: project.join(".cas/artifacts"),
            });
        }
    }
    skip
}

/// Every artifacts root this process could plausibly mean: the default
/// (`~/.cas/artifacts`), whatever the candidate's own `.cas/config.toml`
/// declares (an artifacts copy carries the config it was copied from), and
/// whatever the ambient project store declares. Registering is rare enough
/// that checking all three is cheaper than being wrong.
fn artifacts_roots(repo_path: &Path) -> Vec<PathBuf> {
    let mut configured: Vec<Option<String>> = vec![None];
    let mut candidate_roots = vec![repo_path.join(".cas")];
    if let Ok(ambient) = crate::store::detect::find_cas_root() {
        candidate_roots.push(ambient);
    }
    for cas_dir in candidate_roots {
        if let Ok(config) = crate::config::Config::load(&cas_dir) {
            let value = config.factory().artifacts_root;
            if value.is_some() && !configured.contains(&value) {
                configured.push(value);
            }
        }
    }
    let mut roots = Vec::new();
    for value in configured {
        let root = crate::config::resolved_factory_artifacts_root(value.as_deref());
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// Literal and canonical spellings of one path, deduplicated.
fn path_spellings(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    if let Ok(canonical) = path.canonicalize()
        && canonical != out[0]
    {
        out.push(canonical);
    }
    out
}

/// The base, if any spelling of the candidate lies at or below any spelling of
/// it. Returns the base's literal spelling so the logged reason matches what
/// the operator configured.
fn matching_base(candidates: &[PathBuf], base: &Path) -> Option<PathBuf> {
    path_spellings(base)
        .into_iter()
        .any(|spelling| candidates.iter().any(|c| c.starts_with(&spelling)))
        .then(|| base.to_path_buf())
}

/// Any directory under the system temporary roots is disposable for host-wide
/// discovery. A temp checkout can still be used explicitly as the current
/// project, but it must never be swept merely because a scan found it.
fn temp_root(candidates: &[PathBuf]) -> Option<RegistrySkip> {
    for base in path_spellings(&std::env::temp_dir()) {
        for candidate in candidates {
            let Ok(rest) = candidate.strip_prefix(&base) else {
                continue;
            };
            if rest.components().next().is_some() {
                return Some(RegistrySkip::Temp(base.to_path_buf()));
            }
        }
    }
    // `std::env::temp_dir()` is normally `/tmp`; include the explicit macOS
    // spelling and `/var/tmp` because discovery is also used on remote hosts.
    for base in [
        Path::new("/tmp"),
        Path::new("/var/tmp"),
        Path::new("/private/tmp"),
        Path::new("/private/var/tmp"),
    ] {
        for candidate in candidates {
            if candidate.starts_with(base) && candidate != base {
                return Some(RegistrySkip::Temp(base.to_path_buf()));
            }
        }
    }
    None
}

fn canonical_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

// A loaded test host can hold a healthy read past the shipped budget, so unit
// tests in any crate get room and mark stalled paths in `READS` themselves.
fn registry_scan_budget() -> Duration {
    Duration::from_secs(if crate::in_unit_test_process() { 120 } else { 1 })
}

fn registry_row_budget() -> Duration {
    Duration::from_millis(if crate::in_unit_test_process() { 30_000 } else { 100 })
}

/// Paths with an unfinished reader, and when each one's caller gives up on it.
static READS: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());

/// Check every prefix before touching it, including the target of each
/// symlink. Call inside the read deadline: even lstat can block on a mount.
pub fn privacy_protected(path: &Path) -> bool {
    privacy_decision(path).unwrap_or(true)
}

// Only an affirmative policy decision permits skipping a sibling config.
// Failed metadata reads and unresolved link chains leave ownership unknown.
fn privacy_decision(path: &Path) -> Option<bool> {
    use std::path::Component;

    if !cfg!(target_os = "macos") {
        return Some(false);
    }
    let home = dirs::home_dir()?;
    let mut pending = std::path::absolute(path).ok()?;
    let homes: Vec<_> = path_spellings(&home)
        .iter()
        .map(|home| PathBuf::from(home.as_os_str().to_ascii_lowercase()))
        .collect();
    let protected = |path: &Path| {
        let path = path.as_os_str().to_ascii_lowercase();
        homes.iter().any(|home| {
            let Ok(relative) = Path::new(&path).strip_prefix(home) else {
                return false;
            };
            [
                "documents",
                "desktop",
                "downloads",
                "library/mobile documents",
                "library/cloudstorage",
                "library/mail",
                "library/messages",
                ".trash",
            ]
            .iter()
            .any(|folder| relative.starts_with(folder))
        })
    };

    'links: for _ in 0..=32 {
        if protected(&pending) {
            return Some(true);
        }
        let mut prefix = PathBuf::new();
        let mut components = pending.components();
        while let Some(component) = components.next() {
            match component {
                Component::ParentDir => {
                    prefix.pop();
                }
                Component::Normal(name) => {
                    prefix.push(name);
                    if protected(&prefix) {
                        return Some(true);
                    }
                    match std::fs::symlink_metadata(&prefix) {
                        Ok(meta) if meta.is_symlink() => {
                            let target = std::fs::read_link(&prefix).ok()?;
                            prefix.pop();
                            pending = prefix.join(target).join(components.as_path());
                            continue 'links;
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => return None,
                    }
                }
                _ => prefix.push(component),
            }
        }
        return Some(false);
    }
    None
}

enum RegistryProbe<T> {
    Protected,
    Read(T),
}

impl<T> RegistryProbe<T> {
    fn value(self) -> Option<T> {
        match self {
            Self::Read(value) => Some(value),
            Self::Protected => None,
        }
    }
}

/// Bound read-only filesystem work, including the first syscall. Each
/// expired path stays quarantined until its uncancellable reader exits.
pub fn bounded_registry_read<T: Send + 'static>(
    path: &Path,
    deadline: Instant,
    read: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<T> {
    bounded_registry_probe(path, deadline, read)?.value()
}

fn bounded_registry_probe<T: Send + 'static>(
    path: &Path,
    deadline: Instant,
    read: impl FnOnce(&Path) -> T + Send + 'static,
) -> Option<RegistryProbe<T>> {
    use std::sync::{Condvar, mpsc};

    const MAX_ACTIVE: usize = 16;
    static FINISHED: Condvar = Condvar::new();
    struct Slot(PathBuf);
    impl Drop for Slot {
        fn drop(&mut self) {
            if let Ok(mut reads) = READS.lock() {
                reads.remove(&self.0);
                FINISHED.notify_all();
            }
        }
    }

    let slot = {
        let mut reads = READS.lock().ok()?;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let Some(&until) = reads.get(path) else {
                if reads.values().filter(|&&end| end > now).count() >= MAX_ACTIVE {
                    return None;
                }
                break;
            };
            if until <= now {
                return None;
            }
            let wait = until.min(deadline).saturating_duration_since(now);
            (reads, _) = FINISHED.wait_timeout(reads, wait).ok()?;
        }
        reads.insert(path.to_owned(), deadline);
        Slot(path.to_owned())
    };
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let value = match privacy_decision(&slot.0) {
                Some(true) => RegistryProbe::Protected,
                Some(false) => RegistryProbe::Read(read(&slot.0)),
                None => return,
            };
            drop(slot);
            let _ = tx.send(value);
        })
        .ok()?;
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}

/// Probe independent paths in registry order. Limit each wait to a share of
/// the remaining scan so a run of stalled paths cannot spend the whole budget.
pub fn scan_registry_paths<T: Send + 'static>(
    paths: &[PathBuf],
    deadline: Instant,
    read: impl Fn(&Path) -> T + Copy + Send + Sync + 'static,
) -> Vec<Option<T>> {
    scan_registry_probes(paths, deadline, read)
        .into_iter()
        .map(|probe| probe.and_then(RegistryProbe::value))
        .collect()
}

fn scan_registry_probes<T: Send + 'static>(
    paths: &[PathBuf],
    deadline: Instant,
    read: impl Fn(&Path) -> T + Copy + Send + Sync + 'static,
) -> Vec<Option<RegistryProbe<T>>> {
    use rayon::prelude::*;

    const READERS: usize = 8;
    if paths.is_empty() {
        return Vec::new();
    }
    let batches = paths.len().div_ceil(READERS) as u32;
    let budget = registry_row_budget().min(
        deadline.saturating_duration_since(Instant::now()) / (batches + 1),
    );
    let probe = |path: &PathBuf| {
        bounded_registry_probe(path, deadline.min(Instant::now() + budget), read)
    };
    if paths.len() == 1 {
        return vec![probe(&paths[0])];
    }
    match rayon::ThreadPoolBuilder::new()
        .num_threads(paths.len().min(READERS))
        .build()
    {
        Ok(pool) => pool.install(|| paths.par_iter().map(probe).collect()),
        Err(_) => paths.iter().map(|_| None).collect(),
    }
}

/// Run `test` while each path's reader has expired without exiting, so every
/// competing read gives the path up at once and no test waits on the clock.
#[cfg(any(test, feature = "test-support"))]
pub fn with_stalled_registry_reads(paths: impl IntoIterator<Item = PathBuf>, test: impl FnOnce()) {
    let paths: Vec<_> = paths.into_iter().collect();
    let expired = Instant::now();
    READS.lock().unwrap().extend(paths.iter().map(|path| (path.clone(), expired)));
    test();
    READS.lock().unwrap().retain(|path, _| !paths.contains(path));
}

/// Register `repo_path` in the host registry.
///
/// **Non-fatal by design.** Every known call site is a best-effort upsert on
/// a startup hot path (`cas init`, factory daemon boot, MCP server boot);
/// losing the upsert must not break the primary operation. Failures are
/// logged at `warn!` and swallowed. If callers need a fatal variant, use
/// [`open_host_known_repo_store`] + [`KnownRepoStore::upsert`] directly.
pub fn register_repo(repo_path: &Path) {
    match register_repo_strict(repo_path) {
        Ok(Registration::Registered) => {
            debug!(path = %repo_path.display(), "registered repo in host known_repos");
        }
        Ok(Registration::SkippedScratch { .. }) => {}
        Err(e) => warn!(
            path = %repo_path.display(),
            error = %e,
            "failed to register repo in host known_repos registry (non-fatal)",
        ),
    }
}

/// What [`register_repo_strict`] did with a project root that passed its checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    Registered,
    /// The repo is a throwaway checkout under this scratch root; no row was written.
    SkippedScratch {
        root: PathBuf,
    },
}

/// Fallible variant of [`register_repo`]. Use this when you actually want
/// to propagate the error (e.g. a CLI `cas known-repos add` explicitly run
/// by the user). Note: does NOT install schema — run
/// [`ensure_host_schema`] first if the caller is the bootstrap site.
/// Registration requires a real project root. Discovery applies its additional
/// disposable-root policy when it sweeps the registry.
///
/// A repo under a scratch root is a throwaway checkout, so it is not recorded
/// (`Ok(Registration::SkippedScratch)`, no row). Rows recorded under one before this guard existed are
/// forgotten here, which is the one-time prune.
pub fn register_repo_strict(repo_path: &Path) -> anyhow::Result<Registration> {
    anyhow::ensure!(
        is_project_root(repo_path),
        "{} is not a project root (git top level or pinned canonical_id), or is below ~/Archive",
        repo_path.display()
    );
    let store = open_host_known_repo_store()?;
    let rows = store.list()?;
    let scratch = host_scratch_roots(&rows)?;
    let deadline = Instant::now() + registry_scan_budget();
    let (stale, rows): (Vec<_>, Vec<_>) = rows.into_iter().partition(|row| {
        let until = deadline.min(Instant::now() + registry_row_budget());
        scratch.iter().any(|base| row.path.starts_with(base))
            && (!cfg!(target_os = "macos")
                || bounded_registry_read(&row.path, until, |_| ()).is_some())
    });
    for row in &stale {
        forget_known_repo_row_exact(&row.path)?;
    }
    if let Some(base) = scratch_root_of(&scratch, repo_path) {
        debug!(
            path = %repo_path.display(),
            scratch = %base.display(),
            "not registering a scratch repo",
        );
        return Ok(Registration::SkippedScratch { root: base });
    }
    store.upsert(&registered_path_for_inode(repo_path, &rows))?;
    Ok(Registration::Registered)
}

/// Registry writes need every applicable scratch root to rule out disposable checkouts.
pub fn host_scratch_roots(registered: &[cas_store::KnownRepo]) -> anyhow::Result<Vec<PathBuf>> {
    let (roots, complete) = scratch_inventory(registered);
    anyhow::ensure!(complete, "scratch root inventory incomplete; registry unchanged");
    Ok(roots)
}

fn scratch_inventory(registered: &[cas_store::KnownRepo]) -> (Vec<PathBuf>, bool) {
    let deadline = Instant::now() + registry_scan_budget();
    let home = dirs::home_dir();
    let mut roots = vec![scratch_root_base()];
    let mut complete = true;
    let configs: Vec<_> = std::iter::once(host_cas_dir().join("config.toml"))
        .chain(registered.iter().map(|repo| repo.path.join(".cas/config.toml")))
        .collect();
    let probes = scan_registry_probes(&configs, deadline, |path| {
        match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(toml::Table::new()),
            Ok(md) if md.is_file() => {}
            _ => return None,
        }
        let text = std::fs::read_to_string(path).ok()?;
        toml::from_str::<toml::Table>(&text).ok()
    });
    for (index, result) in probes.into_iter().enumerate() {
        let config = match result {
            Some(RegistryProbe::Protected) if index != 0 => continue, // sibling, never host
            Some(RegistryProbe::Read(Some(config))) => config,
            _ => {
                complete = false;
                continue;
            }
        };
        for section in ["factory", "staging"] {
            let root = cas_types::factory_scratch::parse_scratch_root(
                config
                    .get(section)
                    .and_then(|table| table.get("scratch_root"))
                    .and_then(toml::Value::as_str),
            );
            if let Some(root) = root
                && !home.as_deref().is_some_and(|home| home.starts_with(&root))
                && !roots.contains(&root)
            {
                roots.push(root);
            }
        }
    }
    for result in scan_registry_paths(&roots, deadline, |path| match path.canonicalize() {
        Ok(path) => Some(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(path.to_owned()),
        Err(_) => None,
    }) {
        let Some(canonical) = result.flatten() else {
            complete = false;
            continue;
        };
        if !home.as_deref().is_some_and(|home| home.starts_with(&canonical))
            && !roots.contains(&canonical)
        {
            roots.push(canonical);
        }
    }
    (roots, complete)
}

pub fn scratch_root_of(roots: &[PathBuf], path: &Path) -> Option<PathBuf> {
    let candidates = path_spellings(path);
    roots
        .iter()
        .find(|base| candidates.iter().any(|c| c.starts_with(base)))
        .cloned()
}

/// Retain the first registered spelling of a directory when bind mounts give
/// one inode multiple real paths. Symlinks already collapse via canonicalize.
pub fn registered_path_for_inode(path: &Path, registered: &[cas_store::KnownRepo]) -> PathBuf {
    let canonical = canonical_path(path);
    if registered.iter().any(|repo| repo.path == canonical) {
        return canonical;
    }
    let Some(inode) = project_inode_key(&canonical) else {
        return canonical;
    };
    let paths: Vec<_> = registered.iter().map(|repo| repo.path.clone()).collect();
    let deadline = Instant::now() + registry_scan_budget();
    let matches = scan_registry_paths(&paths, deadline, move |path| {
        project_inode_key(path) == Some(inode)
            && !privacy_protected(&path.join(".cas/config.toml"))
            && is_project_root(path)
    });
    paths.into_iter().zip(matches)
        .find_map(|(path, same)| (same == Some(true)).then_some(path))
        .unwrap_or(canonical)
}

/// Filesystem identity for real-path deduplication across bind mounts.
#[cfg(unix)]
pub fn project_inode_key(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
pub fn project_inode_key(_path: &Path) -> Option<(u64, u64)> {
    None
}

/// Describe a host-registry failure as an infrastructure problem, including
/// bounded local process evidence when SQLite reports lock contention.
pub fn host_registry_write_error(repo_path: &Path, error: &anyhow::Error) -> String {
    let error_text = error.to_string();
    let locked = error_text.contains("database is locked")
        || error_text.contains("database table is locked");
    let db_path = host_cas_dir().join("cas.db");
    let holders = locked
        .then(|| open_holder_pids(&db_path))
        .unwrap_or_default();
    let holder_text = if holders.is_empty() {
        "holding PID could not be identified".to_string()
    } else {
        format!(
            "holding PID{}: {}",
            if holders.len() == 1 { "" } else { "s" },
            holders
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };

    if locked {
        format!(
            "HOST REGISTRY UNAVAILABLE: failed to register {} in {}: {error_text}; {holder_text}. Inspect with `fuser -v {db}` and `ps -o pid,ppid,stat,etime,wchan:20,cmd -p <PID>`; stop the owning worker or send SIGTERM, then SIGKILL only if the orphan remains wedged, and retry.",
            repo_path.display(),
            db_path.display(),
            db = db_path.display(),
        )
    } else {
        format!(
            "HOST REGISTRY UNAVAILABLE: failed to register {} in {}: {error_text}. Check ownership and writability of the host registry, then retry.",
            repo_path.display(),
            db_path.display(),
        )
    }
}

#[cfg(target_os = "linux")]
fn open_holder_pids(db_path: &Path) -> Vec<u32> {
    let db_path = db_path
        .canonicalize()
        .unwrap_or_else(|_| db_path.to_path_buf());
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let shm_path = PathBuf::from(format!("{}-shm", db_path.display()));
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut holders = Vec::new();
    for process in processes.flatten() {
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        let holds_registry = fds.flatten().any(|fd| {
            std::fs::read_link(fd.path())
                .is_ok_and(|target| target == db_path || target == wal_path || target == shm_path)
        });
        if holds_registry {
            holders.push(pid);
        }
    }
    holders.sort_unstable();
    holders.dedup();
    holders
}

#[cfg(not(target_os = "linux"))]
fn open_holder_pids(_db_path: &Path) -> Vec<u32> {
    Vec::new()
}

/// PIDs with the host registry database, WAL, or shared-memory file open.
/// Used by `gc_report` to surface Cassy children that survived their worker.
pub fn host_registry_open_pids() -> Vec<u32> {
    open_holder_pids(&host_cas_dir().join("cas.db"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env_guard::{AmbientEnvRestore, TestEnvGuard, test_env_lock};

    // Serialize the two simulated hosts from the first ambient seed through
    // the last restore. Each seed and the inner guard take test_env_lock separately.
    static AMBIENT_HOST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn registration_fixture() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join(".cas")).unwrap();
        std::fs::write(
            repo.path().join(".cas/config.toml"),
            "[project]\ncanonical_id = \"registry-isolation-sentinel\"\n",
        )
        .unwrap();
        repo
    }

    #[test]
    fn inherited_registry_tripwire_blocks_fixture_registration_cas_88a0() {
        // Model the operator's registry in a disposable HOME. Never open the
        // actual host database, even when exercising the broken fixture.
        let host = tempfile::tempdir().unwrap();
        let host_cas = host.path().join(".cas");
        std::fs::create_dir(&host_cas).unwrap();
        let store = SqliteKnownRepoStore::open(&host_cas).unwrap();
        store.init().unwrap();
        store.upsert(Path::new("/operator/sentinel")).unwrap();
        let before = store.list().unwrap();
        let repo = registration_fixture();
        let _host_lock = AMBIENT_HOST.lock().unwrap_or_else(|e| e.into_inner());
        let _ambient_home = AmbientEnvRestore::set("HOME", host.path());
        let _tripwire = AmbientEnvRestore::set(
            cas_store::shared_db::PROTECTED_DBS_ENV,
            host_cas.join("cas.db"),
        );
        let mut guard = TestEnvGuard::new();
        // CAS_ROOT alone does not isolate the host-scoped known-repo writer.
        guard.set("CAS_ROOT", repo.path().join(".cas"));
        let result = std::panic::catch_unwind(|| {
            crate::store::known_repos::register_repo(repo.path());
        });
        assert_eq!(
            store.list().unwrap(),
            before,
            "fixture polluted host known_repos"
        );
        let panic = result.expect_err("nonfatal registration must not swallow the tripwire");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("refusing to open protected database"),
            "{message}"
        );
    }

    #[test]
    fn temp_home_registration_preserves_host_registry_tripwires_cas_88a0() {
        let host = tempfile::tempdir().unwrap();
        let host_cas = host.path().join(".cas");
        std::fs::create_dir(&host_cas).unwrap();
        let store = SqliteKnownRepoStore::open(&host_cas).unwrap();
        store.init().unwrap();
        store.upsert(Path::new("/operator/sentinel")).unwrap();
        let before = store.list().unwrap();
        let repo = registration_fixture();
        let _host_lock = AMBIENT_HOST.lock().unwrap_or_else(|e| e.into_inner());
        let _ambient_home = AmbientEnvRestore::set("HOME", host.path());
        let _protected_home = AmbientEnvRestore::set("CAS_TEST_PROTECTED_HOME", host.path());
        let protected_db = host_cas.join("cas.db");
        let _tripwire =
            AmbientEnvRestore::set(cas_store::shared_db::PROTECTED_DBS_ENV, &protected_db);
        {
            let guard = TestEnvGuard::temp_home();
            crate::store::known_repos::ensure_host_schema().unwrap();
            crate::store::known_repos::register_repo_strict(repo.path()).unwrap();
            let isolated = crate::store::known_repos::open_host_known_repo_store().unwrap();
            let rows = isolated.list().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].path, repo.path().canonicalize().unwrap());
            assert_eq!(rows[0].touch_count, 1);
            assert_eq!(
                crate::store::known_repos::host_cas_dir(),
                guard.home().join(".cas")
            );
            assert_eq!(store.list().unwrap(), before);
            assert_eq!(
                std::env::var_os(cas_store::shared_db::PROTECTED_DBS_ENV),
                Some(protected_db.clone().into_os_string())
            );
            assert_eq!(
                std::env::var_os("CAS_TEST_PROTECTED_HOME"),
                Some(host.path().as_os_str().to_owned())
            );
        }
        // Other temp_home tests can run once the inner guard releases its lock.
        let _observer = test_env_lock();
        assert_eq!(
            std::env::var_os("HOME"),
            Some(host.path().as_os_str().to_owned())
        );
        assert_eq!(
            std::env::var_os(cas_store::shared_db::PROTECTED_DBS_ENV),
            Some(protected_db.into_os_string())
        );
    }

    #[test]
    fn host_cas_dir_follows_home() {
        TestEnvGuard::run_with_temp_home(|home| {
            let resolved = host_cas_dir();
            assert_eq!(resolved, home.join(".cas"));
        });
    }

    #[test]
    #[should_panic(expected = "test subprocess resolved the protected host HOME")]
    fn host_cas_dir_guard_rejects_protected_test_home() {
        let mut guard = TestEnvGuard::temp_home();
        let protected_home = guard.home().to_path_buf();
        guard.set("CAS_TEST_PROTECTED_HOME", &protected_home);

        let _ = host_cas_dir();
    }

    #[test]
    fn register_repo_strict_creates_host_dir_and_inserts() {
        TestEnvGuard::run_with_temp_home(|home| {
            let external =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let repo = external.path().join("myproject");
            std::fs::create_dir_all(repo.join(".cas")).unwrap();
            std::fs::write(
                repo.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"myproject\"\n",
            )
            .unwrap();

            // Bootstrap schema first — mirrors the `cas init` contract.
            ensure_host_schema().unwrap();
            register_repo_strict(&repo).unwrap();

            let store = open_host_known_repo_store().unwrap();
            let list = store.list().unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].path, repo.canonicalize().unwrap());
            assert!(home.join(".cas/cas.db").exists());
        });
    }

    #[test]
    fn register_repo_is_non_fatal_on_missing_schema() {
        // Pre-schema: register_repo must NOT panic and must NOT abort;
        // the warn-and-swallow contract is what the hot boot path depends on.
        TestEnvGuard::run_with_temp_home(|_| {
            let external =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let repo = external.path().join("pre-init-repo");
            std::fs::create_dir_all(repo.join(".cas")).unwrap();
            std::fs::write(
                repo.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"pre-init\"\n",
            )
            .unwrap();
            // Schema intentionally not installed.
            register_repo(&repo); // expect no panic, no abort
        });
    }

    #[test]
    fn locked_registry_error_names_holder_pid_and_is_not_input_rejection() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let db_path = home.join(".cas/cas.db");
            let _open_holder = rusqlite::Connection::open(&db_path).unwrap();
            let repo = home.join("repo");
            let message = host_registry_write_error(
                &repo,
                &anyhow::anyhow!("database error: database is locked"),
            );

            assert!(message.starts_with("HOST REGISTRY UNAVAILABLE:"));
            #[cfg(target_os = "linux")]
            assert!(message.contains(&format!("holding PID: {}", std::process::id())));
            assert!(message.contains("fuser -v"));
        });
    }

    /// cas-647c: the measured incident. A closed violet task copied a CAS
    /// root to `~/.cas/artifacts/cas-1bfb/fresh-proxy` as a proxy-health
    /// fixture and ran `cas serve` inside it, which auto-registered the copy as
    /// a host project. `cas doctor` then opened its 10-table database, found no
    /// `tasks`, and warned about a project DB that "could NOT be read" — with
    /// no command that cleared it, because the path existed so `prune-missing`
    /// refused to touch it.
    #[test]
    fn registration_rejects_unpinned_container_and_artifact_copy() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let fixture = home.join(".cas/artifacts/cas-1bfb/fresh-proxy");
            std::fs::create_dir_all(fixture.join(".cas")).unwrap();
            let external =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let real = external.path().join("myproject");
            std::fs::create_dir_all(real.join(".cas")).unwrap();
            std::fs::write(
                real.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"myproject\"\n",
            )
            .unwrap();

            register_repo(&fixture);
            register_repo_strict(&real).unwrap();

            let paths: Vec<PathBuf> = open_host_known_repo_store()
                .unwrap()
                .list()
                .unwrap()
                .into_iter()
                .map(|repo| repo.path)
                .collect();
            assert_eq!(paths.len(), 1);
            assert!(!paths.contains(&fixture.canonicalize().unwrap()));
            assert!(paths.contains(&real.canonicalize().unwrap()));
            assert!(matches!(
                registry_skip(&fixture),
                Some(RegistrySkip::Artifacts(_))
            ));
            // A real pinned project may still be excluded from discovery when
            // this test binary runs beneath a disposable temp root.
            assert!(matches!(
                registry_skip(&real),
                None | Some(RegistrySkip::Temp(_))
            ));
        });
    }

    /// Local registration is intentionally independent from the discovery
    /// guard. Explicitly registered roots remain visible in known_repos so
    /// local startup and binding flows can resolve them; update discovery
    /// applies `registry_skip_for_known_roots` when it sweeps the registry.
    #[test]
    fn register_repo_strict_rejects_unpinned_scratch_root() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let scratch = home.join(".cas/scratch/fresh-proxy");
            std::fs::create_dir_all(scratch.join(".cas")).unwrap();

            assert!(register_repo_strict(&scratch).is_err());

            let store = open_host_known_repo_store().unwrap();
            assert_eq!(store.count().unwrap(), 0);
            assert!(matches!(
                registry_skip(&scratch),
                Some(RegistrySkip::Scratch(_))
            ));
            assert!(
                registry_skip(&scratch)
                    .unwrap()
                    .reason()
                    .contains("scratch")
            );
        });
    }

    #[test]
    fn a_stalled_registry_read_does_not_block_a_healthy_sibling() {
        let env = TestEnvGuard::temp_home();
        let dir = env.home();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let stalled = dir.join("stalled");
        std::fs::create_dir(&stalled).unwrap();
        let until = Instant::now() + Duration::from_millis(20);
        assert_eq!(bounded_registry_read(&stalled, until, move |_| blocked.recv().ok()), None);
        let deadline = Instant::now() + Duration::from_secs(2);
        assert_eq!(bounded_registry_read(&stalled, deadline, |_| ()), None);
        assert_eq!(bounded_registry_read(dir, deadline, Path::is_dir), Some(true));
        release.send(()).unwrap();
    }

    #[test]
    fn registration_respects_host_privacy_without_pruning_siblings() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let store = open_host_known_repo_store().unwrap();
            let project = registration_fixture();
            let target = project.path().canonicalize().unwrap();
            for folder in ["Documents", "Desktop", "Downloads"] {
                let sibling = home.join(folder).join("old");
                std::fs::create_dir_all(sibling.join(".cas")).unwrap();
                std::fs::write(
                    sibling.join(".cas/config.toml"),
                    format!("[factory]\nscratch_root = {target:?}\n"),
                )
                .unwrap();
                store.upsert(&sibling).unwrap();
            }
            #[cfg(target_os = "macos")]
            {
                use std::os::unix::fs::symlink;

                let alias = home.join("work/alias");
                let repo = home.join("work/repo");
                std::fs::create_dir_all(repo.join(".cas")).unwrap();
                store.upsert(&alias).unwrap();
                store.upsert(&repo).unwrap();
                symlink("./../Documents/old", &alias).unwrap();
                symlink(
                    home.join("Documents/old/.cas/config.toml"),
                    repo.join(".cas/config.toml"),
                ).unwrap();
                symlink("./repo", home.join("work/accessible")).unwrap();
                assert!(!privacy_protected(&home.join("work/accessible")));
                assert!(privacy_protected(&alias));
                assert!(privacy_protected(&repo.join(".cas/config.toml")));
            }
            register_repo(&target);
            let rows = store.list().unwrap();
            let protected = cfg!(target_os = "macos");
            assert_eq!(rows.len(), if protected { 6 } else { 3 });
            assert_eq!(rows.iter().any(|row| row.path == target), protected);
            assert_eq!(host_scratch_roots(&rows).unwrap().contains(&target), !protected);
        });
    }

    #[test]
    fn registration_skips_scratch_roots_and_forgets_recorded_rows_cas_ad27() {
        TestEnvGuard::run_with_temp_home(|_| {
            ensure_host_schema().unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let scratch = fixtures.path().join("scratch");
            let real = fixtures.path().join("real");
            let throwaway = scratch.join("cas-4602/p1");
            for (repo, config) in [
                (
                    &real,
                    format!(
                        "[project]\ncanonical_id = \"real\"\n[factory]\nscratch_root = {:?}\n",
                        scratch.display().to_string()
                    ),
                ),
                (&throwaway, "[project]\ncanonical_id = \"p1\"\n".to_string()),
            ] {
                std::fs::create_dir_all(repo.join(".cas")).unwrap();
                std::fs::write(repo.join(".cas/config.toml"), config).unwrap();
            }
            let recorded = || -> Vec<PathBuf> {
                let rows = open_host_known_repo_store().unwrap().list().unwrap();
                rows.into_iter().map(|row| row.path).collect()
            };

            register_repo_strict(&real).unwrap();
            register_repo_strict(&throwaway).unwrap();
            assert_eq!(recorded(), [real.canonicalize().unwrap()]);

            open_host_known_repo_store()
                .unwrap()
                .upsert(&throwaway.canonicalize().unwrap())
                .unwrap();
            assert_eq!(recorded().len(), 2);
            register_repo_strict(&real).unwrap();
            assert_eq!(recorded(), [real.canonicalize().unwrap()]);

            let store = open_host_known_repo_store().unwrap();
            let mut stalled = Vec::new();
            for i in 0..10 {
                let repo = fixtures.path().join(format!("slow-{i}"));
                store.upsert(&repo).unwrap();
                stalled.push(repo.join(".cas/config.toml"));
            }
            let rows = store.list().unwrap();
            let unknown = registration_fixture();
            let expect_incomplete = || {
                assert!(register_repo_strict(unknown.path()).is_err());
                let after = recorded();
                assert_eq!(after.len(), rows.len());
                assert!(!after.contains(&unknown.path().canonicalize().unwrap()));
            };
            // Expired readers that never exit: no probe waits on the clock.
            let stall = |paths: &[PathBuf]| {
                let expired = Instant::now();
                READS.lock().unwrap().extend(paths.iter().map(|path| (path.clone(), expired)));
            };
            #[cfg(unix)]
            {
                let alias = fixtures.path().join("alias");
                std::os::unix::fs::symlink(&real, &alias).unwrap();
                let mut spellings = rows.clone();
                spellings.last_mut().unwrap().path = alias.clone();
                let slow: Vec<_> = spellings.iter().take(10).map(|row| row.path.clone()).collect();
                stall(&slow);
                assert_eq!(registered_path_for_inode(&real, &spellings), alias);
            }
            let config = stalled[0].clone();
            stall(&stalled);
            assert!(scratch_inventory(&rows).0.contains(&scratch));
            expect_incomplete();
            READS.lock().unwrap().retain(|path, _| !stalled.contains(path));
            let cas = config.parent().unwrap();
            std::fs::create_dir_all(cas).unwrap();
            std::fs::write(&config, "[factory").unwrap();
            expect_incomplete();
            std::fs::remove_file(&config).unwrap();
            std::fs::remove_dir(cas).unwrap();
            std::fs::write(cas, "not a directory").unwrap();
            expect_incomplete();
        });
    }

    /// A `[factory] artifacts_root` pointed somewhere other than the default
    /// must be honoured — the skip follows configuration, not a hardcoded path.
    #[test]
    fn registry_skip_follows_a_configured_artifacts_root_cas_647c() {
        TestEnvGuard::run_with_temp_home(|home| {
            let artifacts = home.join("durable-artifacts");
            std::fs::create_dir_all(&artifacts).unwrap();
            std::fs::write(
                home.join(".cas/config.toml"),
                format!(
                    "[factory]\nartifacts_root = {:?}\n",
                    artifacts.display().to_string()
                ),
            )
            .unwrap();
            let fixture = artifacts.join("cas-1bfb/fresh-proxy");
            std::fs::create_dir_all(&fixture).unwrap();

            assert!(matches!(
                registry_skip(&fixture),
                Some(RegistrySkip::Artifacts(_))
            ));
            // The default location stays covered too, not replaced.
            assert!(matches!(
                registry_skip(&home.join(".cas/artifacts/cas-9999/copy")),
                Some(RegistrySkip::Artifacts(_))
            ));
        });
    }

    /// Every root under `$TMPDIR` is disposable for host-wide discovery. The
    /// updater must not mistake test/probe/container directories for projects.
    #[test]
    fn registry_skip_names_all_temp_roots_cas_647c() {
        TestEnvGuard::run_with_temp_home(|home| {
            let temp = std::env::temp_dir();
            assert!(matches!(
                registry_skip(&temp.join("cas-probe-comm-1234/root")),
                Some(RegistrySkip::Temp(_))
            ));
            assert!(matches!(
                registry_skip(&temp.join("custom-wt-abcd/erin")),
                Some(RegistrySkip::Temp(_))
            ));
            assert!(matches!(
                registry_skip(&temp.join("ordinary-project")),
                Some(RegistrySkip::Temp(_))
            ));
            // The temp HOME itself is also outside the project registry's
            // intended durable roots.
            assert!(matches!(registry_skip(home), Some(RegistrySkip::Temp(_))));
            assert!(matches!(
                registry_skip(&home.join("myproject")),
                Some(RegistrySkip::Temp(_))
            ));
        });
    }

    #[test]
    fn registry_skip_rejects_bare_folder_identity_and_nested_artifacts() {
        let mut env = TestEnvGuard::temp_home();
        let fixture_parent = crate::test_paths::runtime_fixture_parent();
        // The worker cwd is under `.cas/worktrees`; stop Git at the fixture's
        // parent so `git -C <fixture>/.cas` cannot inherit the checkout's
        // `.git` directory and origin remote.
        env.set("GIT_CEILING_DIRECTORIES", fixture_parent.as_os_str());
        {
            // Keep this fixture outside the temporary HOME and system
            // temporary roots. GIT_CEILING_DIRECTORIES above is the
            // isolation boundary for the enclosing checkout.
            let bare = tempfile::Builder::new()
                .prefix("cas-1d41-bare-")
                .tempdir_in(&fixture_parent)
                .unwrap();
            std::fs::create_dir_all(bare.path().join(".cas")).unwrap();
            assert!(matches!(
                registry_skip(bare.path()),
                Some(RegistrySkip::NotProjectRoot(_))
            ));

            let project = PathBuf::from("/home/u/registered-project");
            let copy = project.join(".cas/artifacts/cas-1d41/container");
            assert!(matches!(
                registry_skip_for_known_roots(&copy, &[project]),
                Some(RegistrySkip::NestedArtifacts { .. })
            ));
        }
    }

    #[test]
    fn project_root_requires_exact_git_top_level_or_pin_and_excludes_archive() {
        TestEnvGuard::run_with_temp_home(|home| {
            let container = home.join("Projects");
            let first = container.join("Accounting");
            let nested = first.join("Roark Realty/2022");
            std::fs::create_dir_all(&nested).unwrap();
            for root in [&first, &nested] {
                assert!(
                    Command::new("git")
                        .arg("init")
                        .arg(root)
                        .output()
                        .unwrap()
                        .status
                        .success()
                );
            }
            assert!(!is_project_root(&container));
            assert!(is_project_root(&first));
            assert!(is_project_root(&nested));
            assert!(!is_project_root(&first.join("Roark Realty")));

            let archive = home.join("Archive/OldProject");
            std::fs::create_dir_all(archive.join(".cas")).unwrap();
            std::fs::write(
                archive.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"old\"\n",
            )
            .unwrap();
            assert!(!is_project_root(&archive));
            assert!(matches!(
                registry_skip(&archive),
                Some(RegistrySkip::Archive(_))
            ));

            ensure_host_schema().unwrap();
            assert!(register_repo_strict(&container).is_err());
            assert!(register_repo_strict(&archive).is_err());
            register_repo_strict(&first).unwrap();
            register_repo_strict(&nested).unwrap();
            assert_eq!(open_host_known_repo_store().unwrap().count().unwrap(), 2);
            assert!(!container.join(".cas").exists());
        });
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_project_registers_once() {
        TestEnvGuard::run_with_temp_home(|home| {
            let project = home.join("Documents/Accounting");
            std::fs::create_dir_all(project.join(".cas")).unwrap();
            std::fs::write(
                project.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"accounting\"\n",
            )
            .unwrap();
            let alias = home.join("Accounting");
            std::os::unix::fs::symlink(&project, &alias).unwrap();
            ensure_host_schema().unwrap();
            register_repo_strict(&project).unwrap();
            register_repo_strict(&alias).unwrap();
            assert_eq!(open_host_known_repo_store().unwrap().count().unwrap(), 1);
        });
    }

    #[test]
    fn ensure_host_schema_records_migration_and_is_idempotent() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            // m199 row must be present.
            let db = home.join(".cas/cas.db");
            let conn = rusqlite::Connection::open(&db).unwrap();
            let id: i64 = conn
                .query_row("SELECT id FROM cas_migrations WHERE id = 199", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(id, 199);
            let binding_id: i64 = conn
                .query_row("SELECT id FROM cas_migrations WHERE id = 214", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(binding_id, 214);

            // Running twice must not double-insert.
            ensure_host_schema().unwrap();
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM cas_migrations WHERE id = 199",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "ensure_host_schema must be idempotent");
        });
    }

    #[test]
    fn ensure_host_schema_backfills_when_table_preexists() {
        // Simulates a host that installed under the pre-fix code which
        // created the table via raw DDL without the migrations row.
        TestEnvGuard::run_with_temp_home(|home| {
            let cas_dir = home.join(".cas");
            std::fs::create_dir_all(&cas_dir).unwrap();
            let db = cas_dir.join("cas.db");
            let conn = rusqlite::Connection::open(&db).unwrap();
            for sql in m199_known_repos::MIGRATION.up {
                conn.execute(sql, []).unwrap();
            }
            drop(conn);
            // Now install the schema via the migration-aware path — it
            // must see the table, NOT re-run the DDL, AND record the row.
            ensure_host_schema().unwrap();
            let conn = rusqlite::Connection::open(&db).unwrap();
            let applied_at: String = conn
                .query_row(
                    "SELECT applied_at FROM cas_migrations WHERE id = 199",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(applied_at, "BOOTSTRAP");
        });
    }

    #[test]
    fn a_slow_registry_read_gets_the_unit_test_budget() {
        use std::time::{Duration, Instant};
        let read = |_: &Path| std::thread::sleep(Duration::from_millis(400));
        let deadline = Instant::now() + Duration::from_secs(20);
        let rows = scan_registry_paths(&["/slow".into()], deadline, read);
        assert_eq!(rows, [Some(())]);
    }
}
