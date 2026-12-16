//! `cas known-repos {list,status,bind,unbind,seed,prune-missing}` — inspect and
//! maintain the host repo registry.
//!
//! The registry itself lives in `~/.cas/cas.db::known_repos` and is upserted
//! automatically by `cas init`, factory daemon startup, and MCP server
//! startup. The commands here exist for diagnostics and for one-time seeding
//! on hosts that pre-date the auto-upsert hooks.

use anyhow::Result;
use cas_store::KnownRepoStore;
use clap::Subcommand;
use serde::Serialize;
use std::path::PathBuf;

use crate::store::known_repos::{
    KnownRepoState, classify_known_repo, ensure_host_schema, forget_known_repo_row_exact,
    host_scratch_roots, is_project_root, open_host_known_repo_store, project_inode_key,
    scratch_root_of,
};
use crate::worktree::discovery::{list_tracked_repos, seed};

#[derive(Subcommand, Clone, Debug)]
pub enum KnownReposCommands {
    /// Print every repo in the host-scoped known_repos registry.
    List,
    /// Show explicit selector bindings and validate their live host identity.
    Status,
    /// Explicitly bind a portable selector to one canonical repository root.
    Bind {
        /// Canonical repository root to select. Symlinks and nested paths are rejected.
        #[arg(long)]
        repo: PathBuf,
    },
    /// Remove one exact host-local selector binding. Repositories and their
    /// known-repo registrations are never removed.
    Unbind {
        /// Exact portable selector shown by `cas known-repos status`.
        selector: String,
    },
    /// Seed the registry from existing host state (sessions.cwd + session
    /// JSON files). Idempotent.
    Seed {
        /// Additionally scan $HOME up to depth 5 for `.cas/` directories.
        /// Slow on large home directories; opt in explicitly.
        #[arg(long)]
        scan_home: bool,
    },
    /// Remove registry rows for paths that no longer exist.
    ///
    /// Repository files are never deleted. A moved/restored checkout can be
    /// registered again with `cas init` or `cas known-repos seed`.
    PruneMissing {
        /// Report what would be removed without changing the registry.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove rows that are not real project roots, are below ~/Archive,
    /// or duplicate another row's filesystem directory.
    /// Repository files and explicit selector bindings are left untouched.
    Prune {
        /// Remove entries that fail the project-root predicate or duplicate an inode.
        #[arg(long)]
        invalid: bool,
        /// Report invalid rows without changing the registry.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove one registry row by path, whether or not the path still exists,
    /// along with any selector binding that points at it.
    ///
    /// This is the exit `prune-missing` cannot provide: a disposable root that
    /// is still on disk (a factory artifact copy, a probe fixture) is a live
    /// path, so pruning refuses it and the only remaining move was hand-written
    /// SQL. Repository files are never deleted.
    Forget {
        /// Repository root to remove from the host registry.
        path: PathBuf,
        /// Confirm forgetting the current project's own root.
        #[arg(long)]
        yes: bool,
    },
}

pub fn execute(cmd: &KnownReposCommands, json: bool) -> Result<()> {
    // `known-repos` is the bootstrap entry point for the registry, so we
    // install the schema here (idempotent) to cover hosts where `cas init`
    // predates the registry.
    ensure_host_schema()?;
    match cmd {
        KnownReposCommands::List => execute_list(json),
        KnownReposCommands::Status => execute_status(json),
        KnownReposCommands::Bind { repo } => execute_bind(repo),
        KnownReposCommands::Unbind { selector } => execute_unbind(selector),
        KnownReposCommands::Seed { scan_home } => execute_seed(*scan_home),
        KnownReposCommands::PruneMissing { dry_run } => execute_prune_missing(*dry_run),
        KnownReposCommands::Prune { invalid, dry_run } => {
            anyhow::ensure!(
                *invalid,
                "select a prune mode, for example `cas known-repos prune --invalid`"
            );
            execute_prune_invalid(*dry_run)
        }
        KnownReposCommands::Forget { path, yes } => execute_forget(path, *yes),
    }
}

fn execute_prune_invalid(dry_run: bool) -> Result<()> {
    let store = open_host_known_repo_store()?;
    let mut rows = store.list()?;
    rows.sort_by(|left, right| left.path.cmp(&right.path));
    let mut seen_inodes = std::collections::HashSet::new();
    let invalid = rows
        .into_iter()
        .filter(|repo| {
            !is_project_root(&repo.path)
                || project_inode_key(&repo.path).is_some_and(|inode| !seen_inodes.insert(inode))
        })
        .collect::<Vec<_>>();
    let mut affected = Vec::new();
    for repo in &invalid {
        if dry_run || forget_known_repo_row_exact(&repo.path)? > 0 {
            affected.push(&repo.path);
        }
    }
    println!(
        "{} invalid or duplicate known-repo row(s) {}. Repository files were not changed.",
        affected.len(),
        if dry_run {
            "would be removed (dry run)"
        } else {
            "removed"
        }
    );
    for path in affected {
        println!("  - {}", path.display());
    }
    Ok(())
}

/// What one `forget` actually changed. Returned rather than printed so the
/// receipt and the tests describe the same transaction.
#[derive(Debug, PartialEq, Eq)]
struct ForgetReport {
    removed: usize,
    unbound: Vec<String>,
}

fn execute_forget(path: &std::path::Path, yes: bool) -> Result<()> {
    let report = forget(path, yes)?;
    let target = canonical_or_owned(path);
    if report.removed == 0 && report.unbound.is_empty() {
        println!(
            "No known-repo row for {}. Nothing to forget; repository files were not changed.",
            target.display()
        );
        return Ok(());
    }
    println!(
        "Forgot {} known-repo row for {}. Repository files were not changed.",
        report.removed,
        target.display()
    );
    for selector in &report.unbound {
        println!("  - removed host-local binding `{selector}` (it pointed here)");
    }
    println!("Re-register it any time with `cas init` in that directory.");
    Ok(())
}

fn forget(path: &std::path::Path, yes: bool) -> Result<ForgetReport> {
    let target = canonical_or_owned(path);
    if !yes && is_current_project_root(&target) {
        anyhow::bail!(
            "refusing to forget {} — it is the current project root. Re-run with `--yes` if that \
             is really what you want; the registry row is what host-wide sweeps and `cas doctor`'s \
             cross-project scan use to find this project.",
            target.display()
        );
    }
    let store = open_host_known_repo_store()?;
    let removed = store.forget(&target)?;
    // Bindings are removed here (unlike `prune-missing`, which deliberately
    // preserves them): forgetting a path is an explicit operator instruction
    // about that exact repository, so leaving a selector aimed at it would
    // resolve to a root the registry no longer knows.
    let mut unbound = Vec::new();
    for binding in store.list_bindings()? {
        if canonical_or_owned(&binding.repo_root) == target {
            store.unbind(&binding.selector)?;
            unbound.push(binding.selector);
        }
    }
    unbound.sort();
    Ok(ForgetReport { removed, unbound })
}

fn canonical_or_owned(path: &std::path::Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Is `target` the root of the store this invocation is operating on?
/// `find_cas_root` resolves the `.cas` directory; its parent is the root.
fn is_current_project_root(target: &std::path::Path) -> bool {
    crate::store::detect::find_cas_root()
        .ok()
        .and_then(|cas_root| cas_root.parent().map(canonical_or_owned))
        .is_some_and(|root| root == target)
}

fn execute_bind(repo: &std::path::Path) -> Result<()> {
    let (selector, repo_root, git_common_dir) =
        crate::mcp::tools::core::task::repo_context::binding_identity_for_path(repo)
            .map_err(anyhow::Error::msg)?;
    let store = open_host_known_repo_store()?;
    let scratch = host_scratch_roots(&store.list()?)?;
    if let Some(base) = scratch_root_of(&scratch, &repo_root) {
        anyhow::bail!(
            "refusing to bind {}: it is below the scratch root {}, a throwaway checkout",
            repo_root.display(),
            base.display()
        );
    }
    store
        .bind(&selector, &repo_root, &git_common_dir)
        .map_err(anyhow::Error::from)?;
    println!(
        "Bound selector `{selector}` to host repository {}.",
        repo_root.display()
    );
    println!("Portable task and delivery records remain path-free.");
    Ok(())
}

fn execute_unbind(selector: &str) -> Result<()> {
    let store = open_host_known_repo_store()?;
    let removed = store.unbind(selector)?;
    if removed == 0 {
        println!("No host-local binding exists for selector `{selector}`.");
    } else {
        println!(
            "Removed host-local binding for selector `{selector}`. Repository registration and files were not changed."
        );
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum BindingState {
    Valid,
    Stale,
}

#[derive(Serialize)]
struct BindingRow {
    selector: String,
    repo_root: PathBuf,
    state: BindingState,
}

#[derive(Serialize)]
struct BindingReport {
    bindings: Vec<BindingRow>,
}

fn execute_status(json: bool) -> Result<()> {
    let store = open_host_known_repo_store()?;
    let report = BindingReport {
        bindings: store
            .list_bindings()?
            .into_iter()
            .map(|binding| {
                let state =
                    if crate::mcp::tools::core::task::repo_context::binding_is_live(&binding) {
                        BindingState::Valid
                    } else {
                        BindingState::Stale
                    };
                BindingRow {
                    selector: binding.selector,
                    repo_root: binding.repo_root,
                    state,
                }
            })
            .collect(),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.bindings.is_empty() {
        println!("No explicit host-local repository bindings.");
        return Ok(());
    }
    println!("{} host-local binding(s):", report.bindings.len());
    for binding in report.bindings {
        let state = match binding.state {
            BindingState::Valid => "valid",
            BindingState::Stale => "STALE",
        };
        println!(
            "  [{state}] {} -> {}",
            binding.selector,
            binding.repo_root.display()
        );
    }
    Ok(())
}

fn execute_prune_missing(dry_run: bool) -> Result<()> {
    let report = prune_missing(dry_run)?;
    if dry_run {
        println!(
            "Dry run: {} missing known-repo row(s) would be removed.",
            report.missing
        );
    } else {
        println!(
            "Removed {} missing known-repo row(s). Repository files were not changed.",
            report.removed
        );
    }
    if report.no_store > 0 {
        println!(
            "Retained {} registered root(s) without a Cassy store.",
            report.no_store
        );
        println!("  Remedy: run `cas init` there or `cas known-repos forget <path>`.");
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PruneMissingReport {
    pub(crate) missing: usize,
    pub(crate) no_store: usize,
    pub(crate) removed: usize,
}

pub(crate) fn prune_missing(dry_run: bool) -> Result<PruneMissingReport> {
    let store = open_host_known_repo_store()?;
    let classified = store
        .list()?
        .into_iter()
        .map(|repo| (repo.clone(), classify_known_repo(&repo.path)))
        .collect::<Vec<_>>();
    let missing = classified
        .iter()
        .filter(|(_, state)| matches!(state, KnownRepoState::MissingRoot))
        .map(|(repo, _)| repo)
        .collect::<Vec<_>>();
    let no_store = classified
        .iter()
        .filter(|(_, state)| matches!(state, KnownRepoState::MissingStore))
        .count();
    let mut removed = 0;
    if !dry_run {
        for repo in &missing {
            // Recheck immediately before the registry-only delete so a path
            // restored during the scan is retained.
            if matches!(classify_known_repo(&repo.path), KnownRepoState::MissingRoot) {
                removed += store.forget(&repo.path)?;
            }
        }
    }
    Ok(PruneMissingReport {
        missing: missing.len(),
        no_store,
        removed,
    })
}

#[derive(Serialize)]
struct RepoRow {
    path: PathBuf,
    healthy: bool,
    touch_count: u64,
}

#[derive(Serialize)]
struct RepoReport {
    repos: Vec<RepoRow>,
    binding_count: usize,
}

fn execute_list(json: bool) -> Result<()> {
    let report = RepoReport {
        repos: list_tracked_repos()?
            .into_iter()
            .map(|repo| RepoRow {
                path: repo.path,
                healthy: repo.healthy,
                touch_count: repo.touch_count,
            })
            .collect(),
        binding_count: open_host_known_repo_store()?.list_bindings()?.len(),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.repos.is_empty() {
        println!(
            "No known repos yet. Run `cas init` in a project, or `cas known-repos seed` to bootstrap from existing sessions."
        );
        return Ok(());
    }
    println!("{} known repo(s):", report.repos.len());
    for r in report.repos {
        let flag = if r.healthy { "ok    " } else { "MISSING" };
        println!(
            "  [{flag}] touch_count={:<4} {}",
            r.touch_count,
            r.path.display()
        );
    }
    if report.binding_count > 0 {
        println!(
            "{} explicit binding(s); run `cas known-repos status` for validated details.",
            report.binding_count
        );
    }
    Ok(())
}

fn execute_seed(scan_home: bool) -> Result<()> {
    eprintln!(
        "Seeding known_repos from sessions.cwd + ~/.cas/sessions/*.json{}...",
        if scan_home {
            " + $HOME walk (slow)"
        } else {
            ""
        }
    );
    let report = seed(scan_home)?;
    println!(
        "Seed complete: {} new, {} already-present, {} skipped (no .cas/), {} skipped (disposable root)",
        report.new.len(),
        report.existing.len(),
        report.skipped_missing.len(),
        report.skipped_disposable.len(),
    );
    if !report.new.is_empty() {
        println!("Newly registered:");
        for p in &report.new {
            println!("  + {}", p.display());
        }
    }
    if !report.skipped_missing.is_empty() {
        println!("Skipped (path has no .cas/ subdirectory):");
        for p in &report.skipped_missing {
            println!("  - {}", p.display());
        }
    }
    if !report.skipped_disposable.is_empty() {
        println!("Skipped (disposable root — a copy of a project, not a project):");
        for (path, reason) in &report.skipped_disposable {
            println!("  - {} ({reason})", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    #[test]
    fn prune_invalid_reports_then_removes_container_and_archive_rows() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let project = home.join("Projects/real");
            let container = home.join("Projects");
            let archive = home.join("Archive/old");
            for path in [&project, &archive] {
                std::fs::create_dir_all(path.join(".cas")).unwrap();
                std::fs::write(
                    path.join(".cas/config.toml"),
                    "[project]\ncanonical_id = \"real\"\n",
                )
                .unwrap();
            }
            let store = open_host_known_repo_store().unwrap();
            for path in [&project, &container, &archive] {
                store.upsert(path).unwrap();
            }
            execute_prune_invalid(true).unwrap();
            assert_eq!(store.count().unwrap(), 3);
            execute_prune_invalid(false).unwrap();
            let rows = store.list().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].path, project.canonicalize().unwrap());
        });
    }

    #[cfg(unix)]
    #[test]
    fn prune_invalid_collapses_duplicate_inode_rows() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let project = home.join("project");
            std::fs::create_dir_all(project.join(".cas")).unwrap();
            std::fs::write(
                project.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"project\"\n",
            )
            .unwrap();
            let alias = home.join("zzz-alias");
            std::os::unix::fs::symlink(&project, &alias).unwrap();
            let store = open_host_known_repo_store().unwrap();
            store.upsert(&project).unwrap();
            // Legacy rows can carry a second bind-mount spelling. Insert the
            // alias literally because the store canonicalizes new upserts.
            let db = rusqlite::Connection::open(home.join(".cas/cas.db")).unwrap();
            db.execute(
                "INSERT INTO known_repos(path, first_seen_at, last_touched_at, touch_count) VALUES (?1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 1)",
                [alias.to_string_lossy().to_string()],
            ).unwrap();
            assert_eq!(store.count().unwrap(), 2);
            execute_prune_invalid(false).unwrap();
            assert_eq!(store.count().unwrap(), 1);
            assert_eq!(
                store.list().unwrap()[0].path,
                project.canonicalize().unwrap()
            );
        });
    }

    #[test]
    fn prune_missing_dry_run_is_non_mutating_and_apply_keeps_existing_paths() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let existing = home.join("existing");
            let missing = home.join("missing");
            std::fs::create_dir(&existing).unwrap();
            let store = open_host_known_repo_store().unwrap();
            store.upsert(&existing).unwrap();
            store.upsert(&missing).unwrap();

            assert_eq!(
                prune_missing(true).unwrap(),
                PruneMissingReport {
                    missing: 1,
                    no_store: 1,
                    removed: 0,
                }
            );
            assert_eq!(store.count().unwrap(), 2);

            assert_eq!(
                prune_missing(false).unwrap(),
                PruneMissingReport {
                    missing: 1,
                    no_store: 1,
                    removed: 1,
                }
            );
            let rows = store.list().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].path, existing.canonicalize().unwrap());
        });
    }

    #[test]
    fn prune_missing_distinguishes_a_live_root_without_a_cas_store() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let without_store = home.join("registered-without-cas");
            std::fs::create_dir_all(&without_store).unwrap();
            let store = open_host_known_repo_store().unwrap();
            store.upsert(&without_store).unwrap();

            assert_eq!(
                prune_missing(true).unwrap(),
                PruneMissingReport {
                    missing: 0,
                    no_store: 1,
                    removed: 0,
                }
            );
            assert_eq!(store.count().unwrap(), 1);
        });
    }

    /// cas-647c: the incident had no exit. `prune-missing` only removes rows
    /// whose path is gone; the artifacts fixture still existed, so the
    /// supervisor had to hand-write `DELETE FROM known_repos`. `forget` is that
    /// missing verb: it removes the row and any binding that points at it,
    /// prints a receipt, and never touches the files.
    #[test]
    fn forget_removes_a_live_registry_row_and_its_bindings_and_is_idempotent_cas_647c() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let fixture = home.join("fresh-proxy");
            std::fs::create_dir_all(fixture.join(".git")).unwrap();
            let keep = home.join("myproject");
            std::fs::create_dir_all(&keep).unwrap();

            let store = open_host_known_repo_store().unwrap();
            store.upsert(&keep).unwrap();
            store
                .bind("project:fresh-proxy", &fixture, &fixture.join(".git"))
                .unwrap();
            assert_eq!(store.count().unwrap(), 2);

            let report = forget(&fixture, false).unwrap();
            assert_eq!(report.removed, 1);
            assert_eq!(report.unbound, vec!["project:fresh-proxy".to_string()]);
            assert_eq!(store.count().unwrap(), 1);
            assert!(store.get_binding("project:fresh-proxy").unwrap().is_none());
            assert!(
                fixture.exists(),
                "forget must never delete repository files"
            );

            // Idempotent: a second run is a no-op receipt, not an error.
            assert_eq!(
                forget(&fixture, false).unwrap(),
                ForgetReport {
                    removed: 0,
                    unbound: Vec::new(),
                }
            );
            assert_eq!(store.count().unwrap(), 1);
        });
    }

    /// Forgetting the store you are standing in is almost always a mistake, so
    /// it needs an explicit `--yes`.
    #[test]
    fn forget_refuses_the_current_project_root_without_yes_cas_647c() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            // TestEnvGuard pins CAS_ROOT to <home>/.cas, so <home> is the
            // current project root.
            let store = open_host_known_repo_store().unwrap();
            store.upsert(home).unwrap();

            let refusal = forget(home, false).unwrap_err().to_string();

            assert!(refusal.contains("--yes"), "{refusal}");
            assert_eq!(store.count().unwrap(), 1, "refusal must not mutate");

            assert_eq!(forget(home, true).unwrap().removed, 1);
            assert_eq!(store.count().unwrap(), 0);
        });
    }

    #[test]
    fn bind_refuses_a_scratch_repository_cas_ad27() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let root = fixtures.path().canonicalize().unwrap();
            let scratch = root.join("scratch");
            std::fs::write(
                home.join(".cas/config.toml"),
                format!(
                    "[factory]\nscratch_root = {:?}\n",
                    scratch.display().to_string()
                ),
            )
            .unwrap();
            let make_repo = |repo: &std::path::Path, id: &str| {
                std::fs::create_dir_all(repo.join(".cas")).unwrap();
                std::fs::write(
                    repo.join(".cas/config.toml"),
                    format!("[project]\ncanonical_id = \"{id}\"\n"),
                )
                .unwrap();
                assert!(
                    crate::bounded_process::Command::new("git")
                        .arg("-C")
                        .arg(repo)
                        .args(["init", "-q"])
                        .status()
                        .unwrap()
                        .success()
                );
            };
            let real = root.join("real");
            let throwaway = scratch.join("p1");
            make_repo(&real, "real");
            make_repo(&throwaway, "p1");
            let store = open_host_known_repo_store().unwrap();

            crate::store::known_repos::with_stalled_registry_reads([home.join(".cas/config.toml")], || {
                assert!(execute_bind(&throwaway).is_err());
                assert_eq!(store.count().unwrap(), 0);
                assert!(store.list_bindings().unwrap().is_empty());
            });
            execute_bind(&real).unwrap();
            assert_eq!(store.count().unwrap(), 1);
            assert_eq!(store.list_bindings().unwrap().len(), 1);

            assert!(execute_bind(&throwaway).is_err());
            assert_eq!(store.count().unwrap(), 1);
            assert_eq!(store.list_bindings().unwrap().len(), 1);
        });
    }

    #[test]
    fn prune_missing_never_removes_or_rebinds_stale_selector_binding() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let stale = home.join("removed");
            std::fs::create_dir_all(stale.join(".git")).unwrap();
            let store = open_host_known_repo_store().unwrap();
            store
                .bind("project:stale", &stale, &stale.join(".git"))
                .unwrap();
            std::fs::remove_dir_all(&stale).unwrap();

            assert_eq!(
                prune_missing(false).unwrap(),
                PruneMissingReport {
                    missing: 1,
                    no_store: 0,
                    removed: 1,
                }
            );
            assert_eq!(store.count().unwrap(), 0);
            assert!(
                store.get_binding("project:stale").unwrap().is_some(),
                "stale binding must remain explicit until operator unbind"
            );
        });
    }
}
