//! Store detection and factory functions
//!
//! Cassy uses project-scoped storage in `./.cas/` directories.
//! Each project requires `cas init` before use.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cas_types::{Event, EventEntityType, EventType};

use super::{
    AgentStore, CodeStore, CommitLinkStore, EntityStore, EventStore, FileChangeStore, LoopStore,
    MarkdownRuleStore, MarkdownStore, PromptQueueStore, PromptStore, ReminderStore, RuleStore,
    SkillStore, SpawnQueueStore, SpecStore, SqliteAgentStore, SqliteCodeStore,
    SqliteCommitLinkStore, SqliteEntityStore, SqliteEventStore, SqliteFileChangeStore,
    SqliteLoopStore, SqlitePromptQueueStore, SqlitePromptStore, SqliteReminderStore,
    SqliteRuleStore, SqliteSkillStore, SqliteSpawnQueueStore, SqliteSpecStore, SqliteStore,
    SqliteSupervisorQueueStore, SqliteTaskStore, SqliteVerificationStore, SqliteWorktreeStore,
    Store, SupervisorQueueStore, TaskStore, VerificationStore, WorktreeStore,
};
use crate::cloud::{CloudConfig, SyncQueue};
use crate::config::Config;
use crate::error::CasError;
use crate::migration::run_migrations;
use crate::store::{SyncingEntryStore, SyncingRuleStore, SyncingSkillStore, SyncingTaskStore};

/// Result type for detect functions (uses CasError for richer error handling)
type Result<T> = std::result::Result<T, CasError>;

/// Type of storage backend
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreType {
    /// Modern SQLite storage
    Sqlite,
    /// Legacy markdown files
    Markdown,
}

/// Check if a project store exists in the current directory tree
pub fn has_project_cas() -> bool {
    find_cas_root().is_ok()
}

/// Find the .cas directory by searching up the directory tree
///
/// Priority order:
/// 1. CAS_ROOT environment variable (if set and valid)
/// 2. Git worktree detection (uses main repo's .cas)
/// 3. Walk up directory tree from cwd
pub fn find_cas_root() -> Result<PathBuf> {
    // 1. Check CAS_ROOT env var first (highest priority)
    // This enables workers in clones to use the main repo's .cas
    if let Ok(cas_root) = cas_core::env_overlay::var("CAS_ROOT") {
        let path = PathBuf::from(&cas_root);
        if path.exists() && path.is_dir() {
            // cas-b69a (GH #157): the override is legitimate but must never be
            // silent — announce it before the caller reads or writes anything.
            if let Ok(cwd) = std::env::current_dir() {
                announce_root_override_once(&path, &cwd);
            }
            return Ok(path);
        }
        // If CAS_ROOT is set but invalid, fall through to other methods
        // (The invalid path will be ignored and we'll try worktree/walk detection)
    }

    // 2. Existing logic: worktree detection, directory walk
    let cwd = std::env::current_dir()?;
    find_cas_root_from(&cwd)
}

/// Whether the process locale can display UTF-8 glyphs and box drawing.
///
/// `LC_ALL` overrides `LC_CTYPE`, which overrides `LANG`; a locale that names
/// no UTF-8 encoding (`C`, `POSIX`, `en_US.ISO-8859-1`) gets ASCII. With no
/// nonempty locale variable, POSIX defaults to C: do not infer UTF-8 from
/// terminal styling support.
pub fn locale_is_utf8() -> bool {
    for key in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            let lower = value.to_ascii_lowercase();
            return lower.contains("utf-8") || lower.contains("utf8");
        }
    }
    false
}

/// Query terminal width, defaulting to 80 columns.
pub fn terminal_width() -> u16 {
    // An explicit COLUMNS override wins so non-TTY consumers (tests, CI
    // captures) can pin the wrap width deterministically.
    if let Some(cols) = std::env::var("COLUMNS")
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .filter(|cols| *cols >= 40)
    {
        return cols;
    }
    crossterm::terminal::size()
        .map(|(cols, _)| cols)
        .unwrap_or(80)
}

/// cas-b69a (GH #157): the notice emitted when `CAS_ROOT` resolves a
/// different store than the caller's location would have.
///
/// ROOT CAUSE this makes visible: `find_cas_root` checks `CAS_ROOT` before the
/// working directory, and nothing said so. During the cas-b129 M3 rehearsal an
/// operator copied the project store to `/tmp`, `cd`'d into the copy and ran the
/// migration — under a factory session `CAS_ROOT` still pointed at the live
/// project, so the "rehearsal" wrote 126 knowledge_pages rows and deleted 11
/// sync_queue rows in production (restored from the tool's own ledger).
///
/// The precedence is deliberately NOT changed: factory workers in clones and
/// worktrees depend on `CAS_ROOT` winning. What changes is that the loser is
/// named out loud.
///
/// Returns `None` when there is nothing to disambiguate: no competing root, or
/// both candidates are the same store (compared through `canonicalize` so a
/// symlinked or `..`-laden spelling of the same directory is not reported as a
/// conflict).
pub(crate) fn root_override_notice(env_root: &Path, cwd_root: &Path) -> Option<String> {
    let same = canonical_or_owned(env_root) == canonical_or_owned(cwd_root);
    if same {
        return None;
    }
    // Convert decoration only: the paths identify real stores and must not
    // have their punctuation rewritten by a whole-message ASCII fallback.
    let (mark, dash) = if locale_is_utf8() {
        ("⚠️", "—")
    } else {
        ("[WARN]", "--")
    };
    let width = usize::from(terminal_width()).max(8);
    let compact = format!(
        "{mark} {} vs {} {dash} CAS_ROOT default",
        env_root.display(), cwd_root.display(),
    );
    let mut lines = Vec::new();
    if ratatui::text::Line::raw(compact.as_str()).width() <= width {
        // Keep the whole store choice on the first line whenever it fits.
        lines.push(compact);
    } else {
        lines.push(format!("{mark} {dash} CAS_ROOT default"));
        lines.push("    CAS_ROOT:".to_owned());
        append_root_notice_path(&mut lines, env_root, width);
        lines.push("    Working-directory store:".to_owned());
        append_root_notice_path(&mut lines, cwd_root, width);
    }
    append_root_notice_prose(&mut lines,
        "CAS_ROOT supplies the default store. An explicit --store here selects \
         the working-directory store; --store cas-root selects CAS_ROOT.", width);
    append_root_notice_prose(&mut lines,
        "To act on the working-directory store instead, clear the variable for this command:", width);
    lines.push("    env -u CAS_ROOT cas <command>".to_owned());
    Some(lines.join("\n"))
}

/// Paths are identities, so never truncate or split on whitespace inside them.
/// A backslash explicitly marks a lossless continuation onto the indented row.
fn append_root_notice_path(lines: &mut Vec<String>, path: &Path, width: usize) {
    let path = path.display().to_string();
    let mut rest = path.as_str();
    let available = width.saturating_sub(4).max(2);
    while ratatui::text::Line::raw(rest).width() > available {
        let end = rest.char_indices()
            .map(|(index, ch)| index + ch.len_utf8())
            .take_while(|&end| ratatui::text::Line::raw(&rest[..end]).width() < available)
            .last().expect("a character fits the path continuation");
        lines.push(format!("    {}\\", &rest[..end]));
        rest = &rest[end..];
    }
    lines.push(format!("    {rest}"));
}

/// Only fixed explanatory prose is word-wrapped; the remedy is a separate row.
fn append_root_notice_prose(lines: &mut Vec<String>, prose: &str, width: usize) {
    let mut line = "   ".to_owned();
    for word in prose.split_whitespace() {
        if line.len() > 3 && ratatui::text::Line::raw(format!("{line} {word}")).width() > width {
            lines.push(line);
            line = "   ".to_owned();
        }
        line.push(' ');
        line.push_str(word);
    }
    lines.push(line);
}

/// cas-e1c7: `CAS_ROOT` and the working directory resolve two different stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootConflict {
    /// The store `CAS_ROOT` names (what every command uses by default).
    pub env_root: PathBuf,
    /// The store the working directory resolves to on its own.
    pub cwd_root: PathBuf,
}

/// cas-e1c7: whether `CAS_ROOT` overrides a different working-directory store
/// for this process. `None` when `CAS_ROOT` is unset or invalid, when the
/// working directory has no store, or when both name the same store.
pub fn root_conflict() -> Option<RootConflict> {
    let env_root = cas_core::env_overlay::var_os("CAS_ROOT")?;
    let cwd = std::env::current_dir().ok()?;
    root_conflict_for(Path::new(&env_root), &cwd)
}

