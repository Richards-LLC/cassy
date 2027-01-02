//! Durable ownership and completion of capped detached worker commands.
//! A detached command queues for build admission and wakes its worker once.
//! Queue acceptance is idempotent; an interrupted notification retries on the
//! daemon's existing reminder scan, without changing the command's exit status.
use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    id: String,
    pub(crate) worker_id: String,
    pub worker: String,
    session: Option<String>,
    pub task: Option<String>,
    pub repo: PathBuf,
    log: PathBuf,
    log_offset: u64,
    pub(crate) started_at: DateTime<Utc>,
    pub pid: Option<u32>,
    fingerprint: Option<u64>,
    pub finished_at: Option<DateTime<Utc>>,
    pub exit_code: Option<i32>,
    notified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub id: String,
    pub at: DateTime<Utc>,
    pub exit_code: Option<i32>,
    pub log: PathBuf,
}
impl Completion {
    pub fn detail(&self) -> String {
        let status = self
            .exit_code
            .map(|code| format!("EXIT {code}"))
            .unwrap_or_else(|| "exit status unavailable".into());
        format!(
            "Detached job {} exited (observed {}) with {status}. Log: {}",
            self.id,
            self.at.to_rfc3339(),
            self.log.display()
        )
    }
}

#[derive(Default)]
pub struct Snapshot {
    pub running: bool,
    pub completion: Option<Completion>,
}
fn directory(root: &Path) -> PathBuf {
    root.join("worker-runs")
}
fn path(root: &Path, id: &str) -> Result<PathBuf> {
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid detached worker run id");
    }
    Ok(directory(root).join(format!("{id}.json")))
}
fn lock(root: &Path) -> Result<File> {
    std::fs::create_dir_all(directory(root))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory(root).join("state.lock"))?;
    file.lock_exclusive()?;
    Ok(file)
}
fn save(root: &Path, run: &Run) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory(root))?;
    serde_json::to_writer(temporary.as_file_mut(), run)?;
    temporary.persist(path(root, &run.id)?)?;
    Ok(())
}
pub fn load(root: &Path, id: &str) -> Result<Run> {
    Ok(serde_json::from_slice(&std::fs::read(path(root, id)?)?)?)
}
pub fn entries(root: &Path) -> Result<Vec<Run>> {
    entries_except(root, &HashSet::new())
}

/// Runs a daemon scan may still have to finish or announce. A run that is
/// finished and announced never changes again, so each record is read only
/// until it settles: a project keeps thousands of them (#3012).
fn unsettled(root: &Path) -> Result<Vec<Run>> {
    static SETTLED: Mutex<BTreeMap<PathBuf, HashSet<PathBuf>>> = Mutex::new(BTreeMap::new());
    let mut settled = SETTLED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let settled = settled.entry(root.to_path_buf()).or_default();
    let (done, open): (Vec<_>, Vec<_>) = entries_except(root, settled)?
        .into_iter()
        .partition(|run| run.finished_at.is_some() && run.notified);
    for run in done {
        settled.insert(path(root, &run.id)?);
    }
    Ok(open)
}

fn entries_except(root: &Path, skip: &HashSet<PathBuf>) -> Result<Vec<Run>> {
    let files = match std::fs::read_dir(directory(root)) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut runs = Vec::new();
    for entry in files {
        let file = entry?.path();
        if file.extension().is_some_and(|ext| ext == "json") && !skip.contains(&file) {
            match std::fs::read(&file)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| Ok(serde_json::from_slice::<Run>(&bytes)?))
            {
                Ok(run) => runs.push(run),
                Err(error) => tracing::warn!(%error, "unreadable detached worker run record"),
            }
        }
    }
    Ok(runs)
}

/// Retained run spans as (worker id, worker name, started, finished). `started` includes any
/// build-admission wait; an unfinished run has no end.
pub fn spans(
    root: &Path,
) -> Result<Vec<(String, String, DateTime<Utc>, Option<DateTime<Utc>>)>> {
    Ok(entries(root)?
        .into_iter()
        .map(|run| (run.worker_id, run.worker, run.started_at, run.finished_at))
        .collect())
}

