//! One build for compatible queued worker checks.
//!
//! A detached run that waits for a builder slot leaves an offer here. The run
//! that gets the slot claims the compatible offers, merges their immutable
//! tips into a private candidate and runs the union of their selections there
//! once. Each claimed runner then writes its own receipt and sends its own
//! completion, so ownership, freshness and wakes stay with that runner. A
//! failed candidate is split until each affected run is alone: the one change
//! its log points at apart from the rest, or else in halves.

use super::*;
use crate::factory_capacity_wait::{BoundLease, CapacityWait};
use crate::factory_review_scratch::Checkout;

/// Starts a line in every log a batch leaves.
const LOG_MARK: &str = "worker-check batch candidate ";
const CLAIM_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// One change in a candidate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub task: String,
    pub worker: String,
    pub head: String,
    pub selections: Vec<String>,
}

/// One selection the candidate ran, with its full log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    pub selection: Selection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_sha256: Option<String>,
}

/// The merged commit that was tested, and everything that went into it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub commit: String,
    pub target: String,
    pub base: String,
    pub members: Vec<Member>,
    pub ran: Vec<Ran>,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedCandidate {
    pub commit: String,
    pub target: String,
    pub base: String,
    pub members: Vec<Member>,
    /// Only the selections whose command started.
    pub ran: Vec<Ran>,
    /// Planned selections an earlier failure kept from starting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_run: Vec<Selection>,
    pub status: String,
    /// Each test its logs report as not passing; empty for a failed build.
    pub failures: Vec<String>,
}

/// What batching contributed to a receipt. Without a `candidate` the run was
/// isolated; `failed` names the batches it was split from, so an interaction
/// failure stays visible after each change passes alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<Candidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<FailedCandidate>,
}

fn names(members: &[Member]) -> String {
    members.iter().map(|member| format!("{}@{}", member.task, member.head)).collect::<Vec<_>>().join(",")
}

fn ran_note(ran: &[Ran]) -> String {
    ran.iter().map(|ran| {
        let log = ran.log.as_ref().zip(ran.log_sha256.as_ref())
            .map(|(log, hash)| format!(" log={} sha256={hash}", log.display())).unwrap_or_default();
        format!(" ran=\"{} {}\"{log}", ran.selection.package(), ran.selection.display_selection())
    }).collect()
}

/// Whether evidence counts for `head` bound for `target`. An isolated run
/// always does; a candidate must hold that tip and have that target.
pub(super) fn proves_for(evidence: Option<&Evidence>, head: &str, target: Option<&str>) -> bool {
    let name = |branch: &str| {
        let branch = branch.strip_prefix("refs/heads/").or_else(|| branch.strip_prefix("refs/remotes/")).unwrap_or(branch);
        branch.strip_prefix("origin/").unwrap_or(branch).to_owned()
    };
    evidence.and_then(|evidence| evidence.candidate.as_ref()).is_none_or(|candidate|
        candidate.members.iter().any(|member| member.head == head)
            && target.is_none_or(|target| name(target) == name(&candidate.target)))
}

/// Whether a saved log holds batch output rather than one tip's own run. Every
/// log a batch touches names its candidate this way: candidate and member
/// logs, the builder's own output and each receipt line.
pub(super) fn is_batch_log(log: &str) -> bool { log.contains("batch candidate") }

/// Each readable log of a candidate, without its colours.
fn plain_logs(ran: &[Ran]) -> Vec<String> {
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("ANSI pattern");
    ran.iter().filter_map(|ran| std::fs::read_to_string(ran.log.as_ref()?).ok())
        .map(|log| ansi.replace_all(&log, "").into_owned()).collect()
}

fn failures(ran: &[Ran]) -> Vec<String> {
    let line = regex::Regex::new(r"(?m)^ *(?:FAIL|TIMEOUT|ABORT|SIG[A-Z0-9]+|LEAK-FAIL) +\[[^\]]*\] +(?:\( *[0-9]+/ *[0-9]+\) +)?(\S+) +(\S+)$")
        .expect("failed test line");
    let mut names = std::collections::BTreeSet::new();
    for log in plain_logs(ran) {
        names.extend(line.captures_iter(&log).map(|row| format!("{} {}", &row[1], &row[2])));
    }
    names.into_iter().collect()
}

