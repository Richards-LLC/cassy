//! Integration tests for the opportunistic cross-repo sweep.

use std::fs;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::Duration;

use crate::config::WorktreesConfig;
use crate::store::KnownRepoStore;
use crate::store::known_repos::{ensure_host_schema, open_host_known_repo_store};
use crate::test_env_guard::TestEnvGuard;
use crate::worktree::sweep::opportunistic::{
    OpportunisticOutcome, debounce_file, is_due, log_file, run_forced, run_if_due,
};

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn bootstrap_repo(parent: &Path, name: &str) -> PathBuf {
    let repo = parent.join(name);
    fs::create_dir_all(repo.join(".cas")).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    git_ok(&repo, &["config", "user.email", "t@t.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    git_ok(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "initial"]);
    repo
}

fn add_worktree_at_aged(repo: &Path, root: &Path, name: &str, age: Duration) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(root).unwrap();
    git_ok(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            &format!("factory/{name}"),
            path.to_str().unwrap(),
            "main",
        ],
    );
    git_ok(&path, &["config", "user.email", "t@t.com"]);
    git_ok(&path, &["config", "user.name", "Test"]);
    git_ok(&path, &["config", "commit.gpgsign", "false"]);
    set_mtime_back(&path, age);
    path
}

fn add_worktree_aged(repo: &Path, name: &str, age: Duration) -> PathBuf {
    add_worktree_at_aged(repo, &repo.join(".cas").join("worktrees"), name, age)
}

fn set_mtime_back(path: &Path, age: Duration) {
    let target = std::time::SystemTime::now() - age;
    let ft = filetime::FileTime::from_system_time(target);
    filetime::set_file_mtime(path, ft).unwrap();
}

fn register(repo: &Path) {
    let store = open_host_known_repo_store().unwrap();
    store.upsert(repo).unwrap();
}

fn ttl_zero() -> WorktreesConfig {
    WorktreesConfig {
        abandon_ttl_hours: 0,
        global_sweep_debounce_secs: 0,
        sweep_claude_agent_dirs: true,
        ..Default::default()
    }
}

#[test]
fn reclaims_old_clean_worktree() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        let wt = add_worktree_aged(&repo, "old-clean", Duration::from_secs(48 * 3600));
        register(&repo);

        #[cfg(target_os = "macos")]
        {
            let db = repo.join(".cas/cas.db");
            let target = home.join("Documents/cas.db");
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&target, &db).unwrap();
            let guarded = run_forced(&ttl_zero()).unwrap();
            assert!(guarded.per_repo[0].repo_error.as_deref().unwrap().contains("privacy-protected"));
            assert!(wt.exists() && !target.exists());
            fs::remove_file(db).unwrap();

            let cfg = repo.join(".cas/config.toml");
            let cfg_target = home.join("Documents/config.toml");
            std::os::unix::fs::symlink(&cfg_target, &cfg).unwrap();
            let guarded_cfg = run_forced(&ttl_zero()).unwrap();
            assert!(guarded_cfg.per_repo[0].repo_error.is_some());
            assert!(wt.exists() && !cfg_target.exists());
            fs::remove_file(cfg).unwrap();
        }

        let s = run_forced(&ttl_zero()).unwrap();
        assert_eq!(s.reclaimed, 1);
        assert_eq!(s.young_preserved, 0);
        assert!(!wt.exists(), "clean old worktree must be removed");
    });
}

