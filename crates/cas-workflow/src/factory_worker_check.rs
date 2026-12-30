//! Capped compile and targeted-test evidence. The runner serializes admission
//! and holds OS slot/lane locks until Cargo exits; descendants never inherit them.
//! A separate target lifetime lease is inherited to protect surviving children.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};

use anyhow::{Context, Result, bail};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod stability;
pub mod widened;
pub mod javascript;
mod admission;
mod lane_lock;
mod receipts;
mod selection;

pub use crate::host::Application;

pub trait WorkerCheckHooks {
    fn cli_core(&self, cas_root: &Path) -> Box<dyn std::any::Any>;
    fn seed_worker_target_from_baseline(&self, cas_root: &Path, repo: &Path) -> Result<()>;
}

pub use admission::*;
pub use lane_lock::*;
pub use receipts::*;
pub use selection::*;

#[cfg(unix)]
static WORKER_WAIT_SIGNAL: AtomicI32 = AtomicI32::new(0);
#[cfg(unix)]
static WORKER_WAIT_HANDLER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(unix)]
extern "C" fn record_worker_wait_signal(signum: libc::c_int) {
    WORKER_WAIT_SIGNAL.store(signum, Ordering::Relaxed);
}

/// Signal handling applies only while this worker Cargo command is owned.
#[cfg(unix)]
struct WorkerWaitSignals {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

#[cfg(unix)]
impl WorkerWaitSignals {
    fn install() -> std::io::Result<Self> {
        let mut guard = Self {
            _lock: WORKER_WAIT_HANDLER_LOCK.lock().unwrap_or_else(|error| error.into_inner()),
            previous: Vec::new(),
        };
        WORKER_WAIT_SIGNAL.store(0, Ordering::Relaxed);
        for signum in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = record_worker_wait_signal as *const () as libc::sighandler_t;
            unsafe { libc::sigemptyset(&mut action.sa_mask) };
            if unsafe { libc::sigaction(signum, &action, &mut previous) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            guard.previous.push((signum, previous));
        }
        Ok(guard)
    }
}

#[cfg(unix)]
impl Drop for WorkerWaitSignals {
    fn drop(&mut self) {
        for (signum, previous) in self.previous.iter().rev() {
            unsafe { libc::sigaction(*signum, previous, std::ptr::null_mut()) };
        }
        WORKER_WAIT_SIGNAL.store(0, Ordering::Relaxed);
    }
}

#[cfg(unix)]
pub fn worker_group_has_live_members(group: libc::pid_t) -> bool {
    let Ok(output) = Command::new("ps").args(["-A", "-o", "pgid=,stat="]).output() else {
        return true;
    };
    if !output.status.success() {
        return true;
    }
    String::from_utf8_lossy(&output.stdout).lines().any(|row| {
        let mut fields = row.split_whitespace();
        fields.next().and_then(|value| value.parse::<libc::pid_t>().ok()) == Some(group)
            && fields.next().is_some_and(|state| !state.starts_with('Z'))
    })
}

#[cfg(unix)]
fn wait_for_worker_command(child: &mut std::process::Child) -> Result<std::process::ExitStatus> {
    use std::time::{Duration, Instant};

    let group = child.id() as libc::pid_t;
    loop {
        let signum = WORKER_WAIT_SIGNAL.swap(0, Ordering::Relaxed);
        if signum != 0 {
            // The group leader remains unreaped through both signals, so its
            // PGID cannot be reused while its Python supervisor clears Cargo.
            unsafe { libc::killpg(group, signum) };
            let grace_deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < grace_deadline && worker_group_has_live_members(group) {
                // try_wait would reap the group leader before the final KILL.
                std::thread::sleep(Duration::from_millis(50));
            }
            unsafe { libc::killpg(group, libc::SIGKILL) };
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            bail!("worker command PID {group} did not exit after SIGKILL");
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CheckReceipt {
    pub head: String,
    pub repo: PathBuf,
    pub packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    #[serde(default)]
    pub no_default_features: bool,
    /// The compile target, `--lib` or `--tests`; absent on test receipts and
    /// on check receipts written before cas-23114.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The exact `Selection` executed for a compile check; absent on test and legacy receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran: Option<Selection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<TestReceipt>,
}

impl CheckReceipt {
    fn check_note(&self) -> String {
        if let Some(Selection::Check { package, target, no_default_features, workspace }) = &self.ran {
            return format!(
                "check: PASS {} packages={package} target={} no_default_features={no_default_features}{}",
                self.head,
                target.as_arg(),
                workspace_note(workspace.as_deref()),
            );
        }
        let target = self.target.as_deref().map(|target| format!(" target={target}")).unwrap_or_default();
        format!("check: PASS {} packages={}{target} no_default_features={}{}",
            self.head, self.packages.join(","), self.no_default_features, workspace_note(self.workspace.as_deref()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TestReceipt {
    pub filter: String,
    pub harness: Option<String>,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    /// The exact `Selection` executed to produce this receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran: Option<Selection>,
    /// When widened, the caller's original `Selection` before widening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<Selection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stability: Option<stability::Proof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widened: Option<widened::Proof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_log: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_path_opt_out: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_recorded: Option<SupervisorRecordedProof>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SupervisorRecordedProof {
    supervisor_id: String,
    task_id: String,
    tested_repo: PathBuf,
    cargo_args: Vec<String>,
    log_path: PathBuf,
    log_sha256: String,
    /// cas-763f: logs of repeats 2..=5 behind a recorded stability proof.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    repeat_logs: Vec<(PathBuf, String)>,
    recorded_at: String,
}

/// An authenticated supervisor attests the exit code of an existing run;
/// recording never starts Cargo or relaxes worker admission.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupervisorTestEvidence {
    head: String,
    repo: PathBuf,
    cargo_args: Vec<String>,
    log_path: PathBuf,
    exit_code: i32,
    /// cas-763f: a peer machine's capped repeats 2..=5 of the changed tests.
    #[serde(default)]
    repeat_log_paths: Vec<PathBuf>,
}

impl TestReceipt {
    pub fn executed_target(&self) -> Option<TestTarget> {
        match &self.ran {
            Some(Selection::Test { target, .. }) => Some(target.clone()),
            Some(Selection::Check { .. }) => None,
            None => Some(self.harness.clone().map_or(TestTarget::Lib, TestTarget::Test)),
        }
    }

    pub fn executed_filter(&self) -> Option<&str> {
        match &self.ran {
            Some(Selection::Test { filter, .. }) => filter.as_deref(),
            Some(Selection::Check { .. }) => None,
            None => (!self.filter.is_empty()).then_some(self.filter.as_str()),
        }
    }

    /// Selection column for audit output, derived strictly from `ran`.
    fn selection_summary(&self, package: Option<&str>) -> String {
        if package.is_none() {
            return self.filter.clone();
        }
        if let Some(ran) = &self.ran {
            return ran.display_selection();
        }
        let target = self
            .executed_target()
            .map_or_else(|| "--lib".to_owned(), |target| target.display_arg());
        match self.executed_filter() {
            Some(filter) => format!("{target} {filter}"),
            None => target,
        }
    }

    fn path_note(&self) -> String {
        let mut note = self
            .host_path_opt_out
            .as_ref()
            .map(|reason| format!(" [host PATH opt-out: {reason}]"))
            .unwrap_or_default();
        note.push_str(&workspace_note(self.workspace.as_deref()));
        if let Some(proof) = &self.supervisor_recorded {
            note.push_str(&format!(
                " [supervisor-recorded by {} for {}; log sha256={}]",
                proof.supervisor_id, proof.task_id, proof.log_sha256
            ));
        }
        if let Some(log) = &self.selected_log {
            note.push_str(&format!(" [selected log: {}]", log.display()));
        }
        if let Some(proof) = &self.stability {
            note.push_str(&format!(" [stability: {} consecutive passes; changed_tests={}; runner={}; elapsed_ms={}]",
                proof.consecutive_passes, proof.tests.len(), proof.runner, proof.elapsed_ms));
            if !proof.inactive.is_empty() {
                note.push_str(&format!(" [environment-gated changed tests inactive, not run: {}]",
                    proof.inactive.iter().map(|test| format!("{} :: {}", test.path, test.name)).collect::<Vec<_>>().join("; ")));
            }
        }
        if let Some(proof) = &self.widened {
            if let Some(requested) = &self.requested {
                note.push_str(&format!(" [widened from: {}: {}]", requested.display_selection(), proof.reason));
            }
            note.push_str(&format!(" [widened: {:?}; runner={}; passes=1]", proof.scope, proof.runner));
        }
        note
    }
}

#[derive(Debug)]
pub struct TargetedTest {
    package: String,
    harness: Option<String>,
    filter: String,
}

fn workspace_note(workspace: Option<&Path>) -> String {
    workspace.map(|path| format!(" [workspace: {}]", path.display())).unwrap_or_default()
}

fn relative_cargo_path(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|component| matches!(component,
        std::path::Component::Normal(_) | std::path::Component::CurDir))
}

fn cargo_selection(args: &[String]) -> Option<(&[String], Option<&Path>)> {
    if let [selection @ .., flag, manifest] = args
        && flag == "--manifest-path"
    {
        let path = Path::new(manifest);
        return (relative_cargo_path(path) && path.file_name().is_some_and(|name| name == "Cargo.toml")
            && manifest.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/_.-".contains(&byte)))
            .then_some((selection, Some(path)));
    }
    Some((args, None))
}

pub fn valid_package(package: &str) -> bool {
    package
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && package
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Targeted tests may disambiguate duplicate crate names with an exact version.
/// Keep URLs, partial versions, ranges and shell syntax outside the capped lane.
fn package_selector(package: &str) -> Option<(&str, Option<&str>)> {
    let (name, version) = match package.split_once('@') {
        Some((name, version)) => {
            semver::Version::parse(version).ok()?;
            (name, Some(version))
        }
        None => (package, None),
    };
    valid_package(name).then_some((name, version))
}

/// A worker compile names at most this many crates; more is a workspace
/// build in pieces (cas-23114).
pub const MAX_CHECK_PACKAGES: usize = 1;

/// Deliberately excludes glob/package-ID expressions, aliases, flags that
/// broaden the scope, and arbitrary Cargo configuration or toolchains.
pub fn check_packages(args: &[String]) -> Option<Vec<String>> {
    match Selection::parse(args)? {
        Selection::Check { package, .. } => Some(vec![package]),
        Selection::Test { .. } => None,
    }
}

/// Only positive named-test selectors may be joined by union/intersection.
/// Exclude all(), negation, regex/globs and predicates that select a whole binary.
/// The single nextest summary of a selected-test log, when every executed
/// test passed. Shared by supervisor-recorded and carried receipts.
fn passing_summary_count(log: &str) -> Result<u64> {
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]")?;
    let log = ansi.replace_all(log, "");
    let summary = regex::Regex::new(
        r"(?m)^ *Summary +\[[^\r\n]*\] +(([0-9/]+) tests? run: ([0-9]+) passed([^\r\n]*))$",
    )?;
    let summaries = summary.captures_iter(&log).collect::<Vec<_>>();
    if summaries.len() != 1 {
        // cas-e751: worker-check's producer log also holds the guard phase's
        // summary; only its "Selected test log" isolates the requested run.
        bail!("log must contain exactly one selected nextest summary; pass the \"Selected test log\" path worker-check prints, not its full output");
    }
    // Slow and leaky tests passed; a retried or timed-out one did not pass cleanly.
    let clean = regex::Regex::new(r"^(?: \([0-9]+ (?:slow|leaky)(?:, [0-9]+ (?:slow|leaky))*\))?(?:, [0-9]+ skipped)?$")?;
    let count: u64 = summaries[0][3].parse()?;
    if count == 0 || summaries[0][2] != summaries[0][3] || !clean.is_match(&summaries[0][4]) {
        bail!("log must show a nonzero selection with every executed test passed, but nextest reported \"{}\"", &summaries[0][1]);
    }
    Ok(count)
}

/// Whether nextest reported a pass on this line. It labels a passing test
/// that left a process holding its output `LEAK`.
fn is_pass_line(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("PASS [") || line.starts_with("LEAK [")
}

/// cas-289b: a selected-test log's nextest pass and Summary lines.
fn passing_run_lines(log: &str) -> String {
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("ANSI pattern");
    let log = ansi.replace_all(log, "");
    log.lines()
        .filter(|line| is_pass_line(line) || line.trim_start().starts_with("Summary ["))
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// cas-289b: whether carried run lines prove `count` passing tests, each of
/// `package` (and `harness`) and selected by `filter`.
/// cas-289b: digest of a carried run bound to the filter that minted it.
fn passing_run_digest(filter: &str, passing_run: &str, workspace: Option<&Path>) -> String {
    let mut digest = Sha256::new();
    digest.update(format!("{filter}\n{passing_run}"));
    if let Some(workspace) = workspace {
        digest.update(b"\0");
        digest.update(workspace.as_os_str().as_encoded_bytes());
    }
    hex::encode(digest.finalize())
}

fn passing_run_proves(tree: (&Path, &str), run: &str, package: &str, harness: Option<&str>, filter: &str, count: u64,
    proof: Option<&stability::Proof>) -> Result<()> {
    let (name, _) = package_selector(package).context("unreadable package selector")?;
    let binary = match harness {
        Some(harness) => format!("{name}::{harness}"),
        None => name.to_string(),
    };
    let passes = pass_rows(run);
    let summary = passing_summary_count(run)?;
    if summary != count || passes.len() as u64 != count {
        bail!("counted {count} passing tests, but the log has {} PASS lines and a summary of {summary}", passes.len());
    }
    if let Some(pass) = passes.iter().find(|pass| pass.0 != binary || !stability::rust::filter_matches(filter, pass.1)) {
        bail!("{} {} passed outside the selection {binary} {filter}", pass.0, pass.1);
    }
    let Some(proof) = proof else { return Ok(()) };
    stability::rust::proves_declarations(tree.0, tree.1, name, harness, proof,
        &passes.iter().map(|pass| pass.1).collect::<Vec<_>>())
}

/// Each PASS line's test binary and test name.
fn pass_rows(run: &str) -> Vec<(&str, &str)> {
    let line = regex::Regex::new(r"^ *(?:PASS|LEAK) +\[[^\]]*\] +(?:\( *[0-9]+/ *[0-9]+\) +)?(\S+) +(\S+)$").expect("PASS line");
    run.lines().filter_map(|text| line.captures(text)).map(|row| row.extract::<2>().1.into()).collect()
}

/// Whether a whole-crate run's log shows each of these changed tests passing.
fn crate_run_proves(
    tree: (&Path, &str),
    log: &str,
    package: &str,
    fallback_harness: Option<&str>,
    owned: &[stability::Identity],
) -> bool {
    if owned.is_empty() {
        return true;
    }
    let Some((name, _)) = package_selector(package) else { return false };
    let run = passing_run_lines(log);
    let rows = pass_rows(&run);
    let owners = stability::rust::owners(tree.0, tree.1, owned).unwrap_or_default();
    let mut by_harness: BTreeMap<Option<String>, Vec<stability::Identity>> = BTreeMap::new();
    for identity in owned {
        let harness = owners
            .get(identity)
            .filter(|(owner_pkg, _)| owner_pkg == name)
            .map(|(_, harness)| harness.clone())
            .unwrap_or_else(|| fallback_harness.map(str::to_owned));
        by_harness.entry(harness).or_default().push(identity.clone());
    }
    by_harness.into_iter().all(|(harness, tests)| {
        let binary = harness
            .as_deref()
            .map_or_else(|| name.to_string(), |harness| format!("{name}::{harness}"));
        let names = rows
            .iter()
            .filter(|pass| pass.0 == binary)
            .map(|pass| pass.1)
            .collect::<Vec<_>>();
        stability::rust::proves_declarations(
            tree.0,
            tree.1,
            name,
            harness.as_deref(),
            &changed_proof(tests, 0),
            &names,
        )
        .is_ok()
    })
}

/// One passing nextest run of these changed tests.
fn changed_proof(tests: Vec<stability::Identity>, elapsed_ms: u128) -> stability::Proof {
    stability::Proof {
        runner: "nextest".into(), tests, consecutive_passes: stability::REQUIRED_PASSES, elapsed_ms, inactive: Vec::new(),
    }
}

/// cas-2517: the union terms of a selected filter that no PASS line matched.
fn unmatched_filter_terms<'a>(filter: &'a str, log: &str) -> Vec<&'a str> {
    let terms = filter.split('|').map(str::trim).collect::<Vec<_>>();
    if terms.len() < 2 {
        return Vec::new();
    }
    let line = regex::Regex::new(r"^ *(?:PASS|LEAK) +\[[^\]]*\] +(?:\( *[0-9]+/ *[0-9]+\) +)?\S+ +(\S+)$").expect("PASS line");
    let run = passing_run_lines(log);
    let names = run.lines().filter_map(|text| line.captures(text)).map(|pass| pass[1].to_string()).collect::<Vec<_>>();
    terms.into_iter().filter(|term| !names.iter().any(|name| stability::rust::filter_matches(term, name))).collect()
}

pub fn named_filter(filter: &str) -> bool {
    regex::Regex::new(r"^[ \t]*test\(=?[A-Za-z0-9_][A-Za-z0-9_:.-]*\)(?:[ \t]*[|&][ \t]*test\(=?[A-Za-z0-9_][A-Za-z0-9_:.-]*\))*[ \t]*$")
        .is_ok_and(|pattern| pattern.is_match(filter))
}

pub fn targeted_test(args: &[String]) -> Option<TargetedTest> {
    match Selection::parse(args)? {
        Selection::Test { package, target, filter: Some(filter), .. } => {
            let harness = match target {
                TestTarget::Lib => None,
                TestTarget::Test(harness) => Some(harness),
                TestTarget::AllTargets => return None,
            };
            Some(TargetedTest { package, harness, filter })
        }
        _ => None,
    }
}

/// The refusal for a Cargo command outside the package-scoped grammar.
pub const CARGO_SHAPE: &str =
    "Only a one-crate check -p <crate> --lib|--tests or nextest run -p <crate> [--lib|--test <harness>] -E 'test(name)' is allowed. Join named runs for distinct packages in the Cassy workspace with --and";

/// The refusal names the shape the caller was attempting: a JavaScript
/// runner command is never answered with the Cargo-only grammar.
fn admission_refusal(args: &[String]) -> &'static str {
    if javascript::names_runner(args) {
        javascript::SHAPE
    } else {
        CARGO_SHAPE
    }
}

pub fn allowed_args(args: &[String]) -> bool {
    Selection::parse_invocation(args).is_some() || javascript::allowed_args(args)
}

fn cargo_workspace(repo: &Path, cwd: &Path, manifest: Option<&Path>, cargo: &Path) -> Result<PathBuf> {
    let cwd = cwd.canonicalize()?;
    let relative = cwd.strip_prefix(repo).context("Cargo directory is outside the worktree")?;
    let explicit = manifest.is_some();
    let manifest = match manifest {
        Some(path) => cwd.join(path),
        None => relative.ancestors().map(|directory| repo.join(directory).join("Cargo.toml"))
            .find(|path| path.is_file()).unwrap_or_else(|| repo.join("Cargo.toml")),
    };
    let root_manifest = repo.join("Cargo.toml");
    if !explicit && manifest == root_manifest && !manifest.exists() && cwd == repo {
        return Ok(repo.to_path_buf());
    }
    let bounded_manifest = |path: &Path| -> Result<PathBuf> {
        let path = path.canonicalize().context("Cargo manifest is unavailable")?;
        let relative = path.strip_prefix(repo).context("Cargo manifest is outside the worktree")?;
        if path.file_name().is_none_or(|name| name != "Cargo.toml") || !path.is_file() {
            bail!("Cargo manifest must select a Cargo.toml inside the worktree");
        }
        git(repo, &["cat-file", "-e", &format!("HEAD:{}", relative.display())])
            .context("Cargo manifest must be tracked at the delivery commit")?;
        Ok(path)
    };
    let manifest = bounded_manifest(&manifest)?;
    if !explicit && manifest == root_manifest {
        return Ok(repo.to_path_buf());
    }
    let mut command = Command::new(cargo);
    strip_secret_env(&mut command, &[]);
    let output = command.current_dir(manifest.parent().context("Cargo manifest directory")?)
        .args(["locate-project", "--workspace", "--message-format", "plain", "--manifest-path"])
        .arg(&manifest).output().context("locating the selected Cargo workspace")?;
    if !output.status.success() {
        bail!("Could not locate the selected Cargo workspace: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let workspace_manifest = bounded_manifest(Path::new(std::str::from_utf8(&output.stdout)?.trim()))?;
    Ok(workspace_manifest.parent().context("Cargo workspace directory")?.to_path_buf())
}

fn nested_workspace<'a>(repo: &Path, workspace: &'a Path) -> Option<&'a Path> {
    workspace.strip_prefix(repo).ok().filter(|path| !path.as_os_str().is_empty())
}

fn nested_package(repo: &Path, workspace: &Path, package: &str) -> Result<Option<PathBuf>> {
    nested_workspace(repo, workspace).map(|_| {
        let (manifest, _) = package_manifest(workspace, package)?;
        let manifest = manifest.canonicalize()?;
        let directory = manifest.parent().context("Cargo package directory")?;
        directory.strip_prefix(repo).map(Path::to_path_buf).context("Cargo package is outside the worktree")
    }).transpose()
}

/// Use the same explicit [[test]] name/path inventory as cas-test-targets.py;
/// auto-discovered suites and source-module aliases are not harness names.
fn validate_harness(repo: &Path, selection: &Selection) -> Result<()> {
    let Some(harness) = selection.harness() else {
        return Ok(());
    };
    let (path, value) = package_manifest(repo, selection.package())?;
    let found = value
        .get("test")
        .and_then(toml::Value::as_array)
        .is_some_and(|targets| {
            targets.iter().any(|target| {
                target.get("name").and_then(toml::Value::as_str) == Some(harness)
                    && target
                        .get("path")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|source| {
                            path.parent().is_some_and(|dir| dir.join(source).is_file())
                        })
            })
        });
    // Cargo auto-discovers tests/<name>.rs and tests/<name>/main.rs as harnesses
    // unless the package turns autotests off (cas-cli does, to avoid per-suite binaries).
    let autotests = value
        .get("package")
        .and_then(|package| package.get("autotests"))
        .and_then(toml::Value::as_bool)
        != Some(false);
    let discovered = autotests
        && path.parent().is_some_and(|dir| {
            !harness.contains(['/', '\\'])
                && (dir.join("tests").join(format!("{harness}.rs")).is_file()
                    || dir.join("tests").join(harness).join("main.rs").is_file())
        });
    if !found && !discovered {
        bail!(
            "Worker test refused: {harness} is not an explicit test harness in {} (cas-test-targets.py inventory)",
            selection.package()
        );
    }
    Ok(())
}

fn package_manifest(repo: &Path, package: &str) -> Result<(PathBuf, toml::Value)> {
    let (name, version) = package_selector(package).context("invalid package selector")?;
    let root = repo.join("Cargo.toml");
    let manifest: toml::Value = toml::from_str(&std::fs::read_to_string(&root)?)?;
    let mut manifests = vec![root];
    if let Some(members) = manifest
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(toml::Value::as_array)
    {
        for member in members.iter().filter_map(toml::Value::as_str) {
            manifests.extend(
                glob::glob(&repo.join(member).join("Cargo.toml").to_string_lossy())?
                    .collect::<std::result::Result<Vec<_>, _>>()?,
            );
        }
    }
    for path in manifests {
        let value: toml::Value = toml::from_str(&std::fs::read_to_string(&path)?)?;
        if value
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            == Some(name)
        {
            if let Some(version) = version {
                let declared = value.get("package").and_then(|p| p.get("version"));
                let resolved = declared.and_then(toml::Value::as_str).or_else(|| {
                    declared
                        .and_then(|v| v.get("workspace"))
                        .and_then(toml::Value::as_bool)
                        .filter(|inherited| *inherited)
                        .and_then(|_| manifest.get("workspace")?.get("package")?.get("version")?.as_str())
                });
                if resolved != Some(version) {
                    continue;
                }
            }
            return Ok((path, value));
        }
    }
    bail!("Worker test refused: package {package} not found in workspace")
}

/// Receipt keys follow the registered worker's actual checkout, including
/// recovered clones. Reading proof does not require its current branch to
/// remain the delivered branch; callers validate the task's repository.
pub fn assigned_worker_checkout(cas_root: &Path, task: &cas_types::Task) -> Result<PathBuf> {
    let agents = crate::store::open_agent_store(cas_root)?;
    let worker = task
        .assignee
        .as_deref()
        .and_then(|assignee| cas_store::resolve_agent_identity(agents.as_ref(), assignee))
        .filter(|agent| agent.role == cas_types::AgentRole::Worker)
        .context("task must be assigned to a registered worker")?;
    // Same metadata/convention precedence as the factory worker roster.
    worker
        .metadata
        .get("clone_path")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(|| crate::config::worktree_root_for_cas_root(cas_root).join(&worker.name))
        .canonicalize()
        .context("assigned worker checkout is unavailable")
}

/// The lease generation and recorded branch that authorize access to a
/// target store. Renewal keeps this identity; releasing/reclaiming does not.
#[derive(PartialEq, Eq)]
struct CrossRepoBinding {
    worker_id: String,
    worker_name: String,
    factory_session: Option<String>,
    task_id: String,
    lease_epoch: u64,
    checkout: PathBuf,
    branch_start: cas_types::FactoryBranchStart,
    target_store: PathBuf,
    common_dir: PathBuf,
}

/// A cross-repo worker uses the source factory's admission and the target
/// store's Cargo cache only for its exact checkout and live task binding.
fn cross_repo_binding(cas_root: &Path, repo: &Path) -> Option<CrossRepoBinding> {
    let session = std::env::var("CAS_SESSION_ID").ok()?;
    let agents = crate::store::open_agent_store(cas_root).ok()?;
    let worker = agents.get(&session).ok()?;
    if worker.role != cas_types::AgentRole::Worker
        || !worker.is_alive()
        || worker.machine_id != Some(cas_types::Agent::get_or_generate_machine_id())
        || Path::new(worker.metadata.get("clone_path")?).canonicalize().ok()? != repo
    {
        return None;
    }
    let tasks = crate::store::open_task_store_local(cas_root).ok()?;
    let branch = crate::factory_isolation::branch_at(repo)?;
    let (_, common_dir) = cas_repo_facts::repo_context::git_layout(repo).ok()?;
    let mut bindings = agents.list_renewable_task_leases(&worker.id).ok()?.into_iter().filter_map(|lease| {
        let task = tasks.get(&lease.task_id).ok()?;
        let start = task.deliverables.factory_branch_start.filter(|start| {
            task.status == cas_types::TaskStatus::InProgress
                && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                && start.branch == branch
                && task.deliverables.work_target.as_ref() == Some(&start.work_target)
                && cas_types::task_assignee_matches(Some(&start.assignee), &worker.id, &worker.name)
        })?;
        let context = cas_repo_facts::repo_context::resolve_repo_context(cas_root, &start.work_target).ok()?;
        let target_store = context.repo_root.join(".cas").canonicalize().ok()?;
        let worktrees = crate::config::worktree_root_for_repo(&target_store, &context.repo_root)
            .canonicalize().ok()?;
        (target_store != cas_root
            && repo != context.repo_root
            && repo.parent() == Some(worktrees.as_path())
            && common_dir == context.git_common_dir).then(|| CrossRepoBinding {
                worker_id: worker.id.clone(),
                worker_name: worker.name.clone(),
                factory_session: worker.factory_session.clone(),
                task_id: task.id,
                lease_epoch: lease.epoch,
                checkout: repo.to_path_buf(),
                branch_start: start,
                target_store,
                common_dir: common_dir.clone(),
            })
    });
    let binding = bindings.next()?;
    bindings.next().is_none().then_some(binding)
}

pub fn read_supervisor_test_request(path: &Path) -> Result<String> {
    let metadata = std::fs::metadata(path).with_context(|| {
        format!(
            "test receipt request file {} is missing; create the JSON evidence file and pass its path to --request",
            path.display()
        )
    })?;
    if metadata.len() > 512 * 1024 {
        bail!("supervisor evidence payload exceeds 512 KiB");
    }
    std::fs::read_to_string(path)
        .with_context(|| format!("failed to read test receipt request file {}", path.display()))
}

pub fn record_supervisor_test_from_cli(
    cas_root: &Path,
    task_id: &str,
    request: &Path,
) -> Result<String> {
    let payload = read_supervisor_test_request(request)?;
    let core = Application.cli_core(cas_root);
    record_supervisor_test(&*core, task_id, &payload)
}

/// Record an existing supervisor-run selection under the assigned worker's
/// normal receipt key. The authority, task binding and provenance are checked
/// here so MCP and CLI use exactly the same path.
pub fn record_supervisor_test(
    core: &dyn std::any::Any,
    task_id: &str,
    payload: &str,
) -> Result<String> {
    let (cas_root, supervisor_id) = Application
        .supervisor_context(core)
        .context("record_test_receipt requires a live registered supervisor")?;
    if payload.len() > 512 * 1024 {
        bail!("supervisor evidence payload exceeds 512 KiB");
    }
    let evidence: SupervisorTestEvidence = serde_json::from_str(payload)
        .context("payload must contain head, repo, cargo_args, log_path and exit_code")?;
    if !valid_git_oid(&evidence.head) {
        bail!("head must be the full tested commit SHA");
    }
    if !evidence.repo.is_absolute() || !evidence.log_path.is_absolute() {
        bail!("repo and log_path must be absolute paths");
    }
    let test = targeted_test(&evidence.cargo_args).context(
        "cargo_args must be nextest run -p <crate> [--lib|--test <harness>] -E 'test(name)'",
    )?;
    let root = cas_root.canonicalize()?;
    let tasks = crate::store::open_task_store(&root)?;
    let task = tasks.get(task_id)?;
    if task.status == cas_types::TaskStatus::Closed {
        bail!("cannot record new test evidence for a closed task");
    }
    let repo = assigned_worker_checkout(&root, &task)?;
    let tested_repo = evidence
        .repo
        .canonicalize()
        .context("tested checkout is unavailable")?;
    for checkout in [&repo, &tested_repo] {
        if PathBuf::from(git(checkout, &["rev-parse", "--show-toplevel"])?).canonicalize()?
            != *checkout
            || clean_head(checkout)? != evidence.head
        {
            bail!(
                "task worker checkout and tested checkout must both be clean at {}",
                evidence.head
            );
        }
    }
    let (_, manifest) = cargo_selection(&evidence.cargo_args).context("invalid Cargo manifest path")?;
    let workspace = cargo_workspace(&repo, &repo, manifest, Path::new("cargo"))?;
    let tested_workspace = cargo_workspace(&tested_repo, &tested_repo, manifest, Path::new("cargo"))?;
    let workspace_id = nested_workspace(&repo, &workspace);
    if workspace_id != nested_workspace(&tested_repo, &tested_workspace) {
        bail!("task checkout and tested checkout selected different Cargo workspaces");
    }
    let ran = Selection::Test {
        package: test.package.clone(),
        target: test.harness.clone().map_or(TestTarget::Lib, TestTarget::Test),
        filter: Some(test.filter.clone()),
        workspace: workspace_id.map(Path::to_path_buf),
    };
    package_manifest(&workspace, ran.package())?;
    validate_harness(&workspace, &ran)?;
    let package_dir = nested_package(&repo, &workspace, ran.package())?;
    let _lane = lock_supervisor_receipt_lane(&root, &repo)?;
    let path = selection_receipt_path(&root, &repo, &evidence.head, &ran);
    // Just like an executed retry, failed evidence invalidates only this
    // exact command's earlier receipt, never another selection's proof.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // cas-763f: as for a worker rerun, any recording of changed tests
    // withdraws overlapping stability proof until this evidence passes.
    let config = crate::config::Config::load(&root)?.factory();
    let target = task.deliverables.work_target.as_ref()
        .map(|work| work.target_branch.clone()).or(config.epic_base_branch);
    let (owned, _) = stability::rust::selected_inputs(&repo, &diff_base(&repo, target.as_deref())?, &evidence.head, &ran, package_dir.as_deref())?;
    let identities = owned.iter().map(|test| test.identity.clone()).collect::<Vec<_>>();
    let withdrawn = stability::invalidate(&root, &repo, &evidence.head, &identities)?;
    if evidence.exit_code != 0 {
        bail!(
            "supervisor test exited {}; no PASS receipt recorded",
            evidence.exit_code
        );
    }
    let (log_path, bytes, log, count) = read_selected_log(&evidence.log_path)?;
    // A log that does not show every changed test passing revives nothing.
    let proven = passing_run_proves((&repo, &evidence.head), &passing_run_lines(&log), &test.package,
        test.harness.as_deref(), &test.filter, count, Some(&changed_proof(identities, 0))).is_ok();
    let mut repeat_logs = Vec::new();
    let stability = if evidence.repeat_log_paths.is_empty() { None } else {
        if owned.is_empty() {
            bail!("this selection owns no changed tests; no stability evidence is needed");
        }
        // nextest names a test by binary id (package, or package::harness)
        // and full path; a same-named test elsewhere is not this test.
        let names_passed = |log: &str| owned.iter().all(|test| {
            let binary = test.harness.as_ref()
                .map_or_else(|| test.package.clone(), |harness| format!("{}::{harness}", test.package));
            let suffix = format!(" {binary} {}", test.identity.name);
            log.lines().any(|line| {
                let line = line.trim_end();
                is_pass_line(line) && line.ends_with(&suffix)
            })
        });
        if !names_passed(&log) {
            bail!("selected log does not show every changed test passing");
        }
        let mut seen = vec![(log_path.clone(), hex::encode(Sha256::digest(&bytes)))];
        for path in &evidence.repeat_log_paths {
            let (path, bytes, log, count) = read_selected_log(path)?;
            let hash = hex::encode(Sha256::digest(&bytes));
            if seen.iter().any(|(seen_path, seen_hash)| *seen_path == path || *seen_hash == hash) {
                bail!("each repeat must be its own run log");
            }
            if count != owned.len() as u64 || !names_passed(&log) {
                bail!("each repeat log must show exactly the changed tests passing");
            }
            seen.push((path, hash));
        }
        repeat_logs = seen.split_off(1);
        Some(stability::Proof {
            runner: "nextest".into(),
            tests: owned.into_iter().map(|test| test.identity).collect(),
            consecutive_passes: (evidence.repeat_log_paths.len() + 1) as u32,
            elapsed_ms: 0,
            inactive: Vec::new(),
        })
    };
    // A receipt is not transferable across ownership or source mutations
    // while the log was read. The worker lane lock also fences capped writers.
    if tasks.get(task_id)?.assignee != task.assignee
        || clean_head(&repo)? != evidence.head
        || clean_head(&tested_repo)? != evidence.head
    {
        bail!("task assignment or checkout changed while recording; no PASS receipt recorded");
    }
    let provenance = SupervisorRecordedProof {
        supervisor_id,
        task_id: task_id.to_string(),
        tested_repo,
        cargo_args: evidence.cargo_args,
        log_path,
        log_sha256: hex::encode(Sha256::digest(&bytes)),
        repeat_logs,
        recorded_at: chrono::Utc::now().to_rfc3339(),
    };
    let record = CheckReceipt {
        no_default_features: false, target: None,
        workspace: None,
        ran: None,
        head: evidence.head,
        repo,
        packages: vec![test.package],
        test: Some(TestReceipt {
            filter: test.filter,
            harness: test.harness,
            count,
            workspace: workspace_id.map(Path::to_path_buf),
            ran: Some(ran),
            requested: None,
            stability,
            widened: None,
            selected_log: Some(provenance.log_path.clone()),
            host_path_opt_out: None,
            supervisor_recorded: Some(provenance),
        }),
    };
    let proof = record.test.as_ref().expect("test receipt");
    let receipt = format!(
        "test: PASS {} {} {} {}{}",
        record.head,
        record.packages[0],
        proof.selection_summary(Some(&record.packages[0])),
        proof.count,
        proof.path_note()
    );
    tasks.append_note(
        task_id,
        &format!(
            "[{}] SUPERVISOR-RECORDED TEST: {}; provenance={}",
            chrono::Utc::now().to_rfc3339(),
            receipt,
            serde_json::to_string(&proof.supervisor_recorded)?
        ),
    )?;
    std::fs::create_dir_all(path.parent().context("receipt directory")?)?;
    if proven { restore(withdrawn)?; }
    std::fs::write(&path, serde_json::to_vec(&record)?)?;
    update_withdrawals(&root, &record.repo, &record.head, &[path], false)?;
    Ok(receipt)
}

/// One selected nextest run: its canonical path, bytes, ANSI-free text and
/// passing count. Exactly one summary with every executed test passed.
fn read_selected_log(path: &Path) -> Result<(PathBuf, Vec<u8>, String, u64)> {
    let log_path = path.canonicalize()?;
    if !std::fs::metadata(&log_path)?.is_file() {
        bail!("supervisor log must be a regular file");
    }
    let mut log_file = File::open(&log_path)?;
    let mut bytes = Vec::new();
    use std::io::Read;
    (&mut log_file)
        .take(25 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > 25 * 1024 * 1024 {
        bail!("supervisor log must be non-empty and at most 25 MiB");
    }
    let log = std::str::from_utf8(&bytes).context("supervisor log must be UTF-8")?;
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]")?;
    let log = ansi.replace_all(log, "").into_owned();
    let count = passing_summary_count(&log).map_err(|error| anyhow::anyhow!("supervisor {error}"))?;
    Ok((log_path, bytes, log, count))
}

pub fn lock_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A compiler-cache daemon may outlive Cargo. Keep all admission,
        // lane and slot descriptors in this runner, never in descendants.
        options.custom_flags(libc::O_CLOEXEC);
    }
    Ok(options.open(path)?)
}

pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    // cas-39f3: the runner only reads git state. `git status` otherwise
    // rewrites a stat-dirty index under the worker's `index.lock`, and a git
    // killed during that write strands a zero-byte lock that blocks commits.
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .current_dir(repo)
        .output()?;
    if !output.status.success() {
        bail!("git {} failed", args.join(" "));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

pub fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub const HOST_PATH_OPT_OUT: &str = "CAS_WORKER_TEST_ALLOW_HOST_PATH";
const HEADFUL_FILTER: &str = "test(=e2e::factory_tui_headful::factory_tui_headful_reuse_window)";

/// Compose the existing explicit opt-ins rather than weakening default test isolation.
fn live_headful_mode(test: Option<&Selection>, isolated_test_env: Option<&Path>, host_reason: Option<&str>) -> Result<bool> {
    if std::env::var_os("CAS_HEADFUL_E2E").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return Ok(false);
    }
    if !test.is_some_and(|test| test.package() == "cas"
        && test.harness() == Some("e2e_test") && test.filter() == Some(HEADFUL_FILTER))
    {
        bail!("Live headful requires the exact e2e_test selection {HEADFUL_FILTER} in package cas");
    }
    if host_reason.is_none() {
        bail!("Live headful requires CAS_WORKER_TEST_ALLOW_HOST_PATH with a single-line reason; run from the operator's own terminal");
    }
    if isolated_test_env.is_some() {
        bail!("Live headful cannot use the credential-free isolated-test-env profile; retain the selected Claude account environment");
    }
    if !cfg!(target_os = "macos") {
        bail!("Live headful requires macOS with Terminal.app; no live test was executed");
    }
    Ok(true)
}

fn host_path_opt_out() -> Result<Option<String>> {
    let Some(reason) = std::env::var_os(HOST_PATH_OPT_OUT) else {
        return Ok(None);
    };
    let reason = reason
        .to_str()
        .context("host PATH opt-out reason must be Unicode")?
        .trim();
    if reason.is_empty() || reason.chars().any(char::is_control) {
        bail!("{HOST_PATH_OPT_OUT} requires a nonempty, single-line reason");
    }
    Ok(Some(reason.to_string()))
}

#[cfg(unix)]
fn isolated_test_path(
    cargo: &Path,
    cwd: &Path,
    slots: &Path,
) -> Result<(tempfile::TempDir, std::ffi::OsString)> {
    let started = std::time::Instant::now();
    let bin = tempfile::tempdir_in(slots)?;
    let search = std::env::var_os("PATH").unwrap_or_default();
    let mut resolve_dirs = std::env::split_paths(&search).collect::<Vec<_>>();
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME") {
        resolve_dirs.push(PathBuf::from(cargo_home).join("bin"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        resolve_dirs.push(PathBuf::from(home).join(".cargo").join("bin"));
    }
    let resolve = |name: &Path| {
        let candidates = if name.is_absolute() || name.components().count() > 1 {
            vec![name.to_path_buf()]
        } else {
            resolve_dirs
                .iter()
                .map(|dir| dir.join(name))
                .collect()
        };
        candidates
            .into_iter()
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    cwd.join(path)
                }
            })
            .find(|path| executable(path))
    };
    let resolved_cargo =
        resolve(cargo).context("cannot resolve Cargo before isolating test PATH")?;
    let rustup = resolve(Path::new("rustup")).or_else(|| {
        resolved_cargo.canonicalize().ok().filter(|path| path.file_name().is_some_and(|name| name == "rustup"))
    });
    let concrete = |name: &str, tool: PathBuf| -> Result<PathBuf> {
        use std::os::unix::fs::MetadataExt;
        let tool = tool.canonicalize()?;
        let proxy = rustup.as_ref().is_some_and(|rustup| {
            tool.metadata().ok().zip(rustup.metadata().ok())
                .is_some_and(|(tool, rustup)| tool.dev() == rustup.dev() && tool.ino() == rustup.ino())
        });
        if !proxy || name == "rustup" {
            return Ok(tool);
        }
        // Rustup proxies prepend CARGO_HOME/bin when dispatching. Resolve their
        // actual toolchain binary before constructing the isolated environment.
        use crate::bounded_process::{Deadline, run_command};
        let budget = std::time::Duration::from_secs(2);
        let mut command = Command::new(rustup.as_ref().unwrap());
        strip_secret_env(&mut command, &[]);
        command.args(["which", name]).current_dir(cwd);
        let output = run_command(&mut command, Deadline::after(budget), budget)
            .map_err(|_| anyhow::anyhow!("cannot resolve concrete {name} through rustup"))?;
        if !output.status.success() {
            bail!("rustup cannot resolve concrete {name}: {}", String::from_utf8_lossy(&output.stderr));
        }
        let direct = PathBuf::from(String::from_utf8(output.stdout)?.trim());
        if !direct.is_absolute() || !executable(&direct) || direct.canonicalize()? == tool {
            bail!("rustup did not resolve a concrete executable for {name}");
        }
        Ok(direct)
    };
    let concrete_cargo = concrete("cargo", resolved_cargo)?.canonicalize()?;
    let toolchain_bin = concrete_cargo.parent();
    std::os::unix::fs::symlink(&concrete_cargo, bin.path().join("cargo"))?;
    for name in ["rustc", "rustdoc", "rustup", "cargo-nextest"] {
        let tool = toolchain_bin
            .map(|directory| directory.join(name))
            .filter(|path| executable(path))
            .or_else(|| resolve(Path::new(name)));
        if let Some(tool) = tool {
            std::os::unix::fs::symlink(concrete(name, tool)?, bin.path().join(name))?;
        }
    }
    // cas-1c4b: hide the host harness binaries, not their directories.
    // Dropping a whole directory (e.g. /opt/homebrew/bin, which holds codex
    // and claude) silently swapped in Apple's /usr/bin/git. A directory that
    // holds a harness binary is replaced in place by a private mirror of its
    // other entries, minus rustup proxies: dispatching one would prepend
    // $CARGO_HOME/bin and restore the hidden binaries.
    const HARNESS: [&str; 3] = ["cas", "codex", "claude"];
    let rustup_proxy = |path: &Path| {
        use std::os::unix::fs::MetadataExt;
        rustup.as_ref().is_some_and(|rustup| {
            path.metadata().ok().zip(rustup.metadata().ok())
                .is_some_and(|(tool, rustup)| tool.dev() == rustup.dev() && tool.ino() == rustup.ino())
        })
    };
    let mirrors = bin.path().join("harness-free");
    let mut retained = Vec::new();
    for (index, dir) in std::env::split_paths(&search)
        .map(|dir| if dir.is_absolute() { dir } else { cwd.join(dir) })
        .enumerate()
    {
        if !HARNESS.iter().any(|name| dir.join(name).is_file()) {
            retained.push(dir);
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mirror = mirrors.join(index.to_string());
        std::fs::create_dir_all(&mirror)?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let source = entry.path();
            if HARNESS.iter().any(|harness| name == *harness) || rustup_proxy(&source) {
                continue;
            }
            std::os::unix::fs::symlink(&source, mirror.join(&name))?;
        }
        retained.push(mirror);
    }
    let path = std::env::join_paths(std::iter::once(bin.path()).chain(retained.iter().map(PathBuf::as_path)))?;
    println!(
        "Worker test PATH: concrete Rust tools + PATH with host harness binaries hidden; setup={:.3}ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
    Ok((bin, path))
}

pub fn clean_head(repo: &Path) -> Result<String> {
    if !git(repo, &["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        bail!("Commit the worker change before checking; worker PASS must name a clean commit");
    }
    git(repo, &["rev-parse", "HEAD"])
}

fn require_unchanged_head(repo: &Path, head: &str) -> Result<()> {
    let current = clean_head(repo)?;
    if current != head {
        bail!("Worker checkout moved from {head} to {current}; rerun from the intended commit");
    }
    Ok(())
}

#[cfg(unix)]
fn worker_sccache() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var("CAS_FACTORY_DISABLE_SCCACHE").as_deref() == Ok("1") {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|dir| dir.is_absolute()).map(|dir| dir.join("sccache"))
        .find(|path| std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0))
}

