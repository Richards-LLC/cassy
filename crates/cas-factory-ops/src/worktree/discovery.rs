//! Cross-repo discovery for sweep tooling.
//!
//! Wraps the host-scoped [`crate::store::known_repos`] helpers with a
//! disk-health check so callers (`cas worktree sweep --all-repos`,
//! `cas sweep-all`, Unit 3's opportunistic trigger) get a filtered list of
//! repos they can actually act on. Also exposes the `seed` fallback used by
//! `cas known-repos seed` for hosts that adopted the registry after their
//! repos were already in use.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use tracing::debug;

use crate::store::KnownRepoStore;
use crate::store::known_repos::{
    KnownRepoState, bounded_registry_read, classify_known_repo, host_cas_dir,
    open_host_known_repo_store, privacy_protected, scan_registry_paths,
};

/// A repository discovered via the host registry.
#[derive(Debug, Clone)]
pub struct DiscoveredRepo {
    /// Canonical absolute path to the repo root.
    pub path: PathBuf,
    /// `true` if `<path>/.cas/` exists on disk right now.
    pub healthy: bool,
    /// Number of registry upserts recorded for this path.
    pub touch_count: u64,
}

/// List the repos we could classify. A protected or timed-out path must
/// neither reach the opportunistic sweep nor be marked missing for pruning.
///
/// Returns repos in `last_touched_at DESC` order (most-recently-used first),
/// which matches how `cas sweep-all` wants to process them.
pub fn list_tracked_repos() -> Result<Vec<DiscoveredRepo>> {
    let store = open_host_known_repo_store()?;
    let records = store.list()?;
    let deadline = Instant::now() + Duration::from_secs(1);
    let paths: Vec<_> = records.iter().map(|r| r.path.join(".cas/worktrees")).collect();
    let states = scan_registry_paths(&paths, deadline, |root| {
        root.parent()?.parent().map(classify_known_repo)
    });
    Ok(records
        .into_iter()
        .zip(states)
        .filter_map(|(r, state)| {
            let state = state??;
            Some(DiscoveredRepo {
                healthy: state == KnownRepoState::Ready,
                path: r.path,
                touch_count: r.touch_count,
            })
        })
        .collect())
}

/// Result of a seed run.
#[derive(Debug, Default, Clone)]
pub struct SeedReport {
    /// Paths that were upserted for the first time.
    pub new: Vec<PathBuf>,
    /// Paths already present (still touched).
    pub existing: Vec<PathBuf>,
    /// Paths rejected because `<path>/.cas/` is not a directory.
    pub skipped_missing: Vec<PathBuf>,
    /// Paths rejected by the registry skip policy, paired with the reason.
    /// These have a `.cas/` but are not live project roots for host sweeps.
    pub skipped_disposable: Vec<(PathBuf, String)>,
}

impl SeedReport {
    pub fn total_considered(&self) -> usize {
        self.new.len()
            + self.existing.len()
            + self.skipped_missing.len()
            + self.skipped_disposable.len()
    }
}