/// GH #529: the TTL-driven GC has a separate deletion path from the manual
/// sweep. A live pnpm-style primary-checkout link into the aged worktree must
/// block this path too, otherwise GC creates broken imports long after the
/// linking mistake.
#[cfg(unix)]
#[test]
fn preserves_old_worktree_linked_from_primary_node_modules() {
    use std::os::unix::fs::symlink;

    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        fs::write(repo.join("package.json"), "{}").unwrap();
        let wt = add_worktree_aged(&repo, "pnpm-link", Duration::from_secs(48 * 3600));
        let package = wt.join("node_modules/.pnpm/pkg@1/node_modules/pkg");
        fs::create_dir_all(&package).unwrap();
        let link = repo.join("node_modules/pkg");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&package, &link).unwrap();
        register(&repo);

        let summary = run_forced(&ttl_zero()).unwrap();
        let outcome = &summary.per_repo[0].entries[0].1;
        match outcome {
            OpportunisticOutcome::InboundSymlinksBlocked { links } => {
                assert_eq!(links.len(), 1, "links: {links:?}");
                assert_eq!(links[0].link, link);
            }
            other => panic!("expected inbound-link refusal, got {other:?}"),
        }
        assert!(wt.exists(), "worktree must survive the refusal");
        assert!(link.exists(), "dependency link must remain live");
    });
}

#[test]
fn preserves_old_worktree_of_a_live_worker_cas_0716() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        let age = Duration::from_secs(48 * 3600);
        let live = add_worktree_aged(&repo, "live-worker", age);
        let retired = add_worktree_aged(&repo, "retired-worker", age);
        let mut worker = cas_types::Agent::new("id-live".into(), "live-worker".into());
        worker.role = cas_types::AgentRole::Worker;
        crate::store::open_agent_store(&repo.join(".cas"))
            .unwrap()
            .register(&worker)
            .unwrap();
        register(&repo);

        let s = run_forced(&ttl_zero()).unwrap();
        assert_eq!((s.preserved, s.reclaimed), (1, 1));
        assert!(live.exists(), "a live worker's worktree must survive");
        assert!(!retired.exists());
    });
}

#[test]
fn preserves_old_dirty_and_unmerged_worktrees() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        let age = Duration::from_secs(48 * 3600);
        let dirty = add_worktree_aged(&repo, "old-dirty", age);
        fs::write(dirty.join("wip.txt"), "uncommitted work\n").unwrap();
        let unmerged = add_worktree_aged(&repo, "old-unmerged", age);
        fs::write(unmerged.join("feature.txt"), "committed work\n").unwrap();
        git_ok(&unmerged, &["add", "."]);
        git_ok(&unmerged, &["commit", "-q", "-m", "feature"]);
        register(&repo);

        let s = run_forced(&ttl_zero()).unwrap();
        assert_eq!((s.preserved, s.reclaimed), (2, 0));
        assert!(dirty.join("wip.txt").exists());
        assert!(unmerged.join("feature.txt").exists());
        assert!(!repo.join(".cas/salvage").exists());
    });
}

#[test]
fn preserves_young_worktree() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        let wt = add_worktree_aged(&repo, "fresh", Duration::from_secs(10));
        register(&repo);

        let config = WorktreesConfig {
            abandon_ttl_hours: 24,
            ..ttl_zero()
        };
        let s = run_forced(&config).unwrap();
        assert_eq!(s.young_preserved, 1);
        assert_eq!(s.reclaimed, 0);
        assert!(wt.exists());
    });
}

#[test]
fn claude_agent_dirs_feature_flag_respected() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        // Simulated .claude worktree: a real git worktree with agent- prefix.
        let agent_dir = repo.join(".claude/worktrees/agent-foo");
        fs::create_dir_all(agent_dir.parent().unwrap()).unwrap();
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "agent/foo",
                agent_dir.to_str().unwrap(),
                "main",
            ],
        );
        set_mtime_back(&agent_dir, Duration::from_secs(48 * 3600));
        register(&repo);

        // Flag off → agent dir must be preserved.
        let off = WorktreesConfig {
            sweep_claude_agent_dirs: false,
            ..ttl_zero()
        };
        let s = run_forced(&off).unwrap();
        assert_eq!(s.reclaimed, 0);
        assert!(agent_dir.exists(), "feature flag off preserves agent dir");

        // Flag on → agent dir reclaimed.
        let s = run_forced(&ttl_zero()).unwrap();
        assert_eq!(s.reclaimed, 1);
        assert!(!agent_dir.exists());
    });
}