#[cfg(unix)]
fn discard_shared_fingerprints(target: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    if !target.exists() {
        return Ok(());
    }
    // Old seeders shared mutable freshness records. Their contents may already
    // describe another lane's rebuild, so copying them now would preserve a
    // poisoned cache. Drop only affected fingerprint directories; Cargo will
    // rebuild those units and keep unrelated private metadata/artifacts.
    // Profiles live under target/<profile> or target/<triple>/<profile>.
    let mut roots = Vec::new();
    for entry in walkdir::WalkDir::new(target)
        .max_depth(3)
        .follow_links(false)
    {
        let entry = entry?;
        if entry.file_type().is_dir() && entry.file_name() == ".fingerprint" {
            roots.push(entry.into_path());
        }
    }
    for root in roots {
        for unit in std::fs::read_dir(root)? {
            let unit = unit?;
            if !unit.file_type()?.is_dir() {
                continue;
            }
            let mut shared = false;
            for record in std::fs::read_dir(unit.path())? {
                let record = record?;
                if record.file_type()?.is_file() && record.metadata()?.nlink() > 1 {
                    shared = true;
                    break;
                }
            }
            if shared {
                std::fs::remove_dir_all(unit.path())?;
            }
        }
    }
    Ok(())
}

/// The fixed provider credential-free test profile; never an arbitrary env override.
pub const ISOLATED_TEST_CREDENTIALS: [&str; 4] = [
    "NEON_API_KEY",
    "NEON_TOKEN",
    "VERCEL_TOKEN",
    "VERCEL_API_TOKEN",
];

