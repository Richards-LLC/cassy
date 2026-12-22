//! cas-a047 (GH #2834): two consecutive failed gate runs on one shared branch
//! with the same failure signature (failing test files and first error line)
//! are a deterministic red, not a flake. Cassy wakes the supervisor once,
//! opens a diagnose task and holds factory merges, pushes and reruns into that
//! branch until a delivery that touches a failing file (or the diagnose task's
//! own delivery) lands, the branch goes green, or a live supervisor overrides
//! with a reason. Detection reads the completed runs the CI watcher already
//! lists; it adds no rerun, poll or lap.

use std::collections::BTreeSet;
use std::path::Path;

use cas_store::NotificationPriority;
use serde::{Deserialize, Serialize};

use crate::account_registry::RootAccountHost;
use crate::backlog_hygiene::TaskWorkflowHooks;

/// Keep the watcher's run and borrowed transport types at the poll boundary.
pub trait CiWorkflowHooks {
    fn log_text(&self, line: &str) -> String;
    fn failing_tests(&self, log: &str) -> Vec<String>;
    fn shell_command_invocations(&self, command: &str) -> Vec<(String, Vec<String>)>;
    fn shell_git_pushes(&self, command: &str, cwd: &Path) -> Option<Vec<ShellGitPush>>;
}

/// A completed run as the CI watcher lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedRun {
    pub id: u64,
    pub run_attempt: u64,
    pub name: String,
    pub head_branch: String,
    pub head_sha: String,
    pub html_url: String,
    pub conclusion: Option<String>,
}

/// The CI watcher's own run type, read at the poll boundary.
pub trait WatchedRun {
    fn completed_run(&self) -> CompletedRun;
}

/// The CI watcher's transport: the failed log of one run.
pub trait FailedLogSource {
    fn failed_run_log(&self, run_id: u64) -> Result<Option<String>, String>;
}

/// One `git push` in a shell line, as the shell guard projects it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellGitPush {
    /// Where it may run; `None` where the projection lost the directory.
    pub directories: Vec<Option<std::path::PathBuf>>,
    /// The statement's `NAME=value` words before `git`.
    pub assignments: Vec<String>,
    /// Git's own options before `push`.
    pub options: Vec<String>,
    /// The words after `push`.
    pub args: Vec<String>,
}

const STATE_FILE: &str = "ci-deterministic.json";
const LOCK_FILE: &str = "ci-deterministic.lock";
/// Decision-note marker on the diagnose task that lifts the hold.
pub const OVERRIDE_MARKER: &str = "CI HOLD OVERRIDE:";
const ERROR_CAP: usize = 300;

/// What a failed run failed on: the failing test files (jest/vitest `FAIL
/// <file>`) or Rust test names, and the first error line. The default, with no
/// files, stands for a red whose log names no failing test; it matches nothing.
/// `panicked_in` holds the repository files the failing Rust tests panicked in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub files: Vec<String>,
    #[serde(default)]
    pub panicked_in: Vec<String>,
    pub first_error: Option<String>,
}

impl Signature {
    /// `None` when the log names no failing test: a bare exit code or a
    /// runner error is not evidence of the same failure twice.
    pub fn from_log(log: &str) -> Option<Self> {
        let lines: Vec<String> = log.lines().map(|line| RootAccountHost.log_text(line)).collect();
        let mut files: BTreeSet<String> = RootAccountHost.failing_tests(log).into_iter().collect();
        for line in &lines {
            if let Some(rest) = line.trim().strip_prefix("FAIL ")
                && let Some(file) = rest.split_whitespace().next()
                && !file.starts_with('[')
            {
                files.insert(file.to_string());
            }
        }
        if files.is_empty() {
            return None;
        }
        let panics: Vec<&str> = lines.iter().filter_map(|line| test_panic(line, &files)).collect();
        let panicked_in: BTreeSet<String> = panics.iter()
            .filter_map(|location| location.rsplitn(3, ':').nth(2))
            // An absolute path is the toolchain's or a dependency's.
            .filter(|path| !path.starts_with('/'))
            .map(str::to_string)
            .collect();
        let first_error = first_error(&lines, panics.first().copied());
        Some(Self { files: files.into_iter().collect(), panicked_in: panicked_in.into_iter().collect(), first_error })
    }