/// The source files a failed build's errors point at, or `None` if any error
/// names no file.
fn error_files(ran: &[Ran]) -> Option<std::collections::BTreeSet<String>> {
    // Cargo and nextest close a failed run with these; they add no cause.
    const SUMMARIES: [&str; 3] = ["error: could not compile ", "error: command `", "error: test run failed"];
    let place = regex::Regex::new(r"^ *--> (.+):[0-9]+:[0-9]+$").expect("diagnostic location");
    let mut files = std::collections::BTreeSet::new();
    for log in plain_logs(ran) {
        let mut lines = log.lines();
        while let Some(line) = lines.next() {
            if !line.starts_with("error") || SUMMARIES.iter().any(|summary| line.starts_with(summary)) { continue; }
            let location = lines.by_ref().take_while(|line| !line.is_empty()).find_map(|line| place.captures(line))?;
            files.insert(location[1].to_owned());
        }
    }
    Some(files)
}

/// The binary name nextest prints for a selection's tests.
fn binary(selection: &Selection) -> Option<String> {
    let (name, _) = package_selector(selection.package())?;
    Some(selection.harness().map_or_else(|| name.to_owned(), |harness| format!("{name}::{harness}")))
}

impl Evidence {
    pub(super) fn note(&self) -> String {
        let mut note = String::new();
        if let Some(candidate) = &self.candidate {
            note.push_str(&format!(" [batch: target={} base={} members={}{}]",
                candidate.target, candidate.base, names(&candidate.members), ran_note(&candidate.ran)));
        }
        for failed in &self.failed {
            let tests = if failed.failures.is_empty() { String::new() } else { format!(" failing=\"{}\"", failed.failures.join(", ")) };
            let not_run = failed.not_run.iter()
                .map(|selection| format!(" not_run=\"{} {}\"", selection.package(), selection.display_selection())).collect::<String>();
            note.push_str(&format!(" [split from failed batch {}: target={} base={} members={} ({}){tests}{}{not_run}]",
                failed.commit, failed.target, failed.base, names(&failed.members), failed.status, ran_note(&failed.ran)));
        }
        note
    }
}

pub(super) fn evidence(candidate: Option<&Candidate>, waiter: Option<&Waiter>) -> Option<Evidence> {
    let failed = waiter.map(|waiter| waiter.own.failed.clone()).unwrap_or_default();
    (candidate.is_some() || !failed.is_empty()).then(|| Evidence { candidate: candidate.cloned(), failed })
}

/// Offer a run that admission just told to wait. Without an offer it still
/// queues, and then builds alone.
pub(super) fn offer_while_waiting<T>(waiter: Option<&Waiter>, attempt: Result<T>) -> Result<T> {
    if let (Some(waiter), Err(error)) = (waiter, &attempt)
        && error.downcast_ref::<AdmissionWait>().is_some()
        && let Err(error) = waiter.publish()
    {
        tracing::warn!(%error, "queued worker check was not offered for batching");
    }
    attempt
}

/// The commit a PASS line names: the tested one, never a tip only a batch ran.
pub(super) fn tested_commit(evidence: Option<&Evidence>, head: &str) -> String {
    match evidence.and_then(|evidence| evidence.candidate.as_ref()) {
        Some(candidate) => format!("in batch candidate {} (not an isolated pass of tip {head})", candidate.commit),
        None => head.to_owned(),
    }
}