/// Names of variables that hold secrets. The log redactor in
/// `scripts/run-verified-tests.sh` receives this same pattern.
const SECRET_ENV_NAMES: &str = concat!(
    "(?:^|_)(?:TOKEN|SECRET|PASSWORD|PASSWD|PASSPHRASE|APIKEY|CREDENTIALS?|BYPASS|HEADERS",
    "|(?:API|ACCESS|PRIVATE|SIGNING|ENCRYPTION|AUTH|SERVICE_ROLE)_KEY)(?:_|$)",
    "|^OP_SESSION_|^PGPASSWORD$",
);

/// Values that are credentials whatever the variable is called: a URL with
/// `user:password@`, or a token prefix the log redactor also knows.
const SECRET_ENV_VALUES: &str = concat!(
    r"://[^\s/:@]*:[^\s/@]+@",
    r"|^(?:sk-|gh[opsur]_|github_pat_|xox[a-z]-|napi_|ops_eyJ)[A-Za-z0-9_-]{16,}",
);

/// The Claude login the operator-only live headful run needs in its children.
const HEADFUL_CREDENTIALS: [&str; 3] =
    ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// Cargo, rustc, sccache and the server sccache starts never need the
/// caller's secrets, and a failing sccache prints its whole environment.
fn strip_secret_env(command: &mut Command, keep: &[&str]) {
    static NAMES: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(SECRET_ENV_NAMES).expect("valid secret name pattern"));
    static VALUES: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(SECRET_ENV_VALUES).expect("valid secret value pattern"));
    for (key, value) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        // A *_FILE variable names a path, not the secret itself.
        let secret = NAMES.is_match(&name) && !name.ends_with("_FILE")
            || VALUES.is_match(&value.to_string_lossy());
        if secret && !keep.contains(&name.as_str()) {
            command.env_remove(key);
        }
    }
}