#[test]
fn non_agent_prefix_in_claude_dir_is_ignored() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        // A random dir that isn't an agent-* worktree — must not be touched.
        let random = repo.join(".claude/worktrees/not-an-agent");
        fs::create_dir_all(&random).unwrap();
        fs::write(random.join("do-not-delete"), "preserve me").unwrap();
        set_mtime_back(&random, Duration::from_secs(48 * 3600));
        register(&repo);

        let s = run_forced(&ttl_zero()).unwrap();
        assert_eq!(s.reclaimed, 0);
        assert!(random.exists(), "non-agent-* dir must not be swept");
    });
}

#[test]
fn cross_repo_iteration_continues_on_failure() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let a = bootstrap_repo(home, "a");
        let wt_a = add_worktree_aged(&a, "w1", Duration::from_secs(48 * 3600));
        // b is registered but has no .cas/ — unhealthy.
        let b = home.join("b-moved");
        register(&a);
        let store = open_host_known_repo_store().unwrap();
        store.upsert(&b).unwrap();

        let s = run_forced(&ttl_zero()).unwrap();
        assert_eq!(s.repos_visited, 2);
        assert_eq!(
            s.reclaimed, 1,
            "healthy repo swept despite unhealthy sibling"
        );
        assert!(!wt_a.exists());
        let unhealthy_rec = s
            .per_repo
            .iter()
            .find(|r| r.repo_root.ends_with("b-moved"))
            .unwrap();
        assert!(unhealthy_rec.repo_error.is_some());
    });
}

#[test]
fn debounce_gates_run_if_due() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let _ = bootstrap_repo(home, "repo");
        register(&home.join("repo"));

        let config = WorktreesConfig {
            global_sweep_debounce_secs: 3600,
            ..ttl_zero()
        };
        // No debounce file yet → due.
        assert!(is_due(config.global_sweep_debounce_secs).unwrap());
        let first = run_if_due(&config).unwrap();
        assert!(first.is_some());
        assert!(debounce_file().exists());

        // Immediately re-run → debounce blocks.
        let second = run_if_due(&config).unwrap();
        assert!(second.is_none(), "debounce must block immediate re-run");
    });
}

#[test]
fn writes_summary_line_to_global_sweep_log() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        let _wt = add_worktree_aged(&repo, "old", Duration::from_secs(48 * 3600));
        register(&repo);

        let _s = run_forced(&ttl_zero()).unwrap();
        let path = log_file();
        assert!(path.exists(), "sweep log must be created");
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains("opportunistic-sweep"));
        assert!(contents.contains("reclaimed=1"));
        // Log must be additive across runs.
        let _s2 = run_forced(&ttl_zero()).unwrap();
        let contents2 = fs::read_to_string(&path).unwrap();
        let line_count = contents2.lines().count();
        assert!(line_count >= 2, "log must append, not truncate");
    });
}

#[test]
fn symlink_worktree_is_refused() {
    use std::os::unix::fs::symlink;

    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        let real = add_worktree_aged(&repo, "real", Duration::from_secs(48 * 3600));
        let external = home.join("Documents/external");
        fs::create_dir_all(external.join("nested/.git")).unwrap();
        let link = repo.join(".cas/worktrees/linky");
        symlink(&external, &link).unwrap();
        register(&repo);
        let alias = bootstrap_repo(home, "alias");
        let root = alias.join(".cas/worktrees");
        symlink(&external, &root).unwrap();
        register(&alias);
        assert!(super::list_worktree_dirs(&root, true).is_empty());

        let s = run_forced(&ttl_zero()).unwrap();
        #[cfg(target_os = "macos")]
        assert!(!s.per_repo.iter().any(|out| out.repo_root == alias));
        let linky = s
            .per_repo
            .iter()
            .flat_map(|r| r.entries.iter())
            .find(|(p, _)| p == &link);
        assert!(matches!(linky, Some((_, OpportunisticOutcome::RefusedSymlink))));
        assert!(external.join("nested/.git").exists());
        assert!(!real.exists());
    });
}