/// The compile a selection needs, without its filter.
fn unit(selection: &Selection) -> Selection {
    match selection {
        Selection::Test { package, target, workspace, .. } => Selection::Test {
            package: package.clone(), target: target.clone(), filter: None, workspace: workspace.clone(),
        },
        check => check.clone(),
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Waiting,
    Claimed { pid: u32, start: Option<u64>, by: String },
    Passed(Candidate),
}

#[derive(Clone, Serialize, Deserialize)]
struct Offer {
    run: String,
    pid: u32,
    start: Option<u64>,
    checkout: PathBuf,
    head: String,
    /// The claim this run works under, checked again before a result counts.
    lease: BoundLease,
    worker: String,
    /// Repository, integration target, toolchain, profile and environment.
    key: String,
    selections: Vec<Selection>,
    /// Each compile with its package's feature table.
    units: Vec<(Selection, String)>,
    since: chrono::DateTime<chrono::Utc>,
    /// Set by a split: only runs of the same half may meet again.
    group: Option<String>,
    failed: Vec<FailedCandidate>,
    state: State,
    /// The queue position given back if the batch splits.
    wait: Option<CapacityWait>,
}

impl Offer {
    fn member(&self) -> Member {
        Member {
            task: self.lease.task_id.clone(), worker: self.worker.clone(), head: self.head.clone(),
            selections: self.selections.iter().map(|sel| format!("{} {}", sel.package(), sel.display_selection())).collect(),
        }
    }
}

fn alive(pid: u32, start: Option<u64>) -> bool {
    start.map_or_else(|| cas_runtime::server_signals::pid_alive(pid),
        |start| cas_runtime::server_signals::pid_matches_fingerprint(pid, start))
}

#[derive(Clone)]
struct Offers {
    root: PathBuf,
    directory: PathBuf,
}

impl Offers {
    fn lock(&self) -> Result<File> {
        std::fs::create_dir_all(&self.directory)?;
        let lock = lock_file(&self.directory.join("state.lock"))?;
        lock.lock_exclusive()?;
        Ok(lock)
    }
    fn path(&self, run: &str) -> PathBuf { self.directory.join(format!("{run}.json")) }
    fn read(&self, run: &str) -> Option<Offer> {
        serde_json::from_slice(&std::fs::read(self.path(run)).ok()?).ok()
    }
    fn write(&self, offer: &Offer) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(file.as_file_mut(), offer)?;
        file.persist(self.path(&offer.run))?;
        Ok(())
    }
    fn remove(&self, run: &str) { let _ = std::fs::remove_file(self.path(run)); }

    /// Return a claimed offer to the queue at its earlier position.
    fn release(&self, offer: &Offer) -> Result<()> {
        if !self.path(&offer.run).exists() { return Ok(()); }
        let mut offer = offer.clone();
        offer.state = State::Waiting;
        if let Some(wait) = offer.wait.take() {
            crate::factory_capacity_wait::resume(&self.root, wait)?;
        }
        self.write(&offer)
    }
}

/// This run's place among the offers.
pub(super) struct Waiter {
    offers: Offers,
    own: Offer,
    target: String,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        if let Ok(_lock) = self.offers.lock() { self.offers.remove(&self.own.run); }
    }
}

/// The claim and integration target one run was queued under, whether or not
/// it can share a build.
pub(super) struct Claim {
    root: PathBuf,
    checkout: PathBuf,
    lease: BoundLease,
    target: Option<String>,
}

impl Claim {
    /// `None` for a foreground run, or a worker holding no task.
    pub(super) fn of_queued_run(root: &Path, repo: &Path) -> Result<Option<Self>> {
        if queued_run().is_none() { return Ok(None); }
        let Some(lease) = crate::factory_capacity_wait::bound_lease(root, repo)? else { return Ok(None) };
        let target = integration_target(root, &lease.task_id)?;
        Ok(Some(Self { root: root.to_path_buf(), checkout: repo.to_path_buf(), lease, target }))
    }

    fn current(&self) -> bool {
        crate::factory_capacity_wait::bound_lease(&self.root, &self.checkout).is_ok_and(|lease| lease.as_ref() == Some(&self.lease))
            && integration_target(&self.root, &self.lease.task_id).is_ok_and(|target| target == self.target)
    }

    /// A queued run's result counts only under this claim, whether a batch or
    /// its own build produced it.
    pub(super) fn require_current(&self) -> Result<()> {
        if !self.current() {
            bail!("Worker check refused: the task's lease or integration target changed after this run was queued; submit a new check");
        }
        Ok(())
    }
}