fn launches_path(root: &Path, worker_id: &str) -> PathBuf {
    let name = worker_id.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "_");
    root.join("worker-launches").join(name)
}

/// Records a detached check whose runner process has started.
pub fn record_launch(root: &Path, worker_id: &str, at: DateTime<Utc>) -> Result<()> {
    use std::io::Write;
    let path = launches_path(root, worker_id);
    std::fs::create_dir_all(root.join("worker-launches"))?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{}\n", at.to_rfc3339()).as_bytes())?;
    Ok(())
}

/// The worker's latest detached check launch in `[from, until)`.
pub fn last_launch(
    root: &Path,
    worker_id: &str,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>> {
    let launches = match std::fs::read_to_string(launches_path(root, worker_id)) {
        Ok(launches) => launches,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(launches
        .lines()
        .filter_map(|line| DateTime::parse_from_rfc3339(line).ok())
        .map(|at| at.with_timezone(&Utc))
        .filter(|at| *at >= from && *at < until)
        .max())
}

/// Only a distinct live worker owning this checkout can receive a result.
/// Standalone capped commands keep their existing log-only behaviour.
pub fn register(
    root: &Path,
    repo: &Path,
    log: &Path,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    record(root, repo, Some(log), None, now)
}

/// cas-22c6: a run its caller is watching (a foreground check or a proof
/// script). It holds the checkout while `pid` lives and sends no completion
/// notice; the caller already sees the result.
pub fn attend(
    root: &Path,
    repo: &Path,
    log: Option<&Path>,
    pid: u32,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    record(root, repo, log, Some(pid), now)
}

fn registered_checkout(root: &Path, worker: &cas_types::Agent) -> PathBuf {
    worker
        .metadata
        .get("clone_path")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::config::worktree_root_for_cas_root(root).join(&worker.name))
}

fn live_workers(agents: &dyn crate::store::AgentStore) -> Result<Vec<cas_types::Agent>> {
    Ok(agents.list(None)?.into_iter().filter(|agent| {
        agent.role == cas_types::AgentRole::Worker
            && agent.is_alive()
            && agent.machine_id == Some(cas_types::Agent::get_or_generate_machine_id())
    }).collect())
}

/// cas-23114: whether a live worker on this machine owns the checkout `repo`
/// is in, whatever role the calling process inherited.
pub fn worker_owned(root: &Path, repo: &Path) -> bool {
    let owned = || -> Result<bool> {
        let repo = repo.canonicalize()?;
        let workers = live_workers(crate::store::open_agent_store(root)?.as_ref())?;
        Ok(workers.iter().any(|agent| registered_checkout(root, agent).canonicalize()
            .is_ok_and(|checkout| repo.starts_with(checkout))))
    };
    owned().unwrap_or(false)
}

fn record(
    root: &Path,
    repo: &Path,
    log: Option<&Path>,
    attended: Option<u32>,
    now: DateTime<Utc>,
) -> Result<Option<String>> {
    let repo = repo.canonicalize()?;
    let agents = crate::store::open_agent_store(root)?;
    let workers = live_workers(agents.as_ref())?;
    // cas-c152: a run anywhere inside a worker's checkout (e.g. its hub-web
    // package) is that worker's; the deepest checkout wins over an enclosing one.
    let clone = |agent: &cas_types::Agent| registered_checkout(root, agent).canonicalize().ok();
    let depth = workers.iter()
        .filter_map(|agent| clone(agent).filter(|path| repo.starts_with(path)))
        .map(|path| path.components().count())
        .max();
    let mut owners: Vec<_> = workers.iter()
        .filter(|agent| clone(agent).is_some_and(|path| {
            repo.starts_with(&path) && Some(path.components().count()) == depth
        }))
        .cloned()
        .collect();
    // A task-owned scratch checkout belongs to that task's live assignee.
    let scratch_task = owners.is_empty()
        .then(|| crate::factory_review_scratch::managed_checkout_task(root, &repo))
        .flatten();
    if let Some(task_id) = &scratch_task {
        let task = crate::store::open_task_store_local(root)?.get(task_id)?;
        owners = workers.iter()
            .filter(|agent| cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name))
            .cloned()
            .collect();
    }
    if owners.len() > 1 {
        bail!("detached run has ambiguous checkout ownership");
    }
    let Some(owner) = owners.pop() else {
        return Ok(None);
    };
    let leases = agents.list_agent_leases(&owner.id)?;
    let mut task = scratch_task.or_else(|| leases
        .into_iter()
        .find(|lease| lease.expires_at > now)
        .map(|lease| lease.task_id));
    if task.is_none() {
        let tasks = crate::store::open_task_store_local(root)?;
        let owned = tasks
            .list(Some(cas_types::TaskStatus::InProgress))?
            .into_iter()
            .filter(|task| {
                cas_types::task_assignee_matches(task.assignee.as_deref(), &owner.id, &owner.name)
            })
            .collect::<Vec<_>>();
        if owned.len() == 1 {
            task = Some(owned[0].id.clone());
        }
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let run = Run {
        id: id.clone(),
        worker_id: owner.id,
        worker: owner.name,
        session: owner.factory_session,
        task,
        repo,
        log: log.map(Path::canonicalize).transpose()?.unwrap_or_default(),
        log_offset: log.map(std::fs::metadata).transpose()?.map_or(0, |meta| meta.len()),
        started_at: now,
        pid: attended,
        fingerprint: attended.and_then(cas_runtime::server_signals::read_pid_starttime),
        finished_at: None,
        exit_code: None,
        notified: attended.is_some(),
    };
    let _lock = lock(root)?;
    save(root, &run)?;
    Ok(Some(id))
}

pub fn bind(root: &Path, id: &str, pid: u32) -> Result<()> {
    let _lock = lock(root)?;
    let mut run = load(root, id)?;
    run.pid = Some(pid);
    run.fingerprint = cas_runtime::server_signals::read_pid_starttime(pid);
    save(root, &run)
}

/// The queue can wait only for this session's current worker and its actual
/// live producer. An unknown or leaked lease retains the normal refusal.
pub fn recycle_waits_for_build(root: &Path, worker: &str, session: &str) -> Result<bool> {
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    let Some(owner) = agents.iter().filter(|agent| {
        agent.name == worker
            && agent.role == cas_types::AgentRole::Worker
            && agent.factory_session.as_deref() == Some(session)
            && agent.machine_id == Some(cas_types::Agent::get_or_generate_machine_id())
    }).max_by_key(|agent| agent.registered_at) else {
        return Ok(false);
    };
    let repo = registered_checkout(root, owner);
    // Non-isolated workers need not have a conventional private checkout.
    if !repo.exists() { return Ok(false); }
    let repo = repo.canonicalize()?;
    let worktree_root = crate::config::worktree_root_for_cas_root(root);
    if repo.parent() != worktree_root.canonicalize().ok().as_deref() {
        return Ok(false);
    }
    if let Ok(Some((pid, fingerprint))) = crate::factory_target_cache::owner::builder_identity(root, &repo)
        && entries(root)?.iter().any(|run| {
            run.worker_id == owner.id && run.worker == worker
                && run.session.as_deref() == Some(session) && run.repo.starts_with(&repo)
                && run.finished_at.is_none() && run.exit_code.is_none()
                && run.pid == Some(pid) && run.fingerprint == Some(fingerprint)
        })
    {
        return Ok(true);
    }
    crate::factory_target_cache::owner::for_retirement(root, &repo)?;
    Ok(false)
}

/// A recycle refusal whose owner (a pending close, a draining detached build)
/// finishes by itself. The daemon keeps the request and retries; it reports
/// only an owner that outlives the hold.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TransientOwner(pub String);

/// Stop the registered producer before recycle can kill its worker cgroup.
/// Cargo may be in a sibling scope, so killing only the producer strands its
/// inherited target lease. The producer's TERM handler drains that tree first.
pub async fn stop_before_recycle(root: &Path, workers: &[&cas_types::Agent]) -> Result<()> {
    let workers: std::collections::HashMap<_, _> = workers
        .iter()
        .map(|worker| {
            (worker.id.clone(), (worker.name.clone(), registered_checkout(root, worker)))
        })
        .collect();
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let runs = entries(&root)?.into_iter()
            .filter(|run| run.exit_code.is_none())
            .filter_map(|run| workers.get(&run.worker_id).map(|owner| (run, owner)))
            .map(|(run, (name, checkout))| {
                let checkout = checkout.canonicalize()?;
                let worktree_root = crate::config::worktree_root_for_cas_root(&root)
                    .canonicalize()?;
                if checkout != worktree_root.join(name)
                    || !run.repo.canonicalize()?.starts_with(&checkout)
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("Run {} is not in the private checkout for {name}", run.id),
                    ).into());
                }
                Ok((run, checkout))
            }).collect::<Result<Vec<_>>>()?;
        for (run, _) in &runs {
            if run.finished_at.is_some() { continue; }
            let (Some(pid), Some(fingerprint)) = (run.pid, run.fingerprint) else {
                bail!("Detached run {} has not bound its process identity; retry recycle after launch", run.id);
            };
            if !cas_runtime::server_signals::pid_matches_fingerprint(pid, fingerprint) { continue; }
            #[cfg(unix)]
            {
                // Signal only the durably recorded process incarnation. Its
                // handler owns Cargo's separate process group and grace period.
                if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0
                    && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
                {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                if load(&root, &run.id)?.finished_at.is_some()
                    || !cas_runtime::server_signals::pid_matches_fingerprint(pid, fingerprint)
                { break; }
                if std::time::Instant::now() >= deadline {
                    return Err(TransientOwner(format!(
                        "Detached run {} (pid {pid}) still owns its build; recycle refused before worker teardown", run.id,
                    )).into());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        for (_, checkout) in runs {
            // Also catch a previously lost producer with inherited survivors.
            // An unverifiable or still-held lease refuses teardown; never kill
            // descendants guessed from a stale PID or another worker's name.
            crate::factory_target_cache::owner::for_retirement(&root, &checkout)?;
        }
        Ok(())
    }).await?
}

fn alive(run: &Run, now: DateTime<Utc>) -> bool {
    run.finished_at.is_none()
        && run.pid.map_or_else(
            || now.signed_duration_since(run.started_at) < chrono::Duration::minutes(2),
            |pid| {
                run.fingerprint.map_or_else(
                    || cas_runtime::server_signals::pid_alive(pid),
                    |fingerprint| cas_runtime::server_signals::pid_matches_fingerprint(pid, fingerprint),
                )
            },
        )
}
pub fn snapshot(
    root: &Path,
    worker: &str,
    task: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Snapshot> {
    let agents = crate::store::open_agent_store(root)?;
    let mut result = Snapshot::default();
    for run in entries(root)? {
        if run.worker != worker || task.is_some_and(|task| run.task.as_deref() != Some(task)) {
            continue;
        }
        let current = agents
            .get(&run.worker_id)
            .ok()
            .is_some_and(|agent| agent.is_alive() && agent.factory_session == run.session);
        if !current {
            continue;
        }
        result.running |= alive(&run, now);
        if let Some(at) = run.finished_at
            && result
                .completion
                .as_ref()
                .is_none_or(|previous| at > previous.at)
        {
            result.completion = Some(Completion {
                id: run.id,
                at,
                exit_code: run.exit_code,
                log: run.log,
            });
        }
    }
    Ok(result)
}

pub fn finish(root: &Path, id: &str, code: i32, now: DateTime<Utc>) -> Result<()> {
    let _lock = lock(root)?;
    let mut run = load(root, id)?;
    if run.finished_at.is_none() {
        run.finished_at = Some(now);
        run.exit_code = Some(code);
        save(root, &run)?;
    }
    notify(root, &mut run)
}

fn worker_current(root: &Path, run: &Run) -> Result<bool> {
    let agents = crate::store::open_agent_store(root)?;
    Ok(agents.get(&run.worker_id).ok().is_some_and(|agent| {
        agent.role == cas_types::AgentRole::Worker
            && agent.is_alive()
            && agent.name == run.worker
            && agent.factory_session == run.session
    }))
}

/// cas-fa0f: a queued run keeps waiting only while its worker can still
/// receive the completion; otherwise it exits with the refusal.
pub fn owner_current(root: &Path, id: &str) -> bool {
    load(root, id).and_then(|run| worker_current(root, &run)).unwrap_or(false)
}

/// Runners whose worker can still receive their result. Each PID is the inner
/// `cas` process; a detached run's `sh` wrapper is its parent.
pub fn live_runners(root: &Path) -> Vec<u32> {
    let now = Utc::now();
    entries(root)
        .unwrap_or_default()
        .iter()
        .filter(|run| alive(run, now) && worker_current(root, run).unwrap_or(true))
        .filter_map(|run| run.pid)
        .collect()
}

/// cas-fa0f: the PASS receipt lines this run appended to its log, so the one
/// completion wake carries the result without a log read.
fn receipt_lines(run: &Run) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 1 << 20;
    let read = || -> Result<String> {
        let mut file = File::open(&run.log)?;
        let start = file.metadata()?.len().saturating_sub(TAIL).max(run.log_offset);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(TAIL).read_to_end(&mut tail)?;
        Ok(String::from_utf8_lossy(&tail).into_owned())
    };
    let tail = read().unwrap_or_default();
    let mut lines: Vec<String> = tail.lines()
        .filter(|line| ["check: PASS ", "test: PASS ", "stability: PASS ", "widened: PASS "]
            .iter().any(|prefix| line.starts_with(prefix)))
        .map(str::to_owned)
        .collect();
    lines.drain(..lines.len().saturating_sub(8));
    lines
}

fn notify(root: &Path, run: &mut Run) -> Result<()> {
    if run.notified {
        return Ok(());
    }
    if !worker_current(root, run)? {
        return Ok(());
    }
    let completion = Completion {
        id: run.id.clone(),
        at: run
            .finished_at
            .ok_or_else(|| anyhow::anyhow!("run has not finished"))?,
        exit_code: run.exit_code,
        log: run.log.clone(),
    };
    let receipts = receipt_lines(run);
    let body = format!(
        "{}\nTask: {}\nReceipts: {}\nContinue the assigned task; read the log for failures. This is a command completion, not a task verdict.",
        completion.detail(),
        run.task.as_deref().unwrap_or("not bound at launch"),
        if receipts.is_empty() { "none in this run's log".to_string() } else { receipts.join("; ") }
    );
    let queue = crate::store::open_prompt_queue_store(root)?;
    queue.enqueue_idempotent(
        "worker-check",
        &run.worker,
        &body,
        run.session.as_deref(),
        Some("Detached worker run finished"),
        None,
        &format!("worker-run-complete:{}:{}", run.worker_id, run.id),
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    run.notified = true;
    save(root, run)?;
    cas_runtime::factory_session::wake_daemon_after_enqueue(root);
    Ok(())
}

/// Executes the same capped producer; notification failure never changes its result.
pub fn monitor(root: &Path, id: &str, execute: impl FnOnce() -> Result<()>) -> Result<()> {
    let run = load(root, id)?;
    if std::env::current_dir()?.canonicalize()? != run.repo {
        bail!("detached completion belongs to another checkout");
    }
    bind(root, id, std::process::id())?;
    // A detached run owes its worker this one wake, so it queues for build
    // capacity; an attended run's caller sees a refusal at once.
    let _queued = (!run.notified).then(|| crate::factory_worker_check::QueuedRun::enter(root, id));
    let result = execute();
    if let Err(error) = finish(root, id, if result.is_ok() { 0 } else { 1 }, Utc::now()) {
        eprintln!("worker-check completion pending daemon retry: {error}");
    }
    result
}

pub fn reconcile(root: &Path, session: Option<&str>, now: DateTime<Utc>) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let _lock = lock(root)?;
    for mut run in unsettled(root)? {
        if session.is_some() && run.session.as_deref() != session {
            continue;
        }
        if run.finished_at.is_none() && !alive(&run, now) {
            // A killed runner cannot call finish. Its session wrapper still
            // records EXIT; fence the bounded tail to this launch's log offset.
            let code = (|| -> Result<Option<i32>> {
                let mut file = File::open(&run.log)?;
                let start = file
                    .metadata()?
                    .len()
                    .saturating_sub(4096)
                    .max(run.log_offset);
                file.seek(SeekFrom::Start(start))?;
                let mut tail = String::new();
                file.take(4096).read_to_string(&mut tail)?;
                Ok(tail.lines().rev().find_map(|line| {
                    line.strip_prefix("worker-check: EXIT ")?
                        .trim()
                        .parse()
                        .ok()
                }))
            })()
            .unwrap_or(None);
            run.finished_at = Some(now);
            run.exit_code = code;
            save(root, &run)?;
        }
        if run.finished_at.is_some() && !run.notified {
            notify(root, &mut run)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (crate::test_env_guard::TestEnvGuard, PathBuf, PathBuf, PathBuf) {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let repo = env.home().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let root = crate::store::init_cas_dir(&repo).unwrap();
        env.set_current_dir(&repo);
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut worker = cas_types::Agent::new_with_role(
            "run-worker-id".into(),
            "run-worker".into(),
            cas_types::AgentRole::Worker,
        );
        worker.factory_session = Some("run-session".into());
        worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        worker
            .metadata
            .insert("clone_path".into(), repo.display().to_string());
        agents.register(&worker).unwrap();
        let log = repo.join("run.log");
        std::fs::write(&log, "").unwrap();
        (env, root, repo, log)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recycle_refuses_runs_outside_the_workers_private_checkout() {
        let (_env, root, repo, log) = fixture();
        let checkout = root.join("worktrees/run-worker");
        let foreign = root.join("worktrees/another-worker");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::create_dir_all(&foreign).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut worker = agents.get("run-worker-id").unwrap();
        for (recorded, registered) in [(&repo, &repo), (&foreign, &checkout), (&foreign, &foreign)] {
            worker.metadata.insert("clone_path".into(), recorded.display().to_string());
            agents.update(&worker).unwrap();
            let now = Utc::now();
            let id = register(&root, recorded, &log, now - chrono::Duration::minutes(3))
                .unwrap().unwrap();
            reconcile(&root, Some("run-session"), now).unwrap();
            worker.metadata.insert("clone_path".into(), registered.display().to_string());
            agents.update(&worker).unwrap();
            let error = stop_before_recycle(&root, &[&worker]).await.unwrap_err();
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::PermissionDenied,
            );
            std::fs::remove_file(path(&root, &id).unwrap()).unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recycle_honors_nondefault_worktrees_base_path() {
        let (_env, root, repo, log) = fixture();
        let alt_root = repo.parent().unwrap().join("custom-worktrees");
        let checkout = alt_root.join("run-worker");
        let foreign = alt_root.join("another-worker");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::create_dir_all(&foreign).unwrap();
        // Deliberately do not create `.cas/worktrees`.
        assert!(!root.join("worktrees").exists());
        std::fs::write(
            root.join("config.toml"),
            format!("[worktrees]\nbase_path = {:?}\n", alt_root.to_str().unwrap()),
        )
        .unwrap();

        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut worker = agents.get("run-worker-id").unwrap();
        worker.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&worker).unwrap();

        let now = Utc::now();
        let id = register(&root, &checkout, &log, now - chrono::Duration::minutes(3))
            .unwrap()
            .unwrap();
        reconcile(&root, Some("run-session"), now).unwrap();
        stop_before_recycle(&root, &[&worker])
            .await
            .expect("stop_before_recycle must accept runs inside nondefault worktrees.base_path");
        assert!(
            !recycle_waits_for_build(&root, "run-worker", "run-session").unwrap(),
            "idle checkout under nondefault worktrees.base_path must not fail recycle_waits_for_build"
        );
        std::fs::remove_file(path(&root, &id).unwrap()).unwrap();

        // Negative control: a run recorded in another worker's checkout under alt_root is still refused.
        worker.metadata.insert("clone_path".into(), foreign.display().to_string());
        agents.update(&worker).unwrap();
        let foreign_id = register(&root, &foreign, &log, now - chrono::Duration::minutes(3))
            .unwrap()
            .unwrap();
        reconcile(&root, Some("run-session"), now).unwrap();
        worker.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&worker).unwrap();
        let error = stop_before_recycle(&root, &[&worker]).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::PermissionDenied,
        );
        std::fs::remove_file(path(&root, &foreign_id).unwrap()).unwrap();
    }

    /// #3012: one abandoned run made every daemon scan reread all 6,015 kept records.
    #[test]
    fn a_scan_rereads_only_runs_that_can_still_change() {
        let (_env, root, repo, log) = fixture();
        let now = Utc::now();
        let mut ids = Vec::new();
        for _ in 0..3 {
            ids.push(register(&root, &repo, &log, now).unwrap().unwrap());
        }
        finish(&root, &ids[0], 0, now).unwrap();
        finish(&root, &ids[1], 0, now).unwrap();
        assert_eq!(unsettled(&root).unwrap().len(), 1);
        // A settled record is not opened again, so its later contents are unseen.
        let mut settled = load(&root, &ids[0]).unwrap();
        settled.notified = false;
        save(&root, &settled).unwrap();
        let open: Vec<_> = unsettled(&root).unwrap().into_iter().map(|run| run.id).collect();
        assert_eq!(open, [ids[2].clone()]);
        finish(&root, &ids[2], 0, now).unwrap();
        assert!(unsettled(&root).unwrap().is_empty());
    }

    #[test]
    fn lost_completion_recovers_once_and_never_borrows_an_earlier_log_exit() {
        use std::io::Write;
        let (_env, root, repo, log) = fixture();
        std::fs::write(&log, "worker-check: EXIT 0\n").unwrap();
        let now = Utc::now();
        for (tail, expected) in [("worker-check: EXIT 7\n", Some(7)), ("", None)] {
            let id = register(&root, &repo, &log, now).unwrap().unwrap();
            bind(&root, &id, std::process::id()).unwrap();
            let mut run = load(&root, &id).unwrap();
            // A live recycled PID is not this command's process incarnation.
            run.fingerprint = Some(run.fingerprint.unwrap_or(0) + 1);
            save(&root, &run).unwrap();
            OpenOptions::new()
                .append(true)
                .open(&log)
                .unwrap()
                .write_all(tail.as_bytes())
                .unwrap();
            reconcile(&root, Some("run-session"), now).unwrap();
            reconcile(&root, Some("run-session"), now).unwrap();
            let recovered = load(&root, &id).unwrap();
            assert_eq!(recovered.exit_code, expected);
            assert!(recovered.finished_at.is_some() && recovered.notified);
        }
        let rows = crate::store::open_prompt_queue_store(&root)
            .unwrap()
            .peek_for_targets(&["run-worker"], Some("run-session"), 10)
            .unwrap();
        assert_eq!(
            rows.len(),
            2,
            "one durable wake per recovered run, including unknown status"
        );
    }
}