/// [`root_conflict`] for explicit inputs, so it is testable without touching
/// the process environment.
pub fn root_conflict_for(env_root: &Path, start: &Path) -> Option<RootConflict> {
    if !env_root.is_dir() {
        return None;
    }
    let cwd_root = find_cas_root_ignoring_env(start).ok()?;
    if canonical_or_owned(env_root) == canonical_or_owned(&cwd_root) {
        return None;
    }
    Some(RootConflict {
        env_root: env_root.to_path_buf(),
        cwd_root,
    })
}

/// `canonicalize` when the path resolves, otherwise the path as given. Used only
/// for equality comparison, never for anything the user sees.
fn canonical_or_owned(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// cas-b69a (GH #157): print [`root_override_notice`] to **stderr**, at most
/// once per process.
///
/// stderr, not stdout, so the notice can never corrupt parseable command output
/// (`--json`, hook payloads, MCP stdio framing). Once per process, because
/// `find_cas_root` is called dozens of times per command and a repeated banner
/// would train everyone to ignore it.
///
/// The comparison itself is also done at most once: resolving the competing root
/// walks the directory tree, and that cost should not ride on every lookup.
/// The notice is announced at most once per process.
static ROOT_NOTICE_ONCE: std::sync::Once = std::sync::Once::new();

/// cas-008b: an explicit `--store` choice has settled which store the command
/// acts on, so the "CAS_ROOT supplies the default" notice would contradict it.
/// Spend the one announcement before anything can make it.
pub(crate) fn suppress_root_override_notice() {
    ROOT_NOTICE_ONCE.call_once(|| {});
}

fn announce_root_override_once(env_root: &Path, start: &Path) {
    ROOT_NOTICE_ONCE.call_once(|| {
        let Ok(cwd_root) = find_cas_root_ignoring_env(start) else {
            // No competing store at all — CAS_ROOT is the only candidate and
            // there is nothing for the operator to be confused about.
            return;
        };
        if let Some(notice) = root_override_notice(env_root, &cwd_root) {
            eprintln!("{notice}");
        }
    });
}

/// Find the .cas directory starting from a specific path
///
/// This function handles git worktrees: if we're in a worktree, it looks
/// for .cas in the main repository first, before falling back to walking
/// up the directory tree.
///
/// Detection priority:
/// 1. CAS_ROOT env var (explicit override)
/// 2. Cassy worktree detection (path contains .cas/worktrees/)
/// 3. Git worktree detection (parse .git file)
/// 4. Directory walk (walk up looking for .cas/)
pub fn find_cas_root_from(start: &Path) -> Result<PathBuf> {
    // Respect CAS_ROOT for explicit overrides (useful for workers in clones and external tooling).
    // This mirrors `find_cas_root()` behavior but applies when callers start from an explicit path.
    if let Ok(cas_root) = cas_core::env_overlay::var("CAS_ROOT") {
        let path = PathBuf::from(&cas_root);
        if path.exists() && path.is_dir() {
            // cas-b69a (GH #157): name the root that lost, before any I/O.
            announce_root_override_once(&path, start);
            return Ok(path);
        }
    }

    find_cas_root_ignoring_env(start)
}

/// Authorize migrations and cloud sync on an implicitly inherited worktree store.
/// Factory panes opt in with CAS_ROOT; candidate subprocesses use an isolated root.
pub(crate) fn guard_implicit_worktree_write(cas_dir: &Path, operation: &str) -> Result<()> {
    let target = cas_dir.canonicalize().ok();
    let same_root = |path: &Path| {
        target
            .as_ref()
            .is_some_and(|target| path.canonicalize().ok().as_ref() == Some(target))
    };
    if cas_core::env_overlay::var_os("CAS_ROOT")
        .map(PathBuf::from)
        .is_some_and(|root| root.is_dir() && same_root(&root))
    {
        return Ok(());
    }
    let origins = [
        std::env::current_dir().ok(),
        std::env::var_os("CLAUDE_PROJECT_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_dir()),
    ];
    let inherited = origins.into_iter().flatten().any(|origin| {
        find_cas_root_from_cas_worktree(&origin).is_some_and(|root| same_root(&root))
            || find_main_repo_from_worktree(&origin)
                .is_some_and(|repo| same_root(&repo.join(".cas")))
    });
    if !inherited {
        return Ok(());
    }
    let installed = crate::duplicate_check::find_cas_binaries_on_path()
        .first()
        .and_then(|path| path.canonicalize().ok());
    if installed.is_some()
        && installed
            == std::env::current_exe()
                .ok()
                .and_then(|path| path.canonicalize().ok())
    {
        return Ok(());
    }
    Err(CasError::Other(format!(
        "Cannot {operation} on implicitly shared worktree store {} with this candidate binary. \
         For candidate QA, initialize a disposable project and HOME, then set CAS_ROOT to its existing .cas. \
         To intentionally use this shared store, set CAS_ROOT explicitly or run the installed cas on PATH.",
        cas_dir.display()
    )))
}

/// Resolve the repository root for a path using Git's worktree-aware
/// toplevel resolver.
///
/// Callers that need a project root must use this seam instead of walking
/// parent directories themselves. In particular, a repository can contain a
/// nested `.cas/` directory; that directory is not the project's store when
/// the caller is launched from below the Git toplevel.
pub fn find_git_toplevel(start: &Path) -> Result<PathBuf> {
    crate::worktree::GitOperations::detect_repo_root(start).map_err(|_| CasError::NotInitialized)
}

/// The root `start` resolves to when `CAS_ROOT` is not consulted at all:
/// Cassy worktree detection, then git-worktree detection, then a directory walk.
///
/// Split out for cas-b69a (GH #157) so the detect layer can answer "what would
/// this location have resolved to on its own?" and name it when `CAS_ROOT`
/// overrides it. The resolution order is byte-for-byte the pre-existing one —
/// only its call site moved.
pub(crate) fn find_cas_root_ignoring_env(start: &Path) -> Result<PathBuf> {
    // Check if we're inside a Cassy worktree (.cas/worktrees/<name>/).
    // This is the most reliable detection for factory workers because it
    // doesn't depend on git state or .git file parsing.
    if let Some(cas_dir) = find_cas_root_from_cas_worktree(start) {
        if has_project_store_marker(&cas_dir) {
            return Ok(cas_dir);
        }
    }

    // Check if we're in a git worktree and look for .cas in the main repo.
    // This takes priority because worktrees should share the main repo's .cas.
    if let Some(main_repo) = find_main_repo_from_worktree(start) {
        let cas_dir = main_repo.join(".cas");
        if has_project_store_marker(&cas_dir) {
            return Ok(cas_dir);
        }
    }

    // A Git repository is a hard boundary. In particular, a newly cloned repo
    // inside another Cassy project must never inherit its parent's store.
    // This also keeps a nested `.cas/` from shadowing the project store.
    if let Ok(repo_root) = find_git_toplevel(start) {
        let cas_dir = repo_root.join(".cas");
        if has_project_store_marker(&cas_dir) {
            return Ok(cas_dir);
        }
        return Err(CasError::NotInitialized);
    }

    // Outside Git, retain the directory walk for non-Git projects.
    let mut current = start.to_path_buf();

    loop {
        // Internal state (including host artifacts) is not a project. Never
        // climb out of an enclosing .cas and adopt its owner or an outer store;
        // HOME may deliberately point elsewhere for an isolated command.
        // Factory worktrees were resolved explicitly above.
        if current.file_name().is_some_and(|name| name == ".cas") {
            break;
        }
        let cas_dir = current.join(".cas");
        if has_project_store_marker(&cas_dir) {
            return Ok(cas_dir);
        }

        if !current.pop() {
            break;
        }
    }

    Err(CasError::NotInitialized)
}

/// A `.cas` directory can be only a factory IPC rendezvous. Automatic
/// discovery requires a SQLite/config file or the legacy markdown store;
/// an explicit CAS_ROOT remains authoritative without these markers.
/// [`find_cas_root_ignoring_env`] for a long-lived reader such as the hub,
/// which asks for every listed session several times a second; each answer
/// takes a git probe. A store is kept for ten minutes while it still exists.
/// A directory without one is asked again after a minute, or once it has a
/// `.cas`.
pub(crate) fn project_cas_root(project_dir: &Path) -> Option<PathBuf> {
    use std::collections::HashMap;
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};
    type Roots = Mutex<HashMap<PathBuf, (Instant, Option<PathBuf>)>>;
    static ROOTS: std::sync::LazyLock<Roots> = std::sync::LazyLock::new(Default::default);
    let fresh = |dir: &Path, (at, root): &(Instant, Option<PathBuf>)| match root {
        Some(root) => at.elapsed() < Duration::from_secs(600) && root.is_dir(),
        None => at.elapsed() < Duration::from_secs(60) && !dir.join(".cas").exists(),
    };
    let lock = || ROOTS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(answer) = lock().get(project_dir)
        && fresh(project_dir, answer)
    {
        return answer.1.clone();
    }
    let root = find_cas_root_ignoring_env(project_dir).ok();
    let mut roots = lock();
    roots.retain(|dir, answer| fresh(dir.as_path(), &*answer));
    roots.insert(project_dir.to_path_buf(), (Instant::now(), root.clone()));
    root
}

fn has_project_store_marker(cas_dir: &Path) -> bool {
    cas_dir.is_dir()
        && (cas_dir.join("cas.db").is_file()
            || cas_dir.join("config.toml").is_file()
            || cas_dir.join("entries").is_dir())
}

/// Detect if `start` is inside a Cassy factory worktree (.cas/worktrees/<name>/)
/// and return the parent repo's .cas/ directory.
///
/// Cassy factory worktrees are always created under `<project>/.cas/worktrees/<worker>/`.
/// By detecting the `.cas/worktrees/` path component, we can resolve directly to the
/// parent `.cas/` directory without relying on git state.
fn find_cas_root_from_cas_worktree(start: &Path) -> Option<PathBuf> {
    // Convert to string for pattern matching
    let path_str = start.to_string_lossy();

    // Look for .cas/worktrees/ in the path
    if let Some(idx) = path_str.find(".cas/worktrees/") {
        let cas_dir = PathBuf::from(&path_str[..idx + ".cas".len()]);
        // A Git repo nested inside a factory worktree is its own project.
        // The path marker alone must not grant it the factory parent's store.
        let worktree_suffix = &path_str[idx + ".cas/worktrees/".len()..];
        let worktree_name = worktree_suffix.split('/').next()?;
        let worktree_root = cas_dir.join("worktrees").join(worktree_name);
        if let Ok(repo_root) = find_git_toplevel(start) {
            if canonical_or_owned(&repo_root) != canonical_or_owned(&worktree_root) {
                return None;
            }
        }
        if has_project_store_marker(&cas_dir) {
            return Some(cas_dir);
        }
    }

    None
}

/// Check if we're in a git worktree and return the main repository path.
///
/// Git worktrees have a `.git` file (not directory) containing:
/// ```text
/// gitdir: /path/to/main/.git/worktrees/<worktree-name>
/// ```
///
/// We parse this to find the main repository's path.
/// Handles both absolute and relative gitdir paths.
fn find_main_repo_from_worktree(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();

    loop {
        let git_path = current.join(".git");

        // Check if .git is a file (worktree) rather than a directory
        if git_path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&git_path) {
                // Parse "gitdir: /path/to/main/.git/worktrees/<name>"
                if let Some(gitdir) = content.strip_prefix("gitdir: ") {
                    let gitdir = gitdir.trim();
                    let gitdir_path = PathBuf::from(gitdir);

                    // Resolve relative paths against the worktree root (where .git file lives)
                    let gitdir_path = if gitdir_path.is_relative() {
                        current.join(&gitdir_path)
                    } else {
                        gitdir_path
                    };

                    // The gitdir points to .git/worktrees/<name>
                    // We need to go up to .git, then up again to the repo root
                    // e.g., /path/to/main/.git/worktrees/wt1 -> /path/to/main
                    if let Some(git_dir) = gitdir_path.parent() {
                        // .git/worktrees
                        if git_dir.file_name().is_some_and(|name| name == "worktrees")
                            && let Some(git_dir) = git_dir.parent()
                            && git_dir.file_name().is_some_and(|name| name == ".git")
                        {
                            // .git
                            if let Some(main_repo) = git_dir.parent() {
                                // main repo — canonicalize to resolve any ../ components
                                let main_repo = main_repo
                                    .canonicalize()
                                    .unwrap_or_else(|_| main_repo.to_path_buf());
                                return Some(main_repo);
                            }
                        }
                    }
                }
            }
        }

        // Also check if this is a regular git repo (has .git directory)
        // If so, we're not in a worktree, stop searching
        if git_path.is_dir() {
            return None;
        }

        if !current.pop() {
            break;
        }
    }

    None
}