fn integration_target(root: &Path, task: &str) -> Result<Option<String>> {
    let configured = crate::config::Config::load(root)?.factory().epic_base_branch;
    landing_target(root, &crate::store::open_task_store(root)?.get(task)?, configured)
}

/// The inherited variables a build or test can see, without what the runner
/// replaces or strips (credentials included) and what only names the agent,
/// its session or its checkout.
fn environment() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    const REPLACED: &[&str] = &["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_JOBS", "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER", "TMPDIR", "TMP", "TEMP"];
    const AGENT: &[&str] = &["CAS_SESSION_ID", "CAS_AGENT_ID", "CAS_AGENT_NAME", "CAS_AGENT_ROLE", "CAS_SUPERVISOR_NAME",
        "CAS_ROOT", "CAS_CLONE_PATH", "CAS_PORT_BASE", "CAS_PORT_COUNT", "AI_AGENT", "CLAUDECODE", "CLAUDE_PID",
        "CLAUDE_EFFORT", "CLAUDE_PROJECT_DIR", "CLAUDE_AGENT_SDK_CLIENT_APP", "INVOCATION_ID", "SYSTEMD_EXEC_PID",
        "PWD", "OLDPWD", "SHLVL", "_"];
    let mut variables = std::env::vars_os().filter(|(name, value)| {
        let text = name.to_string_lossy();
        !REPLACED.contains(&text.as_ref()) && !AGENT.contains(&text.as_ref())
            && !text.starts_with("CAS_FACTORY_") && !text.starts_with("CLAUDE_CODE_")
            && !is_secret_env(name, value)
    }).map(|(name, value)| {
        if name != "PATH" { return (name, value); }
        // Each agent session has its own copy of this guard.
        let shared = std::env::split_paths(&value).filter(|dir| !dir.iter().any(|part| part == "rm-guard"));
        let value = std::env::join_paths(shared).unwrap_or(value.clone());
        (name, value)
    }).collect::<Vec<_>>();
    variables.sort();
    variables
}