/// Literal child-only test inputs; admission identity, tool selection and build
/// limits cannot be changed through this metadata. A leading '-' unsets a key.
pub fn test_environment_spec(spec: &str) -> Option<(&str, Option<&str>)> {
    let (key, value) = match spec.strip_prefix('-') {
        Some(key) => (key, None),
        None => {
            let (key, value) = spec.split_once('=')?;
            (key, Some(value))
        }
    };
    matches!(key, "HOME" | "CARGO_HOME" | "RUSTUP_HOME" | "CI"
        | "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM" | "GIT_CONFIG_NOSYSTEM"
        | "GIT_AUTHOR_NAME" | "GIT_AUTHOR_EMAIL" | "GIT_COMMITTER_NAME" | "GIT_COMMITTER_EMAIL"
        // cas-3751a: the sandbox-runtime binary the worker sandbox corpus test runs through.
        | "CAS_SRT_BIN")
        .then_some((key, value))
}

pub fn validate_test_environment(args: &[String], test_env: &[String]) -> Result<()> {
    if javascript::allowed_args(args) {
        if test_env.iter().any(|spec| javascript_test_environment_spec(spec).is_none()) {
            bail!("JavaScript test inputs require TEST_DATABASE_URL or *_TEST_DATABASE_URL with a password-free loopback PostgreSQL URL and no query or fragment");
        }
        return Ok(());
    }
    if !test_env.is_empty()
        && (!matches!(Selection::parse_invocation(args), Some((ParsedInvocation::Tests(_), _)))
            || test_env.iter().any(|spec| test_environment_spec(spec).is_none()))
    {
        bail!("Test environment overrides require named targeted tests and allowlisted HOME, Rust home, Git identity/config or CI inputs");
    }
    Ok(())
}

