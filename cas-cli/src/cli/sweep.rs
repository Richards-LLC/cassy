//! `cas worktree sweep` / `cas sweep-all` — reclaim factory worktree directories.
//!
//! Wraps the pure sweep logic in `crate::worktree::sweep` with human-readable
//! stdout formatting. The sweep module itself returns structured reports; the
//! command-line interaction (flag parsing, "would do" vs. "did", per-repo
//! counts, cumulative bytes) lives here.

use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use clap::Args;

use crate::worktree::sweep::{
    Disposition, RepoSweepReport, SweepOptions, git_primary_repo_root, sweep_all_known,
    sweep_one_repo,
};

/// Flags shared by `cas worktree sweep` and `cas sweep-all`.
#[derive(Args, Clone, Debug)]
pub struct SweepBaseArgs {
    /// Report only — do not remove any worktree.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Clone, Debug)]
pub struct SweepArgs {
    /// Sweep every repo in the host known_repos registry instead of just the
    /// current repo.
    #[arg(long)]
    pub all_repos: bool,
    #[command(flatten)]
    pub base: SweepBaseArgs,
}

/// `cas worktree sweep`.
pub fn execute_sweep(args: &SweepArgs) -> Result<()> {
    let opts = SweepOptions {
        dry_run: args.base.dry_run,
    };

    if args.all_repos {
        return run_all(opts);
    }

    let cwd = std::env::current_dir()?;
    let repo_root = find_repo_root(&cwd)?;
    let report = sweep_one_repo(&repo_root, opts);
    print_repo(&report, opts);
    Ok(())
}

/// `cas sweep-all` — equivalent to `cas worktree sweep --all-repos`. No
/// `--all-repos` flag here because it is redundant at this entry point.
pub fn execute_sweep_all(args: &SweepBaseArgs) -> Result<()> {
    let opts = SweepOptions {
        dry_run: args.dry_run,
    };
    run_all(opts)
}

fn run_all(opts: SweepOptions) -> Result<()> {
    let report = sweep_all_known(opts)?;
    if report.repos.is_empty() {
        println!(
            "No repos in the host known_repos registry. \
             Run `cas known-repos seed` to bootstrap from existing state, or \
             `cas init` in a repo to register it."
        );
        return Ok(());
    }
    for repo in &report.repos {
        print_repo(repo, opts);
    }
    let removed = report.total_removed();
    let skipped = report.total_skipped();
    let bytes = report.total_bytes_reclaimed();
    println!(
        "\n— Total: {removed} removed, {skipped} skipped across {} repo(s){} ({}) —",
        report.repos.len(),
        if opts.dry_run { " (dry run)" } else { "" },
        format_bytes(bytes),
    );
    // Log the summary line to the host sweep log for Unit 3's debounce
    // mtime check to be meaningful to humans grepping the log later.
    append_log_line(&format!(
        "{} {} mode={} repos={} removed={} skipped={} bytes={}",
        chrono::Utc::now().to_rfc3339(),
        env!("CARGO_PKG_VERSION"),
        if opts.dry_run { "dry" } else { "wet" },
        report.repos.len(),
        removed,
        skipped,
        bytes,
    ));
    Ok(())
}

fn print_repo(report: &RepoSweepReport, _opts: SweepOptions) {
    println!("\n{}", report.repo_root.display());
    if let Some(err) = &report.repo_error {
        println!("  ! {err}");
        return;
    }
    if let Some((reference, commit)) = &report.comparison {
        println!("  Compared with {reference} ({commit})");
    }
    if report.worktrees.is_empty() {
        println!("  (no factory worktrees)");
        return;
    }
    for wt in &report.worktrees {
        println!(
            "  {} {}",
            badge(&wt.disposition),
            wt.worktree_path.display()
        );
        if let Some(detail) = detail(&wt.disposition) {
            println!("      {detail}");
        }
    }
    println!(
        "  → {} removed, {} skipped{}",
        report.removed_count(),
        report.skipped_count(),
        if report.prune_ran { ", prune ran" } else { "" },
    );
}

fn badge(d: &Disposition) -> &'static str {
    match d {
        Disposition::Removed => "[removed]       ",
        Disposition::SkippedLive { .. } => "[skip: live]    ",
        Disposition::SkippedLocked { .. } => "[skip: locked]  ",
        Disposition::SkippedDirty { .. } => "[skip: dirty]   ",
        Disposition::SkippedUnmerged { .. } => "[skip: unmerged]",
        Disposition::SkippedDirtyUnmerged { .. } => "[skip: d+u]     ",
        Disposition::SkippedExternalSymlinks { .. } => "[skip: links]   ",
        Disposition::WouldRemove => "[would remove]  ",
        Disposition::Error { .. } => "[error]         ",
    }
}