/// Detect the storage type for a .cas directory
pub fn detect_store_type(cas_dir: &Path) -> StoreType {
    let db_path = cas_dir.join("cas.db");
    if db_path.exists() {
        return StoreType::Sqlite;
    }

    let entries_dir = cas_dir.join("entries");
    if entries_dir.exists() {
        return StoreType::Markdown;
    }

    // Default to SQLite for new installations
    StoreType::Sqlite
}

/// Open base entry store (sqlite/markdown).
/// Never wraps with [`SyncingEntryStore`] — safe for pull/apply-remote.
fn open_store_base(cas_dir: &Path, stamp_origin: bool) -> Result<Arc<dyn Store>> {
    let store_type = detect_store_type(cas_dir);

    let base_store: Arc<dyn Store> = match store_type {
        StoreType::Sqlite => {
            let origin = stamp_origin
                .then(|| crate::cloud::resolve_canonical_id(cas_dir))
                .flatten();
            let store = SqliteStore::open_with_origin_project(cas_dir, origin.as_deref())?;
            store.init()?;
            Arc::new(store)
        }
        StoreType::Markdown => {
            let store = MarkdownStore::open(cas_dir)?;
            store.init()?;
            Arc::new(store)
        }
    };

    Ok(base_store)
}

/// Open the appropriate store based on what exists.
///
/// When logged in, wraps writes with [`SyncingEntryStore`] so local edits
/// enqueue to the cloud SyncQueue. For pull / apply-remote paths use
/// [`open_store_local`] instead — otherwise every pulled row re-enters the
/// queue and push↔pull never settles (cas-7fbb).
pub fn open_store(cas_dir: &Path) -> Result<Arc<dyn Store>> {
    let base_store = open_store_base(cas_dir, true)?;

    // Wrap with cloud sync if logged in
    if let Ok(cloud_config) = CloudConfig::load_from_cas_dir(cas_dir) {
        if cloud_config.is_logged_in() {
            if let Ok(queue) = SyncQueue::open(cas_dir) {
                let _ = queue.init();
                return Ok(Arc::new(
                    SyncingEntryStore::new(base_store, Arc::new(queue))
                        .with_cloud_config(Arc::new(cloud_config)),
                ));
            }
        }
    }

    Ok(base_store)
}

/// Open entry store without cloud SyncQueue wrappers.
///
/// Use on pull / team-pull / daemon cloud-sync apply paths so remote rows
/// are written locally without re-enqueueing (cas-7fbb).
pub fn open_store_local(cas_dir: &Path) -> Result<Arc<dyn Store>> {
    open_store_base(cas_dir, false)
}

/// Open base task store. No SyncingTaskStore.
fn open_task_store_base(cas_dir: &Path) -> Result<Arc<dyn TaskStore>> {
    let origin_project = crate::cloud::resolve_canonical_id(cas_dir);
    let store = SqliteTaskStore::open_with_origin_project(cas_dir, origin_project.as_deref())?;
    store.init()?;
    let mut base_store: Arc<dyn TaskStore> = Arc::new(store);

    // cas-4342 (GH #701): rows quarantined by `cas doctor --fix-cloud-rows`
    // are hidden from every list surface here, at the one seam they all share,
    // rather than at each board caller. Innermost on purpose: the wrappers
    // above must see the same board the operator does. A ledger that cannot be
    // opened simply hides nothing — a suppression must never be able to take
    // the whole task store down with it.
    if let Ok(queue) = crate::cloud::SyncQueue::open(cas_dir) {
        let queue = Arc::new(queue);
        if queue
            .quarantined_count(crate::cloud::QUARANTINE_TASK)
            .is_ok()
        {
            base_store = Arc::new(crate::store::QuarantineFilteringTaskStore::new(
                base_store, queue,
            ));
        }
    }

    Ok(base_store)
}

/// Open the task store (cloud-sync wrap when logged in).
/// Prefer [`open_task_store_local`] for pull/apply-remote paths.
pub fn open_task_store(cas_dir: &Path) -> Result<Arc<dyn TaskStore>> {
    let base_store = open_task_store_base(cas_dir)?;

    // Wrap with cloud sync if logged in
    if let Ok(cloud_config) = CloudConfig::load_from_cas_dir(cas_dir) {
        if cloud_config.is_logged_in() {
            let queue = SyncQueue::open(cas_dir)?;
            queue.init()?;
            let store = SyncingTaskStore::new(base_store, Arc::new(queue))
                .with_cloud_config(Arc::new(cloud_config));
            // A prior local task write may have committed immediately before
            // its outbox transaction failed or the process exited. A logged-in
            // store never falls back to an unsynced writer when this repair
            // path itself is unavailable (the queue open/init above). The
            // repair pass runs once per process and then on a bounded
            // schedule, never waits on a lock, and bounds its SQLite write
            // wait: opens are read paths (GH #1165). Until the next pass,
            // an open re-reports the last pass's failure.
            store.reconcile_if_due()?;
            return Ok(Arc::new(store));
        }
    }

    Ok(base_store)
}