/// Everything besides the change itself that decides what a build means.
fn compatibility(repo: &Path, head: &str, target: &str, cargo: &Path) -> Result<String> {
    let (_, common) = cas_repo_facts::repo_context::git_layout(repo).map_err(|error| anyhow::anyhow!("{error:?}"))?;
    let mut digest = Sha256::new();
    let mut add = |value: &[u8]| { digest.update(value); digest.update(b"\0"); };
    add(common.as_os_str().as_encoded_bytes());
    add(target.as_bytes());
    add(git(repo, &["ls-tree", head, "--", "rust-toolchain", "rust-toolchain.toml", ".cargo/config",
        ".cargo/config.toml", ".config/nextest.toml"])?.as_bytes());
    let manifest: toml::Value = toml::from_str(&std::fs::read_to_string(repo.join("Cargo.toml"))?)?;
    for table in ["profile", "patch"] {
        add(manifest.get(table).map(toml::Value::to_string).unwrap_or_default().as_bytes());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for tool in [cargo, Path::new("rustc"), Path::new("cargo-nextest")] {
        let found = std::env::split_paths(&path).map(|dir| dir.join(tool)).find(|path| executable(path));
        add(found.and_then(|path| path.canonicalize().ok()).unwrap_or_default().as_os_str().as_encoded_bytes());
    }
    for (name, value) in environment() {
        add(name.as_encoded_bytes());
        add(value.as_encoded_bytes());
    }
    Ok(hex::encode(digest.finalize()))
}

impl Waiter {
    /// `None` leaves the run exactly as an unbatched one.
    pub(super) fn new(claim: &Claim, head: &str, cargo: &Path, selections: Vec<Selection>) -> Result<Option<Self>> {
        let (Some(run), Some(target)) = (queued_run(), claim.target.clone()) else { return Ok(None) };
        let (root, repo) = (claim.root.as_path(), claim.checkout.as_path());
        let owner = crate::factory_worker_runs::load(root, &run)?;
        let units = selections.iter().map(|selection| {
            let features = package_manifest(repo, selection.package())?.1.get("features")
                .map(toml::Value::to_string).unwrap_or_default();
            Ok((unit(selection), features))
        }).collect::<Result<Vec<_>>>()?;
        let pid = std::process::id();
        let directory = root.join(cas_types::factory_scratch::WORKER_CHECK_SLOTS_DIR).join("batch");
        Ok(Some(Self {
            offers: Offers { root: root.to_path_buf(), directory },
            own: Offer {
                run, pid, start: cas_runtime::server_signals::read_pid_starttime(pid),
                checkout: repo.to_path_buf(), head: head.to_owned(), lease: claim.lease.clone(), worker: owner.worker,
                key: compatibility(repo, head, &target, cargo)?,
                selections, units, since: chrono::Utc::now(), group: None, failed: Vec::new(),
                state: State::Waiting, wait: None,
            },
            target,
        }))
    }

    fn claim_of(&self, offer: &Offer) -> Claim {
        Claim {
            root: self.offers.root.clone(), checkout: offer.checkout.clone(),
            lease: offer.lease.clone(), target: Some(self.target.clone()),
        }
    }

    /// The candidate passed without proving this run's own selection, so this
    /// run queues again and is never batched.
    pub(super) fn run_alone(&mut self, candidate: &Candidate, cause: &anyhow::Error) {
        println!("worker-check: batch candidate {} does not prove this run ({cause:#}); testing it alone", candidate.commit);
        self.own.failed.push(FailedCandidate {
            commit: candidate.commit.clone(), target: candidate.target.clone(), base: candidate.base.clone(),
            members: candidate.members.clone(), ran: candidate.ran.clone(), not_run: Vec::new(),
            status: format!("{} was not proven: {cause:#}", self.own.lease.task_id), failures: Vec::new(),
        });
        self.own.group = Some(uuid::Uuid::new_v4().to_string());
        if let Ok(_lock) = self.offers.lock() { self.offers.remove(&self.own.run); }
    }

    /// Offer this run to the next builder once admission made it wait.
    pub(super) fn publish(&self) -> Result<()> {
        let _lock = self.offers.lock()?;
        if self.offers.path(&self.own.run).exists() { return Ok(()); }
        self.offers.write(&self.own)
    }

    pub(super) fn claimed(&self) -> bool {
        self.offers.read(&self.own.run).is_some_and(|offer| !matches!(offer.state, State::Waiting))
    }

    /// The candidate that covered this run, or `None` to queue again.
    pub(super) fn wait(&mut self) -> Result<Option<Candidate>> {
        let mut announced = false;
        loop {
            let Some(offer) = self.offers.read(&self.own.run) else { return Ok(None) };
            self.own.failed = offer.failed;
            match offer.state {
                State::Waiting => return Ok(None),
                State::Passed(candidate) => return Ok(Some(candidate)),
                State::Claimed { pid, start, by } => {
                    if !announced {
                        announced = true;
                        // A refusal racing the claim may have queued again.
                        crate::factory_capacity_wait::admitted(&self.offers.root, &self.own.checkout)?;
                        println!("worker-check: joined the batch that {by} is building; this run records its own result");
                    }
                    if !alive(pid, start) {
                        let _lock = self.offers.lock()?;
                        if let Some(offer) = self.offers.read(&self.own.run)
                            && matches!(offer.state, State::Claimed { pid: now, .. } if now == pid)
                        {
                            println!("worker-check: the batch builder exited; queueing again");
                            self.offers.release(&offer)?;
                        }
                    }
                }
            }
            std::thread::sleep(CLAIM_POLL);
        }
    }

    /// This run now holds a builder slot. Claim what can share its build;
    /// nothing here waits for a run that is not already queued.
    pub(super) fn lead(&mut self) -> Result<Option<Batch>> {
        let lock = self.offers.lock()?;
        if let Some(stored) = self.offers.read(&self.own.run) {
            self.own.group = stored.group;
            self.own.failed = stored.failed;
        }
        self.offers.remove(&self.own.run);
        let mut others = Vec::new();
        for entry in std::fs::read_dir(&self.offers.directory)?.flatten() {
            let Ok(other) = std::fs::read(entry.path()).map_err(anyhow::Error::from)
                .and_then(|bytes| Ok(serde_json::from_slice::<Offer>(&bytes)?)) else { continue };
            if !alive(other.pid, other.start) {
                self.offers.remove(&other.run);
            } else if self.compatible(&other) {
                others.push(other);
            }
        }
        others.sort_by_key(|offer| offer.since);
        for other in &mut others {
            other.wait = crate::factory_capacity_wait::suspend(&self.offers.root, &other.checkout)?;
            other.state = State::Claimed { pid: self.own.pid, start: self.own.start, by: self.own.worker.clone() };
            self.offers.write(other)?;
        }
        drop(lock);
        self.form(others)
    }

    fn compatible(&self, other: &Offer) -> bool {
        let root = &self.offers.root;
        matches!(other.state, State::Waiting)
            && other.key == self.own.key
            && other.group == self.own.group
            && other.units.iter().all(|unit| self.own.units.contains(unit))
            && crate::factory_worker_runs::owner_current(root, &other.run)
            && crate::factory_worker_runs::load(root, &other.run).is_ok_and(|run| run.repo == other.checkout)
            && self.claim_of(other).current()
            && clean_head(&other.checkout).is_ok_and(|head| head == other.head)
    }

    /// Merge the claimed tips and check the result out. A tip that conflicts
    /// goes straight back to the queue.
    fn form(&mut self, others: Vec<Offer>) -> Result<Option<Batch>> {
        if others.is_empty() { return Ok(None); }
        let repo = self.own.checkout.clone();
        let mut batch = Batch {
            offers: self.offers.clone(), members: vec![self.own.clone()], claimed: others,
            commit: self.own.head.clone(), base: String::new(), target: self.target.clone(), checkout: None,
        };
        let date = git(&repo, &["show", "-s", "--format=%cI", &self.own.head])?;
        for other in std::mem::take(&mut batch.claimed) {
            match merge(&repo, &batch.commit, &other.head, &date) {
                Ok(Some(commit)) => {
                    batch.commit = commit;
                    batch.members.push(other);
                }
                result => {
                    println!("worker-check: {} is not batched: {}", other.lease.task_id, result.err()
                        .map_or_else(|| "its change conflicts".to_owned(), |error| format!("{error:#}")));
                    let _lock = self.offers.lock()?;
                    self.offers.release(&other)?;
                }
            }
        }
        if batch.members.len() == 1 { return Ok(None); }
        batch.base = stability::proof_base(&repo, &self.target, &batch.commit)?;
        let checkout = crate::factory_review_scratch::create_batch(&self.offers.root, &repo, &self.own.lease.task_id, &batch.commit)?;
        // The leader's lane is held here, so its finished output can seed the
        // first build of this checkout.
        if let Err(error) = crate::factory_review_scratch::Application
            .seed_review_target_from_worker(&self.offers.root, &repo, &checkout.path, true)
        {
            tracing::warn!(%error, "batch target seed skipped; Cargo will rebuild privately");
        }
        batch.checkout = Some(checkout);
        println!("worker-check: batch candidate {} on {} (base {}) tests {} queued changes in one build: {}",
            batch.commit, batch.target, batch.base, batch.members.len(), names(&batch.described()));
        Ok(Some(batch))
    }
}

/// Merge two tips without touching a checkout; `None` on conflict.
fn merge(repo: &Path, left: &str, right: &str, date: &str) -> Result<Option<String>> {
    if receipt_head_is_ancestor(repo, right, left) { return Ok(Some(left.to_owned())); }
    let run = |args: &[&str]| {
        let mut command = Command::new("git");
        command.args(args).current_dir(repo).env("GIT_OPTIONAL_LOCKS", "0");
        for role in ["AUTHOR", "COMMITTER"] {
            command.env(format!("GIT_{role}_NAME"), "Cassy worker-check")
                .env(format!("GIT_{role}_EMAIL"), "worker-check@localhost")
                .env(format!("GIT_{role}_DATE"), date);
        }
        command.output()
    };
    let merged = run(&["merge-tree", "--write-tree", "--no-messages", left, right])?;
    match merged.status.code() {
        Some(0) => {}
        Some(1) => return Ok(None),
        _ => bail!("git merge-tree failed: {}", String::from_utf8_lossy(&merged.stderr).trim()),
    }
    let tree = String::from_utf8(merged.stdout)?;
    let commit = run(&["commit-tree", tree.trim(), "-p", left, "-p", right, "-m", "Worker check batch candidate"])?;
    if !commit.status.success() {
        bail!("git commit-tree failed: {}", String::from_utf8_lossy(&commit.stderr).trim());
    }
    Ok(Some(String::from_utf8(commit.stdout)?.trim().to_owned()))
}

/// A claimed group and its candidate. Dropping it unfinished (an error, or a
/// stopped builder) returns every other run to the queue.
pub(super) struct Batch {
    offers: Offers,
    /// The builder's own offer first.
    members: Vec<Offer>,
    claimed: Vec<Offer>,
    pub(super) commit: String,
    base: String,
    target: String,
    checkout: Option<Checkout>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        let Ok(_lock) = self.offers.lock() else { return };
        for offer in self.members.iter().skip(1).chain(&self.claimed) {
            if let Err(error) = self.offers.release(offer) {
                tracing::warn!(%error, run = %offer.run, "batched run was not released; it recovers when this builder exits");
            }
        }
    }
}