/// Seed the registry from existing host state.
///
/// Sources, unioned and deduplicated by canonical path:
/// 1. `sessions.cwd` on the host `~/.cas/cas.db` (written by Claude Code
///    hooks on every session start).
/// 2. `project_dir` from every `~/.cas/sessions/*.json` factory summary.
///
/// Only paths where `<path>/.cas/` is a real directory are inserted; the
/// rest are reported in [`SeedReport::skipped_missing`].
///
/// If `include_home_scan` is `true`, additionally scan `$HOME` up to 5
/// levels deep for `.cas` directories. This is slow (seconds on a busy
/// home dir) and must be gated behind an explicit CLI flag.
pub fn seed(include_home_scan: bool) -> Result<SeedReport> {
    let store = open_host_known_repo_store()?;
    let mut registered = store.list()?;
    let mut already: std::collections::HashSet<PathBuf> =
        registered.iter().map(|r| r.path.clone()).collect();

    let scratch = crate::store::known_repos::host_scratch_roots(&registered)?;

    let mut candidates: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();

    // Source 1: sessions.cwd on host DB.
    for p in session_cwds_from_host_db()? {
        candidates.insert(p);
    }
    // Source 2: factory SessionSummary JSON.
    for p in project_dirs_from_session_json()? {
        candidates.insert(p);
    }
    // Source 3 (opt-in): filesystem scan.
    if include_home_scan {
        for p in home_cas_scan() {
            candidates.insert(p);
        }
    }

    let mut report = SeedReport::default();
    for cand in candidates {
        let deadline = Instant::now() + Duration::from_millis(100);
        let accessible = bounded_registry_read(&cand.join(".cas"), deadline, |cas| {
            if privacy_protected(&cas.join("config.toml")) || privacy_protected(&cas.join("config.yaml")) {
                return None;
            }
            Some(cas.is_dir())
        });
        let Some(present) = accessible.flatten() else {
            debug!(path = %cand.display(), "seed skipped an unavailable store");
            continue;
        };
        if !present {
            report.skipped_missing.push(cand);
            continue;
        }
        if let Some(skip) = crate::store::known_repos::registry_skip(&cand) {
            debug!(
                path = %cand.display(),
                reason = %skip.reason(),
                "seed skipped a non-project root",
            );
            report.skipped_disposable.push((cand, skip.reason()));
            continue;
        }
        if let Some(base) = crate::store::known_repos::scratch_root_of(&scratch, &cand) {
            let skip = crate::store::known_repos::RegistrySkip::Scratch(base);
            report.skipped_disposable.push((cand, skip.reason()));
            continue;
        }
        let canonical = crate::store::known_repos::registered_path_for_inode(&cand, &registered);
        let is_new = !already.contains(&canonical);
        store.upsert(&canonical)?;
        if is_new {
            already.insert(canonical.clone());
            registered = store.list()?;
            report.new.push(canonical);
        } else {
            report.existing.push(canonical);
        }
    }
    debug!(
        new = report.new.len(),
        existing = report.existing.len(),
        skipped = report.skipped_missing.len(),
        skipped_disposable = report.skipped_disposable.len(),
        "known_repos seed complete",
    );
    Ok(report)
}

/// Raw-SQL read of distinct `sessions.cwd` from the host DB. Routes through
/// the shared_db pool so we inherit the 5s busy_timeout + WAL pragmas —
/// without it, a seed invoked while a factory daemon holds a write lock
/// would return `SQLITE_BUSY` immediately and silently report zero rows.
/// Schema may have evolved; a missing `sessions` table is treated as empty.
fn session_cwds_from_host_db() -> Result<Vec<PathBuf>> {
    let db_path = host_cas_dir().join("cas.db");
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let conn = cas_store::shared_db::shared_connection(&db_path)?;
    let conn = conn.lock().unwrap_or_else(|p| p.into_inner());
    // sessions table may not exist on very fresh hosts.
    let has_sessions: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='sessions'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    if has_sessions == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare("SELECT DISTINCT cwd FROM sessions WHERE cwd IS NOT NULL")?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .filter_map(|r| r.ok())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .collect();
    Ok(rows)
}

/// Parse `project_dir` out of every `~/.cas/sessions/*.json`.
fn project_dirs_from_session_json() -> Result<Vec<PathBuf>> {
    let sessions_dir = host_cas_dir().join("sessions");
    if !sessions_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&sessions_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(dir) = value.get("project_dir").and_then(|v| v.as_str()) {
            let pb = PathBuf::from(dir);
            if pb.is_absolute() {
                out.push(pb);
            }
        }
    }
    Ok(out)
}

/// Scan `$HOME` up to 5 levels for `.cas/` directories. Slow; gated behind
/// an explicit flag in the CLI.
fn home_cas_scan() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    walk(&home, 0, 5, &mut found);
    found
}