fn detail(d: &Disposition) -> Option<String> {
    match d {
        Disposition::SkippedLive { worker } => Some(format!(
            "{worker} is live; sweep never touches a live worker's worktree"
        )),
        Disposition::SkippedLocked { reason } => Some(match reason {
            Some(reason) => format!(
                "locked in Git ({reason}); unlock with `git worktree unlock` before sweeping"
            ),
            None => "locked in Git; unlock with `git worktree unlock` before sweeping".to_string(),
        }),
        Disposition::SkippedDirty { modified_files } => Some(format!(
            "{modified_files} modified file(s); commit or discard them first"
        )),
        Disposition::SkippedUnmerged { unmerged_commits } => Some(format!(
            "{unmerged_commits} unmerged commit(s); merge or delete the branch first"
        )),
        Disposition::SkippedDirtyUnmerged {
            modified_files,
            unmerged_commits,
        } => Some(format!(
            "{modified_files} modified + {unmerged_commits} unmerged; \
             dirty and unmerged worktrees are never auto-removed"
        )),
        Disposition::SkippedExternalSymlinks { links } => Some(format!(
            "{} live link(s) from primary node_modules resolve into this worktree; run the package-manager reinstall before retrying ({})",
            links.len(),
            links
                .iter()
                .map(|link| format!("{} -> {}", link.link.display(), link.target.display()))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        Disposition::Error { reason } => Some(reason.clone()),
        _ => None,
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn find_repo_root(cwd: &std::path::Path) -> Result<PathBuf> {
    let env_cas_root = cas_core::env_overlay::var_os("CAS_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    resolve_single_repo_root(cwd, env_cas_root.as_deref())
}

fn resolve_single_repo_root(
    cwd: &std::path::Path,
    env_cas_root: Option<&std::path::Path>,
) -> Result<PathBuf> {
    // Single-repository `cas worktree sweep` must stay inside the Git
    // repository containing `cwd` (resolving linked worktrees back to their
    // primary repository) and refuse whenever an inherited `CAS_ROOT` points
    // outside that repository.
    let repo_root = git_primary_repo_root(cwd).map_err(|git_err| {
        if let Some(cas_root) = env_cas_root {
            anyhow::anyhow!(
                "Refusing to sweep outside a Git repository ({git_err}). \
                 Single-repository `cas worktree sweep` will not follow CAS_ROOT ({}) \
                 outside its repository. Run from inside that repository, or pass --all-repos.",
                cas_root.display(),
            )
        } else {
            anyhow::anyhow!(
                "Not inside a Cassy-initialized Git repository ({git_err}). \
                 Run `cas init` in a repository, or pass --all-repos to sweep every known repo."
            )
        }
    })?;

    let expected_cas_root = repo_root.join(".cas");
    let expected_cas_is_real_dir = std::fs::symlink_metadata(&expected_cas_root)
        .is_ok_and(|md| !md.file_type().is_symlink() && md.is_dir());

    if let Some(cas_root) = env_cas_root {
        let resolved_env_cas_root = if cas_root.is_absolute() {
            cas_root.to_path_buf()
        } else {
            cwd.join(cas_root)
        };
        let matches_cwd_repo = expected_cas_is_real_dir
            && matches!(
                (
                    std::fs::canonicalize(&resolved_env_cas_root),
                    std::fs::canonicalize(&expected_cas_root),
                ),
                (Ok(env_canon), Ok(expected_canon)) if env_canon == expected_canon
            );
        if !matches_cwd_repo {
            anyhow::bail!(
                "Refusing to sweep: CAS_ROOT points outside the current Git repository.\n\
                 \x20 current Git repository: {}\n\
                 \x20 expected store:         {}\n\
                 \x20 CAS_ROOT:               {}\n\
                 Run from inside the target repository, clear CAS_ROOT \
                 (`env -u CAS_ROOT cas worktree sweep`), or pass `--all-repos`.",
                repo_root.display(),
                expected_cas_root.display(),
                cas_root.display(),
            );
        }
    }

    let initialized = expected_cas_is_real_dir
        && crate::store::find_cas_root_ignoring_env(&repo_root)
            .ok()
            .and_then(|found| std::fs::canonicalize(found).ok())
            .zip(std::fs::canonicalize(&expected_cas_root).ok())
            .is_some_and(|(found, expected)| found == expected);
    let explicit_matching_dir = env_cas_root.is_some() && expected_cas_is_real_dir;

    if !initialized && !explicit_matching_dir {
        anyhow::bail!(
            "Not inside a Cassy-initialized repo ({}). Run `cas init`, \
             or pass --all-repos to sweep every known repo.",
            repo_root.display(),
        );
    }

    Ok(repo_root)
}

fn append_log_line(line: &str) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let logs = home.join(".cas").join("logs");
    if let Err(e) = std::fs::create_dir_all(&logs) {
        tracing::warn!(error = %e, "could not create ~/.cas/logs");
        return;
    }
    let path = logs.join("global-sweep.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use cas_types::{Agent, AgentRole, AgentStatus};

    use super::*;
    use crate::store::KnownRepoStore;
    use crate::store::known_repos::{ensure_host_schema, open_host_known_repo_store};
    use crate::test_env_guard::TestEnvGuard;

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap_or_else(|e| panic!("git {args:?} in {}: {e}", dir.display()));
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_git_repo(parent: &Path, name: &str, init_cas: bool) -> PathBuf {
        let repo = parent.join(name);
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        git_ok(&repo, &["config", "user.email", "t@t.com"]);
        git_ok(&repo, &["config", "user.name", "Test"]);
        git_ok(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join(".gitignore"), "*.local\n").unwrap();
        fs::write(repo.join("README.md"), format!("{name}\n")).unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "initial"]);
        if init_cas {
            let cas = repo.join(".cas");
            fs::create_dir_all(&cas).unwrap();
            let _ = crate::store::open_agent_store(&cas).unwrap();
        }
        repo.canonicalize().unwrap()
    }

    fn add_worktree(repo: &Path, path: &Path, branch: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        git_ok(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                branch,
                path.to_str().unwrap(),
                "main",
            ],
        );
        path.canonicalize().unwrap()
    }

    #[test]
    fn single_repo_cli_sweep_stays_inside_cwd_repo_and_honors_locks() {
        let mut env = TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        ensure_host_schema().unwrap();

        // Session repo A (with an idle eligible worktree and a live linked worker).
        let repo_a = init_git_repo(&home, "session-a", true);
        let a_eligible = add_worktree(
            &repo_a,
            &repo_a.join(".cas/worktrees/a-eligible"),
            "factory/a-eligible",
        );
        let a_sentinel = a_eligible.join("keep.local");
        let a_sentinel_bytes = b"sentinel:session-a\n";
        fs::write(&a_sentinel, a_sentinel_bytes).unwrap();

        let a_worker = add_worktree(
            &repo_a,
            &repo_a.join(".cas/worktrees/live-worker"),
            "factory/live-worker",
        );
        let a_worker_sub = a_worker.join("nested/dir");
        fs::create_dir_all(&a_worker_sub).unwrap();
        let mut worker = Agent::new("id-live-worker".into(), "live-worker".into());
        worker.role = AgentRole::Worker;
        worker.status = AgentStatus::Active;
        worker.last_heartbeat = chrono::Utc::now();
        crate::store::open_agent_store(&repo_a.join(".cas"))
            .unwrap()
            .register(&worker)
            .unwrap();

        // Valid linked worktree outside `.cas/worktrees/` (e.g. custom base_path).
        let a_custom_worker = add_worktree(
            &repo_a,
            &home.join("custom-wt/a-custom"),
            "factory/a-custom",
        );

        // Unrelated scratch repo B (uninitialized), unrelated Cassy-initialized
        // repo B2, nested standalone repo inside A's worker, and a non-Git dir.
        let repo_b_uninit = init_git_repo(&home, "scratch-b-uninit", false);
        let repo_b_init = init_git_repo(&home, "repo-b-init", true);
        let b_locked = add_worktree(
            &repo_b_init,
            &repo_b_init.join(".cas/worktrees/b-locked"),
            "factory/b-locked",
        );
        let b_locked_sentinel = b_locked.join("keep.local");
        let b_locked_bytes = b"sentinel:b-locked\n";
        fs::write(&b_locked_sentinel, b_locked_bytes).unwrap();
        let b_lock_note = "hold:cli";
        git_ok(
            &repo_b_init,
            &[
                "worktree",
                "lock",
                "--reason",
                b_lock_note,
                b_locked.to_str().unwrap(),
            ],
        );
        let b_eligible = add_worktree(
            &repo_b_init,
            &repo_b_init.join(".cas/worktrees/b-eligible"),
            "factory/b-eligible",
        );
        let b_eligible_sentinel = b_eligible.join("keep.local");
        fs::write(&b_eligible_sentinel, b"sentinel:b-eligible\n").unwrap();

        let nested_repo = init_git_repo(&a_worker, "nested-unrelated", false);
        let non_git_dir = home.join("plain-dir");
        fs::create_dir_all(&non_git_dir).unwrap();

        // 1. Two-repo mismatch control: inherited session CAS_ROOT=A/.cas must
        //    never sweep A (or B) from unrelated cwd B, nested repo, or non-Git dir,
        //    and dry/wet runs must agree.
        env.set("CAS_ROOT", repo_a.join(".cas"));
        for unrelated_cwd in [&repo_b_uninit, &repo_b_init, &nested_repo, &non_git_dir] {
            env.set_current_dir(unrelated_cwd);
            let dry = execute_sweep(&SweepArgs {
                all_repos: false,
                base: SweepBaseArgs { dry_run: true },
            });
            let wet = execute_sweep(&SweepArgs {
                all_repos: false,
                base: SweepBaseArgs { dry_run: false },
            });
            assert!(
                dry.is_err(),
                "dry-run from {} with inherited CAS_ROOT=A must refuse",
                unrelated_cwd.display()
            );
            assert!(
                wet.is_err(),
                "wet-run from {} with inherited CAS_ROOT=A must refuse",
                unrelated_cwd.display()
            );
        }
        assert!(a_eligible.exists(), "session A worktree must survive mismatch");
        assert_eq!(fs::read(&a_sentinel).unwrap(), a_sentinel_bytes);
        assert!(b_eligible.exists() && b_locked.exists());
        assert_eq!(fs::read(&b_locked_sentinel).unwrap(), b_locked_bytes);

        // 2. Valid linked-worker invocations (default `.cas/worktrees`, subdir,
        //    and custom path) still resolve Repo A with matching or unset CAS_ROOT.
        for linked_cwd in [&a_worker, &a_worker_sub, &a_custom_worker] {
            assert_eq!(find_repo_root(linked_cwd).unwrap(), repo_a);
        }
        env.set_current_dir(&a_worker_sub);
        execute_sweep(&SweepArgs {
            all_repos: false,
            base: SweepBaseArgs { dry_run: true },
        })
        .unwrap();
        assert!(a_eligible.exists(), "dry-run must preserve eligible worktree");

        env.remove("CAS_ROOT");
        assert_eq!(find_repo_root(&a_worker).unwrap(), repo_a);
        execute_sweep(&SweepArgs {
            all_repos: false,
            base: SweepBaseArgs { dry_run: false },
        })
        .unwrap();
        assert!(
            !a_eligible.exists(),
            "valid linked-worker wet sweep must reclaim idle eligible sibling"
        );
        assert!(a_worker.exists(), "live linked worker must survive");

        // 3. Explicit matching fixture CAS_ROOT=B/.cas in cwd=B: dry and wet
        //    agree on the locked checkout (kept with sentinel intact), while
        //    the unlocked eligible sibling is reclaimed on wet run.
        env.set("CAS_ROOT", repo_b_init.join(".cas"));
        env.set_current_dir(&repo_b_init);
        assert_eq!(find_repo_root(&repo_b_init).unwrap(), repo_b_init);
        let dry_report = sweep_one_repo(&repo_b_init, SweepOptions { dry_run: true });
        assert!(dry_report.worktrees.iter().any(|w| {
            w.worktree_path == b_locked
                && matches!(
                    w.disposition,
                    Disposition::SkippedLocked {
                        reason: Some(ref r)
                    } if r == b_lock_note
                )
        }));
        assert!(dry_report.worktrees.iter().any(|w| {
            w.worktree_path == b_eligible && matches!(w.disposition, Disposition::WouldRemove)
        }));
        execute_sweep(&SweepArgs {
            all_repos: false,
            base: SweepBaseArgs { dry_run: true },
        })
        .unwrap();
        assert!(b_locked.exists() && b_eligible.exists());

        execute_sweep(&SweepArgs {
            all_repos: false,
            base: SweepBaseArgs { dry_run: false },
        })
        .unwrap();
        assert!(b_locked.exists(), "locked checkout must survive CLI sweep");
        assert_eq!(fs::read(&b_locked_sentinel).unwrap(), b_locked_bytes);
        assert!(
            !b_eligible.exists(),
            "unlocked eligible sibling must be reclaimed by CLI sweep"
        );

        // 4. Explicit `--all-repos` semantics remain intact even when cwd is an
        //    unrelated repo with inherited CAS_ROOT.
        let a_all = add_worktree(
            &repo_a,
            &repo_a.join(".cas/worktrees/a-all"),
            "factory/a-all",
        );
        let b_all = add_worktree(
            &repo_b_init,
            &repo_b_init.join(".cas/worktrees/b-all"),
            "factory/b-all",
        );
        let store = open_host_known_repo_store().unwrap();
        store.upsert(&repo_a).unwrap();
        store.upsert(&repo_b_init).unwrap();

        env.set("CAS_ROOT", repo_a.join(".cas"));
        env.set_current_dir(&repo_b_uninit);
        execute_sweep(&SweepArgs {
            all_repos: true,
            base: SweepBaseArgs { dry_run: true },
        })
        .unwrap();
        assert!(a_all.exists() && b_all.exists());

        execute_sweep(&SweepArgs {
            all_repos: true,
            base: SweepBaseArgs { dry_run: false },
        })
        .unwrap();
        assert!(!a_all.exists(), "--all-repos must reclaim eligible worktree in A");
        assert!(!b_all.exists(), "--all-repos must reclaim eligible worktree in B");
        assert!(b_locked.exists(), "--all-repos must still honor Git locks");
        assert_eq!(fs::read(&b_locked_sentinel).unwrap(), b_locked_bytes);
        assert!(a_worker.exists(), "--all-repos must still preserve live workers");
    }
}