#[test]
fn cross_repo_custom_worktree_roots_preserve_live_and_honor_foreign_configs() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let age = Duration::from_secs(48 * 3600);

        // Repo A configures an absolute custom worktree root with a live worker
        // checkout and an eligible checkout; Repo B uses its own separate root.
        let repo_a = bootstrap_repo(home, "repo-a");
        let custom_a_root = home.join("custom-a-worktrees");
        fs::write(
            repo_a.join(".cas/config.toml"),
            format!("[worktrees]\nbase_path = {:?}\n", custom_a_root),
        )
        .unwrap();
        let live_a = add_worktree_at_aged(&repo_a, &custom_a_root, "live-a", age);
        let eligible_a = add_worktree_at_aged(&repo_a, &custom_a_root, "eligible-a", age);
        let mut worker_a = cas_types::Agent::new("id-live-a".into(), "live-a".into());
        worker_a.role = cas_types::AgentRole::Worker;
        crate::store::open_agent_store(&repo_a.join(".cas"))
            .unwrap()
            .register(&worker_a)
            .unwrap();

        let repo_b = bootstrap_repo(home, "repo-b");
        let eligible_b = add_worktree_aged(&repo_b, "eligible-b", age);

        register(&repo_a);
        register(&repo_b);

        // 1. Launching with Repo A's absolute custom config must not apply A's
        // root to Repo B: A's live checkout survives, and each eligible
        // checkout is handled by its own repo.
        let mut repo_a_cfg = ttl_zero();
        repo_a_cfg.base_path = custom_a_root.to_string_lossy().into_owned();
        let s1 = run_forced(&repo_a_cfg).unwrap();
        assert_eq!(s1.repos_visited, 2);
        assert!(live_a.exists(), "Repo A's live checkout must survive");
        assert!(!eligible_a.exists(), "Repo A's eligible checkout reclaimed");
        assert!(!eligible_b.exists(), "Repo B's eligible checkout reclaimed");

        let out_a = s1
            .per_repo
            .iter()
            .find(|r| r.repo_root.file_name() == repo_a.file_name())
            .unwrap();
        let out_b = s1
            .per_repo
            .iter()
            .find(|r| r.repo_root.file_name() == repo_b.file_name())
            .unwrap();
        assert!(out_a.entries.iter().any(|(p, o)| {
            p.file_name() == live_a.file_name()
                && matches!(o, OpportunisticOutcome::LiveOwner { worker } if worker == "live-a")
        }));
        assert!(out_a.entries.iter().any(|(p, o)| {
            p.file_name() == eligible_a.file_name()
                && matches!(o, OpportunisticOutcome::Reclaimed { .. })
        }));
        assert_eq!(out_b.entries.len(), 1);
        assert!(out_b.entries.iter().any(|(p, o)| {
            p.file_name() == eligible_b.file_name()
                && matches!(o, OpportunisticOutcome::Reclaimed { .. })
        }));

        // 2. Launching from a default-config repo must still honor Repo A's
        // foreign custom root while keeping A's live checkout alive.
        let eligible_a_2 = add_worktree_at_aged(&repo_a, &custom_a_root, "eligible-a-2", age);
        let s2 = run_forced(&ttl_zero()).unwrap();
        assert_eq!(s2.reclaimed, 1);
        assert!(live_a.exists(), "Repo A's live checkout must still survive");
        assert!(
            !eligible_a_2.exists(),
            "foreign custom root must be honored even from a default-config launch"
        );

        // 3. A foreign checkout placed inside Repo B's worktree root cannot
        // reach recursive deletion after Git refuses ownership — neither via
        // direct removal nor via opportunistic sweep.
        let foreign_a = add_worktree_at_aged(
            &repo_a,
            &repo_b.join(".cas/worktrees"),
            "foreign-a",
            age,
        );
        assert!(
            crate::worktree::sweep::remove_worktree_dir(&repo_b, &foreign_a).is_err(),
            "direct removal must refuse foreign checkout after git rejects ownership"
        );
        assert!(foreign_a.exists(), "foreign checkout must survive direct removal");

        let s3 = run_forced(&ttl_zero()).unwrap();
        let out_b_3 = s3
            .per_repo
            .iter()
            .find(|r| r.repo_root.file_name() == repo_b.file_name())
            .unwrap();
        assert!(out_b_3.entries.iter().any(|(p, o)| {
            p.file_name() == foreign_a.file_name()
                && matches!(o, OpportunisticOutcome::Error { .. })
        }));
        assert!(foreign_a.exists(), "foreign checkout must survive sweep");
    });
}