fn walk(dir: &Path, depth: usize, max: usize, out: &mut Vec<PathBuf>) {
    if depth >= max {
        return;
    }
    // Skip obvious speedbumps.
    if let Some(name) = dir.file_name().and_then(|s| s.to_str()) {
        if matches!(
            name,
            "node_modules" | "target" | ".git" | ".venv" | "venv" | ".next" | "dist" | "build"
        ) {
            return;
        }
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if privacy_protected(&path) || !path.is_dir() {
            continue;
        }
        if path.file_name().and_then(|s| s.to_str()) == Some(".cas") {
            if let Some(parent) = path.parent() {
                out.push(parent.to_path_buf());
            }
            continue; // don't descend into .cas itself
        }
        walk(&path, depth + 1, max, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::known_repos::ensure_host_schema;
    use crate::test_env_guard::TestEnvGuard;

    #[test]
    fn list_tracked_flags_healthy_correctly() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let healthy = home.join("healthy");
            let moved = home.join("moved");
            std::fs::create_dir_all(healthy.join(".cas")).unwrap();
            std::fs::create_dir_all(&moved).unwrap(); // no .cas/ → unhealthy

            let store = open_host_known_repo_store().unwrap();
            store.upsert(&healthy).unwrap();
            store.upsert(&moved).unwrap();

            let protected = home.join("Documents/old");
            std::fs::create_dir_all(protected.join(".cas")).unwrap();
            store.upsert(&protected).unwrap();

            let mut stalled = Vec::new();
            for i in 0..10 {
                let repo = home.join(format!("slow-{i}"));
                store.upsert(&repo).unwrap();
                stalled.push(repo.join(".cas/worktrees"));
            }
            crate::store::known_repos::with_stalled_registry_reads(stalled, || {
                let list = list_tracked_repos().unwrap();
                assert_eq!(list.iter().any(|r| r.path == protected), !cfg!(target_os = "macos"));
                assert_eq!(store.count().unwrap(), 13, "discovery must never prune a skipped row");
                assert!(list.iter().find(|r| r.path.ends_with("healthy")).unwrap().healthy);
                assert!(!list.iter().find(|r| r.path.ends_with("moved")).unwrap().healthy);
            });
        });
    }

    #[test]
    fn seed_skips_missing_cas_dir() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            // Seed source: a session JSON pointing at a real repo and a fake one.
            let sessions_dir = home.join(".cas/sessions");
            std::fs::create_dir_all(&sessions_dir).unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let real = fixtures.path().join("real-repo");
            std::fs::create_dir_all(real.join(".cas")).unwrap();
            std::fs::write(
                real.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"real-repo\"\n",
            )
            .unwrap();
            let fake = home.join("fake-repo"); // no .cas/

            std::fs::write(
                sessions_dir.join("a.json"),
                serde_json::json!({ "project_dir": real.to_string_lossy() }).to_string(),
            )
            .unwrap();
            std::fs::write(
                sessions_dir.join("b.json"),
                serde_json::json!({ "project_dir": fake.to_string_lossy() }).to_string(),
            )
            .unwrap();

            let report = seed(false).unwrap();
            assert_eq!(report.new.len(), 1, "only real repo seeded");
            assert_eq!(report.skipped_missing.len(), 1);
            assert!(report.new[0].ends_with("real-repo"));
        });
    }

    #[test]
    fn seed_does_not_initialize_container_with_two_projects() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let container = home.join("Projects");
            for name in ["one", "two"] {
                let repo = container.join(name);
                std::fs::create_dir_all(repo.join(".cas")).unwrap();
                std::fs::write(
                    repo.join(".cas/config.toml"),
                    format!("[project]\ncanonical_id = \"{name}\"\n"),
                )
                .unwrap();
            }
            let sessions = home.join(".cas/sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            std::fs::write(
                sessions.join("container.json"),
                serde_json::json!({"project_dir": container.to_string_lossy()}).to_string(),
            )
            .unwrap();
            let report = seed(false).unwrap();
            assert!(report.new.is_empty());
            assert!(report.skipped_missing.contains(&container));
            assert!(!container.join(".cas").exists());
        });
    }

    /// cas-647c: a factory task that copies a CAS root into
    /// `~/.cas/artifacts/<task>/` leaves a `.cas/` behind, and a session JSON
    /// pointing at it. Seeding must not adopt the copy as a host project — it
    /// is a fixture, and every later host-wide sweep would treat it as live.
    #[test]
    fn seed_skips_disposable_artifact_and_scratch_roots_cas_647c() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let sessions_dir = home.join(".cas/sessions");
            std::fs::create_dir_all(&sessions_dir).unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let real = fixtures.path().join("real-repo");
            let fixture = home.join(".cas/artifacts/cas-1bfb/fresh-proxy");
            let sandbox = home.join(".cas/scratch/probe");
            let configured = fixtures.path().join("scratch/probe2");
            for root in [&real, &fixture, &sandbox, &configured] {
                std::fs::create_dir_all(root.join(".cas")).unwrap();
            }
            std::fs::write(
                real.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"real-repo\"\n",
            )
            .unwrap();
            std::fs::write(
                configured.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"probe2\"\n",
            )
            .unwrap();
            std::fs::write(
                home.join(".cas/config.toml"),
                format!(
                    "[staging]\nscratch_root = {:?}\n",
                    fixtures.path().join("scratch").display().to_string()
                ),
            )
            .unwrap();
            for (name, root) in [
                ("a.json", &real),
                ("b.json", &fixture),
                ("c.json", &sandbox),
            ] {
                std::fs::write(
                    sessions_dir.join(name),
                    serde_json::json!({ "project_dir": root.to_string_lossy() }).to_string(),
                )
                .unwrap();
            }
            // A factory session summary, shaped as the factory writes it.
            let metadata = serde_json::json!({
                "name": "scratch-probe",
                "daemon_pid": std::process::id(),
                "supervisor": { "name": "supervisor", "pid": null, "worktree_path": null },
                "workers": [],
                "epic_id": null,
                "project_dir": configured.to_string_lossy(),
            });
            std::fs::write(sessions_dir.join("d.json"), metadata.to_string()).unwrap();

            #[cfg(target_os = "macos")]
            {
                let protected = home.join("Documents/old");
                std::fs::create_dir_all(protected.join(".cas")).unwrap();
                std::fs::write(
                    sessions_dir.join("protected.json"),
                    serde_json::json!({ "project_dir": protected }).to_string(),
                ).unwrap();
            }
            crate::store::known_repos::with_stalled_registry_reads([home.join(".cas/config.toml")], || {
                assert!(seed(false).is_err());
                assert_eq!(open_host_known_repo_store().unwrap().count().unwrap(), 0);
            });
            let report = seed(false).unwrap();

            assert_eq!(report.new.len(), 1, "only the real repo is a project");
            assert!(report.new[0].ends_with("real-repo"));
            assert_eq!(report.skipped_missing.len(), 0);
            assert_eq!(report.skipped_disposable.len(), 3);
            let named: Vec<String> = report
                .skipped_disposable
                .iter()
                .map(|(path, _)| path.display().to_string())
                .collect();
            assert!(named.iter().any(|p| p.contains("fresh-proxy")), "{named:?}");
            assert!(
                named.iter().any(|p| p.ends_with(".cas/scratch/probe")),
                "{named:?}"
            );
            assert!(
                named.iter().any(|p| p.ends_with("scratch/probe2")),
                "{named:?}"
            );
            assert_eq!(open_host_known_repo_store().unwrap().count().unwrap(), 1);
        });
    }

    #[test]
    fn seed_idempotent_second_run_has_no_new() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let sessions_dir = home.join(".cas/sessions");
            std::fs::create_dir_all(&sessions_dir).unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let repo = fixtures.path().join("repo");
            std::fs::create_dir_all(repo.join(".cas")).unwrap();
            std::fs::write(
                repo.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"repo\"\n",
            )
            .unwrap();
            std::fs::write(
                sessions_dir.join("s.json"),
                serde_json::json!({ "project_dir": repo.to_string_lossy() }).to_string(),
            )
            .unwrap();

            let first = seed(false).unwrap();
            assert_eq!(first.new.len(), 1);
            assert_eq!(first.existing.len(), 0);

            let second = seed(false).unwrap();
            assert_eq!(second.new.len(), 0);
            assert_eq!(second.existing.len(), 1);
        });
    }

    #[test]
    fn list_empty_registry_returns_empty() {
        TestEnvGuard::run_with_temp_home(|_| {
            ensure_host_schema().unwrap();
            let list = list_tracked_repos().unwrap();
            assert!(list.is_empty());
        });
    }

    #[test]
    fn seed_ignores_corrupt_session_json() {
        TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let sessions_dir = home.join(".cas/sessions");
            std::fs::create_dir_all(&sessions_dir).unwrap();
            std::fs::write(sessions_dir.join("good.json"), "{}").unwrap(); // no project_dir
            std::fs::write(sessions_dir.join("broken.json"), "{not json").unwrap();
            std::fs::write(sessions_dir.join("bad.txt"), "ignored").unwrap();

            // Must not panic; must not error.
            let report = seed(false).unwrap();
            assert_eq!(report.total_considered(), 0);
        });
    }
}