    /// Whether `path` is a failing test file, a file a failing test panicked
    /// in, or the source file of a failing Rust test's module.
    fn covers(&self, path: &str) -> bool {
        let is = |path: &str, file: &str| path.strip_suffix(file).is_some_and(|dir| dir.is_empty() || dir.ends_with('/'));
        let source = path.strip_suffix(".rs").map(|path| path.strip_suffix("/mod").unwrap_or(path));
        self.files.iter().chain(&self.panicked_in).any(|file| is(path, file))
            || source.is_some_and(|source| self.files.iter().any(|test| {
                let Some((module, _)) = test.rsplit_once("::") else { return false };
                // An inline `mod tests` lives in its parent's file.
                let parent = module.strip_suffix("::tests").unwrap_or(module);
                module != "tests" && [module, parent].iter().any(|module| is(source, &module.replace("::", "/")))
            }))
    }

    fn describe(&self) -> String {
        format!(
            "{} failing ({}); first error: {}",
            self.files.len(),
            self.files.join(", "),
            self.first_error.as_deref().unwrap_or("not found in the log"),
        )
    }
}

/// The `path:line:column` of a `thread '<test>' (<id>) panicked at` line of one
/// of `tests`. The thread id is left out: it differs on every run.
fn test_panic<'a>(line: &'a str, tests: &BTreeSet<String>) -> Option<&'a str> {
    let (test, rest) = line.trim().strip_prefix("thread '")?.split_once('\'')?;
    let (_, location) = rest.split_once("panicked at ")?;
    tests.contains(test).then(|| location.trim_end_matches(':'))
}