#[test]
fn preserves_old_locked_worktree_and_sentinel_while_reclaiming_eligible_sibling() {
    TestEnvGuard::run_with_temp_home(|home| {
        ensure_host_schema().unwrap();
        let repo = bootstrap_repo(home, "repo");
        fs::write(repo.join(".gitignore"), "*.local\n").unwrap();
        git_ok(&repo, &["add", ".gitignore"]);
        git_ok(&repo, &["commit", "-q", "-m", "ignore local sentinels"]);

        let age = Duration::from_secs(48 * 3600);
        let locked_with_note = add_worktree_aged(&repo, "locked-note", age);
        let locked_plain = add_worktree_aged(&repo, "locked-plain", age);
        let eligible = add_worktree_aged(&repo, "eligible-aged", age);

        let note_sentinel = locked_with_note.join("sentinel.local");
        let plain_sentinel = locked_plain.join("sentinel.local");
        let note_bytes = b"sentinel:opp-note:1\n";
        let plain_bytes = b"sentinel:opp-plain:2\n";
        fs::write(&note_sentinel, note_bytes).unwrap();
        fs::write(&plain_sentinel, plain_bytes).unwrap();

        let lock_note = "hold:opp";
        git_ok(
            &repo,
            &[
                "worktree",
                "lock",
                "--reason",
                lock_note,
                locked_with_note.to_str().unwrap(),
            ],
        );
        git_ok(&repo, &["worktree", "lock", locked_plain.to_str().unwrap()]);
        // Reset directory mtimes after writing sentinel files so both locked
        // worktrees are definitely past the abandon TTL.
        set_mtime_back(&locked_with_note, age);
        set_mtime_back(&locked_plain, age);
        set_mtime_back(&eligible, age);
        register(&repo);

        let summary = run_forced(&ttl_zero()).unwrap();
        assert_eq!(summary.preserved, 2);
        assert_eq!(summary.reclaimed, 1);
        assert_eq!(summary.errors, 0);

        let entries = &summary.per_repo[0].entries;
        assert!(entries.iter().any(|(p, o)| {
            p == &locked_with_note
                && matches!(
                    o,
                    OpportunisticOutcome::Locked { reason: Some(r) } if r == lock_note
                )
        }));
        assert!(entries.iter().any(|(p, o)| {
            p == &locked_plain && matches!(o, OpportunisticOutcome::Locked { reason: None })
        }));
        assert!(entries.iter().any(|(p, o)| {
            p == &eligible && matches!(o, OpportunisticOutcome::Reclaimed { .. })
        }));

        assert!(locked_with_note.exists(), "locked-note checkout must survive");
        assert!(locked_plain.exists(), "locked-plain checkout must survive");
        assert!(!eligible.exists(), "aged eligible sibling must be reclaimed");
        assert_eq!(fs::read(&note_sentinel).unwrap(), note_bytes);
        assert_eq!(fs::read(&plain_sentinel).unwrap(), plain_bytes);
    });
}