impl Batch {
    pub(super) fn repo(&self) -> &Path { &self.checkout.as_ref().expect("formed batch checkout").path }

    fn described(&self) -> Vec<Member> { self.members.iter().map(Offer::member).collect() }

    /// Mark and hash one finished selection's log.
    pub(super) fn ran(&self, selection: Selection, log: Option<PathBuf>) -> Result<Ran> {
        let log_sha256 = log.as_ref().map(|log| -> Result<String> {
            use std::io::Write;
            writeln!(OpenOptions::new().append(true).open(log)?, "\n{LOG_MARK}{}: members={}", self.commit, names(&self.described()))?;
            Ok(hex::encode(Sha256::digest(std::fs::read(log)?)))
        }).transpose()?;
        Ok(Ran { selection, log, log_sha256 })
    }

    /// Each distinct compile once, with the union of its members' filters.
    pub(super) fn selections(&self) -> Vec<Selection> {
        let mut union: Vec<(Selection, Vec<String>)> = Vec::new();
        for selection in self.members.iter().flat_map(|offer| &offer.selections) {
            let unit = unit(selection);
            let index = union.iter().position(|(known, _)| *known == unit).unwrap_or_else(|| {
                union.push((unit, Vec::new()));
                union.len() - 1
            });
            if let Some(filter) = selection.filter().map(str::to_owned).filter(|filter| !union[index].1.contains(filter)) {
                union[index].1.push(filter);
            }
        }
        union.into_iter().map(|(unit, filters)| match unit {
            Selection::Test { package, target, workspace, .. } => Selection::Test {
                package, target, workspace,
                filter: Some(match filters.as_slice() {
                    [only] => only.clone(),
                    many => many.iter().map(|filter| format!("({filter})")).collect::<Vec<_>>().join(" | "),
                }),
            },
            check => check,
        }).collect()
    }