/// cas-a836: request_changes, reopen and proof-scope corrections commit
/// through cas-store directly and bypass the syncing wrapper. Queue the
/// committed row so peer machines see it; the local write stands either way.
pub fn publish_direct_task_write(cas_dir: &Path, task_id: &str) -> std::result::Result<(), String> {
    let published = open_task_store(cas_dir)
        .map_err(|error| error.to_string())
        .and_then(|store| store.publish_current_row(task_id).map_err(|error| error.to_string()));
    if let Err(error) = &published {
        tracing::warn!(%task_id, %error, "cas-a836: direct task write not queued for cloud sync");
    }
    published
}

/// Open task store without cloud SyncQueue wrappers (cas-7fbb).
pub fn open_task_store_local(cas_dir: &Path) -> Result<Arc<dyn TaskStore>> {
    open_task_store_base(cas_dir)
}

/// Open base skill store. No SyncingSkillStore.
fn open_skill_store_base(cas_dir: &Path) -> Result<Arc<dyn SkillStore>> {
    let store = SqliteSkillStore::open(cas_dir)?;
    store.init()?;
    let base_store: Arc<dyn SkillStore> = Arc::new(store);

    Ok(base_store)
}

/// Open the skill store (cloud-sync wrap when logged in).
/// Prefer [`open_skill_store_local`] for pull/apply-remote paths.
pub fn open_skill_store(cas_dir: &Path) -> Result<Arc<dyn SkillStore>> {
    let base_store = open_skill_store_base(cas_dir)?;

    // Wrap with cloud sync if logged in
    if let Ok(cloud_config) = CloudConfig::load_from_cas_dir(cas_dir) {
        if cloud_config.is_logged_in() {
            if let Ok(queue) = SyncQueue::open(cas_dir) {
                let _ = queue.init();
                return Ok(Arc::new(
                    SyncingSkillStore::new(base_store, Arc::new(queue))
                        .with_cloud_config(Arc::new(cloud_config)),
                ));
            }
        }
    }

    Ok(base_store)
}

/// Open skill store without cloud SyncQueue wrappers (cas-7fbb).
pub fn open_skill_store_local(cas_dir: &Path) -> Result<Arc<dyn SkillStore>> {
    open_skill_store_base(cas_dir)
}

/// Open the entity store for knowledge graph
pub fn open_entity_store(cas_dir: &Path) -> Result<Arc<dyn EntityStore>> {
    let store = SqliteEntityStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

pub(crate) const REVIEW_NOTE: &str = "whole-flow review:";

fn task_events(root: &Path, task_id: &str) -> anyhow::Result<Vec<Event>> {
    Ok(crate::store::open_event_store(root)?.list_for_entity(EventEntityType::Task, task_id, 10_000)?)
}

fn supervisor_decisions(events: &[Event]) -> impl Iterator<Item = &str> {
    events.iter()
        .filter(|event| event.event_type == EventType::TaskNoteAdded)
        .filter_map(|event| event.metadata.as_ref()?.get("supervisor_decision")?.as_str())
}

pub(crate) fn verified_review_artifact(root: &Path, task_id: &str, rejected_at: chrono::DateTime<chrono::Utc>) -> anyhow::Result<Option<String>> {
    let events = task_events(root, task_id)?;
    for id in supervisor_decisions(&events).filter_map(|note| note.trim().strip_prefix(REVIEW_NOTE).map(str::trim)) {
        if let Ok(artifact) = crate::artifacts::lookup_metadata(root, Some(task_id), id)
            && chrono::DateTime::parse_from_rfc3339(&artifact.created_at).is_ok_and(|created| created >= rejected_at)
            && let Ok(markdown) = crate::artifacts::proof::read_verified_text(root, &artifact, 256 * 1024)
            && is_whole_flow_review(&markdown)
        {
            return Ok(Some(id.to_owned()));
        }
    }
    Ok(None)
}

fn is_whole_flow_review(markdown: &str) -> bool {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let mut text = String::new();
    let mut cells = Vec::new();
    let mut table = false;
    let mut matrix = false;
    let mut heading = false;
    let mut mismatches = false;
    let mut mismatch_item = false;
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::TableHead | Tag::TableRow) => cells.clear(),
            Event::Start(Tag::TableCell | Tag::Heading { .. } | Tag::Item) => text.clear(),
            Event::End(TagEnd::TableCell) => cells.push(text.trim().to_owned()),
            Event::End(TagEnd::TableHead) => {
                table = cells.iter().map(|cell| cell.to_ascii_lowercase())
                    .eq(["actor", "operation", "design", "observed"].map(String::from));
            }
            Event::End(TagEnd::TableRow) if table => {
                matrix |= cells.len() == 4 && cells.iter().all(|cell| !cell.is_empty());
            }
            Event::End(TagEnd::Table) => table = false,
            Event::End(TagEnd::Heading(_)) => {
                heading = text.trim().eq_ignore_ascii_case("mismatches");
                mismatches = false;
            }
            Event::Start(Tag::List(_)) if heading => mismatches = true,
            Event::End(TagEnd::List(_)) => mismatches = false,
            Event::End(TagEnd::Item) if mismatches => mismatch_item |= !text.trim().is_empty(),
            Event::Text(part) | Event::Code(part) => text.push_str(&part),
            _ => {}
        }
    }
    matrix && mismatch_item
}

#[test]
fn whole_flow_review_predicate_gh2373() {
    let header = "| Actor | Operation | Design | Observed |";
    let row = "| Owner | Abort | Allowed | Unreachable |";
    let mismatches = "## Mismatches\n\n- Abort is unreachable.";
    for (head, body, tail, valid) in [
        (header, row, mismatches, true),
        ("| Actor | Design | Operation | Observed |", row, mismatches, false),
        (header, "| Owner | Abort | | Unreachable |", mismatches, false),
        (header, row, "## Mismatches\n\nAbort is unreachable.", false),
        (header, row, "## Mismatches\n\n## Other\n\n- Abort is unreachable.", false),
    ] {
        let markdown = format!("{head}\n| --- | --- | --- | --- |\n{body}\n\n{tail}\n");
        assert_eq!(is_whole_flow_review(&markdown), valid, "{markdown}");
    }
}