/// The first line under the first non-console jest `●` block, else the first
/// failing test's `panic` location, else the first error or panic line;
/// GitHub's closing `##[error]Process completed` names no cause and is skipped.
fn first_error(lines: &[String], panic: Option<&str>) -> Option<String> {
    let after_block = lines
        .iter()
        .position(|line| line.trim().starts_with('●') && line.trim() != "● Console")
        .and_then(|block| lines[block + 1..].iter().map(|line| line.trim()).find(|line| !line.is_empty()));
    let marker = || {
        lines.iter().map(|line| line.trim()).find(|line| {
            !line.starts_with("##[error]Process completed")
                && (line.contains("error:") || line.contains("Error:") || line.contains("error[") || line.contains("panicked at"))
        })
    };
    let panic = panic.map(|location| format!("panicked at {location}"));
    after_block.map(str::to_string).or(panic).or_else(|| marker().map(str::to_string))
        .map(|line| line.chars().take(ERROR_CAP).collect())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FailedRun {
    run_id: u64,
    attempt: u64,
    sha: String,
    url: String,
    signature: Signature,
}

/// A held branch. `run_ids` are the identical red runs reruns may not repeat;
/// `fixes` are the source commits admitted as its fix, whose merge releases it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hold {
    pub branch: String,
    pub signature: Signature,
    pub run_ids: Vec<u64>,
    pub diagnose_task: String,
    #[serde(default)]
    pub fixes: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Entry {
    branch: String,
    workflow: String,
    last_failed: Option<FailedRun>,
    hold: Option<Hold>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    entries: Vec<Entry>,
}

fn read_state(cas_dir: &Path) -> State {
    std::fs::read(cas_dir.join(STATE_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Read-modify-write under an exclusive lock: the daemon records runs while
/// an MCP merge may release a hold.
fn update_state<T>(cas_dir: &Path, change: impl FnOnce(&mut State) -> T) -> std::io::Result<T> {
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(cas_dir.join(LOCK_FILE))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let mut state = read_state(cas_dir);
    let out = change(&mut state);
    let tmp = cas_dir.join(format!("{STATE_FILE}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&state).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, cas_dir.join(STATE_FILE))?;
    Ok(out)
}

fn normalize(branch: &str) -> &str {
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    branch.strip_prefix("origin/").unwrap_or(branch)
}

/// Record the poll's completed runs on shared branches: the repository's
/// default branch, the configured integration branch and `epic/` branches. A
/// worker's own `factory/` lane is excluded: its pushes are its owner's fix
/// attempts and the red-lane relay already routes them.
pub fn observe(cas_dir: &Path, session_name: &str, transport: &dyn FailedLogSource, runs: &[impl WatchedRun]) {
    let listed: Vec<CompletedRun> = runs.iter().map(WatchedRun::completed_run).collect();
    let shared: Vec<String> = [RootAccountHost.integration_branch(cas_dir), cas_landing::task_target::resolve_default_branch(cas_dir).ok()]
        .into_iter()
        .flatten()
        .collect();
    let mut runs: Vec<&CompletedRun> = listed
        .iter()
        .filter(|run| run.head_branch.starts_with("epic/") || shared.contains(&run.head_branch))
        .filter(|run| matches!(run.conclusion.as_deref(), Some("success" | "failure")))
        .collect();
    runs.sort_by_key(|run| (run.id, run.run_attempt));
    let decisive = |run: &CompletedRun| {
        let later: Vec<&&CompletedRun> = runs.iter()
            .filter(|other| other.head_branch == run.head_branch && other.name == run.name
                && (other.id, other.run_attempt) > (run.id, run.run_attempt))
            .collect();
        later.len() < 2 && !later.iter().any(|other| other.conclusion.as_deref() == Some("success"))
    };
    for run in runs.iter().copied().filter(|&run| decisive(run) && !seen(cas_dir, run)) {
        match run.conclusion.as_deref() {
            Some("success") => {
                let cleared = update_state(cas_dir, |state| {
                    state.entries.retain(|entry| !(entry.branch == run.head_branch && entry.workflow == run.name));
                });
                if let Err(error) = cleared {
                    tracing::warn!(%error, branch = %run.head_branch, "deterministic-red state not cleared");
                }
            }
            Some("failure") => {
                let log = match transport.failed_run_log(run.id) {
                    Ok(log) => log,
                    Err(error) => {
                        tracing::debug!(run = run.id, %error, "failed log unavailable for deterministic-red check");
                        continue;
                    }
                };
                let signature = log.as_deref().and_then(Signature::from_log).unwrap_or_default();
                if let Err(error) = record_failure(cas_dir, session_name, run, signature) {
                    tracing::warn!(%error, run = run.id, "deterministic-red state not recorded");
                }
            }
            _ => {}
        }
    }
}

/// The state already reflects a run no newer than its branch's last recorded
/// failure, and a green run when there is no failure to clear.
fn seen(cas_dir: &Path, run: &CompletedRun) -> bool {
    let state = read_state(cas_dir);
    let entry = state.entries.iter().find(|entry| entry.branch == run.head_branch && entry.workflow == run.name);
    match entry.and_then(|entry| entry.last_failed.as_ref()) {
        Some(last) => (run.id, run.run_attempt) <= (last.run_id, last.attempt),
        None => run.conclusion.as_deref() == Some("success"),
    }
}

/// Compare with the previous failed run of this branch and workflow; on a
/// match, hold the branch once, open its diagnose task and wake the supervisor.
fn record_failure(cas_dir: &Path, session_name: &str, run: &CompletedRun, signature: Signature) -> std::io::Result<()> {
    let failed = FailedRun {
        run_id: run.id,
        attempt: run.run_attempt,
        sha: run.head_sha.clone(),
        url: run.html_url.clone(),
        signature: signature.clone(),
    };
    let new_hold = update_state(cas_dir, |state| {
        let index = match state.entries.iter().position(|e| e.branch == run.head_branch && e.workflow == run.name) {
            Some(index) => index,
            None => {
                state.entries.push(Entry { branch: run.head_branch.clone(), workflow: run.name.clone(), ..Entry::default() });
                state.entries.len() - 1
            }
        };
        let entry = &mut state.entries[index];
        let previous = entry.last_failed.replace(failed.clone());
        // A different failure is a new problem, not this one again.
        let Some(previous) = previous.filter(|previous| !signature.files.is_empty() && previous.signature == signature) else {
            entry.hold = None;
            return None;
        };
        if let Some(hold) = entry.hold.as_mut().filter(|hold| hold.signature == signature) {
            hold.run_ids.push(run.id);
            return None;
        }
        let hold = Hold {
            branch: run.head_branch.clone(),
            signature: signature.clone(),
            run_ids: vec![previous.run_id, run.id],
            diagnose_task: String::new(),
            fixes: Vec::new(),
        };
        entry.hold = Some(hold.clone());
        Some((hold, previous))
    })?;
    let Some((mut hold, previous)) = new_hold else { return Ok(()) };
    hold.diagnose_task = open_diagnose_task(cas_dir, &hold, &previous, &failed).unwrap_or_default();
    let diagnose_task = hold.diagnose_task.clone();
    update_state(cas_dir, |state| {
        if let Some(stored) = state.entries.iter_mut().filter_map(|entry| entry.hold.as_mut())
            .find(|stored| stored.branch == hold.branch && stored.run_ids.contains(&run.id))
        {
            stored.diagnose_task = diagnose_task;
        }
    })?;
    wake_supervisor(cas_dir, session_name, &hold, &previous, &failed);
    Ok(())
}

fn hold_terms(hold: &Hold) -> String {
    format!(
        "Factory merges, pushes and reruns into {branch} are held until a delivery that touches a failing file \
         or this diagnose task's delivery lands, or {branch} goes green. Supervisor override with a reason: \
         task action=notes id={task} note_type=decision notes=\"{OVERRIDE_MARKER} <reason>\".",
        branch = hold.branch,
        task = hold.diagnose_task,
    )
}

fn open_diagnose_task(cas_dir: &Path, hold: &Hold, previous: &FailedRun, current: &FailedRun) -> Option<String> {
    use cas_types::{Priority, Task, TaskType};
    let store = crate::store::open_task_store(cas_dir).ok()?;
    let id = store.generate_id().ok()?;
    let failing = match hold.signature.files.as_slice() {
        [first, rest @ ..] if !rest.is_empty() => format!("{first} and {} more", rest.len()),
        files => files.concat(),
    };
    let mut task = Task::new(id, format!("Diagnose deterministic CI failure on {}: {failing}", hold.branch));
    task.task_type = TaskType::Bug;
    task.priority = Priority::HIGH;
    task.origin_project = store.project_id().map(str::to_owned);
    task.external_ref = Some(format!("ci-deterministic:{}:{}", hold.branch, current.run_id));
    let mut held = hold.clone();
    held.diagnose_task = task.id.clone();
    task.description = format!(
        "Two consecutive failed runs on {} failed identically, so this is deterministic, not a flake. Rerunning or \
         merging more work will not change it; find the cause.\n\nSignature: {}\n\nRuns: {} at {} and {} at {}\n\n{}",
        hold.branch,
        hold.signature.describe(),
        previous.url, &previous.sha[..previous.sha.len().min(12)],
        current.url, &current.sha[..current.sha.len().min(12)],
        hold_terms(&held),
    );
    match store.create_atomic(&task, &[], None, Some("ci-deterministic")) {
        Ok(()) => Some(task.id),
        Err(error) => {
            tracing::warn!(%error, branch = %hold.branch, "deterministic-red diagnose task not filed");
            None
        }
    }
}

fn wake_supervisor(cas_dir: &Path, session_name: &str, hold: &Hold, previous: &FailedRun, current: &FailedRun) {
    let Ok(queue) = crate::store::open_prompt_queue_store(cas_dir) else { return };
    let key = format!("ci-deterministic:{}:{}", hold.branch, current.run_id);
    let body = format!(
        "DETERMINISTIC RED on {}: runs {} and {} failed with the same signature.\n{}\nDiagnose task: {}\n{}",
        hold.branch, previous.url, current.url, hold.signature.describe(), hold.diagnose_task, hold_terms(hold),
    );
    let summary = format!("DETERMINISTIC RED: {}", hold.branch);
    if let Err(error) = queue.enqueue_idempotent(
        &format!("lifecycle-wake:{key}"), "supervisor", &body, Some(session_name), Some(&summary),
        Some(NotificationPriority::High), &key, Some(&cas_store::QueueOrigin::Daemon),
    ) {
        tracing::warn!(%error, branch = %hold.branch, "deterministic-red wake not queued");
    }
}

/// The branch's hold while its diagnose task is open and carries no override.
/// No readable diagnose task means no way out, so the hold fails open. Only a
/// decision note the notes tool stamped as a live supervisor's overrides; the
/// note text itself anyone can write.
pub fn active_hold(cas_dir: &Path, branch: &str) -> Option<Hold> {
    let branch = normalize(branch);
    let hold = read_state(cas_dir).entries.into_iter().filter_map(|entry| entry.hold).find(|hold| hold.branch == branch)?;
    let task = crate::store::open_task_store(cas_dir).ok()?.get(&hold.diagnose_task).ok()?;
    let overridden = || {
        RootAccountHost.supervisor_decisions(cas_dir, &task.id)
            .iter()
            .flat_map(|note| note.lines())
            .any(|line| line.split_once(OVERRIDE_MARKER).is_some_and(|(_, reason)| !reason.trim().is_empty()))
    };
    let lifted = matches!(task.status, cas_types::TaskStatus::Closed | cas_types::TaskStatus::Cancelled) || overridden();
    (!lifted).then_some(hold)
}

/// Lift every hold that admitted `source_sha` as its fix, once that commit's
/// merge is published or its PR is seen merged.
pub fn release_fix(cas_dir: &Path, source_sha: &str) {
    let fixed = |hold: &Hold| hold.fixes.iter().any(|fix| fix == source_sha);
    if !read_state(cas_dir).entries.iter().filter_map(|entry| entry.hold.as_ref()).any(fixed) {
        return;
    }
    if let Err(error) = update_state(cas_dir, |state| {
        for entry in state.entries.iter_mut().filter(|entry| entry.hold.as_ref().is_some_and(fixed)) {
            entry.hold = None;
        }
    }) {
        tracing::warn!(%error, source_sha, "deterministic-red hold not released");
    }
}

/// G-179 for a factory merge of `source` into `target`. A delivery of the
/// diagnose task, or one whose diff touches a failing file, is the fix: its
/// source commit is admitted and returned, and lifts the hold only through
/// [`release_fix`] once its merge lands. CI or a later gate may still refuse it.
pub fn merge_admission(
    cas_dir: &Path,
    repo: &Path,
    target: &str,
    source: &str,
    task_id: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(hold) = active_hold(cas_dir, target) else { return Ok(None) };
    let changed = git_output(repo, &["diff", "--name-only", &format!("{target}...{source}")]).unwrap_or_default();
    let touches = changed.lines().any(|path| hold.signature.covers(path));
    if touches || task_id.is_some_and(|id| !hold.diagnose_task.is_empty() && id == hold.diagnose_task) {
        let Some(sha) = git_output(repo, &["rev-parse", "--verify", "--quiet", &format!("{source}^{{commit}}")]) else {
            return Ok(None);
        };
        let recorded = update_state(cas_dir, |state| {
            if let Some(held) = state.entries.iter_mut().filter_map(|entry| entry.hold.as_mut()).find(|held| held.branch == hold.branch)
                && !held.fixes.contains(&sha)
            {
                held.fixes.push(sha.clone());
            }
        });
        if let Err(error) = recorded {
            tracing::warn!(%error, branch = %hold.branch, "deterministic-red fix not recorded; the hold lifts when the branch goes green");
        }
        return Ok(Some(sha));
    }
    // gate[G-179 merge-admission integrity]: Deterministic red holds merges, pushes and reruns into its branch
    Err(crate::gates::tag("G-179", format!(
        "DETERMINISTIC RED HOLD: {} failed the same way on consecutive runs {} ({}). This delivery touches no \
         failing file, so merging it cannot turn the branch green.\n{}",
        hold.branch, hold.run_ids.iter().map(u64::to_string).collect::<Vec<_>>().join(", "),
        hold.signature.describe(), hold_terms(&hold),
    )))
}

/// Git's trimmed output in `dir`, `None` when it fails or prints nothing.
pub fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let output = crate::bounded_process::Command::new("git").current_dir(dir).args(args).output().ok()?;
    let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !out.is_empty()).then_some(out)
}

/// How long the guard's dry run of a push may take.
const DRY_RUN: std::time::Duration = std::time::Duration::from_secs(10);
/// What the guard's probe push must always be.
const PROBE: [&str; 4] = ["--dry-run", "--porcelain", "--no-verify", "--no-quiet"];
const REPEATS: &str = "Another push or rerun will fail the same way.";

/// G-179 for a shell `git push` that writes a held branch of the CI-watched
/// repository, or a `gh run rerun` of a held run. While a hold is active, a
/// push the guard cannot judge is refused too.
pub fn shell_refusal(cas_dir: &Path, cwd: &Path, command: &str) -> Option<String> {
    let holds: Vec<Hold> = read_state(cas_dir).entries.into_iter()
        .filter_map(|entry| active_hold(cas_dir, &entry.hold?.branch))
        .collect();
    if holds.is_empty() {
        return None;
    }
    let rerun = RootAccountHost.shell_command_invocations(command).into_iter()
        .filter(|(name, args)| name == "gh" && matches!(args.get(..2), Some([run, rerun]) if run == "run" && rerun == "rerun"))
        .find_map(|(_, args)| {
            holds.iter().find(|hold| args[2..].iter().any(|word| word.parse::<u64>().is_ok_and(|id| hold.run_ids.contains(&id))))
        });
    let (hold, why) = match rerun {
        Some(hold) => (hold, REPEATS),
        None => pushed(cas_dir, cwd, command, &holds)?,
    };
    Some(crate::gates::tag("G-179", format!(
        "DETERMINISTIC RED HOLD: {} failed the same way on consecutive runs ({}). {why}\n{}",
        hold.branch, hold.signature.describe(), hold_terms(hold),
    )))
}

/// The hold a shell line's push writes, or the first hold with why the push
/// could not be judged.
fn pushed<'a>(cas_dir: &Path, cwd: &Path, command: &str, holds: &'a [Hold]) -> Option<(&'a Hold, &'static str)> {
    let Some(pushes) = RootAccountHost.shell_git_pushes(command, cwd) else {
        return (command.contains("git") && command.contains("push"))
            .then_some((&holds[0], "The guard could not read this shell line to judge its push."));
    };
    let watched = watched_urls(cas_dir);
    pushes.iter().find_map(|push| match push_writes(push, holds, &watched) {
        Ok(hit) => hit.map(|hold| (hold, REPEATS)),
        Err(why) => Some((&holds[0], why)),
    })
}

/// The hold `push` writes, judged by Git: the same invocation as a dry run in
/// each directory it may run in, hitting a ref line that is not up to date,
/// targets a held branch and is under a watched URL. `Err` says why Git could
/// not judge it.
fn push_writes<'a>(
    push: &ShellGitPush,
    holds: &'a [Hold],
    watched: &[String],
) -> Result<Option<&'a Hold>, &'static str> {
    let end = push.args.iter().position(|word| word == "--").unwrap_or(push.args.len());
    if push.assignments.iter().chain(&push.options).chain(&push.args).any(|word| word.contains(['$', '`'])) {
        return Err("This push has a shell expansion the guard cannot resolve; spell its words out.");
    }
    for directory in &push.directories {
        let directory = directory.as_ref().ok_or("The guard cannot tell which directory this push runs in.")?;
        let mut git = crate::bounded_process::Command::new("git");
        git.current_dir(directory)
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(push.assignments.iter().filter_map(|word| word.split_once('=')))
            .args(&push.options)
            .arg("push")
            // First, so a trailing option that takes a value errors rather than swallowing them.
            .args(PROBE)
            .args(&push.args[..end])
            // And again last, so the user's `-q` or `--verify` cannot undo them.
            .args(PROBE)
            .args(&push.args[end..]);
        let output = crate::bounded_process::run_command(&mut git, crate::bounded_process::Deadline::after(DRY_RUN), DRY_RUN)
            .map_err(|_| "This push's dry run did not finish.")?;
        if !output.status.success() {
            return Err("This push's dry run failed.");
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut url = "";
        for line in stdout.lines() {
            if let Some(to) = line.strip_prefix("To ") {
                url = to;
            } else if let Some((flag, refs)) = line.split_once('\t')
                && flag != "="
                && let Some((_, destination)) = refs.split('\t').next().and_then(|refs| refs.rsplit_once(':'))
                && (watched.is_empty() || watched.contains(&identity(url)))
                && let Some(hold) = holds.iter().find(|hold| destination.strip_prefix("refs/heads/") == Some(hold.branch.as_str()))
            {
                return Ok(Some(hold));
            }
        }
    }
    Ok(None)
}

/// The CI-watched repository: the project's `origin` fetch and push URLs as
/// Git expands them, by [`identity`]. Empty when unreadable, so every URL counts.
fn watched_urls(cas_dir: &Path) -> Vec<String> {
    let project = cas_dir.parent().unwrap_or(cas_dir);
    [&["remote", "get-url", "--all", "origin"][..], &["remote", "get-url", "--push", "--all", "origin"][..]]
        .into_iter()
        .filter_map(|args| git_output(project, args))
        .flat_map(|urls| urls.lines().map(identity).collect::<Vec<_>>())
        .collect()
}

/// A URL's repository: a GitHub `owner/repo` in lowercase, else the URL.
fn identity(url: &str) -> String {
    cas_runtime::git_evidence::parse_origin_url(url)
        .map(|repo| repo.full_name().to_lowercase())
        .unwrap_or_else(|| url.trim().to_string())
}