    /// Hand the passing candidate to every member.
    pub(super) fn pass(mut self, ran: Vec<Ran>, elapsed_ms: u64) -> Result<Candidate> {
        let candidate = Candidate {
            commit: self.commit.clone(), target: self.target.clone(), base: self.base.clone(),
            members: self.described(), ran, elapsed_ms,
        };
        let _lock = self.offers.lock()?;
        while self.members.len() > 1 {
            let mut offer = self.members[1].clone();
            if self.offers.path(&offer.run).exists() {
                offer.state = State::Passed(candidate.clone());
                self.offers.write(&offer)?;
            }
            self.members.remove(1);
        }
        drop(_lock);
        Ok(candidate)
    }

    /// The one member every failure points at: the only one that selected each
    /// failing test and changed each file that did not compile. This only
    /// orders the retries. An interaction can point at a change that is fine.
    fn suspect(&self, failed: &FailedCandidate) -> Option<usize> {
        // Two members split the same way whichever is the suspect.
        if self.members.len() == 2 { return None; }
        let mut suspect = None;
        let mut agree = |points: &dyn Fn(&Offer) -> bool| {
            let mut named = (0..self.members.len()).filter(|index| points(&self.members[*index]));
            let index = named.next()?;
            (named.next().is_none() && *suspect.get_or_insert(index) == index).then_some(())
        };
        for failure in &failed.failures {
            let (owner, test) = failure.split_once(' ')?;
            agree(&|offer| offer.selections.iter().any(|selection| binary(selection).as_deref() == Some(owner)
                && selection.filter().is_some_and(|filter| stability::rust::filter_matches(filter, test))))?;
        }
        for file in error_files(&failed.ran)? {
            agree(&|offer| git(&offer.checkout, &["diff", "--name-only", &format!("{}...{}", self.base, offer.head), "--", &file])
                .is_ok_and(|changed| !changed.is_empty()))?;
        }
        suspect
    }