/// Explicit local fixture inputs for JavaScript children, never runner identity
/// or provider credentials. Preserve the caller's exact bytes after validation.
pub fn javascript_test_environment_spec(spec: &str) -> Option<(&str, &str)> {
    let (key, value) = spec.split_once('=')?;
    if !(key == "TEST_DATABASE_URL" || key.ends_with("_TEST_DATABASE_URL"))
        || !key.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = url::Url::parse(value).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    (matches!(url.scheme(), "postgres" | "postgresql") && loopback
        && url.password().is_none() && url.query().is_none() && url.fragment().is_none())
        .then_some((key, value))
}

pub fn execute(cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
    execute_at_with_scope_and_environment(
        cas_root,
        args,
        &std::env::current_dir()?,
        Path::new("cargo"),
        cfg!(target_os = "linux").then_some(Path::new("systemd-run")),
        isolated_test_env,
        test_env,
    )
}

/// Run the capped runner in its own session and return once it has started
/// (cas-3d04). The worker guard routes a backgrounded `... > log 2>&1 &` here
/// instead of keeping the shell's `&`: Codex `exec_command` SIGKILLs the
/// shell's whole process group as soon as the shell exits
/// (codex-rs/utils/pty `kill_process_group` via `UnifiedExecProcess::drop`),
/// so a `&` job died before writing a byte and the call still exited 0. A new
/// session is outside that group. Its stdout and stderr both go to this
/// process's stdout (the shell's log redirect), never the harness pipe.
#[cfg(unix)]
pub fn execute_detached(cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
    execute_detached_with(&std::env::current_exe()?, cas_root, args, isolated_test_env, test_env)
}

/// [`execute_detached`] with the runner's executable named, so a test can
/// stand in for the `cas` binary (cas-c152).
#[cfg(unix)]
pub fn execute_detached_with(executable: &Path, cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
    if !allowed_args(args) {
        bail!(admission_refusal(args));
    }
    validate_test_environment(args, test_env)?;
    let repo = std::env::current_dir()?;
    let log = detached_log_path().context("detached worker-check requires a regular output log")?;
    let run = crate::factory_worker_runs::register(cas_root, &repo, &log, chrono::Utc::now())?;
    let command = detached_runner_command_with_run(
        executable, cas_root, args, isolated_test_env, run.as_deref(), test_env,
    );
    let mut child = match spawn_detached(command).context("starting the detached worker-check runner") {
        Ok(child) => child,
        Err(error) => {
            if let Some(id) = &run { let _ = crate::factory_worker_runs::finish(cas_root, id, 1, chrono::Utc::now()); }
            return Err(error);
        }
    };
    if let Some(id) = &run
        && let Err(error) = crate::factory_worker_runs::bind(cas_root, id, child.id())
    {
        // The unreaped session leader is ours, so its PID/PGID cannot be reused.
        unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL); }
        let _ = child.wait();
        return Err(error.context("registering the detached runner PID"));
    }
    if let Some(id) = &run
        && let Err(error) = crate::factory_worker_runs::load(cas_root, id).and_then(|run| {
            crate::factory_worker_runs::record_launch(cas_root, &run.worker_id, run.started_at)
        })
    {
        eprintln!("worker-check: the turn ledger will miss this launch: {error}");
    }
    println!(
        "worker-check: detached pid {} in its own session; this log receives its output and receipt",
        child.id()
    );
    Ok(())
}

/// The detached runner, ending its log with `worker-check: EXIT <code>` so a
/// refused or failed run is distinguishable from one still running (cas-6591).
#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn detached_runner_command(executable: &Path, cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>) -> Command {
    detached_runner_command_with_run(executable, cas_root, args, isolated_test_env, None, &[])
}

#[cfg(unix)]
pub fn detached_runner_command_with_run(executable: &Path, cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, run: Option<&str>, test_env: &[String]) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", r#"
runner=
interrupted=
forward_signal() {
    interrupted=$1
    if [ -n "$runner" ]; then kill -"$1" "$runner" 2>/dev/null || :; fi
}
trap 'forward_signal TERM' TERM
trap 'forward_signal INT' INT
trap 'forward_signal HUP' HUP
"$0" "$@" &
runner=$!
if [ -n "$interrupted" ]; then forward_signal "$interrupted"; fi
while :; do
    interrupted=
    wait "$runner"
    code=$?
    # A trapped signal interrupts wait before the producer drains its groups.
    [ -n "$interrupted" ] || break
done
echo "worker-check: EXIT $code"
exit "$code"
"#])
        .arg(executable)
        .args(["factory", "worker-check", "--cas-root"])
        .arg(cas_root);
    if let Some(directory) = isolated_test_env {
        command.arg("--isolated-test-env").arg(directory);
    }
    for spec in test_env { command.arg("--test-env").arg(spec); }
    if let Some(id) = run { command.arg("--completion-id").arg(id); }
    command.arg("--").args(args);
    command
}

