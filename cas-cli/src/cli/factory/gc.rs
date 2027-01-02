//! CLI entry points for the factory GC MCP actions.

use std::io::Write;
use std::path::Path;

use anyhow::{Result, bail};
use rmcp::handler::server::wrapper::Parameters;
use serde_json::json;

use super::FactoryGcCommands;

pub(super) fn execute(
    command: &FactoryGcCommands,
    cli: &crate::cli::Cli,
    cas_root: Option<&Path>,
) -> Result<()> {
    let cas_root =
        cas_root.ok_or_else(|| anyhow::anyhow!("factory GC requires a Cassy project"))?;

    let request = match command {
        FactoryGcCommands::Report => {
            json!({ "action": "gc_report", "json": cli.json, "full": cli.full })
        }
        #[cfg(target_os = "macos")]
        FactoryGcCommands::DeepReclaim { worker, target } => {
            return deep_reclaim(cas_root, worker.as_deref(), target);
        }
        FactoryGcCommands::Cleanup {
            force,
            dry_run,
            no_dry_run,
        } => json!({
            "action": "gc_cleanup",
            "json": cli.json,
            "full": cli.full,
            "force": force,
            // dry_run gates only the stricter cache/process/journey tiers;
            // earlier metadata cleanup and force-only tiers keep their gates.
            "dry_run": if *dry_run { Some(true) } else if *no_dry_run { Some(false) } else { None },
        }),
    };
    let request =
        serde_json::from_value::<crate::mcp::tools::service::CoordinationRequest>(request)?;

    let core = crate::mcp::CasCore::with_daemon(cas_root.to_path_buf(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::CasService::new(core);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let response = with_cleanup_progress(
        matches!(command, FactoryGcCommands::Cleanup { .. }) && !cli.json,
        std::time::Duration::from_secs(5),
        |elapsed| {
            eprintln!("[INFO] GC cleanup running: {elapsed}s elapsed; inventory can take time.")
        },
        || runtime.block_on(service.factory(Parameters(request))),
    )
    .map_err(|error| anyhow::Error::msg(error.message.to_string()))?;

    let mut stdout = std::io::stdout().lock();
    let mut wrote_text = false;
    for content in response.content {
        if let Some(text) = content.as_text() {
            stdout.write_all(text.text.as_bytes())?;
            wrote_text = true;
        }
    }
    if !wrote_text {
        bail!("factory GC handler returned no text report");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn deep_reclaim(cas_root: &Path, worker: Option<&str>, targets: &[std::path::PathBuf]) -> Result<()> {
    use std::io::IsTerminal;

    let label = match (worker, targets) {
        (Some(worker), []) => format!("{worker:?}"),
        (None, [_, ..]) if targets.iter().all(|target| target.is_absolute()) => {
            targets.iter().map(|target| format!("{target:?}")).collect::<Vec<_>>().join(", ")
        }
        _ => bail!("deep reclaim requires one worker name or exact absolute target paths"),
    };
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("deep reclaim requires an interactive terminal");
    }
    eprint!("Deep reclaim inspects open files host-wide and may trigger macOS privacy prompts. Reclaim {label}? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    stdin.read_line(&mut answer)?;
    if !answer.trim().eq_ignore_ascii_case("y") {
        bail!("deep reclaim canceled");
    }
    if let Some(worker) = worker {
        if !crate::factory_target_cache::retirement::deep_reclaim(cas_root, worker)? {
            bail!("retained target for {worker:?}; inspect the factory log for the reason and size");
        }
    }
    // One refusal must not strand the rest of an approved batch.
    let mut kept = Vec::new();
    for target in targets {
        match crate::factory_target_cache::deep_reclaim_target(cas_root, target) {
            Ok(report) => match report.caches.first() {
                Some(record) if record.disposition == crate::factory_target_cache::CacheDisposition::Reclaimed => {}
                Some(record) => kept.push(format!("retained {target:?} ({} bytes): {}", record.bytes, record.reason)),
                None => kept.push(report.remediation),
            },
            Err(error) => kept.push(format!("retained {target:?}: {error}")),
        }
    }
    if !kept.is_empty() {
        bail!("{}", kept.join("\n"));
    }
    eprintln!("Target cleanup completed for {label}.");
    Ok(())
}

/// Inventory contains blocking filesystem/process probes, so the heartbeat
/// must not depend on the handler yielding to the current-thread runtime.
fn with_cleanup_progress<T>(
    enabled: bool,
    interval: std::time::Duration,
    mut report: impl FnMut(u64) + Send,
    operation: impl FnOnce() -> T,
) -> T {
    if !enabled {
        return operation();
    }
    std::thread::scope(|scope| {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let heartbeat = scope.spawn(move || {
            let started = std::time::Instant::now();
            loop {
                report(started.elapsed().as_secs());
                if stopped.recv_timeout(interval) != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    break;
                }
            }
        });
        let result = operation();
        drop(stop);
        let _ = heartbeat.join();
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::time::Duration;

    #[cfg(target_os = "macos")]
    #[test]
    fn named_recovery_command_parses_and_batches_targets_cas_5d897194() {
        let command = format!("{} --target /b",
            crate::factory_target_cache::TERMINAL_RECLAIM_COMMAND.replace("<absolute-path>", "/a"));
        let cli = crate::cli::Cli::try_parse_from(command.split(' ')).unwrap();
        let Some(crate::cli::Commands::Factory(args)) = cli.command else { panic!("not a factory command") };
        let Some(super::super::FactoryCommands::Gc { command: FactoryGcCommands::DeepReclaim { worker, target }, .. }) = args.command
            else { panic!("not deep-reclaim") };
        assert_eq!((worker, target), (None, vec!["/a".into(), "/b".into()]));
    }

    #[test]
    fn gc_cleanup_reclaims_expired_host_artifacts_cas_f1b7() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let now = chrono::Utc::now();
        let mut roots = Vec::new();
        let mut expired = Vec::new();
        let mut kept = Vec::new();
        for name in ["one", "two"] {
            let project = env.home().join(name);
            let root = crate::store::init_cas_dir(&project).unwrap();
            std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = {name:?}\n")).unwrap();
            crate::store::known_repos::register_repo_strict(&project).unwrap();
            let tasks = crate::store::open_task_store_local(&root).unwrap();
            let artifacts = crate::config::project_factory_artifacts_root(
                &root, &crate::config::resolved_factory_artifacts_root(None));
            for (suffix, age) in [("old", 30), ("fresh", 1), ("cited", 30), ("release", 30)] {
                let id = format!("cas-{name}-{suffix}");
                let mut task = cas_types::Task::new(id.clone(), id.clone());
                task.status = cas_types::TaskStatus::Closed;
                task.closed_at = Some(now - chrono::Duration::days(age));
                task.updated_at = task.closed_at.unwrap();
                tasks.add(&task).unwrap();
                let path = artifacts.join(&id);
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(path.join("proof.txt"), b"fixture proof").unwrap();
                let modified = std::time::SystemTime::now() - Duration::from_secs(age as u64 * 86400);
                for item in [path.join("proof.txt"), path.clone()] {
                    std::fs::File::open(item).unwrap().set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
                }
                if suffix == "old" { expired.push(path); } else { kept.push(path); }
                if matches!(suffix, "cited" | "release") {
                    cas_store::SqliteArtifactStore::open(&root).unwrap().record_local(&cas_store::NewArtifact {
                        id: format!("art-{name}-{suffix}"), task_id: id, name: "proof.txt".into(),
                        mime: "text/plain".into(), size_bytes: 13, sha256: "a".repeat(64),
                    }).unwrap();
                }
            }
            let mut release = cas_store::NewQualityEvent::new(format!("release-{name}"), cas_store::QualityPayload::Release {
                commit_to_main_minutes: None, main_to_published_minutes: None, ejections: 0, rescues: 0,
            });
            release.local_note = Some(format!("art-{name}-release"));
            cas_store::record_quality_event(&root, &release).unwrap();
            roots.push(root);
        }
        // A live task in one project cites another project's published alias.
        let mut live = cas_types::Task::new("cas-live".into(), "Keep published proof".into());
        live.notes = "art-one-cited art-two-cited".into();
        crate::store::open_task_store_local(&roots[1]).unwrap().add(&live).unwrap();
        // Dead owner targets are disposable; unpushed source and live/cited
        // worktrees remain protected through the actual Git/reference probes.
        let git = |path: &Path, args: &[&str]| {
            let result = crate::bounded_process::Command::new("git").arg("-C").arg(path)
                .args(args).env_remove("GIT_DIR").env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE").output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        };
        let mut source_kept = Vec::new();
        // Retention cites a worktree by substring of its worker name. These
        // names must not be spellable in hex: a managed review's path embeds
        // the fixture commit sha, and a sha containing "dead" once cited the
        // dead worker's worktree and kept it (GH lane CI run 45090261301).
        for name in ["retired", "unpushed", "live", "cited", "unknown", "active"] {
            let path = roots[0].join("worktrees").join(name);
            std::fs::create_dir_all(&path).unwrap();
            git(&path, &["init", "-b", &format!("factory/{name}")]);
            std::fs::write(path.join(".gitignore"), "target/\n").unwrap();
            std::fs::write(path.join("source"), "committed").unwrap();
            git(&path, &["add", "."]);
            git(&path, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "-m", "fixture"]);
            git(&path, &["update-ref", &format!("refs/remotes/origin/factory/{name}"), "HEAD"]);
            if name == "unpushed" {
                std::fs::write(path.join("source"), "local commit").unwrap();
                git(&path, &["add", "."]);
                git(&path, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "-m", "unpushed"]);
            }
            if name != "unknown" {
                let mut owner = cas_types::Agent::new(format!("owner-{name}"), name.into());
                owner.role = cas_types::AgentRole::Worker;
                owner.status = if name == "active" { cas_types::AgentStatus::Active } else { cas_types::AgentStatus::Shutdown };
                cas_store::AgentStore::register(&cas_store::SqliteAgentStore::open(&roots[0]).unwrap(), &owner).unwrap();
            }
            let target = crate::factory_scratch::worker_target_dir(&path);
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join("object"), "disposable").unwrap();
            if matches!(name, "unknown" | "active") {
                source_kept.push(path);
                kept.push(target);
            } else if matches!(name, "live" | "cited") {
                let mut task = cas_types::Task::new(format!("cas-protect-{name}"), "Fixture protection".into());
                task.notes = format!("factory/{name}");
                crate::store::open_task_store_local(&roots[1]).unwrap().add(&task).unwrap();
                source_kept.push(path);
                expired.push(target);
            } else {
                expired.push(target);
                if name == "retired" { expired.push(path); } else { source_kept.push(path); }
            }
        }
        // Cross-project live citation through a terminal task must be transitive.
        let mut intermediate = cas_types::Task::new("cas-intermediary".into(), "Terminal reference".into());
        intermediate.status = cas_types::TaskStatus::Closed;
        intermediate.notes = "art-one-cited art-two-cited".into();
        crate::store::open_task_store_local(&roots[0]).unwrap().add(&intermediate).unwrap();
        let store = crate::store::open_task_store_local(&roots[1]).unwrap();
        live.notes = "cas-intermediary".into();
        store.update(&live).unwrap();
        for category in ["scratch", "review-scratch"] {
            for (name, old, cited) in [("expired", true, false), ("fresh", false, false), ("cited", true, true)] {
                let path = roots[0].join(category).join(name);
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(path.join("proof.txt"), "fixture proof").unwrap();
                if old {
                    let time = std::time::SystemTime::now() - Duration::from_secs(2 * 86400);
                    for item in [path.join("proof.txt"), path.clone()] {
                        std::fs::File::open(item).unwrap().set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();
                    }
                }
                if cited {
                    let mut task = cas_types::Task::new(format!("cas-{category}-ref"), "Scratch reference".into());
                    task.notes = path.to_string_lossy().into_owned();
                    store.add(&task).unwrap();
                }
                if old && !cited { expired.push(path); } else { kept.push(path); }
            }
        }
        // Real managed reviews use their own collector, including targets and
        // seed stages. Citations do not protect these regenerable builds.
        let repo = roots[0].parent().unwrap();
        git(repo, &["init", "-b", "main"]);
        git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-m", "fixture"]);
        let head = crate::bounded_process::Command::new("git").arg("-C").arg(repo)
            .args(["rev-parse", "HEAD"]).output().unwrap();
        let head = String::from_utf8(head.stdout).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), "target/\n").unwrap();
        let mut review_removed = Vec::new();
        for kind in ["live-cited", "release-cited", "owner-only", "uncited"] {
            let mut task = cas_types::Task::new(format!("cas-review-{kind}"), "Managed preservation fixture".into());
            let tasks = crate::store::open_task_store_local(&roots[0]).unwrap();
            tasks.add(&task).unwrap();
            let review = crate::factory_review_scratch::create(&roots[0], repo, &task.id, None, head.trim()).unwrap();
            let checkout = review.path.clone();
            let directory = checkout.parent().unwrap().to_path_buf();
            drop(review);
            let marker = directory.join("owner.json");
            let mut owner: serde_json::Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
            owner["created_at"] = serde_json::json!("2020-01-01T00:00:00Z");
            owner["last_used_at"] = serde_json::json!("2020-01-01T00:00:00Z");
            std::fs::write(marker, serde_json::to_vec(&owner).unwrap()).unwrap();
            std::fs::create_dir(checkout.join("target")).unwrap();
            std::fs::write(checkout.join("target/output"), b"disposable").unwrap();
            task.status = cas_types::TaskStatus::Closed;
            if kind == "owner-only" { task.notes = directory.to_string_lossy().into_owned(); }
            tasks.update(&task).unwrap();
            match kind {
                "live-cited" => {
                    // A task with the same local id in another project is a
                    // different owner and its explicit citation still counts.
                    let mut reference = cas_types::Task::new(task.id.clone(), "Cross-project review citation".into());
                    reference.notes = directory.to_string_lossy().into_owned();
                    store.add(&reference).unwrap();
                }
                "release-cited" => {
                    let mut release = cas_store::NewQualityEvent::new("release-review", cas_store::QualityPayload::Release {
                        commit_to_main_minutes: None, main_to_published_minutes: None, ejections: 0, rescues: 0,
                    });
                    release.local_note = Some(directory.to_string_lossy().into_owned());
                    cas_store::record_quality_event(&roots[1], &release).unwrap();
                }
                _ => {}
            }
            // Adopted build policy: citations protect published artifacts,
            // not regenerable managed reviews or their targets.
            review_removed.push(directory.clone());
            expired.push(directory);
        }
        #[cfg(unix)]
        {
            let external = env.home().join("outside-retention");
            std::fs::create_dir_all(&external).unwrap();
            std::fs::write(external.join("proof.txt"), "must survive").unwrap();
            std::os::unix::fs::symlink(&external, roots[0].join("scratch/linked")).unwrap();
            // A forged persisted trash owner cannot authorize deletion outside
            // the registered category, even when the data itself is a symlink.
            let trash = env.home().join(".cas/retention/trash/forged");
            std::fs::create_dir_all(&trash).unwrap();
            std::fs::write(trash.join("owner.json"), serde_json::to_vec(&serde_json::json!({
                "project": roots[0], "category": "scratch", "path": external, "keys": []
            })).unwrap()).unwrap();
            std::os::unix::fs::symlink(&external, trash.join("data")).unwrap();
            kept.push(external);
        }
        env.set_current_dir(roots[0].parent().unwrap());
        env.set("CAS_ROOT", &roots[0]);
        let run = |extra: &[&str]| {
            let mut args = vec!["cas", "--json", "factory", "gc", "cleanup"];
            args.extend_from_slice(extra);
            let cli = crate::cli::Cli::try_parse_from(args).unwrap();
            let Some(crate::cli::Commands::Factory(factory)) = &cli.command else { unreachable!() };
            let Some(super::super::FactoryCommands::Gc { command }) = &factory.command else { unreachable!() };
            execute(command, &cli, Some(&roots[0])).unwrap();
        };
        run(&["--dry-run"]);
        assert!(expired.iter().all(|path| path.exists()));
        run(&[]);
        let report = crate::artifacts::retention::host::last_report().unwrap();
        let reclaims = cfg!(target_os = "linux");
        assert_eq!(report.reclaimed_bytes() > 0, reclaims, "{report:?}");
        assert!(!report.incomplete, "{:?}", report);
        #[cfg(unix)]
        assert!(report.rows.iter().any(|row| row.path == roots[0].join("scratch/linked")
            && row.disposition.starts_with("retained: symlinked retention path")
            && row.reclaimed_bytes == 0), "{report:?}");
        for path in &review_removed {
            assert!(report.rows.iter().any(|row| &row.path == path && (row.reclaimed_bytes > 0) == reclaims), "{report:?}");
        }
        for category in ["artifacts", "worktrees", "targets", "scratch", "review-scratch"] {
            assert!(report.rows.iter().any(|row| row.category == category && (row.reclaimed_bytes > 0) == reclaims), "{category}: {report:?}");
        }
        assert!(source_kept.iter().all(|path| path.join("source").exists()));
        eprintln!("fixture: reclaimed_bytes={}", report.reclaimed_bytes());
        assert!(expired.iter().all(|path| path.exists() != reclaims), "{expired:?}");
        assert!(kept.iter().all(|path| path.exists()), "{kept:?}");
        // The idle daemon entry point runs the very same host policy, without
        // opt-in flags; its scheduler is tested separately at the 80% boundary.
        let automatic_path = &expired[0];
        std::fs::create_dir_all(automatic_path).unwrap();
        std::fs::write(automatic_path.join("proof.txt"), "automatic fixture").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(30 * 86400);
        for path in [automatic_path.join("proof.txt"), automatic_path.clone()] {
            std::fs::File::open(path).unwrap().set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
        }
        std::fs::remove_file(env.home().join(".cas/retention/last-sweep.json")).unwrap();
        crate::artifacts::retention::host::automatic(&roots[0], true);
        assert_eq!(automatic_path.exists(), !reclaims);
        assert_eq!(crate::artifacts::retention::host::last_report().unwrap().reclaimed_bytes() > 0, reclaims);
        #[cfg(unix)]
        {
            // Neither the namespace itself nor a configured ancestor may lead
            // retention into a different evidence tree after canonicalization.
            let base = crate::config::resolved_factory_artifacts_root(None);
            let namespace = crate::config::project_factory_artifacts_root(&roots[1], &base);
            let proof = namespace.join("cas-two-old/proof.txt");
            std::fs::create_dir_all(proof.parent().unwrap()).unwrap();
            std::fs::write(&proof, b"must survive namespace links").unwrap();
            let old = std::time::SystemTime::now() - Duration::from_secs(30 * 86400);
            for path in [proof.as_path(), proof.parent().unwrap()] {
                std::fs::File::open(path).unwrap().set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
            }
            for original in [&namespace, &base] {
                let external = env.home().join("linked-evidence");
                std::fs::rename(original, &external).unwrap();
                std::os::unix::fs::symlink(&external, original).unwrap();
                run(&[]);
                assert_eq!(std::fs::read(&proof).unwrap(), b"must survive namespace links");
                assert_eq!(crate::artifacts::retention::host::last_report().unwrap().reclaimed_bytes(), 0);
                std::fs::remove_file(original).unwrap();
                std::fs::rename(external, original).unwrap();
            }
        }
    }

    #[test]
    fn cleanup_progress_runs_during_blocking_work_and_is_silent_when_disabled() {
        let (lines, received) = std::sync::mpsc::channel();
        with_cleanup_progress(
            true,
            Duration::from_millis(1),
            |elapsed| {
                lines.send(elapsed).unwrap();
            },
            || {
                // The operation cannot finish until both the initial update and a
                // heartbeat arrive; no sleep or async scheduling is involved.
                for _ in 0..2 {
                    received.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            },
        );
        assert_eq!(
            with_cleanup_progress(
                false,
                Duration::ZERO,
                |_| panic!("JSON/report mode must never start progress"),
                || 7
            ),
            7
        );
    }
}