    /// Split a failed group in two: the suspect and the rest, or halves. The
    /// builder keeps its slot for its own part; the other part queues again
    /// and can only batch with itself.
    pub(super) fn split(mut self, waiter: &mut Waiter, status: String, ran: Vec<Ran>, not_run: Vec<Selection>) -> Result<Option<Batch>> {
        println!("worker-check: batch candidate {} failed ({status}); splitting {} changes to isolate the failure",
            self.commit, self.members.len());
        let failed = FailedCandidate {
            commit: self.commit.clone(), target: self.target.clone(), base: self.base.clone(),
            members: self.described(), failures: failures(&ran), ran, not_run, status,
        };
        let suspect = self.suspect(&failed);
        if let Some(index) = suspect {
            println!("worker-check: the log points at {}; retrying it apart from the rest", self.members[index].lease.task_id);
        }
        let half = self.members.len().div_ceil(2);
        let groups = [uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string()];
        for (index, offer) in self.members.iter_mut().enumerate() {
            offer.failed.push(failed.clone());
            let second = suspect.map_or(index >= half, |suspect| index == suspect);
            offer.group = Some(groups[usize::from(second)].clone());
        }
        waiter.own.failed = self.members[0].failed.clone();
        waiter.own.group = self.members[0].group.clone();
        let (kept, others): (Vec<_>, Vec<_>) = self.members.drain(1..).partition(|offer| offer.group == waiter.own.group);
        self.members.extend(others);
        // Releases the other part and the candidate checkout.
        drop(self);
        waiter.form(kept)
    }
}

/// This run's part of a candidate log: the PASS lines its selection matches.
/// The count is this run's own, and the first line names the full log.
pub(super) fn member_log(candidate: &Candidate, selection: &Selection) -> Result<(u64, String)> {
    let ran = candidate.ran.iter().find(|ran| unit(&ran.selection) == unit(selection))
        .context("the batch did not run this selection's target")?;
    let (Some(path), Some(hash), Some(filter)) = (&ran.log, &ran.log_sha256, selection.filter()) else {
        bail!("the batch kept no log for this selection");
    };
    let log = std::fs::read_to_string(path).with_context(|| format!("batch log {}", path.display()))?;
    if hex::encode(Sha256::digest(log.as_bytes())) != *hash {
        bail!("batch log {} changed after the run", path.display());
    }
    let binary = binary(selection).context("unreadable package selector")?;
    let run = passing_run_lines(&log);
    let lines = run.lines().filter(|line| pass_rows(line).first()
        .is_some_and(|(owner, test)| *owner == binary && stability::rust::filter_matches(filter, test)))
        .collect::<Vec<_>>();
    let count = lines.len() as u64;
    let plural = if count == 1 { "test" } else { "tests" };
    Ok((count, format!(
        "{LOG_MARK}{}: the tests this run selected. Full log: {} sha256={hash}\n{}\n     Summary [batch candidate] {count} {plural} run: {count} passed\n",
        candidate.commit, path.display(), lines.join("\n"))))
}