/// This process's stdout when it is a regular file (a foreground check's log).
pub fn stdout_log_path() -> Option<PathBuf> {
    detached_log_path().filter(|path| path.is_file())
}

/// Resolve the actual redirected file, rather than interpreting shell text.
#[cfg(target_os = "linux")]
fn detached_log_path() -> Option<PathBuf> {
    std::fs::read_link("/proc/self/fd/1").ok().filter(|path| path.is_absolute() && path.is_file())
}

#[cfg(target_os = "macos")]
fn detached_log_path() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes to this buffer.
    if unsafe { libc::fcntl(libc::STDOUT_FILENO, libc::F_GETPATH, buffer.as_mut_ptr()) } < 0 { return None; }
    let length = buffer.iter().position(|byte| *byte == 0)?;
    Some(PathBuf::from(std::ffi::OsString::from_vec(buffer[..length].to_vec())))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn detached_log_path() -> Option<PathBuf> { None }

/// Spawn `command` as a new session leader with stdin closed and both output
/// streams on this process's stdout.
#[cfg(unix)]
pub fn spawn_detached(mut command: Command) -> std::io::Result<std::process::Child> {
    use std::os::fd::AsFd;
    let log = std::io::stdout().as_fd().try_clone_to_owned()?;
    command
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // SAFETY: setsid is async-signal-safe and touches no parent state.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

#[cfg(not(unix))]
pub fn execute_detached(_cas_root: &Path, _args: &[String], _isolated_test_env: Option<&Path>, _test_env: &[String]) -> Result<()> {
    bail!("worker-check --detach needs a Unix session; run the check in the foreground")
}

#[cfg(any(test, feature = "test-support"))]
pub fn execute_at(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path) -> Result<()> {
    execute_at_with_scope(cas_root, args, cwd, cargo, None, None)
}

/// cas-d95c: run a task's named tests at a verification's bound head under the
/// same admission as a worker check (PSI and builder cap, a counted builder
/// slot, a private target, the zero-test guard). A verifier otherwise has no
/// clean checkout of that head under the worktrees root, and fell back to
/// plain Cargo that no admission saw.
pub fn execute_verifier(
    cas_root: &Path,
    task_id: &str,
    dispatch_id: Option<&str>,
    head: &str,
    args: &[String],
) -> Result<()> {
    execute_verifier_at(
        cas_root,
        task_id,
        dispatch_id,
        head,
        args,
        &std::env::current_dir()?,
        Path::new("cargo"),
        cfg!(target_os = "linux").then_some(Path::new("systemd-run")),
    )
}

pub fn execute_verifier_at(
    cas_root: &Path,
    task_id: &str,
    dispatch_id: Option<&str>,
    head: &str,
    args: &[String],
    cwd: &Path,
    cargo: &Path,
    scope_runner: Option<&Path>,
) -> Result<()> {
    if targeted_test(args).is_none() {
        bail!(
            "Verifier tests run named tests only: `nextest run -p <crate> [--lib|--test <harness>] -E 'test(module::name)'`"
        );
    }
    let checkout =
        crate::factory_review_scratch::create(cas_root, cwd, task_id, dispatch_id, head)?;
    execute_at_with_scope(cas_root, args, &checkout.path, cargo, scope_runner, None)
}

/// Prefer the active task's declared integration target, never the pushed
/// worker branch's upstream (which would erase the task diff after a push).
fn proof_diff_base(cas_root: &Path, repo: &Path, configured: Option<&str>) -> Result<String> {
    let mut target = configured.map(str::to_string);
    if let Ok(session) = std::env::var("CAS_SESSION_ID") {
        let agents = crate::store::open_agent_store(cas_root)?;
        if let Ok(agent) = agents.get(&session) {
            let tasks = crate::store::open_task_store(cas_root)?;
            for lease in agents.list_agent_leases(&agent.id)? {
                let task = tasks.get(&lease.task_id)?;
                if task.status == crate::types::TaskStatus::InProgress {
                    target = task.deliverables.work_target.map(|work| work.target_branch).or(target);
                    break;
                }
            }
        }
    }
    diff_base(repo, target.as_deref())
}

pub fn diff_base(repo: &Path, target: Option<&str>) -> Result<String> {
    if let Some(target) = target {
        return stability::proof_base(repo, target, "HEAD");
    }
    // Standalone checkouts and hermetic fixtures have no factory assignment.
    git(repo, &["merge-base", "refs/remotes/origin/HEAD", "HEAD"])
        .or_else(|_| git(repo, &["rev-parse", "HEAD^"]))
        .or_else(|_| git(repo, &["rev-parse", "HEAD"]))
}

pub fn execute_at_with_scope(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path, scope_runner: Option<&Path>, isolated_test_env: Option<&Path>) -> Result<()> {
    execute_at_with_scope_and_environment(cas_root, args, cwd, cargo, scope_runner, isolated_test_env, &[])
}

/// Runs changed-test classification, which happens before build admission, while
/// writing a progress line to `emit` every `interval` so the wait is never silent
/// (GH #2121, #2082).
fn with_classification_progress<T>(interval: std::time::Duration, package: &str, emit: impl Fn(&str) + Send, classify: impl FnOnce() -> T) -> T {
    std::thread::scope(|scope| {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let heartbeat = scope.spawn(move || {
            let started = std::time::Instant::now();
            while stopped.recv_timeout(interval) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                emit(&format!(
                    "worker-check: still classifying changed tests for {package} before build admission ({}s elapsed)",
                    started.elapsed().as_secs()));
            }
        });
        let result = classify();
        drop(stop);
        let _ = heartbeat.join();
        result
    })
}

/// A named Rust selection that ran zero tests (verified-test guard status 4).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct ZeroSelection(String);

/// The verified-test guard's exit status for a selection that ran no test.
const ZERO_SELECTION_STATUS: i32 = 4;

/// cas-fcb1: a named selection that runs zero tests is no failure; the capped
/// runner runs the owning crate once instead, and park accepts that crate
/// receipt for the selection's changed tests. A failing run still fails.
pub fn execute_at_with_scope_and_environment(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path, scope_runner: Option<&Path>, isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
    let mut check = LogicalCheck::default();
    match execute_selection_at(cas_root, args, cwd, cargo, scope_runner, isolated_test_env, test_env, false, &mut check) {
        Err(error) if error.downcast_ref::<ZeroSelection>().is_some() => {
            eprintln!("{error:#}; running the owning crate once instead");
            execute_selection_at(cas_root, args, cwd, cargo, scope_runner, isolated_test_env, test_env, true, &mut check)
        }
        result => result,
    }
}

/// What a zero-test selection hands to its owning-crate retry: one checkout
/// lane, one head, and the receipts and changed tests the pair must prove.
#[derive(Default)]
struct LogicalCheck {
    lane: Option<LaneLock>,
    head: Option<String>,
    cross_repo: Option<CrossRepoBinding>,
    target_dir: Option<PathBuf>,
    withdrawn: Withdrawn,
    owned: Vec<stability::Identity>,
}

struct TestRun {
    ran: Selection,
    requested: Option<Selection>,
    owned: Vec<stability::rust::Test>,
    prior: Vec<stability::Proof>,
    widened: Option<widened::Proof>,
    withdraw_crate_scope: bool,
    ran_receipt: PathBuf,
    log: tempfile::NamedTempFile,
    count: tempfile::TempPath,
}