/// Open the agent store for multi-agent coordination
pub fn open_agent_store(cas_dir: &Path) -> Result<Arc<dyn AgentStore>> {
    let root = cas_dir.to_path_buf();
    let store = SqliteAgentStore::open(cas_dir)?.with_lease_review(move |task_id, rejected_at| {
        verified_review_artifact(&root, task_id, rejected_at)
            .map_err(|error| cas_store::StoreError::Other(format!("Could not inspect whole-flow review for {task_id}: {error}")))
    });
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the loop store
pub fn open_loop_store(cas_dir: &Path) -> Result<Arc<dyn LoopStore>> {
    let store = SqliteLoopStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the verification store for task quality gates
pub fn open_verification_store(cas_dir: &Path) -> Result<Arc<dyn VerificationStore>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the worktree store for tracking git worktrees
pub fn open_worktree_store(cas_dir: &Path) -> Result<Arc<dyn WorktreeStore>> {
    let store = SqliteWorktreeStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the code store for indexed source code
pub fn open_code_store(cas_dir: &Path) -> Result<Arc<dyn CodeStore>> {
    let store = SqliteCodeStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the supervisor queue store for factory session Director → Supervisor communication
pub fn open_supervisor_queue_store(cas_dir: &Path) -> Result<Arc<dyn SupervisorQueueStore>> {
    let store = SqliteSupervisorQueueStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the prompt queue store (for supervisor → worker communication)
pub fn open_prompt_queue_store(cas_dir: &Path) -> Result<Arc<dyn PromptQueueStore>> {
    let store = SqlitePromptQueueStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the reminder store (for supervisor "Remind Me" feature)
pub fn open_reminder_store(cas_dir: &Path) -> Result<Arc<dyn ReminderStore>> {
    let store = SqliteReminderStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the spawn queue store (for dynamic worker lifecycle management)
pub fn open_spawn_queue_store(cas_dir: &Path) -> Result<Arc<dyn SpawnQueueStore>> {
    let store = SqliteSpawnQueueStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the prompt store (for code attribution / git blame)
pub fn open_prompt_store(cas_dir: &Path) -> Result<Arc<dyn PromptStore>> {
    let store = SqlitePromptStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the file change store (for code attribution / git blame)
pub fn open_file_change_store(cas_dir: &Path) -> Result<Arc<dyn FileChangeStore>> {
    let store = SqliteFileChangeStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the commit link store (for code attribution / git blame)
pub fn open_commit_link_store(cas_dir: &Path) -> Result<Arc<dyn CommitLinkStore>> {
    let store = SqliteCommitLinkStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the event store (for activity tracking)
pub fn open_event_store(cas_dir: &Path) -> Result<Arc<dyn EventStore>> {
    let store = SqliteEventStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open the spec store
pub fn open_spec_store(cas_dir: &Path) -> Result<Arc<dyn SpecStore>> {
    let store = SqliteSpecStore::open(cas_dir)?;
    store.init()?;
    Ok(Arc::new(store))
}

/// Open base rule store. No SyncingRuleStore / SyncQueue.
fn open_rule_store_base(cas_dir: &Path, stamp_origin: bool) -> Result<Arc<dyn RuleStore>> {
    let store_type = detect_store_type(cas_dir);

    let base_store: Arc<dyn RuleStore> = match store_type {
        StoreType::Sqlite => {
            let origin = stamp_origin
                .then(|| crate::cloud::resolve_canonical_id(cas_dir))
                .flatten();
            let store = SqliteRuleStore::open_with_origin_project(cas_dir, origin.as_deref())?;
            store.init()?;
            Arc::new(store)
        }
        StoreType::Markdown => {
            let store = MarkdownRuleStore::open(cas_dir)?;
            store.init()?;
            Arc::new(store)
        }
    };

    // The cut must precede raw Cloud/hub pull writes as well as sessions.
    SyncingRuleStore::start_receipts(cas_dir, base_store.as_ref())?;
    Ok(base_store)
}

/// Open the appropriate rule store (file + cloud sync wrappers when enabled).
/// Prefer [`open_rule_store_local`] for pull/apply-remote paths.
pub fn open_rule_store(cas_dir: &Path) -> Result<Arc<dyn RuleStore>> {
    let config = Config::load(cas_dir).unwrap_or_default();
    open_rule_store_with_sync(cas_dir, &config.sync)
}

pub(crate) fn open_rule_store_with_sync(
    cas_dir: &Path,
    sync: &crate::config::SyncConfig,
) -> Result<Arc<dyn RuleStore>> {
    let base_store = open_rule_store_base(cas_dir, true)?;

    // Wrap with syncing store if sync is enabled
    if sync.enabled && !Config::is_sync_disabled() {
        let project_root = cas_dir.parent().unwrap_or(Path::new("."));
        let target_dir = project_root.join(&sync.target);

        // Check if cloud sync is also enabled. When it is, thread the
        // CloudConfig through so team auto-promotion is active.
        let cloud_setup: Option<(Arc<SyncQueue>, Arc<CloudConfig>)> =
            if let Ok(cloud_config) = CloudConfig::load_from_cas_dir(cas_dir) {
                if cloud_config.is_logged_in() {
                    SyncQueue::open(cas_dir).ok().map(|q| {
                        let _ = q.init();
                        (Arc::new(q), Arc::new(cloud_config))
                    })
                } else {
                    None
                }
            } else {
                None
            };

        if let Some((queue, cloud_config)) = cloud_setup {
            return Ok(Arc::new(
                SyncingRuleStore::with_cloud_queue(
                    base_store,
                    target_dir,
                    sync.min_helpful,
                    queue,
                )
                .with_cloud_config(cloud_config)
                .with_project_root(project_root.to_path_buf()),
            ));
        } else {
            return Ok(Arc::new(
                SyncingRuleStore::new(base_store, target_dir, sync.min_helpful)
                    .with_project_root(project_root.to_path_buf()),
            ));
        }
    }

    Ok(base_store)
}

/// Open rule store without SyncingRuleStore / SyncQueue wrappers (cas-7fbb).
///
/// Skips both cloud enqueue and local `.claude/rules` file sync so pull
/// apply does not re-feed the queue. Local rule-file sync still runs on
/// normal edit paths via [`open_rule_store`].
pub fn open_rule_store_local(cas_dir: &Path) -> Result<Arc<dyn RuleStore>> {
    open_rule_store_base(cas_dir, false)
}

/// Whether `cas_dir` already holds the Cassy store (its `cas.db`).
pub fn cas_store_present(cas_dir: &Path) -> bool {
    // GH #1170: a `cas.db` file is not a store. A 3.49.0 `cas serve` in a
    // `.cas` holding only `proxy.toml` created an empty (schema v0) database;
    // counting that as initialized made `cas init` and even `cas init --force`
    // return it untouched while serve kept refusing it. A store has its base
    // tables. When the file cannot be read (locked, unreadable), keep the old
    // answer rather than risk re-initializing over a real store.
    let db_path = cas_dir.join("cas.db");
    let Ok(metadata) = std::fs::metadata(&db_path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return false;
    }
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return true;
    };
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
         AND name IN ('entries', 'rules', 'tasks')",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|tables| tables > 0)
    .unwrap_or(true)
}

/// Whether `cas_dir` already holds a project configuration file.
pub fn cas_config_present(cas_dir: &Path) -> bool {
    cas_dir.join("config.toml").exists() || cas_dir.join("config.yaml").exists()
}

/// Initialize a .cas directory: create and migrate its store.
///
/// An already-initialized directory (one with `cas.db`) is returned as is. A
/// `.cas` that exists without a store, for example one holding only a
/// committed `config.toml`, gets its store created and migrated; an existing
/// configuration is kept as written (cas-563f). Only a directory with no
/// configuration at all gets the default one.
pub fn init_cas_dir(path: &Path) -> Result<PathBuf> {
    let cas_dir = path.join(".cas");

    if cas_store_present(&cas_dir) {
        return Ok(cas_dir);
    }

    std::fs::create_dir_all(&cas_dir)?;

    // Create SQLite store
    let store = SqliteStore::open(&cas_dir)?;
    store.init()?;

    // A fresh rule store establishes an empty cut before any later pull.
    open_rule_store_base(&cas_dir, false)?;

    // Create task store
    let task_store = SqliteTaskStore::open(&cas_dir)?;
    task_store.init()?;

    // Create skill store
    let skill_store = SqliteSkillStore::open(&cas_dir)?;
    skill_store.init()?;

    // Create entity store for knowledge graph
    let entity_store = SqliteEntityStore::open(&cas_dir)?;
    entity_store.init()?;

    // Create agent store for multi-agent coordination
    let agent_store = SqliteAgentStore::open(&cas_dir)?;
    agent_store.init()?;

    // Create loop store for iteration loops (auto-inits on open)
    let _loop_store = SqliteLoopStore::open(&cas_dir)?;

    // Create verification store for task quality gates (auto-inits on open)
    let _verification_store = SqliteVerificationStore::open(&cas_dir)?;

    // Create the default config, unless the directory already carries one.
    if !cas_config_present(&cas_dir) {
        let config = Config::default();
        config.save(&cas_dir)?;
    }

    // Run migrations to create any additional tables (e.g., worktrees)
    // Fail init if migrations fail to avoid partial/unsafe schema state.
    run_migrations(&cas_dir, false)?;

    Ok(cas_dir)
}

#[cfg(test)]
mod tests {
    use crate::cloud::{SyncOperation, SyncQueue};
    use crate::store::detect::*;
    use crate::store::{SqliteTaskStore, StoreError, TaskStore};
    use crate::test_env_guard::TestEnvGuard;
    use crate::types::Task;
    use std::path::Path;
    use tempfile::TempDir;

    #[test]
    fn test_init_cas_dir() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();

        assert!(cas_dir.exists());
        assert!(cas_dir.join("cas.db").exists());
        // Config is now saved as TOML (preferred format)
        assert!(cas_dir.join("config.toml").exists());
    }

    /// GH #1170: a `cas serve` from 3.49.0 run in a `.cas` holding only a
    /// `proxy.toml` left an empty (schema v0) `cas.db` behind. Its existence
    /// made init report "already initialized" and return the store untouched,
    /// so even `cas init --force` exited 0 with serve still refusing v0.
    #[test]
    fn an_empty_cas_db_is_not_an_initialized_store_gh_1170() {
        let temp = TempDir::new().unwrap();
        let cas = temp.path().join(".cas");
        std::fs::create_dir_all(&cas).unwrap();
        std::fs::write(cas.join("proxy.toml"), "").unwrap();
        std::fs::write(cas.join("cas.db"), b"").unwrap();
        assert!(!cas_store_present(&cas), "an empty cas.db holds no store");

        let cas_dir = init_cas_dir(temp.path()).unwrap();
        assert!(cas_store_present(&cas_dir), "init must create the store over it");
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('entries', 'tasks', 'rules')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 3, "the base tables exist");
        let status = crate::migration::check_migrations(&cas_dir).unwrap();
        assert!(!status.has_pending(), "init leaves the store at the current schema");
    }

    #[test]
    fn init_cas_dir_creates_the_store_in_a_config_only_cas_and_keeps_its_config() {
        // cas-563f: a .cas holding only an intentional config.toml (no
        // cas.db) used to be returned untouched, so `cas init --force`
        // reported success with no store.
        let temp = TempDir::new().unwrap();
        let cas = temp.path().join(".cas");
        std::fs::create_dir_all(&cas).unwrap();
        let config = "[sync]\nenabled = false\ntarget = \".claude/rules/custom\"\n";
        std::fs::write(cas.join("config.toml"), config).unwrap();

        let cas_dir = init_cas_dir(temp.path()).unwrap();

        assert!(cas_dir.join("cas.db").exists(), "the store must be created");
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('entries', 'tasks', 'rules')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 3, "the store must be initialized, not just touched");
        assert_eq!(
            std::fs::read_to_string(cas_dir.join("config.toml")).unwrap(),
            config,
            "an intentional config.toml must not be overwritten"
        );
    }

    #[test]
    fn init_cas_dir_leaves_an_initialized_cas_alone() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        std::fs::write(cas_dir.join("config.toml"), "# operator edits\n").unwrap();
        let db_before = std::fs::read(cas_dir.join("cas.db")).unwrap();

        init_cas_dir(temp.path()).unwrap();

        assert_eq!(
            std::fs::read_to_string(cas_dir.join("config.toml")).unwrap(),
            "# operator edits\n"
        );
        assert_eq!(std::fs::read(cas_dir.join("cas.db")).unwrap(), db_before);
    }

    #[test]
    fn logged_in_task_store_open_reconciles_a_committed_task_sync_intent() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        std::fs::write(cas_dir.join("cloud.json"), r#"{"token":"test-token"}"#).unwrap();

        let local = SqliteTaskStore::open(&cas_dir).unwrap();
        local.init().unwrap();
        let task = Task::new("task-restart-repair".to_string(), "repair me".to_string());
        let queue = SyncQueue::open(&cas_dir).unwrap();
        queue.init().unwrap();
        let intent = queue
            .stage_task_sync_intent(&task.id, "add", None, None, None, None, false)
            .unwrap();
        local
            .add_with_mutation_receipt(&task, &intent.mutation_id)
            .unwrap();

        open_task_store(&cas_dir).unwrap();

        assert!(queue.pending_task_sync_intents().unwrap().is_empty());
        let pending = queue.pending(10, 5).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].entity_id, task.id);
        assert_eq!(pending[0].operation, SyncOperation::Upsert);
    }

    #[test]
    fn logged_in_task_store_open_re_reports_a_still_broken_task_sync_intent() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        std::fs::write(cas_dir.join("cloud.json"), r#"{"token":"test-token"}"#).unwrap();

        let local = SqliteTaskStore::open(&cas_dir).unwrap();
        local.init().unwrap();
        let task = Task::new("task-restart-degraded".to_string(), "repair me".to_string());
        let queue = SyncQueue::open(&cas_dir).unwrap();
        queue.init().unwrap();
        let intent = queue
            .stage_task_sync_intent(&task.id, "add", None, None, None, None, false)
            .unwrap();
        local
            .add_with_mutation_receipt(&task, &intent.mutation_id)
            .unwrap();
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TRIGGER fail_task_enqueue_on_reopen
            BEFORE INSERT ON sync_queue
            WHEN NEW.entity_type = 'task' AND NEW.team_id = ''
            BEGIN
                SELECT RAISE(FAIL, 'injected reopen enqueue failure');
            END;
            "#,
        )
        .unwrap();

        let error = match open_task_store(&cas_dir) {
            Ok(_) => panic!("reopen must report the retained intent while enqueue is broken"),
            Err(error) => error,
        };
        match error {
            CasError::StoreErr(StoreError::SyncDegradedAfterCommit {
                entity_id, reason, ..
            }) => {
                assert_eq!(entity_id, task.id);
                assert!(
                    reason.contains("injected reopen enqueue failure"),
                    "{reason}"
                );
            }
            other => panic!("expected structured degraded-sync error, got {other}"),
        }
        assert_eq!(queue.pending_task_sync_intents().unwrap().len(), 1);
        assert!(queue.pending(10, 5).unwrap().is_empty());
        // GH #1165: the next open does not repeat the pass before it is due,
        // but still re-reports the retained failure.
        match open_task_store(&cas_dir) {
            Err(CasError::StoreErr(StoreError::SyncDegradedAfterCommit { entity_id, .. })) => {
                assert_eq!(entity_id, task.id)
            }
            Err(other) => panic!("expected the retained degraded-sync error, got {other}"),
            Ok(_) => panic!("a still-broken intent must keep being reported"),
        }
    }

    #[test]
    fn logged_in_task_store_refuses_to_fall_back_when_queue_init_fails() {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        std::fs::write(cas_dir.join("cloud.json"), r#"{"token":"test-token"}"#).unwrap();
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        conn.execute_batch("CREATE TABLE task_sync_intents (id INTEGER PRIMARY KEY);")
            .unwrap();

        let error = match open_task_store(&cas_dir) {
            Ok(_) => panic!("logged-in queue init failure must not return an unsynced base store"),
            Err(error) => error,
        };

        assert!(
            error.to_string().contains("entity_id"),
            "the queue schema failure should be surfaced before any local mutation: {error}"
        );
    }

    #[test]
    fn test_find_cas_root() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);

        let temp = TempDir::new().unwrap();
        init_cas_dir(temp.path()).unwrap();

        // Create a subdirectory
        let subdir = temp.path().join("subdir/nested");
        std::fs::create_dir_all(&subdir).unwrap();

        // Should find .cas from subdirectory
        let found = find_cas_root_from(&subdir).unwrap();
        assert_eq!(found, temp.path().join(".cas"));
    }

    #[test]
    fn cas_337b_artifacts_do_not_inherit_foreign_home_store() {
        let mut env = TestEnvGuard::temp_home();
        env.remove("CAS_ROOT");
        let operator = TempDir::new().unwrap();
        let host_store = operator.path().join("operator-home/.cas");
        let artifacts = host_store.join("artifacts/task/qa");
        std::fs::create_dir_all(&artifacts).unwrap();
        std::fs::write(host_store.join("config.toml"), "[sync]\nenabled = false\n").unwrap();
        // Even a project above the host store must not capture artifact commands.
        let outer = operator.path().join(".cas");
        std::fs::create_dir(&outer).unwrap();
        std::fs::write(outer.join("config.toml"), "").unwrap();
        env.set_current_dir(&artifacts);
        assert!(matches!(find_cas_root(), Err(CasError::NotInitialized)));
        std::fs::remove_file(host_store.join("config.toml")).unwrap();
        assert!(matches!(find_cas_root(), Err(CasError::NotInitialized)));
    }

    #[test]
    fn cas_0f22_socket_only_directory_is_skipped_during_walk() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        let ipc = home.join(".cas");
        let project = home.join("uninitialized-project/src");
        std::fs::create_dir_all(&ipc).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        #[cfg(unix)]
        let _socket = std::os::unix::net::UnixListener::bind(ipc.join("factory.sock")).unwrap();
        #[cfg(not(unix))]
        std::fs::write(ipc.join("factory.sock"), "IPC fixture").unwrap();
        assert!(matches!(
            find_cas_root_from(&project),
            Err(CasError::NotInitialized)
        ));

        // A rejected rendezvous must not stop the non-Git ancestor walk.
        let outer = temp.path().join(".cas");
        std::fs::create_dir(&outer).unwrap();
        std::fs::write(outer.join("config.toml"), "").unwrap();
        assert_eq!(find_cas_root_from(&project).unwrap(), outer);
    }

    #[test]
    fn cas_0f22_each_store_marker_is_sufficient_and_wrong_types_are_not() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        for marker in ["cas.db", "config.toml", "entries"] {
            let temp = TempDir::new().unwrap();
            let root = temp.path().join(".cas");
            std::fs::create_dir(&root).unwrap();
            if marker == "entries" {
                std::fs::create_dir(root.join(marker)).unwrap();
            } else {
                std::fs::write(root.join(marker), "").unwrap();
            }
            assert_eq!(find_cas_root_from(temp.path()).unwrap(), root);
        }
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir_all(root.join("cas.db")).unwrap();
        std::fs::create_dir(root.join("config.toml")).unwrap();
        std::fs::write(root.join("entries"), "not a directory").unwrap();
        assert!(matches!(
            find_cas_root_from(temp.path()),
            Err(CasError::NotInitialized)
        ));
    }

    #[test]
    fn cas_0f22_factory_worktree_requires_parent_marker() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(".cas");
        let worker = root.join("worktrees/worker/src");
        std::fs::create_dir_all(&worker).unwrap();
        assert!(find_cas_root_from_cas_worktree(&worker).is_none());
        assert!(matches!(
            find_cas_root_from(&worker),
            Err(CasError::NotInitialized)
        ));
        std::fs::write(root.join("cas.db"), "").unwrap();
        assert_eq!(find_cas_root_from_cas_worktree(&worker), Some(root.clone()));
        assert_eq!(find_cas_root_from(&worker).unwrap(), root);
    }

    #[test]
    fn cas_0f22_real_git_worktree_requires_main_repo_marker() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        let temp = TempDir::new().unwrap();
        let main = temp.path().join("main");
        let worker = temp.path().join("worker");
        std::fs::create_dir(&main).unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .arg("-C")
                .arg(&main)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "fixture git failed: {output:?}");
        };
        git(&["init", "--quiet"]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "fixture",
        ]);
        git(&[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "fixture-worker",
            worker.to_str().unwrap(),
        ]);
        let root = main.canonicalize().unwrap().join(".cas");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("factory.sock"), "IPC fixture").unwrap();
        assert!(matches!(
            find_cas_root_from(&worker),
            Err(CasError::NotInitialized)
        ));
        std::fs::write(root.join("config.toml"), "").unwrap();
        assert_eq!(find_cas_root_from(&worker).unwrap(), root);
    }

    #[test]
    fn cas_0f22_explicit_unmarked_root_still_wins() {
        let temp = TempDir::new().unwrap();
        let explicit = temp.path().join("unmarked");
        std::fs::create_dir(&explicit).unwrap();
        let _env =
            TestEnvGuard::with_optional_vars(&[("CAS_ROOT", Some(explicit.to_str().unwrap()))]);
        assert_eq!(find_cas_root_from(temp.path()).unwrap(), explicit);
        assert_eq!(find_cas_root().unwrap(), explicit);
    }

    #[test]
    fn git_toplevel_wins_over_nested_cas_directory() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        let temp = TempDir::new().unwrap();
        let output = crate::bounded_process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(temp.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "git init failed: {output:?}");
        init_cas_dir(temp.path()).unwrap();

        let subdir = temp.path().join("packages/widget/src");
        std::fs::create_dir_all(&subdir).unwrap();
        init_cas_dir(&temp.path().join("packages/widget")).unwrap();

        let found = find_cas_root_from(&subdir).unwrap();
        assert_eq!(found, temp.path().canonicalize().unwrap().join(".cas"));
    }

    #[test]
    fn uninitialized_nested_git_repo_does_not_inherit_parent_store() {
        let mut env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        let temp = TempDir::new().unwrap();
        let parent_store = init_cas_dir(temp.path()).unwrap();
        let repo = temp.path().join("child");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let output = crate::bounded_process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "git init failed: {output:?}");

        assert!(matches!(
            find_cas_root_ignoring_env(&repo.join("src")),
            Err(CasError::NotInitialized)
        ));
        assert!(matches!(
            find_cas_root_from(&repo.join("src")),
            Err(CasError::NotInitialized)
        ));

        // An explicit override remains authoritative even inside an
        // uninitialized Git repository.
        env.set("CAS_ROOT", parent_store.to_str().unwrap());
        assert_eq!(find_cas_root_from(&repo.join("src")).unwrap(), parent_store);
        env.remove("CAS_ROOT");

        let child_store = init_cas_dir(&repo).unwrap();
        // Git reports the physical toplevel, unlike init_cas_dir's input spelling.
        assert_eq!(
            find_cas_root_from(&repo.join("src")).unwrap(),
            child_store.canonicalize().unwrap()
        );
        assert_ne!(child_store, parent_store);
    }

    #[test]
    fn nested_git_repo_in_factory_worktree_does_not_inherit_factory_store() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let nested_repo = cas_dir.join("worktrees/worker/nested");
        std::fs::create_dir_all(&nested_repo).unwrap();
        let output = crate::bounded_process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&nested_repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "git init failed: {output:?}");
        assert!(matches!(
            find_cas_root_from(&nested_repo),
            Err(CasError::NotInitialized)
        ));
    }

    #[test]
    fn submodule_git_file_does_not_inherit_parent_store() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);
        let temp = TempDir::new().unwrap();
        init_cas_dir(temp.path()).unwrap();
        let parent = temp.path().join("parent");
        std::fs::create_dir_all(&parent).unwrap();
        let output = crate::bounded_process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&parent)
            .output()
            .unwrap();
        assert!(output.status.success(), "git init failed: {output:?}");
        let child = parent.join("submodule");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(parent.join(".git/modules/submodule")).unwrap();
        std::fs::write(
            child.join(".git"),
            "gitdir: ../.git/modules/submodule\n",
        )
        .unwrap();
        assert!(find_main_repo_from_worktree(&child).is_none());
    }

    #[test]
    fn test_detect_store_type() {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();

        // Default should be SQLite
        assert_eq!(detect_store_type(&cas_dir), StoreType::Sqlite);

        // Create entries dir to simulate markdown store
        std::fs::create_dir_all(cas_dir.join("entries")).unwrap();
        assert_eq!(detect_store_type(&cas_dir), StoreType::Markdown);

        // SQLite takes precedence
        std::fs::write(cas_dir.join("cas.db"), "").unwrap();
        assert_eq!(detect_store_type(&cas_dir), StoreType::Sqlite);
    }

    #[test]
    #[ignore] // Uses global state (CWD, env vars) - run with: cargo test -- --ignored
    fn test_has_project_cas() {
        let mut env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);

        let temp = TempDir::new().unwrap();
        // Canonicalize to handle macOS /var -> /private/var symlinks
        let temp_path = temp
            .path()
            .canonicalize()
            .expect("Failed to canonicalize temp path");

        env.set_current_dir(&temp_path);

        // In temp dir with no .cas, should return false
        assert!(!has_project_cas(), "Expected no .cas in empty temp dir");

        // After init, should return true
        init_cas_dir(&temp_path).unwrap();
        assert!(has_project_cas(), "Expected .cas to be found after init");
    }

    #[test]
    fn test_find_cas_root_from_worktree() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);

        // Simulate a git worktree structure:
        // /main_repo/.cas/       <- Cassy directory
        // /main_repo/.git/       <- Main git directory
        // /main_repo/.git/worktrees/wt1/  <- Worktree git data
        // /worktrees/wt1/.git    <- File pointing to main repo
        let temp = TempDir::new().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let main_repo = temp_root.join("main_repo");
        let worktree = temp_root.join("worktrees/wt1");

        // Create main repo with .cas
        std::fs::create_dir_all(&main_repo).unwrap();
        init_cas_dir(&main_repo).unwrap();

        // Create main repo's .git directory and worktrees subdir
        let git_dir = main_repo.join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        let worktree_git_data = git_dir.join("worktrees/wt1");
        std::fs::create_dir_all(&worktree_git_data).unwrap();

        // Create worktree directory with .git file pointing to main repo
        std::fs::create_dir_all(&worktree).unwrap();
        let git_file_content = format!("gitdir: {}", worktree_git_data.display());
        std::fs::write(worktree.join(".git"), git_file_content).unwrap();

        // Should find .cas from worktree by following the git pointer
        let found = find_cas_root_from(&worktree).unwrap();
        assert_eq!(found, main_repo.join(".cas"));

        // Should also work from a subdirectory of the worktree
        let worktree_subdir = worktree.join("src/subdir");
        std::fs::create_dir_all(&worktree_subdir).unwrap();
        let found = find_cas_root_from(&worktree_subdir).unwrap();
        assert_eq!(found, main_repo.join(".cas"));
    }

    #[test]
    fn test_find_main_repo_from_worktree() {
        let temp = TempDir::new().unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let main_repo = temp_root.join("main_repo");
        let worktree = temp_root.join("worktrees/wt1");

        // Create main repo's .git directory and worktrees subdir
        let git_dir = main_repo.join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        let worktree_git_data = git_dir.join("worktrees/wt1");
        std::fs::create_dir_all(&worktree_git_data).unwrap();

        // Create worktree directory with .git file
        std::fs::create_dir_all(&worktree).unwrap();
        let git_file_content = format!("gitdir: {}", worktree_git_data.display());
        std::fs::write(worktree.join(".git"), git_file_content).unwrap();

        // Should find main repo from worktree
        let found = find_main_repo_from_worktree(&worktree);
        assert_eq!(found, Some(main_repo));

        // Should return None for regular git repo
        let regular_repo = temp_root.join("regular_repo");
        std::fs::create_dir_all(regular_repo.join(".git")).unwrap();
        let found = find_main_repo_from_worktree(&regular_repo);
        assert!(found.is_none());

        // Should return None for non-git directory
        let non_git = temp_root.join("non_git");
        std::fs::create_dir_all(&non_git).unwrap();
        let found = find_main_repo_from_worktree(&non_git);
        assert!(found.is_none());
    }

    #[test]
    fn test_find_cas_root_from_cas_worktree() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_ROOT", None)]);

        // Simulate a Cassy factory worktree structure:
        // /project/.cas/          <- Cassy directory with cas.db
        // /project/.cas/worktrees/fox/  <- Worker worktree
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        init_cas_dir(&project).unwrap();

        let worktree = project.join(".cas/worktrees/fox");
        std::fs::create_dir_all(&worktree).unwrap();

        // Should find .cas from Cassy worktree via path pattern detection
        let found = find_cas_root_from_cas_worktree(&worktree);
        assert_eq!(found, Some(project.join(".cas")));

        // Should also work from a subdirectory of the worktree
        let subdir = worktree.join("src/deep/nested");
        std::fs::create_dir_all(&subdir).unwrap();
        let found = find_cas_root_from_cas_worktree(&subdir);
        assert_eq!(found, Some(project.join(".cas")));

        // find_cas_root_from should use Cassy worktree detection
        let found = find_cas_root_from(&worktree).unwrap();
        assert_eq!(found, project.join(".cas"));

        // Should return None for non-worktree paths
        let found = find_cas_root_from_cas_worktree(&project);
        assert!(found.is_none());
    }

    #[test]
    fn test_find_main_repo_from_worktree_relative_gitdir() {
        let temp = TempDir::new().unwrap();
        let main_repo = temp.path().join("main_repo");
        let worktree = temp.path().join("worktrees/wt1");

        // Create main repo's .git directory and worktrees subdir
        let git_dir = main_repo.join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        let worktree_git_data = git_dir.join("worktrees/wt1");
        std::fs::create_dir_all(&worktree_git_data).unwrap();

        // Create worktree with RELATIVE .git path (Git 2.40+)
        std::fs::create_dir_all(&worktree).unwrap();
        let relative_gitdir = "../../main_repo/.git/worktrees/wt1";
        std::fs::write(worktree.join(".git"), format!("gitdir: {relative_gitdir}")).unwrap();

        // Should find main repo even with relative path
        let found = find_main_repo_from_worktree(&worktree);
        assert!(found.is_some());
        // Canonicalize both sides for comparison (resolves symlinks and ../)
        let found_canon = found.unwrap().canonicalize().unwrap();
        let expected_canon = main_repo.canonicalize().unwrap();
        assert_eq!(found_canon, expected_canon);
    }

    /// Both store identities remain visible and copyable in a narrow terminal.
    /// The default notice must leave explicit --store selection to the caller.
    #[test]
    fn root_override_notice_names_both_roots_and_the_winner_cas_b69a() {
        let mut env = TestEnvGuard::new();
        let long_root = format!("/fixtures/{}/store/.cas", "long path-segment/".repeat(12));
        for (locale, mark) in [("C", "[WARN]"), ("C.UTF-8", "⚠️")] {
            env.set("LC_ALL", locale);
            for columns in [80, 120] {
                env.set("COLUMNS", columns.to_string());
                for env_root in ["/live/project/.cas", long_root.as_str()] {
                    let cwd_root = "/tmp/casmig/proj/.cas";
                    let notice = root_override_notice(Path::new(env_root), Path::new(cwd_root))
                        .expect("differing roots must produce a notice");
                    assert!(notice.lines().all(|line| ratatui::text::Line::raw(line).width() <= columns),
                        "{locale}/{columns}: notice must fit the terminal:\n{notice}");
                    // Explicit backslash + indented newline is a lossless path continuation.
                    let joined = notice.replace("\\\n    ", "");
                    assert!(joined.contains(env_root), "full overriding path: {notice}");
                    assert!(joined.contains(cwd_root), "full cwd path: {notice}");
                    let first_line = notice.lines().next().unwrap();
                    if env_root == "/live/project/.cas" {
                        assert!(first_line.contains(env_root), "short paths fit: {first_line}");
                        assert!(first_line.contains(cwd_root), "short paths fit: {first_line}");
                    }
                    assert!(notice.lines().any(|line| line.trim() == "env -u CAS_ROOT cas <command>"),
                        "remedy must be copyable on one line: {notice}");
                    assert!(notice.starts_with(mark), "{locale}: {notice}");
                    if locale == "C" {
                        assert!(notice.is_ascii(), "C-locale decorations must be ASCII: {notice}");
                    }
                }
            }
        }
    }

    /// No conflict, no noise: CAS_ROOT pointing at the very store the working
    /// directory would have found is the overwhelmingly common factory case.
    #[test]
    fn identical_roots_produce_no_notice_cas_b69a() {
        assert!(
            root_override_notice(Path::new("/project/.cas"), Path::new("/project/.cas")).is_none()
        );
    }

    /// Two spellings of the same directory are the same store, not a conflict —
    /// a false alarm here would be worse than silence, because it would teach
    /// people to ignore the real one.
    #[test]
    fn equivalent_paths_spelled_differently_produce_no_notice_cas_b69a() {
        let temp = TempDir::new().unwrap();
        let project = temp.path().join("project");
        let cas_dir = init_cas_dir(&project).unwrap();
        let round_about = project.join("sub").join("..").join(".cas");
        std::fs::create_dir_all(project.join("sub")).unwrap();

        assert!(
            root_override_notice(&cas_dir, &round_about).is_none(),
            "'{}' and '{}' are the same directory",
            cas_dir.display(),
            round_about.display()
        );
    }

    /// cas-b69a: the split-out helper must resolve exactly what the old inline
    /// code did, and must ignore CAS_ROOT entirely — it is what names the loser.
    #[test]
    fn find_cas_root_ignoring_env_reports_the_cwd_derived_root_cas_b69a() {
        let temp = TempDir::new().unwrap();
        let copy = temp.path().join("copy");
        let live = temp.path().join("live");
        init_cas_dir(&copy).unwrap();
        init_cas_dir(&live).unwrap();

        let _env = TestEnvGuard::with_optional_vars(&[(
            "CAS_ROOT",
            Some(live.join(".cas").to_str().unwrap()),
        )]);

        // Precedence is unchanged: CAS_ROOT still wins the actual resolution...
        assert_eq!(
            find_cas_root_from(&copy).unwrap(),
            live.join(".cas"),
            "CAS_ROOT precedence must NOT change — factory workers depend on it"
        );
        // ...but the losing root is knowable, which is what the notice reports.
        assert_eq!(
            find_cas_root_ignoring_env(&copy).unwrap(),
            copy.join(".cas")
        );
        assert!(
            root_override_notice(&live.join(".cas"), &copy.join(".cas")).is_some(),
            "a cwd store different from CAS_ROOT must be reported"
        );
    }

    #[test]
    #[ignore] // Uses global state (CAS_ROOT env var) - run with: cargo test -- --ignored
    fn test_cas_root_env_var() {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        let _env =
            TestEnvGuard::with_optional_vars(&[("CAS_ROOT", Some(cas_dir.to_str().unwrap()))]);

        // find_cas_root should use CAS_ROOT
        let found = find_cas_root().unwrap();
        assert_eq!(found, cas_dir);
    }

    #[test]
    #[ignore] // Uses global state (CAS_ROOT env var, CWD) - run with: cargo test -- --ignored
    fn test_cas_root_env_var_invalid_path() {
        let temp = TempDir::new().unwrap();
        // Canonicalize to handle macOS /var -> /private/var symlinks
        let temp_path = temp
            .path()
            .canonicalize()
            .expect("Failed to canonicalize temp path");

        // Create a real .cas dir to fall back to
        init_cas_dir(&temp_path).unwrap();

        let mut env = TestEnvGuard::with_optional_vars(&[(
            "CAS_ROOT",
            Some("/nonexistent/path/that/does/not/exist"),
        )]);
        env.set_current_dir(&temp_path);

        // Should fall back to directory walk and find the real .cas
        let found = find_cas_root().unwrap();
        assert_eq!(found, temp_path.join(".cas"));
    }
}