// gate-audit[crate_run]: selector Runs the owning crate once after a named selection ran zero tests; admission, the zero-test guard and every refusal still apply, and a failing crate run still fails.
#[allow(clippy::too_many_arguments)]
fn execute_selection_at(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path, scope_runner: Option<&Path>, isolated_test_env: Option<&Path>, test_env: &[String], crate_run: bool, logical: &mut LogicalCheck) -> Result<()> {
    if javascript::allowed_args(args) {
        validate_test_environment(args, test_env)?;
        if isolated_test_env.is_some() {
            bail!("JavaScript stability commands do not accept Rust child environment profiles");
        }
        return javascript::execute(cas_root, args, cwd, test_env);
    }
    validate_test_environment(args, test_env)?;
    let original_args = args;
    let (invocation, manifest) = Selection::parse_invocation(original_args)
        .with_context(|| admission_refusal(original_args))?;
    let testing = matches!(&invocation, ParsedInvocation::Tests(_));
    let grouped = matches!(&invocation, ParsedInvocation::Tests(tests) if tests.len() > 1);
    if let Some(directory) = isolated_test_env {
        if !testing || !directory.is_absolute() || !directory.is_dir() {
            bail!("Isolated worker test environment needs a named targeted test and an existing absolute private XDG_CONFIG_HOME directory");
        }
    }
    let repo = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let cas_root = cas_root.canonicalize()?;
    // Check only isolated, seeded worker caches; never use a shared target.
    let worktree_root = crate::config::worktree_root_for_cas_root(&cas_root);
    let canonical_worktree_root = worktree_root
        .canonicalize()
        .unwrap_or_else(|_| worktree_root.clone());
    let local_checkout = repo.starts_with(&canonical_worktree_root)
        || crate::factory_review_scratch::is_managed_checkout(&cas_root, &repo);
    if !local_checkout && logical.head.is_none() {
        logical.cross_repo = cross_repo_binding(&cas_root, &repo);
    }
    let cross_repo = logical.cross_repo.as_ref();
    if !local_checkout && cross_repo.is_none() {
        bail!("Worker check requires an isolated worktree under {}", worktree_root.display());
    }
    let cache_store = cross_repo.map_or(cas_root.as_path(), |binding| binding.target_store.as_path());
    let target_dir = logical.target_dir.get_or_insert_with(|| crate::factory_scratch::worker_target_dir(&repo));
    let target_dir = target_dir.as_path();
    let require_current_binding = || -> Result<()> {
        if cross_repo.is_some() && cross_repo_binding(&cas_root, &repo).as_ref() != cross_repo {
            bail!("Worker check refused: the cross-repository worker binding changed; submit a new check");
        }
        if crate::factory_scratch::worker_target_dir(&repo) != target_dir {
            bail!("Worker check refused: the private Cargo target changed; submit a new check");
        }
        Ok(())
    };
    require_current_binding()?;
    let head = clean_head(&repo)?;
    if logical.head.get_or_insert_with(|| head.clone()) != &head {
        bail!("Worker checkout moved before the owning crate could run; run the check again");
    }
    let workspace = cargo_workspace(&repo, cwd, manifest, cargo)?;
    let workspace_id = nested_workspace(&repo, &workspace);
    let guarded = workspace == repo && repo.join("cas-cli/Cargo.toml").is_file()
        && repo.join("scripts/check-test-shape.py").is_file();
    if grouped && !guarded {
        bail!("Grouped tests require the Cassy workspace guards");
    }
    let config = crate::config::Config::load(&cas_root)?.factory();
    let slots = cas_root.join(cas_types::factory_scratch::WORKER_CHECK_SLOTS_DIR);
    let proof_base = |configured: Option<&str>| match cross_repo {
        Some(binding) => diff_base(&repo, Some(&binding.branch_start.work_target.target_branch)),
        None => proof_diff_base(&cas_root, &repo, configured),
    };
    let base = if testing {
        admit(&queue_command(&cas_root, original_args, isolated_test_env, test_env), || {
            require_current_binding()?;
            capacity_preflight(&cas_root, &repo, &config, &slots, target_dir)
        })?;
        Some(proof_base(config.epic_base_branch.as_deref())?)
    } else { None };
    // One lane covers invalidation, the shared guard and every selected run.
    // An owning-crate retry keeps the lane its zero-test selection took.
    if logical.lane.is_none() {
        let lane_path = lane_lock_path(&cas_root, &repo)?;
        let lane = try_lock_lane_with_command(&cas_root, &repo, &worker_check_command(original_args))?
            .ok_or_else(|| lane_lock_refusal(&lane_path))?;
        if let Some(stale) = &lane.stale_holder {
            eprintln!("{}", stale_lane_holder_notice(stale, chrono::Utc::now()));
        }
        logical.lane = Some(lane);
    }
    let (check, tests) = match invocation {
        ParsedInvocation::Check(sel) => (Some(sel.with_workspace(workspace_id.map(Path::to_path_buf))), Vec::new()),
        ParsedInvocation::Tests(tests) => (
            None,
            tests.into_iter().map(|sel| sel.with_workspace(workspace_id.map(Path::to_path_buf))).collect(),
        ),
    };
    let check_path = check.as_ref().map(|sel| selection_receipt_path(&cas_root, &repo, &head, sel));
    let initial_receipts = tests
        .iter()
        .map(|sel| selection_receipt_path(&cas_root, &repo, &head, sel))
        .collect::<Vec<_>>();
    if grouped {
        update_withdrawals(&cas_root, &repo, &head, &initial_receipts, true)?;
    }
    let mut runs = Vec::new();
    for requested in tests {
        validate_harness(&workspace, &requested)?;
        let package_dir = nested_package(&repo, &workspace, requested.package())?;
        let classified = with_classification_progress(
            std::time::Duration::from_secs(30),
            requested.package(),
            |line| eprintln!("{line}"),
            || stability::rust::selected_inputs(&repo, base.as_deref().expect("test base"), &head, &requested, package_dir.as_deref()));
        let (mut owned, uncertain_reason) = match classified {
            Ok((tests, uncertain)) => (tests, uncertain.then(|| "widened:unclassified-rust-input".to_owned())),
            Err(error) if error.downcast_ref::<stability::rust::MissingTest>().is_some() => {
                bail!(crate::gates::tag("G-61", format!("CHANGED_TEST_DISCOVERY_FAILED: {error:#}")));
            }
            Err(error) => {
                eprintln!("Changed-test classification uncertain ({error:#}); widening to crate {} for one capped pass", requested.package());
                (Vec::new(), Some(format!("widened:{error:#}")))
            }
        };
        let scope = widened::Scope::Crate(
            package_selector(requested.package()).expect("validated package selector").0.into(),
        );
        let explicit_all_targets = matches!(requested.test_target(), Some(TestTarget::AllTargets));
        let (ran, requested_for_receipt, widened, withdraw_crate_scope) = if explicit_all_targets {
            let Some(reason) = uncertain_reason else {
                bail!(crate::gates::tag("G-61", format!(
                    "Whole-crate --all-targets runs require uncertain changed-test classification for {}; run a named test with --lib or --test <harness> and -E 'test(...)' instead",
                    requested.package(),
                )));
            };
            (
                requested.clone(),
                None,
                Some(widened::Proof { runner: "nextest".into(), scope: scope.clone(), reason, configs: Default::default() }),
                true,
            )
        } else if crate_run {
            owned.clear();
            (
                requested.widen(),
                Some(requested.clone()),
                Some(widened::Proof {
                    runner: "nextest".into(),
                    scope: scope.clone(),
                    reason: widened::ZERO_SELECTION_REASON.to_owned(),
                    configs: Default::default(),
                }),
                true,
            )
        } else if let Some(reason) = uncertain_reason {
            let already_widened = !grouped
                && widened::missing(
                    &PassingTests::new(&cas_root, &repo, &head),
                    std::slice::from_ref(&scope),
                    &Default::default(),
                )
                .is_empty();
            if already_widened {
                (requested.clone(), None, None, true)
            } else {
                (
                    requested.widen(),
                    Some(requested.clone()),
                    Some(widened::Proof { runner: "nextest".into(), scope: scope.clone(), reason, configs: Default::default() }),
                    true,
                )
            }
        } else {
            (requested.clone(), None, None, false)
        };
        let ran_receipt = selection_receipt_path(&cas_root, &repo, &head, &ran);
        let requested_receipt = selection_receipt_path(&cas_root, &repo, &head, &requested);
        let identities = owned.iter().map(|test| test.identity.clone()).collect::<Vec<_>>();
        let prior = if grouped { Vec::new() } else {
            stability::prior(&PassingTests::new(&cas_root, &repo, &head), &identities)
        };
        for stale in [&ran_receipt, &requested_receipt] {
            match std::fs::remove_file(stale) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if withdraw_crate_scope {
            logical.withdrawn.extend(widened::invalidate(&cas_root, &repo, &head, &scope)?);
        }
        logical.withdrawn.extend(stability::invalidate(&cas_root, &repo, &head, &identities)?);
        logical.owned.extend(identities);
        let directory = ran_receipt.parent().context("receipt directory")?.join("logs");
        #[cfg(unix)]
        let directory = stdout_log_path()
            .and_then(|log| log.canonicalize().ok())
            .filter(|log| !log.starts_with(&repo))
            .and_then(|log| log.parent().map(Path::to_path_buf))
            .unwrap_or(directory);
        std::fs::create_dir_all(&directory)?;
        let log = tempfile::Builder::new().prefix("selected-tests-").suffix(".log").tempfile_in(directory)?;
        println!("Selected test log: {}", log.path().display());
        let count = tempfile::NamedTempFile::new_in(&slots)?.into_temp_path();
        runs.push(TestRun {
            ran,
            requested: requested_for_receipt,
            owned,
            prior,
            widened,
            withdraw_crate_scope,
            ran_receipt,
            log,
            count,
        });
    }
    // Close carries ancestor receipts across docs-only commits, even for
    // selections with no changed tests for stability::invalidate to withdraw.
    if grouped {
        for (path, record) in stability::records(&cas_root, &repo, &head)? {
            if record.head != head && runs.iter().any(|run|
                path == selection_receipt_path(&cas_root, &repo, &record.head, &run.ran))
            {
                std::fs::remove_file(path)?;
            }
        }
    }
    if let Some(receipt) = &check_path {
        match std::fs::remove_file(receipt) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    if grouped && runs.iter().any(|run| run.widened.is_some()) {
        bail!("Cannot group an uncertain selection. Run its owning crate separately");
    }
    let host_path_opt_out = if testing { host_path_opt_out()? } else { None };
    let single = runs.first().filter(|_| !grouped).map(|run| &run.ran);
    let live_headful = live_headful_mode(single, isolated_test_env, host_path_opt_out.as_deref())?;
    if live_headful {
        println!("Live headful: enabled; host PATH and Claude credentials inherited");
        println!("Factory launch remains operator-only; normal build caps apply");
    } else if runs.iter().any(|run| run.ran.harness() == Some("e2e_test")
        && run.ran.filter().is_some_and(|filter| filter.contains("factory_tui_headful"))) {
        println!("Live headful: NOT EXERCISED (CAS_HEADFUL_E2E=1 not set)");
    }
    let (admission, slot, snapshot) = admit(&queue_command(&cas_root, original_args, isolated_test_env, test_env), || {
        let admission = lock_file(&slots.join(cas_types::factory_scratch::ADMISSION_LOCK_FILE))?;
        admission.lock_exclusive()?;
        require_current_binding()?;
        let snapshot = inspect_build(&cas_root, &config, &repo, Some(target_dir));
        let violations = snapshot.violations();
        if !violations.is_empty() {
            return Err(violation_refusal(&cas_root, &repo, &snapshot, &violations));
        }
        // OS locks close the snapshot-to-spawn race, even when the soft guard's
        // environment override is set. No force/disable option bypasses the cap.
        let available_slots = available_slot_count(&slots, config.max_concurrent_builders)?;
        match crate::factory_capacity_wait::priority_refusal(
            &cas_root,
            &repo,
            chrono::Utc::now(),
            available_slots,
        ) {
            Ok(Some(cause)) => {
                return Err(recorded_refusal(&cas_root, &repo, &cause, crate::factory_capacity_wait::CapacityKind::PriorityQueue));
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    %error,
                    checkout = %repo.display(),
                    "capacity priority lookup failed; continuing build admission"
                );
            }
        }
        match acquire_slot(&slots, config.max_concurrent_builders) {
            Ok(slot) => Ok((admission, slot, snapshot)),
            Err(error) => match error.downcast_ref::<CapacityRefusal>() {
                Some(refusal) => Err(recorded_refusal(&cas_root, &repo, &refusal.0, crate::factory_capacity_wait::CapacityKind::Other)),
                None => Err(error),
            },
        }
    })?;
    require_current_binding()?;
    crate::factory_target_cache::parked::resume(&cas_root, &repo)?;
    report_disabled_admission(&cas_root, &snapshot);
    if let Err(error) = crate::factory_capacity_wait::admitted(&cas_root, &repo) {
        tracing::warn!(%error, "capacity wait clear failed; continuing admitted build");
    }
    // A parked target may contain proof logs but no debug artifacts. Seed only
    // missing children from the published immutable baseline under the lane lock.
    if let Err(error) = Application.seed_worker_target_from_baseline(cache_store, &repo) {
        tracing::warn!(%error, "worker target re-seed skipped; Cargo will rebuild privately");
    }
    if let Err(error) = crate::factory_review_scratch::seed_target_from_worker(&cas_root, &repo) {
        tracing::warn!(%error, "review worker seed skipped; Cargo will rebuild privately");
    }
    #[cfg(unix)]
    let target_lease = crate::factory_target_cache::owner::acquire(cache_store, &repo)?;
    #[cfg(unix)]
    discard_shared_fingerprints(target_dir)?;
    if let Some(reason) = &host_path_opt_out {
        println!("Worker test PATH: host opt-out: {reason}");
    }
    #[cfg(unix)]
    let test_path = if testing && host_path_opt_out.is_none() {
        Some(isolated_test_path(cargo, cwd, &slots)?)
    } else { None };
    #[cfg(unix)]
    let private_cargo = test_path.as_ref().map(|(bin, _)| bin.path().join("cargo"));
    #[cfg(unix)]
    let cargo = private_cargo.as_deref().unwrap_or(cargo);
    let mut command = if let Some(first) = runs.first() {
        // Embed the shared zero-test guard so projects need no cas-src scripts.
        let verified = include_str!("../../../scripts/run-verified-tests.sh");
        let mut command = if guarded {
            let mut guarded = Command::new("python3");
            guarded.env("PYTHONDONTWRITEBYTECODE", "1");
            guarded.arg("-c").arg(include_str!("../../../scripts/worker-proof-guards.py"))
                .arg("--base").arg(base.as_ref().expect("test base"))
                .arg("--verified-script").arg(verified)
                .arg("--cargo").arg(cargo)
                .arg("--count-file").arg(&first.count)
                .arg("--");
            guarded
        } else {
            let mut plain = Command::new("bash");
            plain.arg("-c").arg(verified).arg("worker-verified-tests");
            plain
        };
        // Match CI's caller environment at the test boundary. Admission and
        // lease handling still use the worker's own environment.
        for (key, _) in std::env::vars_os() {
            let name = key.as_encoded_bytes();
            if name.starts_with(b"CAS_FACTORY_")
                || matches!(
                    name,
                    b"CAS_SESSION_ID"
                        | b"CAS_AGENT_ID"
                        | b"CAS_AGENT_NAME"
                        | b"CAS_AGENT_ROLE"
                        | b"CAS_SUPERVISOR_NAME"
                        | b"CAS_ROOT"
                        | b"CAS_CLONE_PATH"
                )
            {
                command.env_remove(key);
            }
        }
        command
            .env("VERIFIED_TEST_REPO_ROOT", &workspace)
            .env("VERIFIED_TEST_COUNT_FILE", &first.count)
            .env("VERIFIED_TEST_LOG", first.log.path())
            .env("CARGO", cargo);
        command.env("CAS_WORKER_NEXTEST_DISCOVERY_TIMEOUT_SECS", "120");
        command.env("CAS_WORKER_REDACT_NAMES", SECRET_ENV_NAMES);
        command
    } else {
        let mut command = Command::new(cargo);
        command.args(check.as_ref().expect("compile selection").cargo_args());
        // cas-edeb: a nested check must not reuse an outer test's lease runner.
        if let Some(variable) = crate::factory_target_cache::owner::host_runner_env() {
            command.env_remove(variable);
        }
        command
    };
    strip_secret_env(&mut command, if live_headful { &HEADFUL_CREDENTIALS } else { &[] });
    #[cfg(unix)]
    if testing
        && target_lease.is_none()
        && let Some(variable) = crate::factory_target_cache::owner::host_runner_env()
    {
        // Managed review checkouts have no lease-aware runner to replace this value.
        command.env_remove(variable);
    }
    #[cfg(unix)]
    if let Some((_, path)) = &test_path {
        command.env("PATH", path);
    }
    for (index, run) in runs.iter().enumerate() {
        if index > 0 {
            command.arg("--and").arg(&run.count).arg(run.log.path());
        }
        command.args(run.ran.cargo_args());
        if grouped || !logical.owned.is_empty() {
            command.args(["--status-level", "pass"]);
        }
        if live_headful {
            command.args(["--success-output", "immediate"]);
        }
        if !run.owned.is_empty() || run.widened.is_some() || run.withdraw_crate_scope {
            command.args(["--retries", "0"]);
        }
    }
    command
        .current_dir(&workspace)
        .env("CARGO_TARGET_DIR", target_dir)
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "");
    // A separate short namespace leaves room for Unix socket fixture names.
    let temporary = crate::factory_scratch::prepare_test_tmp(&cas_root, &repo)?;
    for key in ["TMPDIR", "TMP", "TEMP"] {
        command.env(key, &temporary);
    }
    #[cfg(unix)]
    {
        use cas_mux::worker_sandbox::{SANDBOX_ENV, SCCACHE_DIR_ENV, SHADOW, sccache_dir};
        let sandboxed = cfg!(target_os = "macos") && std::env::var(SANDBOX_ENV).as_deref() == Ok(SHADOW);
        let private_cache = sandboxed.then(|| sccache_dir(&temporary)).flatten().filter(|dir| {
            std::env::var_os(SCCACHE_DIR_ENV).as_deref() == Some(dir.as_os_str())
        });
        command.env_remove(SCCACHE_DIR_ENV);
        if (!sandboxed || private_cache.is_some())
            && crate::factory_target_cache::owner::slot_key(target_dir).is_some()
            && let Some(cache) = worker_sccache()
        {
            let wrapper_dir = if let Some(dir) = private_cache.as_deref() {
                std::fs::create_dir_all(dir)?;
                command.env(SCCACHE_DIR_ENV, dir);
                dir
            } else {
                &slots
            };
            command.env("RUSTC_WRAPPER", crate::factory_target_cache::owner::write_sccache_wrapper(wrapper_dir)?)
                .env("CAS_WORKER_SCCACHE", cache)
                .env("SCCACHE_IGNORE_SERVER_IO_ERROR", "1");
        }
    }
    for spec in test_env {
        let (key, value) = test_environment_spec(spec).expect("validated test environment");
        match value {
            Some(value) => { command.env(key, value); }
            None => { command.env_remove(key); }
        }
    }
    // Bootstrap/admission keep their inherited identity. Only the final
    // Cargo/test child receives this private configuration directory.
    if let Some(directory) = isolated_test_env {
        command.env("XDG_CONFIG_HOME", directory);
        println!("Worker test environment: provider credentials removed; private XDG_CONFIG_HOME");
    }
    let scope_directory = tempfile::tempdir_in(&slots)?;
    let high = crate::factory_build_memory::memory_high(
        config.worker_memory_high_gib,
        config.max_concurrent_builders,
        &std::fs::read_to_string("/proc/meminfo").unwrap_or_default(),
    );
    let mut command = crate::factory_build_memory::scope_command(
        command, scope_runner, high, &scope_directory.path().join("started"),
    );
    #[cfg(unix)]
    if let Some(lease) = &target_lease {
        lease.inherit(&mut command);
        // cas-4ad0: test binaries start through a runner that closes the
        // inherited lease, so a test's leaked child cannot hold the worktree.
        if testing
            && let Some(variable) = crate::factory_target_cache::owner::host_runner_env()
        {
            let runner = crate::factory_target_cache::owner::write_release_runner(&slots)?;
            command.env(variable, runner);
        }
    }
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    #[cfg(unix)]
    let worker_signals = WorkerWaitSignals::install()?;
    require_unchanged_head(&repo, &head)?;
    require_current_binding()?;
    let started = std::time::Instant::now();
    let mut child = command
        .spawn()
        .context("start capped worker Cargo command")?;
    FileExt::unlock(&admission)?;
    drop(admission);
    #[cfg(unix)]
    let status = wait_for_worker_command(&mut child)?;
    #[cfg(not(unix))]
    let status = child.wait()?;
    #[cfg(unix)]
    drop(worker_signals);
    drop(slot);
    crate::factory_target_cache::parked::hold_live_size(&repo);
    let inputs = require_unchanged_head(&repo, &head).and_then(|()| {
        require_current_binding()?;
        if grouped {
            let current = crate::config::Config::load(&cas_root)?.factory();
            if Some(proof_base(current.epic_base_branch.as_deref())?) != base {
                bail!("Worker proof base changed during grouped tests");
            }
        }
        Ok(())
    });
    if inputs.is_err() || !status.success() {
        for run in runs {
            if inputs.is_ok() && !grouped {
                stability::rust::restore_passing(&cas_root, &repo, &head, &run.owned, run.prior, run.log.path())?;
            }
            run.log.keep()?;
        }
        inputs?;
        if testing && !grouped && !crate_run && status.code() == Some(ZERO_SELECTION_STATUS) {
            bail!(ZeroSelection(crate::gates::tag("G-61", format!("test: ZERO {head}: the selection ran no test"))));
        }
        bail!(crate::gates::tag("G-61", format!(
            "{}: FAIL {head} ({status})",
            if testing { "test" } else { "check" }
        )));
    }
    // Validate all counts and captures before publishing any grouped result.
    let mut records = Vec::new();
    let mut published_receipts = Vec::new();
    let mut proven = true;
    if let Some(ran) = check {
        let Selection::Check { package, target, no_default_features, workspace } = &ran else {
            unreachable!("compile selection");
        };
        records.push((check_path.expect("compile receipt"), CheckReceipt {
            no_default_features: *no_default_features,
            target: Some(target.as_arg().to_owned()),
            head: head.clone(),
            repo: repo.clone(),
            packages: vec![package.clone()],
            workspace: workspace.clone(),
            ran: Some(ran),
            test: None,
        }));
    }
    for run in runs {
        let count: u64 = std::fs::read_to_string(&run.count)
            .context("missing verified-test count")?.trim().parse()?;
        if count == 0 && !grouped && !crate_run {
            bail!(ZeroSelection("Worker test executed zero tests; no PASS receipt recorded".into()));
        }
        if count == 0 {
            bail!("Worker test executed zero tests; no PASS receipt recorded");
        }
        let selected_log = run.log.keep()?.1;
        let log = std::fs::read_to_string(&selected_log)?;
        // A focused run proves its changed tests below or fails the check.
        if run.widened.is_some() {
            let fallback_harness = run.requested.as_ref().and_then(Selection::harness);
            proven &= crate_run_proves((&repo, &head), &log, run.ran.package(), fallback_harness, &logical.owned);
        }
        let proof = (!run.owned.is_empty()).then(|| changed_proof(
            run.owned.into_iter().map(|test| test.identity).collect(), started.elapsed().as_millis()));
        if let Some(filter) = run.ran.filter() {
            if (grouped || proof.is_some())
                && let Err(cause) = passing_run_proves(
                    (&repo, &head),
                    &passing_run_lines(&log),
                    run.ran.package(),
                    run.ran.harness(),
                    filter,
                    count,
                    proof.as_ref(),
                )
            {
                bail!("Selected test evidence does not match {}: {cause:#} ({})", run.ran.package(), selected_log.display());
            }
            let empty = unmatched_filter_terms(filter, &log);
            if !empty.is_empty() {
                bail!(crate::gates::tag("G-61", format!(
                    "EMPTY_FILTER_TERM: test: FAIL {head}: {} matched no executed test; no PASS receipt recorded ({})",
                    empty.join(", "), selected_log.display())));
            }
        }
        let package = run.ran.package().to_owned();
        let filter = run.ran.filter().unwrap_or_default().to_owned();
        let harness = run.ran.harness().map(str::to_owned);
        published_receipts.push(run.ran_receipt.clone());
        records.push((run.ran_receipt, CheckReceipt {
            no_default_features: false,
            target: None,
            head: head.clone(),
            repo: repo.clone(),
            packages: vec![package],
            workspace: None,
            ran: None,
            test: Some(TestReceipt {
                filter,
                harness,
                count,
                workspace: workspace_id.map(Path::to_path_buf),
                ran: Some(run.ran),
                requested: run.requested,
                stability: proof.filter(|_| proven),
                widened: run.widened,
                selected_log: Some(selected_log),
                host_path_opt_out: host_path_opt_out.clone(),
                supervisor_recorded: None,
            }),
        }));
    }
    // This pass proved every test it withdrew, so other selections that share
    // them keep their receipts. Its own receipt below replaces any earlier one.
    if proven { restore(std::mem::take(&mut logical.withdrawn))?; }
    for (receipt, record) in &records {
        std::fs::create_dir_all(receipt.parent().context("receipt directory")?)?;
        std::fs::write(receipt, serde_json::to_vec(record)?)?;
    }
    if testing {
        update_withdrawals(&cas_root, &repo, &head, &published_receipts, false)?;
    }
    for (_, record) in records {
        if let Some(test) = record.test.as_ref() {
            println!(
                "test: PASS {head} {} {} {}{}",
                record.packages[0],
                test.selection_summary(Some(&record.packages[0])),
                test.count,
                test.path_note()
            );
        } else {
            println!("{}", record.check_note());
        }
    }
    Ok(())
}


#[cfg(test)]
mod tests;
