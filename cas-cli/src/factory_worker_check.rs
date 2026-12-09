//! Capped compile and targeted-test evidence. The runner serializes admission
//! and holds OS slot/lane locks until Cargo exits; descendants never inherit them.
//! A separate target lifetime lease is inherited to protect surviving children.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};

use anyhow::{Context, Result, bail};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) mod stability;
pub(crate) mod widened;
pub(crate) mod javascript;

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
fn worker_group_has_live_members(group: libc::pid_t) -> bool {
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
struct CheckReceipt {
    head: String,
    repo: PathBuf,
    packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<PathBuf>,
    #[serde(default)]
    no_default_features: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    test: Option<TestReceipt>,
}

impl CheckReceipt {
    fn check_note(&self) -> String {
        format!("check: PASS {} packages={} no_default_features={}{}",
            self.head, self.packages.join(","), self.no_default_features, workspace_note(self.workspace.as_deref()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct TestReceipt {
    filter: String,
    harness: Option<String>,
    count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stability: Option<stability::Proof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    widened: Option<widened::Proof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected_log: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_path_opt_out: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supervisor_recorded: Option<SupervisorRecordedProof>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SupervisorRecordedProof {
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
            note.push_str(&format!(" [widened: {:?}; runner={}; passes=1]", proof.scope, proof.runner));
        }
        note
    }
}

#[derive(Debug)]
struct TargetedTest {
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

pub(crate) fn valid_package(package: &str) -> bool {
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

/// Deliberately excludes glob/package-ID expressions, aliases, flags that
/// broaden the scope, and arbitrary Cargo configuration or toolchains.
pub(crate) fn check_packages(args: &[String]) -> Option<Vec<String>> {
    let (args, _) = cargo_selection(args)?;
    let mut packages = Vec::new();
    let mut target_selected = None;
    let mut no_default_features = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-p" if args.get(index + 1).is_some_and(|arg| valid_package(arg)) => {
                packages.push(args[index + 1].clone());
                index += 2;
            }
            "--lib" | "--tests" if target_selected.is_none() => {
                target_selected = Some(args[index].as_str());
                index += 1;
            }
            "--no-default-features" if !no_default_features => {
                no_default_features = true;
                index += 1;
            }
            _ => return None,
        }
    }
    (target_selected.is_some() && !packages.is_empty()
        && (!no_default_features || target_selected == Some("--lib"))).then_some(packages)
}

/// Only positive named-test selectors may be joined by union/intersection.
/// Exclude all(), negation, regex/globs and predicates that select a whole binary.
/// The single nextest summary of a selected-test log, when every executed
/// test passed. Shared by supervisor-recorded and carried receipts.
fn passing_summary_count(log: &str) -> Result<u64> {
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]")?;
    let log = ansi.replace_all(log, "");
    let summary = regex::Regex::new(
        r"(?m)^ *Summary +\[[^\r\n]*\] +([0-9]+) tests? run: ([0-9]+) passed(?:, [^\r\n]*)?$",
    )?;
    let summaries = summary.captures_iter(&log).collect::<Vec<_>>();
    if summaries.len() != 1 {
        // cas-e751: worker-check's producer log also holds the guard phase's
        // summary; only its "Selected test log" isolates the requested run.
        bail!("log must contain exactly one selected nextest summary; pass the \"Selected test log\" path worker-check prints, not its full output");
    }
    let run: u64 = summaries[0][1].parse()?;
    let count: u64 = summaries[0][2].parse()?;
    if count == 0 || count != run {
        bail!("log must show a nonzero selection with every executed test passed");
    }
    Ok(count)
}


/// cas-289b: a selected-test log's nextest PASS and Summary lines.
fn passing_run_lines(log: &str) -> String {
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("ANSI pattern");
    let log = ansi.replace_all(log, "");
    log.lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("PASS [") || line.starts_with("Summary [")
        })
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

fn passing_run_proves(run: &str, package: &str, harness: Option<&str>, filter: &str, count: u64) -> bool {
    let Some((name, _)) = package_selector(package) else { return false };
    let binary = match harness {
        Some(harness) => format!("{name}::{harness}"),
        None => name.to_string(),
    };
    let line = regex::Regex::new(r"^ *PASS +\[[^\]]*\] +\( *[0-9]+/ *[0-9]+\) +(\S+) +(\S+)$").expect("PASS line");
    let passes = run.lines().filter_map(|text| line.captures(text)).collect::<Vec<_>>();
    passing_summary_count(run).ok() == Some(count)
        && passes.len() as u64 == count
        && passes.iter().all(|pass| pass[1] == binary && stability::rust::filter_matches(filter, &pass[2]))
}

/// cas-2517: the union terms of a selected filter that no PASS line matched.
fn unmatched_filter_terms<'a>(filter: &'a str, log: &str) -> Vec<&'a str> {
    let terms = filter.split('|').map(str::trim).collect::<Vec<_>>();
    if terms.len() < 2 {
        return Vec::new();
    }
    let line = regex::Regex::new(r"^ *PASS +\[[^\]]*\] +(?:\( *[0-9]+/ *[0-9]+\) +)?\S+ +(\S+)$").expect("PASS line");
    let run = passing_run_lines(log);
    let names = run.lines().filter_map(|text| line.captures(text)).map(|pass| pass[1].to_string()).collect::<Vec<_>>();
    terms.into_iter().filter(|term| !names.iter().any(|name| stability::rust::filter_matches(term, name))).collect()
}

pub(crate) fn named_filter(filter: &str) -> bool {
    regex::Regex::new(r"^[ \t]*test\(=?[A-Za-z0-9_][A-Za-z0-9_:.-]*\)(?:[ \t]*[|&][ \t]*test\(=?[A-Za-z0-9_][A-Za-z0-9_:.-]*\))*[ \t]*$")
        .is_ok_and(|pattern| pattern.is_match(filter))
}

fn targeted_test(args: &[String]) -> Option<TargetedTest> {
    let (args, _) = cargo_selection(args)?;
    if args.get(..3)? != ["nextest", "run", "-p"] {
        return None;
    }
    let package = args.get(3)?.clone();
    if package_selector(&package).is_none() {
        return None;
    }
    let mut index = 4;
    let harness = match args.get(index)?.as_str() {
        "--lib" => {
            index += 1;
            None
        }
        "--test" => {
            let name = args.get(index + 1)?;
            if !valid_package(name) {
                return None;
            }
            index += 2;
            Some(name.clone())
        }
        _ => None,
    };
    if args.get(index)? != "-E" || args.len() != index + 2 {
        return None;
    }
    let filter = args[index + 1].clone();
    named_filter(&filter).then_some(TargetedTest {
        package,
        harness,
        filter,
    })
}

/// The refusal names the shape the caller was attempting: a JavaScript
/// runner command is never answered with the Cargo-only grammar.
fn admission_refusal(args: &[String]) -> &'static str {
    if javascript::names_runner(args) {
        javascript::SHAPE
    } else {
        "Only package-scoped cargo check or nextest run -p <crate> [--lib|--test <harness>] -E 'test(name)' is allowed"
    }
}

pub(crate) fn allowed_args(args: &[String]) -> bool {
    check_packages(args).is_some() || targeted_test(args).is_some() || javascript::allowed_args(args)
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
    let output = Command::new(cargo).current_dir(manifest.parent().context("Cargo manifest directory")?)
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
fn validate_harness(repo: &Path, test: &TargetedTest) -> Result<()> {
    let Some(harness) = &test.harness else {
        return Ok(());
    };
    let (path, value) = package_manifest(repo, &test.package)?;
    let found = value
        .get("test")
        .and_then(toml::Value::as_array)
        .is_some_and(|targets| {
            targets.iter().any(|target| {
                target.get("name").and_then(toml::Value::as_str) == Some(harness.as_str())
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
            test.package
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

fn same_workspace_package(repo: &Path, left: &str, right: &str) -> bool {
    left == right || (package_selector(left).map(|(name, _)| name) == package_selector(right).map(|(name, _)| name)
        && package_manifest(repo, left).ok().zip(package_manifest(repo, right).ok())
            .is_some_and(|((left, _), (right, _))| left == right))
}

/// Receipt keys follow the registered worker's actual checkout, including
/// recovered clones. Reading proof does not require its current branch to
/// remain the delivered branch; callers validate the task's repository.
pub(crate) fn assigned_worker_checkout(cas_root: &Path, task: &cas_types::Task) -> Result<PathBuf> {
    let agents = crate::store::open_agent_store(cas_root)?;
    let worker = task
        .assignee
        .as_deref()
        .and_then(|assignee| {
            crate::mcp::tools::core::task::resolve_agent_identity(agents.as_ref(), assignee)
        })
        .filter(|agent| agent.role == cas_types::AgentRole::Worker)
        .context("task must be assigned to a registered worker")?;
    // Same metadata/convention precedence as the factory worker roster.
    worker
        .metadata
        .get("clone_path")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .unwrap_or_else(|| cas_root.join("worktrees").join(&worker.name))
        .canonicalize()
        .context("assigned worker checkout is unavailable")
}

pub(crate) fn read_supervisor_test_request(path: &Path) -> Result<String> {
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

pub(crate) fn record_supervisor_test_from_cli(
    cas_root: &Path,
    task_id: &str,
    request: &Path,
) -> Result<String> {
    let payload = read_supervisor_test_request(request)?;
    let core = crate::mcp::CasCore::for_cli(cas_root.to_path_buf());
    record_supervisor_test(&core, task_id, &payload)
}

/// Record an existing supervisor-run selection under the assigned worker's
/// normal receipt key. The authority, task binding and provenance are checked
/// here so MCP and CLI use exactly the same path.
pub(crate) fn record_supervisor_test(
    core: &crate::mcp::CasCore,
    task_id: &str,
    payload: &str,
) -> Result<String> {
    let supervisor = core.resolve_live_supervisor_authority().map_err(|_| {
        anyhow::anyhow!("record_test_receipt requires a live registered supervisor")
    })?;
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
    let root = core.cas_root.canonicalize()?;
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
    package_manifest(&workspace, &test.package)?;
    validate_harness(&workspace, &test)?;
    let package_dir = nested_package(&repo, &workspace, &test.package)?;
    let _lane = lock_supervisor_receipt_lane(&root, &repo)?;
    let path = scoped_test_receipt_path(&root, &repo, &evidence.head, &test, workspace_id);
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
    let (owned, _) = stability::rust::selected_inputs(&repo, &diff_base(&repo, target.as_deref())?, &evidence.head, &test, package_dir.as_deref())?;
    stability::invalidate(&root, &repo, &evidence.head,
        &owned.iter().map(|test| test.identity.clone()).collect::<Vec<_>>())?;
    if evidence.exit_code != 0 {
        bail!(
            "supervisor test exited {}; no PASS receipt recorded",
            evidence.exit_code
        );
    }
    let (log_path, bytes, log, count) = read_selected_log(&evidence.log_path)?;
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
                line.trim_start().starts_with("PASS [") && line.ends_with(&suffix)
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
        supervisor_id: supervisor.id,
        task_id: task_id.to_string(),
        tested_repo,
        cargo_args: evidence.cargo_args,
        log_path,
        log_sha256: hex::encode(Sha256::digest(&bytes)),
        repeat_logs,
        recorded_at: chrono::Utc::now().to_rfc3339(),
    };
    let record = CheckReceipt {
        no_default_features: false,
        workspace: None,
        head: evidence.head,
        repo,
        packages: vec![test.package],
        test: Some(TestReceipt {
            filter: test.filter,
            harness: test.harness,
            count,
            workspace: workspace_id.map(Path::to_path_buf),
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
        proof.filter,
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
    std::fs::write(path, serde_json::to_vec(&record)?)?;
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

fn lock_file(path: &Path) -> Result<File> {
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

fn waiting_for_admission(reason: &str) -> String {
    format!("Waiting for build admission: {reason}.\nCapacity wait: keep the task in_progress and retain its lease. Do not set blocked, page the supervisor or arm retry reminders for capacity: a backgrounded run queues for a builder slot, starts when one frees and wakes you once with its result. Priority queues stay quiet, while disk waits share a supervisor notice after 20 minutes that updates only when waiting workers or reclaimable bytes change. Report an actual need for assistance immediately.")
}

/// A typed capacity refusal: retryable without rerunning anything before it.
#[derive(Debug)]
struct AdmissionWait(String);
impl std::fmt::Display for AdmissionWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for AdmissionWait {}

#[cfg(not(test))]
const ADMISSION_POLL: std::time::Duration = std::time::Duration::from_secs(10);
#[cfg(test)]
const ADMISSION_POLL: std::time::Duration = std::time::Duration::from_millis(50);

thread_local! {
    /// cas-fa0f: the detached run this thread produces; it owes its worker one
    /// completion wake, so it queues for admission instead of exiting.
    static QUEUED_RUN: std::cell::RefCell<Option<(PathBuf, String)>> = const { std::cell::RefCell::new(None) };
}

/// Queue this thread's admissions for `run` while the guard lives.
pub(crate) struct QueuedRun(());
impl QueuedRun {
    pub(crate) fn enter(root: &Path, run: &str) -> Self {
        QUEUED_RUN.with(|queued| *queued.borrow_mut() = Some((root.to_path_buf(), run.to_string())));
        Self(())
    }
}
impl Drop for QueuedRun {
    fn drop(&mut self) {
        QUEUED_RUN.with(|queued| *queued.borrow_mut() = None);
    }
}

/// Retry `attempt` while it refuses for capacity and a queued run's worker is
/// still there to receive its completion. Each refusal refreshes the durable
/// capacity wait, which keeps the run's priority position and escalation.
/// A foreground refusal names `command`, the backgrounded form that queues.
fn admit<T>(command: &str, mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    let mut queued_since = None;
    loop {
        match attempt() {
            Err(error) if error.downcast_ref::<AdmissionWait>().is_some()
                && QUEUED_RUN.with(|queued| queued.borrow().as_ref()
                    .is_some_and(|(root, run)| crate::factory_worker_runs::owner_current(root, run))) =>
            {
                if queued_since.is_none() {
                    queued_since = Some(std::time::Instant::now());
                    println!("worker-check: queued for build admission; this run starts when capacity frees and wakes its worker once.\n{error}");
                }
                std::thread::sleep(ADMISSION_POLL);
            }
            Err(error) if queued_since.is_none() && error.downcast_ref::<AdmissionWait>().is_some() => {
                return Err(AdmissionWait(format!("{error}\nQueue it instead: {command}")).into());
            }
            result => {
                if let Some(since) = queued_since && result.is_ok() {
                    println!("worker-check: admitted after {}s in the build queue", since.elapsed().as_secs());
                }
                return result;
            }
        }
    }
}

#[derive(Debug)]
struct CapacityRefusal(String);
impl std::fmt::Display for CapacityRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&waiting_for_admission(&self.0))
    }
}
impl std::error::Error for CapacityRefusal {}

/// The exact backgrounded form of this capped command, which the worker
/// guard routes to a detached, queued run.
fn queue_command(cas_root: &Path, args: &[String]) -> String {
    let quote = |arg: &String| if !arg.is_empty() && arg.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_@.+/=:,-".contains(&byte)) {
        arg.clone()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    };
    let words = args.iter().map(quote).collect::<Vec<_>>().join(" ");
    if javascript::allowed_args(args) {
        // Only Cargo shapes are rewritten by the guard; name the detached runner.
        format!("cas factory worker-check --cas-root {} --detach -- {words} > target/worker-tests.log 2>&1",
            quote(&cas_root.display().to_string()))
    } else if args.first().is_some_and(|arg| arg == "nextest") {
        format!("cargo {words} > target/worker-tests.log 2>&1 &")
    } else {
        format!("cargo check {words} > target/worker-check.log 2>&1 &")
    }
}

fn recorded_refusal(root: &Path, repo: &Path, cause: &str, kind: crate::factory_capacity_wait::CapacityKind) -> anyhow::Error {
    let message = match crate::factory_capacity_wait::record_refusal_with_kind(root, repo, cause, kind, chrono::Utc::now()) {
        Ok(Some(wait)) => format!("{}\nCapacity wait recorded for {}.", waiting_for_admission(&wait.cause), wait.task_id),
        Ok(None) => waiting_for_admission(cause),
        Err(error) => format!("{}\nCapacity wait could not be recorded: {error}. Report storage/ownership assistance if needed.", waiting_for_admission(cause)),
    };
    AdmissionWait(message).into()
}

#[derive(Debug)]
struct BuilderSlot {
    file: Option<File>,
    index: usize,
    root: PathBuf,
}

impl BuilderSlot {
    fn audit(&self, event: &str) {
        use std::io::Write;
        // Never panic in Drop if a caller closes its log stream.
        let _ = writeln!(std::io::stdout().lock(), "worker-check slot: {}", serde_json::json!({
            "event": event,
            "utc": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "slot": self.index,
            "pid": std::process::id(),
            "root": self.root,
        }));
    }
}

impl Drop for BuilderSlot {
    fn drop(&mut self) {
        // Record while still locked: another holder's admission must follow
        // this release record, including on early error returns.
        self.audit("released");
        drop(self.file.take());
    }
}

fn acquire_slot(root: &Path, cap: usize) -> Result<BuilderSlot> {
    std::fs::create_dir_all(root)?;
    for index in 0..cap {
        let slot = lock_file(&root.join(format!("slot-{index}.lock")))?;
        match slot.try_lock_exclusive() {
            Ok(()) => {
                let slot = BuilderSlot { file: Some(slot), index, root: root.to_path_buf() };
                slot.audit("admitted");
                return Ok(slot);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(CapacityRefusal(format!("max_concurrent_builders={cap} slots are occupied")).into())
}

/// A factory daemon's candidate build takes the same admission and builder slot
/// as a capped check. Holding the returned file holds the slot.
pub(crate) fn admit_daemon_build(cas_root: &Path) -> std::result::Result<File, String> {
    let admit = || -> Result<std::result::Result<File, String>> {
        let config = crate::config::Config::load(cas_root)?.factory();
        let slots = cas_root.join("worker-check-slots");
        std::fs::create_dir_all(&slots)?;
        let admission = lock_file(&slots.join("admission.lock"))?;
        admission.lock_exclusive()?;
        let snapshot = crate::factory_build_guard::inspect(cas_root, &config, 1);
        let violations = snapshot.violations();
        if !violations.is_empty() {
            return Ok(Err(violations.join("; ")));
        }
        for index in 0..config.max_concurrent_builders {
            let slot = lock_file(&slots.join(format!("slot-{index}.lock")))?;
            if slot.try_lock_exclusive().is_ok() {
                report_disabled_admission(cas_root, &snapshot);
                return Ok(Ok(slot));
            }
        }
        Ok(Err(format!(
            "max_concurrent_builders={} slots are occupied",
            config.max_concurrent_builders
        )))
    };
    admit().unwrap_or_else(|error| Err(format!("{error:#}")))
}

// gate-audit[forward]: A completed admission can suppress the soft capacity policy through the operator env setting; hard slots have already been acquired.
fn report_disabled_admission(root: &Path, snapshot: &crate::factory_build_guard::BuildGuardSnapshot) {
    if snapshot.disabled {
        let tag = crate::gates::override_tag("G-135", "Build admission accepted with CAS_FACTORY_BUILD_GUARD=off");
        crate::gates::facts::observe_cli_output(root, &tag);
        eprintln!("{tag}");
    }
}

fn violation_refusal(root: &Path, repo: &Path, snapshot: &crate::factory_build_guard::BuildGuardSnapshot, violations: &[String]) -> anyhow::Error {
    let disk_wait = snapshot.disk.as_ref().and_then(|disk| disk.as_ref().ok()).is_some_and(|disk|
        crate::factory_build_guard::disk_pressure(disk, snapshot.live_cargo_workers.saturating_add(snapshot.requested_builders)));
    let kind = if disk_wait { crate::factory_capacity_wait::CapacityKind::Disk }
        else { crate::factory_capacity_wait::CapacityKind::Other };
    recorded_refusal(root, repo, &violations.join("; "), kind)
}

/// cas-45cd (GH #2165): changed-test classification costs minutes and its result
/// is thrown away when admission refuses. Refuse an obviously saturated host
/// (soft guard such as memory PSI, or every builder slot held) before
/// classifying, without taking any lock or slot. The authoritative check still
/// runs under the admission lock after classification.
fn capacity_preflight(root: &Path, repo: &Path, config: &crate::config::FactoryConfig, slots: &Path) -> Result<()> {
    let snapshot = crate::factory_build_guard::inspect(root, config, 1);
    let violations = snapshot.violations();
    if !violations.is_empty() {
        return Err(violation_refusal(root, repo, &snapshot, &violations));
    }
    if available_slot_count(slots, config.max_concurrent_builders)? == 0 {
        return Err(recorded_refusal(root, repo,
            &format!("max_concurrent_builders={} slots are occupied", config.max_concurrent_builders),
            crate::factory_capacity_wait::CapacityKind::Other));
    }
    Ok(())
}

fn available_slot_count(root: &Path, cap: usize) -> Result<usize> {
    std::fs::create_dir_all(root)?;
    let mut available = 0;
    for index in 0..cap {
        let slot = lock_file(&root.join(format!("slot-{index}.lock")))?;
        match slot.try_lock_exclusive() {
            Ok(()) => available += 1,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(available)
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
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

fn executable(path: &Path) -> bool {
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

const HOST_PATH_OPT_OUT: &str = "CAS_WORKER_TEST_ALLOW_HOST_PATH";
const HEADFUL_FILTER: &str = "test(=e2e::factory_tui_headful::factory_tui_headful_reuse_window)";

/// Compose the existing explicit opt-ins rather than weakening default test isolation.
fn live_headful_mode(test: Option<&TargetedTest>, isolated_test_env: Option<&Path>, host_reason: Option<&str>) -> Result<bool> {
    if std::env::var_os("CAS_HEADFUL_E2E").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return Ok(false);
    }
    if !test.is_some_and(|test| test.package == "cas"
        && test.harness.as_deref() == Some("e2e_test") && test.filter == HEADFUL_FILTER)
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

fn clean_head(repo: &Path) -> Result<String> {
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

fn receipt_path(cas_root: &Path, repo: &Path, head: &str) -> PathBuf {
    let key = hex::encode(Sha256::digest(repo.as_os_str().as_encoded_bytes()));
    cas_root
        .join("worker-checks")
        .join(key)
        .join(format!("{head}.json"))
}

fn check_receipt_path(cas_root: &Path, repo: &Path, head: &str, no_default_features: bool, workspace: Option<&Path>) -> PathBuf {
    let path = receipt_path(cas_root, repo, head);
    let features = if no_default_features { "-no-default-features" } else { "" };
    let target = workspace.map(|path| format!("-workspace-{}", hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()))))
        .unwrap_or_default();
    path.with_file_name(format!("{head}{features}{target}.json"))
}

/// Close imports every valid compile configuration, without substituting it
/// for test proof. Missing legacy configuration means Cargo's default features.
pub(crate) fn passing_receipt(cas_root: &Path, repo: &Path, head: &str) -> Option<String> {
    let repo = repo.canonicalize().ok()?;
    let base = receipt_path(cas_root, &repo, head);
    let mut receipts: Vec<_> = std::fs::read_dir(base.parent()?).ok()?.flatten().filter_map(|entry| {
        let name = entry.file_name();
        let suffix = name.to_str()?.strip_prefix(head)?;
        if !suffix.ends_with(".json") || suffix.starts_with("-test-") || !entry.file_type().ok()?.is_file() {
            return None;
        }
        let receipt: CheckReceipt = serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok()?;
        (receipt.test.is_none() && receipt.repo == repo && receipt.head == head
            && receipt.workspace.as_deref().is_none_or(relative_cargo_path)
            && entry.path() == check_receipt_path(cas_root, &repo, head, receipt.no_default_features, receipt.workspace.as_deref())
            && !receipt.packages.is_empty() && receipt.packages.iter().all(|package| valid_package(package)))
            .then(|| receipt.check_note())
    }).collect();
    receipts.sort();
    (!receipts.is_empty()).then(|| receipts.join("\n"))
}

fn test_receipt_path(cas_root: &Path, repo: &Path, head: &str, test: &TargetedTest) -> PathBuf {
    let key = hex::encode(Sha256::digest(
        serde_json::to_vec(&(&test.package, &test.harness, &test.filter))
            .expect("serialize test identity"),
    ));
    receipt_path(cas_root, repo, head).with_file_name(format!("{head}-test-{key}.json"))
}

fn scoped_test_receipt_path(cas_root: &Path, repo: &Path, head: &str, test: &TargetedTest, workspace: Option<&Path>) -> PathBuf {
    let Some(workspace) = workspace else { return test_receipt_path(cas_root, repo, head, test) };
    let key = hex::encode(Sha256::digest(
        serde_json::to_vec(&(&test.package, &test.harness, &test.filter, workspace))
            .expect("serialize workspace test identity"),
    ));
    receipt_path(cas_root, repo, head).with_file_name(format!("{head}-test-{key}.json"))
}

/// One close's evidence at an immutable delivery. Construction does no I/O;
/// package coverage and audit lines share the first read, including its Git
/// classification work. A new close gets a fresh view of receipt files.
pub(crate) struct PassingTests<'a> {
    cas_root: &'a Path,
    repo: &'a Path,
    head: &'a str,
    target: Option<&'a str>,
    synced: &'a [cas_types::PortableTestReceipt],
    records: std::sync::OnceLock<(Vec<(String, Option<String>, TestReceipt)>, Vec<Voided>)>,
}

/// An earlier receipt the carry refused at this head: its tested head, the
/// receipt, and the changed proof inputs that voided it (`None` when the
/// range to the head is unreadable, e.g. not an ancestor).
type Voided = (String, TestReceipt, Option<Vec<String>>);

impl<'a> PassingTests<'a> {
    pub(crate) fn new(cas_root: &'a Path, repo: &'a Path, head: &'a str) -> Self {
        Self {
            cas_root,
            repo,
            head,
            target: None,
            synced: &[],
            records: std::sync::OnceLock::new(),
        }
    }

    /// cas-289b: also count the receipts carried on the task row from the
    /// machine that ran them. Only a receipt for this exact head, with a
    /// named filter, a non-zero count and a recorded log hash is admitted;
    /// a local receipt for the same test wins.
    pub(crate) fn with_synced(mut self, synced: &'a [cas_types::PortableTestReceipt]) -> Self {
        self.synced = synced;
        self
    }

    /// This machine's passing receipts at the head, for the task row.
    pub(crate) fn portable(&self) -> Vec<cas_types::PortableTestReceipt> {
        self.records().iter().filter_map(|(tested_head, package, test)| {
            let passing_run = test.selected_log.as_ref().and_then(|path| std::fs::read_to_string(path).ok())
                .map(|log| passing_run_lines(&log)).unwrap_or_default();
            let valid = match package {
                Some(package) => passing_run_proves(&passing_run, package, test.harness.as_deref(), &test.filter, test.count),
                None => test.stability.as_ref().is_some_and(stability::valid) || test.widened.as_ref().is_some_and(widened::valid),
            };
            valid.then(|| cas_types::PortableTestReceipt {
                head: self.head.to_string(), tested_head: tested_head.clone(),
                package: package.clone().unwrap_or_default(), harness: test.harness.clone(),
                workspace: test.workspace.clone(),
                filter: test.filter.clone(), count: test.count,
                log_sha256: passing_run_digest(&test.filter, &passing_run, test.workspace.as_deref()), passing_run,
                stability: test.stability.as_ref().and_then(|proof| serde_json::to_value(proof).ok()),
                widened: test.widened.as_ref().and_then(|proof| serde_json::to_value(proof).ok()),
            })
        }).collect()
    }

    /// cas-2bdf: judge ancestor receipts against the integration target, so a
    /// merge of that target into the delivery counts only its resolution.
    pub(crate) fn with_target(mut self, target: &'a str) -> Self {
        self.target = Some(target);
        self
    }

    fn records(&self) -> &[(String, Option<String>, TestReceipt)] {
        &self.classified().0
    }

    /// Earlier receipts this head could not carry, with the reason (GH #2288).
    fn voided(&self) -> &[Voided] {
        &self.classified().1
    }

    fn classified(&self) -> &(Vec<(String, Option<String>, TestReceipt)>, Vec<Voided>) {
        self.records.get_or_init(|| {
            let (mut records, voided) = passing_test_records(self.cas_root, self.repo, self.head, self.target);
            for synced in self.synced {
                let Ok(stability) = synced.stability.clone().map(serde_json::from_value::<stability::Proof>).transpose() else { continue };
                let Ok(widened) = synced.widened.clone().map(serde_json::from_value::<widened::Proof>).transpose() else { continue };
                let adapter = synced.package.is_empty();
                let admissible = synced.head == self.head
                    && valid_git_oid(&synced.head)
                    && valid_git_oid(&synced.tested_head)
                    && portable_inputs_unchanged(self.repo, &synced.tested_head, &synced.head, self.target,
                        stability.as_ref(), widened.as_ref())
                    && named_filter(&synced.filter)
                    && synced.count > 0
                    && (adapter || package_selector(&synced.package).is_some())
                    && synced.workspace.as_deref().is_none_or(|path| !adapter && relative_cargo_path(path))
                    && stability.as_ref().is_none_or(stability::valid)
                    && widened.as_ref().is_none_or(widened::valid)
                    && synced.harness.as_deref().is_none_or(valid_package)
                    && passing_run_digest(&synced.filter, &synced.passing_run, synced.workspace.as_deref()) == synced.log_sha256
                    && if adapter { stability.is_some() || widened.is_some() } else {
                        passing_run_proves(&synced.passing_run, &synced.package,
                            synced.harness.as_deref(), &synced.filter, synced.count)
                    };
                let local = records.iter().any(|(_, package, test)| {
                    package.as_deref() == (!adapter).then_some(synced.package.as_str())
                        && test.workspace == synced.workspace
                        && test.harness == synced.harness
                        && test.filter == synced.filter
                });
                if admissible && !local {
                    records.push((synced.tested_head.clone(), (!adapter).then(|| synced.package.clone()), TestReceipt {
                        filter: synced.filter.clone(),
                        harness: synced.harness.clone(),
                        count: synced.count,
                        workspace: synced.workspace.clone(),
                        stability,
                        widened,
                        selected_log: None,
                        host_path_opt_out: None,
                        supervisor_recorded: None,
                    }));
                }
            }
            (records, voided)
        })
    }

    /// cas-bc25: the filters of this tip's passing receipts.
    pub(crate) fn filters(&self) -> Vec<String> {
        self.records().iter().map(|(_, _, test)| test.filter.clone()).collect()
    }

    pub(crate) fn receipts(&self) -> Vec<String> {
        let mut receipts = self.records().iter()
            .map(|(receipt_head, package, test)| {
                let head = self.head;
                let package = package.as_deref().unwrap_or("stability");
                let rebind = (receipt_head != head)
                    .then(|| format!(" rebound from {receipt_head} to {head}"))
                    .unwrap_or_default();
                format!(
                    "test: PASS {receipt_head} {package} {} {}{}{rebind}",
                    test.filter, test.count, test.path_note()
                )
            }).collect::<Vec<_>>();
        receipts.sort();
        receipts.dedup();
        receipts
    }

    pub(crate) fn packages(&self) -> Vec<String> {
        let mut packages = self.records().iter()
            .filter_map(|(_, package, test)| {
                let package = package.as_deref()?;
                let (name, version) = package_selector(package)?;
                // A dependency's other version must never cover this workspace
                // crate. The receipt/audit identity keeps the full selector.
                if version.is_some() && package_manifest(&self.repo.join(test.workspace.as_deref().unwrap_or(Path::new(""))), package).is_err() {
                    return None;
                }
                Some(name.to_string())
            }).collect::<Vec<_>>();
        packages.sort();
        packages.dedup();
        packages
    }
}

#[cfg(test)]
pub(crate) fn passing_test_receipts(cas_root: &Path, repo: &Path, head: &str) -> Vec<String> {
    PassingTests::new(cas_root, repo, head).receipts()
}

/// cas-b38a: the packages with at least one passing targeted test at `head`
/// in this worktree, sorted and once each. The close gate counts a delivered
/// crate as tested when its package is listed here.
pub(crate) fn passing_test_packages(cas_root: &Path, repo: &Path, head: &str) -> Vec<String> {
    PassingTests::new(cas_root, repo, head).packages()
}

/// [`passing_test_packages`] for a delivery bound for `target` (cas-2bdf).
pub(crate) fn passing_test_packages_against(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    target: &str,
) -> Vec<String> {
    PassingTests::new(cas_root, repo, head).with_target(target).packages()
}

/// Exact test receipts plus ancestor receipts whose full commit range contains
/// no Rust, test or build inputs. The latter saves an identical rerun after a
/// documentation-only delivery commit while keeping proof tied to its tested
/// tree. Builtin Markdown and reference history use CI's contract/doc-hygiene
/// proof instead of invalidating Rust receipts. With a target, commits already
/// on it are not part of the range. Also returns the ancestor receipts it
/// refused and why.
fn passing_test_records(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    target: Option<&str>,
) -> (Vec<(String, Option<String>, TestReceipt)>, Vec<Voided>) {
    let Ok(repo) = repo.canonicalize() else {
        return Default::default();
    };
    let mut exact = BTreeMap::new();
    let mut ancestors = Vec::new();
    for (checkout, entry) in worktree_receipt_entries(cas_root, &repo, head) {
        let Some((receipt_head, package, test)) =
            read_passing_test_record(cas_root, &checkout, &entry)
        else {
            continue;
        };
        // GH #2378: another checkout's pass counts only at this exact head.
        if checkout != repo && receipt_head != head {
            continue;
        }
        if receipt_head == head {
            exact.insert(
                (package, test.harness.clone(), test.filter.clone(), test.workspace.clone()),
                (receipt_head, test),
            );
        } else {
            ancestors.push((receipt_head, package, test));
        }
    }

    let mut ranges = BTreeMap::new();
    for (receipt_head, package, test) in &ancestors {
        let key = (package.clone(), test.harness.clone(), test.filter.clone(), test.workspace.clone());
        if exact.contains_key(&key) {
            continue;
        }
        ranges.entry(receipt_head.clone()).or_insert_with(|| {
            receipt_range_changed_paths(&repo, receipt_head, head, target)
        });
    }

    let changed_paths = ranges
        .values()
        .filter_map(Option::as_ref)
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    let proof_inputs = delivered_tree_proof_inputs(&repo, head, &changed_paths)
        .unwrap_or_else(|| changed_paths.clone());

    let mut voided = Vec::new();
    for (receipt_head, package, test) in ancestors {
        let key = (package.clone(), test.harness.clone(), test.filter.clone(), test.workspace.clone());
        if exact.contains_key(&key) {
            continue;
        }
        let Some(changes) = ranges.get(&receipt_head).and_then(Option::as_ref) else {
            voided.push((receipt_head, test, None));
            continue;
        };
        let source_backed = changes.iter().any(|path| path.starts_with("hub-web/dist/"))
            && source_backed_hub_web(&repo, &receipt_head, test.stability.as_ref(), test.widened.as_ref());
        let inputs = changes.iter().filter(|path| invalidates_receipt(path, &proof_inputs, source_backed))
            .cloned().collect::<BTreeSet<_>>();
        if !inputs.is_empty() {
            voided.push((receipt_head, test, Some(inputs.into_iter().collect())));
            continue;
        }
        match exact.entry(key) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert((receipt_head, test));
            }
            std::collections::btree_map::Entry::Occupied(mut slot)
                if receipt_head_is_ancestor(&repo, &slot.get().0, &receipt_head) =>
            {
                slot.insert((receipt_head, test));
            }
            std::collections::btree_map::Entry::Occupied(_) => {}
        }
    }

    let records = exact
        .into_iter()
        .map(|((package, _, _, _), (receipt_head, test))| (receipt_head, package, test))
        .collect();
    (records, voided)
}

fn worktree_receipt_entries(cas_root: &Path, repo: &Path, head: &str) -> impl Iterator<Item = (PathBuf, std::fs::DirEntry)> {
    std::iter::once(repo.to_path_buf()).chain(sibling_worktrees(repo)).flat_map(move |checkout| {
        let mut entries = receipt_path(cas_root, &checkout, head).parent().and_then(|path| std::fs::read_dir(path).ok())
            .into_iter().flatten().flatten().collect::<Vec<_>>();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        entries.into_iter().map(move |entry| (checkout.clone(), entry))
    })
}

/// GH #2378: the other checkouts of this repository. A receipt binds a clean
/// commit, so a pass in any of them proves the same tree at that head; a
/// supervisor closing for a stopped worker runs in that worker's worktree.
/// Read from Git's administrative files, so a close spawns no extra process.
fn sibling_worktrees(repo: &Path) -> Vec<PathBuf> {
    let dot_git = repo.join(".git");
    let common = if dot_git.is_dir() { dot_git } else {
        let Some(admin) = std::fs::read_to_string(&dot_git).ok()
            .and_then(|link| link.trim().strip_prefix("gitdir:").map(|path| repo.join(path.trim())))
        else { return Vec::new() };
        match std::fs::read_to_string(admin.join("commondir")) {
            Ok(common) => admin.join(common.trim()),
            Err(_) => return Vec::new(),
        }
    };
    let linked = std::fs::read_dir(common.join("worktrees")).into_iter().flatten().flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("gitdir")).ok())
        .filter_map(|gitdir| Path::new(gitdir.trim()).parent().map(Path::to_path_buf));
    common.parent().map(Path::to_path_buf).into_iter().chain(linked)
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| path != repo && path.join(".git").exists())
        .collect()
}

fn read_passing_test_record(
    cas_root: &Path,
    repo: &Path,
    entry: &std::fs::DirEntry,
) -> Option<(String, Option<String>, TestReceipt)> {
    if !entry.file_type().ok()?.is_file() {
        return None;
    }
    let record = serde_json::from_slice::<CheckReceipt>(&std::fs::read(entry.path()).ok()?).ok()?;
    let test = record.test?;
    if record.repo != repo
        || record.no_default_features
        || record.workspace.is_some()
        || !test.workspace.as_deref().is_none_or(relative_cargo_path)
        || !named_filter(&test.filter)
        || test.count == 0
        || test
            .harness
            .as_ref()
            .is_some_and(|harness| !valid_package(harness))
    {
        return None;
    }
    // Adapter-only stability receipts share ancestry/input validation, but
    // cannot count as a passing Rust crate test.
    let package = match record.packages.as_slice() {
        [] if test.workspace.is_none() && (test.stability.as_ref().is_some_and(stability::valid) || test.widened.is_some()) => None,
        [package] if package_selector(package).is_some() => Some(package.clone()),
        _ => return None,
    };
    let targeted_test = TargetedTest {
        package: package.clone().or_else(|| test.stability.as_ref().map(|proof| proof.runner.clone()))
            .or_else(|| test.widened.as_ref().map(|proof| proof.runner.clone()))?,
        harness: test.harness.clone(),
        filter: test.filter.clone(),
    };
    (entry.path() == scoped_test_receipt_path(cas_root, repo, &record.head, &targeted_test, test.workspace.as_deref()))
        .then_some((record.head, package, test))
}

/// Recheck worker claims against this clone's immutable Git inputs, rather
/// than trusting ancestry alone or the producer's absolute checkout path.
fn portable_inputs_unchanged(repo: &Path, tested: &str, head: &str, target: Option<&str>,
    stability: Option<&stability::Proof>, widened: Option<&widened::Proof>) -> bool {
    if tested == head { return true; }
    let Some(changes) = receipt_range_changed_paths(repo, tested, head, target) else { return false };
    let changes = changes.into_iter().collect::<BTreeSet<_>>();
    let inputs = delivered_tree_proof_inputs(repo, head, &changes).unwrap_or_else(|| changes.clone());
    let source_backed = changes.iter().any(|path| path.starts_with("hub-web/dist/"))
        && source_backed_hub_web(repo, tested, stability, widened);
    changes.iter().all(|path| !invalidates_receipt(path, &inputs, source_backed))
}

fn invalidates_receipt(path: &str, inputs: &BTreeSet<String>, source_backed: bool) -> bool {
    let builtin_doc = path.starts_with("cas-cli/src/builtins/")
        && (path.ends_with(".md") || path == "cas-cli/src/builtins/reference-history.json");
    if source_backed && path.starts_with("hub-web/") {
        return !path.starts_with("hub-web/dist/") && !path.ends_with(".md");
    }
    !builtin_doc && inputs.contains(path)
}

fn source_backed_hub_web(repo: &Path, head: &str, stability: Option<&stability::Proof>, widened: Option<&widened::Proof>) -> bool {
    let source_spec = |path: &str| path.starts_with("hub-web/") && git(repo, &["show", &format!("{head}:{path}")])
        .and_then(|source| javascript::reads_committed_hub_bundle(path, &source))
        .is_ok_and(|reads_bundle| !reads_bundle);
    stability.is_some_and(|proof| proof.runner == "vitest" && !proof.tests.is_empty()
        && proof.tests.iter().chain(&proof.inactive).map(|test| test.path.as_str()).collect::<BTreeSet<_>>()
            .into_iter().all(source_spec))
        || widened.is_some_and(|proof| match proof.runner.as_str() {
            "vitest" => matches!(&proof.scope, widened::Scope::File(path) if source_spec(path)),
            "playwright" => !proof.configs.is_empty() && proof.configs.iter().all(|(spec, config)| {
                matches!(config.as_str(), "hub-web/playwright.config.ts" | "hub-web/playwright.responsive.config.ts") && source_spec(spec)
            }),
            _ => false,
        })
}

fn receipt_range_changed_paths(
    repo: &Path,
    receipt_head: &str,
    delivered_head: &str,
    target: Option<&str>,
) -> Option<Vec<String>> {
    if !valid_git_oid(receipt_head)
        || !valid_git_oid(delivered_head)
        || !receipt_head_is_ancestor(repo, receipt_head, delivered_head)
    {
        return None;
    }
    let range = format!("{receipt_head}..{delivered_head}");
    let integrated = target.map(|target| integrated_target_refs(repo, target)).unwrap_or_default();
    if integrated.is_empty() {
        return range_log_paths(repo, &["-m", &range]);
    }
    // cas-2bdf: walk the delivery's own first-parent chain. Once merged, the
    // delivery is reachable from the target, so reachability cannot separate
    // it from target work. A merge whose other parents sit on the target's
    // own first-parent history brought in target work, proven by its gate, so
    // only that merge's conflicted and resolution paths are new; any other
    // merge counts in full. Append-only and generated paths do not void.
    let target_line = target_first_parent_line(repo, &integrated)?;
    let chain = git_output(repo, &["rev-list", "--first-parent", "--parents", &range])?;
    let mut paths = Vec::new();
    for line in chain.lines() {
        let mut ids = line.split_whitespace();
        let (Some(commit), Some(first)) = (ids.next(), ids.next()) else { return None };
        let others = ids.collect::<Vec<_>>();
        if others.is_empty() {
            paths.extend(git_paths(repo, &["diff-tree", "-r", "--name-only", "--no-renames", "--no-commit-id", "-z", commit])?);
        } else if others.iter().all(|parent| target_line.contains(*parent)) {
            let mut merged = git_paths(repo, &["diff-tree", "--cc", "-r", "--name-only", "--no-renames", "--no-commit-id", "-z", commit])?;
            for parent in others {
                merged.extend(merge_conflict_paths(repo, first, parent)?);
            }
            paths.extend(merged.into_iter().filter(|path| !append_only_or_generated(path)));
        } else {
            paths.extend(git_paths(repo, &["diff", "--name-only", "--no-renames", "-z", first, commit])?);
        }
    }
    Some(paths)
}

/// Append-only shared files (the changelog and its fragments) and generated
/// bundles. Concurrent deliveries all touch them, so neither a conflict-only
/// repair (cas-2bdf) nor a sibling merge after dispatch (cas-a32c) is a change
/// to reviewed code.
pub(crate) fn append_only_or_generated(path: &str) -> bool {
    matches!(path, "CHANGELOG.md" | ".claude/CODEMAP.md" | "cas-cli/src/builtins/reference-history.json")
        || path.starts_with("changelog.d/") || path.starts_with("hub-web/dist/")
}

/// Commits on the target refs' own first-parent history.
fn target_first_parent_line(repo: &Path, refs: &[String]) -> Option<BTreeSet<String>> {
    let mut args = vec!["rev-list", "--first-parent"];
    args.extend(refs.iter().map(String::as_str));
    Some(git_output(repo, &args)?.lines().map(str::to_owned).collect())
}

/// Paths `git merge` would report as conflicted for these parents, whatever
/// side the recorded resolution later took.
fn merge_conflict_paths(repo: &Path, first: &str, other: &str) -> Option<Vec<String>> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["merge-tree", "--write-tree", "--name-only", first, other])
        .current_dir(repo)
        .output()
        .ok()?;
    match output.status.code() {
        Some(0) => Some(Vec::new()),
        Some(1) => {
            let text = String::from_utf8(output.stdout).ok()?;
            Some(text.lines().skip(1).take_while(|line| !line.is_empty()).map(str::to_owned).collect())
        }
        _ => None,
    }
}

fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    output.status.success().then(|| String::from_utf8(output.stdout).ok()).flatten()
}

fn git_paths(repo: &Path, args: &[&str]) -> Option<Vec<String>> {
    git_output(repo, args).map(|text| {
        text.split('\0').filter(|path| !path.is_empty()).map(str::to_owned).collect()
    })
}

/// The published target and, when it is an ancestor of that, the local ref.
/// cas-6d79: any agent in the shared repository can move the local branch,
/// so only `origin/<target>` vouches for target work. Without it, nothing is
/// treated as integrated and the whole range counts.
fn integrated_target_refs(repo: &Path, target: &str) -> Vec<String> {
    let origin = format!("refs/remotes/origin/{target}");
    let local = format!("refs/heads/{target}");
    let resolves = |reference: &str| {
        git_output(repo, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")]).is_some()
    };
    if !resolves(&origin) {
        return Vec::new();
    }
    let mut refs = vec![origin.clone()];
    if resolves(&local) && git_output(repo, &["merge-base", "--is-ancestor", &local, &origin]).is_some() {
        refs.push(local);
    }
    refs
}

fn range_log_paths(repo: &Path, selection: &[&str]) -> Option<Vec<String>> {
    let Ok(changes) = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["log", "--format=", "--name-only", "--no-renames", "-z"])
        .args(selection)
        .current_dir(repo)
        .output()
    else {
        return None;
    };
    if !changes.status.success() {
        return None;
    }
    changes
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| std::str::from_utf8(path).map(str::to_owned).ok())
        .collect()
}

fn receipt_head_is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    valid_git_oid(ancestor)
        && valid_git_oid(descendant)
        && Command::new("git")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .current_dir(repo)
            .status()
            .is_ok_and(|status| status.success())
}

fn valid_git_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_test_or_build_input_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower == ".env"
        || lower.ends_with(".capture.txt")
        || lower == "hub-web/dist"
        || lower.starts_with("hub-web/dist/")
    {
        return true;
    }
    let parts = lower.split('/').collect::<Vec<_>>();
    let name = parts.last().copied().unwrap_or_default();
    if parts.iter().any(|part| {
        matches!(
            *part,
            "test" | "tests" | "__tests__" | "spec" | "specs" | "fixture" | "fixtures"
                | "testdata" | "snapshots" | "benches" | "build" | "scripts" | "ci"
                | ".cargo" | ".github" | "xtask"
        )
    }) {
        return true;
    }
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    if name.starts_with("test_")
        || name.starts_with("test-")
        || [".test.", "_test.", "-test.", ".spec.", "_spec.", "-spec."]
            .iter()
            .any(|marker| name.contains(marker))
        || matches!(stem, "test" | "spec")
        || matches!(
            name,
            "cargo.toml"
                | "cargo.lock"
                | "build.rs"
                | "makefile"
                | "gnumakefile"
                | "justfile"
                | "taskfile"
                | "cmakelists.txt"
                | "build.ninja"
                | "dockerfile"
                | "rust-toolchain"
                | "rust-toolchain.toml"
                | ".rust-toolchain"
                | "nextest.toml"
                | "clippy.toml"
                | "rustfmt.toml"
                | ".rustfmt.toml"
        )
    {
        return true;
    }
    let extension = name.rsplit_once('.').map(|(_, extension)| extension).unwrap_or_default();
    matches!(
        extension,
        "rs" | "c" | "cc" | "cpp" | "h" | "hpp" | "go" | "py" | "pyi" | "js"
            | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "sh" | "bash" | "java" | "kt"
            | "kts" | "cs" | "php" | "swift" | "lua" | "sql" | "pl" | "r" | "ex"
            | "exs" | "scala" | "clj" | "vue" | "svelte" | "toml" | "lock" | "json"
            | "json5" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "properties" | "xml"
            | "proto" | "graphql" | "nix"
    )
}

/// GH #2288: the per-task changelog, product-overview and bug-family fragments
/// the close gate asks for. Release tooling owns their checks, so one counts
/// as a Rust proof input only when a Rust source names it, never by extension.
fn close_doc_fragment(path: &str) -> bool {
    ["changelog.d/", "docs/product-overview.d/", "docs/qa/bug-families/"].iter()
        .any(|dir| path.strip_prefix(dir).is_some_and(|name| !name.contains('/')))
        && [".md", ".yaml", ".yml"].iter().any(|extension| path.ends_with(extension))
}

/// Read the delivered tree once per close and batch its Rust sources once.
fn delivered_tree_proof_inputs(repo: &Path, head: &str, changed: &BTreeSet<String>) -> Option<BTreeSet<String>> {
    if changed.is_empty() { return Some(BTreeSet::new()); }
    let tree = delivered_tree(repo, head)?;
    let mut inputs = BTreeSet::new();
    // cas-3080/cas-d9c72: the bug-family fragment a close asks for is QA
    // registry data, not a runner input. Its `.yaml` extension alone must not
    // void tested-input proof; a Rust source naming it still does.
    let registry = crate::qa_registry::DEFAULT_PATH;
    let bug_family = |path: &str| path != registry && crate::qa_registry::is_registry_input(registry, path);
    let external = changed.iter().filter(|path| {
        if !close_doc_fragment(path)
            && ((!bug_family(path) && is_test_or_build_input_path(path)) || tree.is_workspace_crate_path(path))
        {
            inputs.insert((*path).clone()); false
        } else { true }
    }).cloned().collect::<Vec<_>>();
    if external.is_empty() { return Some(inputs); }
    for (source_path, source) in tree.rust_sources(repo)? {
        let manifest = tree.manifest_dir_for_source(source_path);
        for path in &external {
            if source_references_path(source, source_path, manifest.as_deref(), path) {
                inputs.insert(path.clone());
            }
        }
    }
    Some(inputs)
}

struct DeliveredTree {
    manifests: BTreeSet<String>,
    sources: Vec<(String, String)>,
    source_bodies: std::sync::OnceLock<Option<Vec<(String, String)>>>,
}

/// Share the immutable delivered-tree scan among proof reads for the same tip.
fn delivered_tree(repo: &Path, head: &str) -> Option<std::sync::Arc<DeliveredTree>> {
    type CachedTree = (String, std::sync::Arc<DeliveredTree>);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedTree>>> = std::sync::OnceLock::new();
    let mut cache = CACHE.get_or_init(|| std::sync::Mutex::new(None)).lock().ok()?;
    if let Some((cached_head, tree)) = cache.as_ref()
        && cached_head == head
    {
        return Some(std::sync::Arc::clone(tree));
    }
    let tree = std::sync::Arc::new(DeliveredTree::load(repo, head)?);
    *cache = Some((head.to_owned(), std::sync::Arc::clone(&tree)));
    Some(tree)
}

impl DeliveredTree {
    fn load(repo: &Path, head: &str) -> Option<Self> {
        let tree = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0")
            .args(["ls-tree", "-r", "-z", "--full-tree", head]).current_dir(repo).output().ok()?;
        if !tree.status.success() { return None; }
        let (mut manifests, mut sources) = (BTreeSet::new(), Vec::new());
        for row in tree.stdout.split(|b| *b == 0).filter(|row| !row.is_empty()) {
            let tab = row.iter().position(|b| *b == b'\t')?;
            let mut fields = row[..tab].split(|b| b.is_ascii_whitespace());
            fields.next()?;
            if fields.next()? != b"blob" { continue; }
            let oid = std::str::from_utf8(fields.next()?).ok()?.to_owned();
            let path = std::str::from_utf8(&row[tab + 1..]).ok()?.to_owned();
            if path == "Cargo.toml" { manifests.insert(String::new()); }
            if let Some(dir) = path.strip_suffix("/Cargo.toml") { manifests.insert(dir.to_owned()); }
            if path.ends_with(".rs") { sources.push((path, oid)); }
        }
        Some(Self { manifests, sources, source_bodies: std::sync::OnceLock::new() })
    }

    fn is_workspace_crate_path(&self, path: &str) -> bool {
        let mut dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        while !dir.is_empty() {
            if self.manifests.contains(dir) { return true; }
            dir = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
        false
    }

    fn manifest_dir_for_source(&self, path: &str) -> Option<String> {
        let mut dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        loop {
            if self.manifests.contains(dir) { return Some(dir.to_owned()); }
            match dir.rsplit_once('/') {
                Some((parent, _)) => dir = parent,
                None => return self.manifests.contains("").then(String::new),
            }
        }
    }

    fn rust_sources(&self, repo: &Path) -> Option<&[(String, String)]> {
        self.source_bodies.get_or_init(|| {
            if self.sources.is_empty() { return Some(Vec::new()); }
            let mut child = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0")
                .args(["cat-file", "--batch"]).current_dir(repo)
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().ok()?;
            use std::io::{Read, Write};
            let mut input = child.stdin.take()?;
            let oids = self.sources.iter().map(|(_, oid)| oid.clone()).collect::<Vec<_>>();
            let writer = std::thread::spawn(move || {
                for oid in oids { writeln!(input, "{oid}")?; }
                Ok::<_, std::io::Error>(())
            });
            let mut stdout = child.stdout.take()?;
            let mut output = Vec::new();
            let read_result = stdout.read_to_end(&mut output);
            drop(stdout);
            let status = child.wait().ok()?;
            let write_result = writer.join().ok()?;
            if !status.success() || read_result.is_err() || write_result.is_err() { return None; }
            let mut cursor = 0;
            let bodies = self.sources.iter().map(|(path, oid)| {
                let end = cursor + output.get(cursor..)?.iter().position(|b| *b == b'\n')?;
                let mut fields = output[cursor..end].split(|b| b.is_ascii_whitespace());
                if fields.next()? != oid.as_bytes() || fields.next()? != b"blob" { return None; }
                let size = std::str::from_utf8(fields.next()?).ok()?.parse::<usize>().ok()?;
                cursor = end + 1;
                let body_end = cursor.checked_add(size)?;
                let body = std::str::from_utf8(output.get(cursor..body_end)?).ok()?.to_owned();
                if output.get(body_end) != Some(&b'\n') { return None; }
                cursor = body_end + 1;
                Some((path.clone(), body))
            }).collect::<Option<Vec<_>>>()?;
            (cursor == output.len()).then_some(bodies)
        }).as_deref()
    }
}

fn source_references_path(source: &str, source_path: &str, manifest: Option<&str>, target: &str) -> bool {
    let dir = source_path.rsplit_once('/').map_or("", |(dir, _)| dir);
    if let Some(name) = target.rsplit('/').next()
        && source.contains(name)
        && (source.contains(target)
            || relative_repo_path(dir, target).is_some_and(|relative| source.contains(&relative)))
    {
        return true;
    }
    [Some(dir), manifest].into_iter().flatten().any(|base| {
        let Some(relative) = relative_repo_path(base, target) else { return false; };
        if normalize_repo_path(base, &relative).as_deref() != Some(target) { return false; }
        match relative.rsplit_once('/') {
            Some((parent, name)) => source.contains(&relative)
                || (source.contains(&format!("{parent}/")) && source.contains(name)),
            None => source.contains(&relative),
        }
    })
}

fn relative_repo_path(base: &str, target: &str) -> Option<String> {
    let from = normalize_repo_path("", base)?;
    let to = normalize_repo_path("", target)?;
    let from = from.split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    let to = to.split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    Some(std::iter::repeat("..").take(from.len() - common)
        .chain(to[common..].iter().copied()).collect::<Vec<_>>().join("/"))
}

fn normalize_repo_path(base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains('\0') { return None; }
    let mut parts = Vec::new();
    for part in base.split('/').chain(path.split('/')) {
        match part { "" | "." => {}, ".." => { parts.pop()?; }, name => parts.push(name) }
    }
    Some(parts.join("/"))
}

/// Write the receipt a passing targeted run leaves, for tests of the gates
/// that read it (cas-b38a).
#[cfg(test)]
/// [`record_passing_test_for_tests`] with the selected-test log a capped
/// run leaves beside its receipt.
#[cfg(test)]
pub(crate) fn record_passing_test_with_log_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    filter: &str,
) {
    record_passing_test_for_tests(cas_root, repo, head, package, filter);
    let repo = repo.canonicalize().expect("canonical repo");
    let path = test_receipt_path(cas_root, &repo, head, &TargetedTest {
        package: package.to_string(), harness: None, filter: filter.to_string(),
    });
    let mut record: CheckReceipt = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let log = path.with_extension("log");
    std::fs::write(&log, format!(
        "    Starting 1 test across 1 binary\n        PASS [   0.010s] (1/1) {package} {}::tests::passes\n     Summary [   0.010s] 1 test run: 1 passed, 0 skipped\n",
        filter.trim_start_matches("test(").trim_end_matches(')'),
    )).unwrap();
    record.test.as_mut().unwrap().selected_log = Some(log);
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

#[cfg(test)]
pub(crate) fn record_passing_test_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    filter: &str,
) {
    record_rust_pass_for_tests(cas_root, repo, head, package, filter, None);
}

#[cfg(test)]
pub(crate) fn record_rust_pass_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    filter: &str,
    stability: Option<stability::Proof>,
) {
    let repo = repo.canonicalize().expect("canonical repo");
    let test = TargetedTest {
        package: package.to_string(),
        harness: None,
        filter: filter.to_string(),
    };
    let path = test_receipt_path(cas_root, &repo, head, &test);
    std::fs::create_dir_all(path.parent().expect("receipt directory"))
        .expect("create receipt directory");
    let record = CheckReceipt {
        no_default_features: false,
        head: head.to_string(),
        repo,
        packages: vec![package.to_string()],
        workspace: None,
        test: Some(TestReceipt {
            filter: filter.to_string(),
            harness: None,
            count: 1,
            workspace: None,
            stability,
            widened: None,
            selected_log: None,
            host_path_opt_out: None,
            supervisor_recorded: None,
        }),
    };
    std::fs::write(
        path,
        serde_json::to_vec(&record).expect("serialize receipt"),
    )
    .expect("write receipt");
}

// Shared with parked-cache eviction: a cache cannot be evicted while its
// capped builder owns the lane, even between process inspection and spawn.
pub(crate) struct LaneLock {
    file: File,
    stale_holder: Option<LaneLockHolder>,
}
impl Drop for LaneLock {
    fn drop(&mut self) {
        // The file itself remains as the stable flock inode, but owner details
        // should survive only a crashed holder, not a clean release.
        let _ = self.file.set_len(0);
        let _ = FileExt::unlock(&self.file);
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct LaneLockHolder {
    pid: u32,
    command: String,
    started_at: String,
    #[serde(default)]
    kind: Option<LaneLockKind>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum LaneLockKind {
    SupervisorReceipt,
    CappedRun,
}

pub(crate) fn try_lock_lane(cas_root: &Path, repo: &Path) -> std::io::Result<Option<LaneLock>> {
    try_lock_lane_at(
        &lane_lock_path(cas_root, repo)?,
        "factory lane operation",
        None,
    )
}

fn lock_supervisor_receipt_lane(cas_root: &Path, repo: &Path) -> Result<LaneLock> {
    let path = lane_lock_path(cas_root, repo)?;
    try_lock_lane_at(
        &path,
        "record_test_receipt",
        Some(LaneLockKind::SupervisorReceipt),
    )?
    .ok_or_else(|| lane_lock_refusal(&path))
}

fn try_lock_lane_with_command(
    cas_root: &Path,
    repo: &Path,
    command: &str,
) -> std::io::Result<Option<LaneLock>> {
    try_lock_lane_at(
        &lane_lock_path(cas_root, repo)?,
        command,
        Some(LaneLockKind::CappedRun),
    )
}

fn try_lock_lane_at(
    path: &Path,
    command: &str,
    kind: Option<LaneLockKind>,
) -> std::io::Result<Option<LaneLock>> {
    std::fs::create_dir_all(path.parent().expect("lane lock directory"))?;
    let mut lock = lock_file(path).map_err(std::io::Error::other)?;
    match lock.try_lock_exclusive() {
        Ok(()) => {
            use std::io::{Read, Seek, SeekFrom, Write};
            lock.seek(SeekFrom::Start(0))?;
            let mut old_contents = String::new();
            lock.read_to_string(&mut old_contents)?;
            let stale_holder = serde_json::from_str::<LaneLockHolder>(&old_contents)
                .ok()
                .filter(|holder| lane_holder_is_alive(holder.pid) == Some(false));
            let holder = LaneLockHolder {
                pid: std::process::id(),
                command: sanitize_lane_command(command),
                started_at: chrono::Utc::now()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                kind,
            };
            lock.set_len(0)?;
            lock.seek(SeekFrom::Start(0))?;
            serde_json::to_writer(&mut lock, &holder).map_err(std::io::Error::other)?;
            lock.flush()?;
            Ok(Some(LaneLock {
                file: lock,
                stale_holder,
            }))
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    }
}

fn sanitize_lane_command(command: &str) -> String {
    command
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .take(240)
        .collect::<String>()
        .trim()
        .to_string()
}

fn worker_check_command(args: &[String]) -> String {
    let suffix = args.join(" ");
    // The executable is stable even when a private Cargo path is used for
    // isolated tests; the suffix is exactly the admitted worker command.
    let command = if suffix.is_empty() {
        "cargo".to_string()
    } else {
        format!("cargo {suffix}")
    };
    sanitize_lane_command(&command)
}

fn lane_lock_refusal(path: &Path) -> anyhow::Error {
    let holder = std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok());
    LaneLockBusy(holder).into()
}

#[derive(Debug)]
struct LaneLockBusy(Option<LaneLockHolder>);

impl std::fmt::Display for LaneLockBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let details = self
            .0
            .as_ref()
            .map(|holder| lane_holder_description(holder, chrono::Utc::now()))
            .unwrap_or_else(|| "Holder details are unavailable. Retry later.".to_string());
        write!(f, "Worktree lane is busy. {details}")
    }
}

impl std::error::Error for LaneLockBusy {}

fn stale_lane_holder_notice(holder: &LaneLockHolder, now: chrono::DateTime<chrono::Utc>) -> String {
    let age = lane_holder_age(holder, now);
    let command = sanitize_lane_command(&holder.command);
    format!(
        "worker-check lane: stale previous holder metadata for pid {} ({command}), started {age} ago; continuing with the lane",
        holder.pid
    )
}

fn lane_holder_description(holder: &LaneLockHolder, now: chrono::DateTime<chrono::Utc>) -> String {
    let age = lane_holder_age(holder, now);
    let start = sanitize_lane_command(&holder.started_at);
    let command = sanitize_lane_command(&holder.command);
    let operation = match holder.kind {
        Some(LaneLockKind::SupervisorReceipt) => "supervisor test receipt recording".to_owned(),
        Some(LaneLockKind::CappedRun) => format!("capped worker run, {command}"),
        None => command,
    };
    let when = format!("started {age} ago ({start})");
    match lane_holder_is_alive(holder.pid) {
        Some(true) => format!(
            "Held by pid {} ({operation}), {when}. Retry when the lane is free.",
            holder.pid
        ),
        Some(false) => format!(
            "Stale holder metadata for pid {} ({operation}), {when}. Inspect the owner of the OS lock.",
            holder.pid
        ),
        None => format!(
            "Holder pid {} ({operation}) has unknown liveness, {when}. Retry later.",
            holder.pid
        ),
    }
}

fn lane_holder_age(holder: &LaneLockHolder, now: chrono::DateTime<chrono::Utc>) -> String {
    chrono::DateTime::parse_from_rfc3339(&holder.started_at)
        .ok()
        .map(|started| {
            let seconds = (now - started.with_timezone(&chrono::Utc)).num_seconds().max(0);
            if seconds >= 3600 {
                format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
            } else if seconds >= 60 {
                format!("{}m", seconds / 60)
            } else {
                format!("{seconds}s")
            }
        })
        .unwrap_or_else(|| "an unknown time".to_string())
}

#[cfg(unix)]
fn lane_holder_is_alive(pid: u32) -> Option<bool> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Some(false);
    }
    // SAFETY: signal zero only checks whether this recorded PID exists.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        Some(true)
    } else {
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Some(false),
            Some(libc::EPERM) => Some(true),
            _ => None,
        }
    }
}

#[cfg(not(unix))]
fn lane_holder_is_alive(_pid: u32) -> Option<bool> {
    None
}

fn lane_lock_path(cas_root: &Path, repo: &Path) -> std::io::Result<PathBuf> {
    // GC must lock the same lane after its checkout has been removed. Never
    // resolve arbitrary missing paths or dangling symlinks as worker lanes.
    let repo = repo.canonicalize().or_else(|error| {
        if crate::factory_scratch::removed_worker(cas_root, repo) {
            Ok(repo.to_path_buf())
        } else { Err(error) }
    })?;
    let key = hex::encode(Sha256::digest(repo.as_os_str().as_encoded_bytes()));
    Ok(cas_root.join("worker-check-slots").join(format!("lane-{key}.lock")))
}

/// Positive, read-only evidence of a capped check waiting for admission or
/// executing in this worktree. A leftover lock file is not a running build.
/// Never take even a shared lock here: it can refuse a concurrent builder.
#[cfg(target_os = "linux")]
pub(crate) fn lane_is_busy(cas_root: &Path, repo: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let metadata = match std::fs::metadata(lane_lock_path(cas_root, repo)?) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(flock_held_on_inode(&std::fs::read_to_string("/proc/locks")?, metadata.ino()))
}

/// Whether a `/proc/locks` table shows a held FLOCK on this inode. The
/// device field is not compared: on btrfs subvolumes and overlayfs it can
/// differ from the `stat` device, which hid a running build (cas-c53a).
#[cfg(target_os = "linux")]
fn flock_held_on_inode(locks: &str, inode: u64) -> bool {
    locks.lines().any(|line| {
        let mut fields = line.split_whitespace();
        // Waiters have `->` before FLOCK; only actual holders count.
        fields.next().is_some()
            && fields.next() == Some("FLOCK")
            && fields
                .nth(3)
                .and_then(|identity| identity.rsplit(':').next())
                .and_then(|ino| ino.parse::<u64>().ok())
                == Some(inode)
    })
}

/// No passive lock table is available on these platforms. Unknown evidence
/// leaves the idle signal alone rather than competing for build admission.
#[cfg(not(target_os = "linux"))]
pub(crate) fn lane_is_busy(_cas_root: &Path, _repo: &Path) -> std::io::Result<bool> {
    Ok(false)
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
pub(crate) const ISOLATED_TEST_CREDENTIALS: [&str; 4] = [
    "NEON_API_KEY",
    "NEON_TOKEN",
    "VERCEL_TOKEN",
    "VERCEL_API_TOKEN",
];

/// Literal child-only test inputs; admission identity, tool selection and build
/// limits cannot be changed through this metadata. A leading '-' unsets a key.
pub(crate) fn test_environment_spec(spec: &str) -> Option<(&str, Option<&str>)> {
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

fn validate_test_environment(args: &[String], test_env: &[String]) -> Result<()> {
    if javascript::allowed_args(args) {
        if test_env.iter().any(|spec| javascript_test_environment_spec(spec).is_none()) {
            bail!("JavaScript test inputs require TEST_DATABASE_URL or *_TEST_DATABASE_URL with a password-free loopback PostgreSQL URL and no query or fragment");
        }
        return Ok(());
    }
    if !test_env.is_empty()
        && (targeted_test(args).is_none() || test_env.iter().any(|spec| test_environment_spec(spec).is_none()))
    {
        bail!("Test environment overrides require named targeted tests and allowlisted HOME, Rust home, Git identity/config or CI inputs");
    }
    Ok(())
}

/// Explicit local fixture inputs for JavaScript children, never runner identity
/// or provider credentials. Preserve the caller's exact bytes after validation.
fn javascript_test_environment_spec(spec: &str) -> Option<(&str, &str)> {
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

pub(crate) fn execute(cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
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
pub(crate) fn execute_detached(cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
    execute_detached_with(&std::env::current_exe()?, cas_root, args, isolated_test_env, test_env)
}

/// [`execute_detached`] with the runner's executable named, so a test can
/// stand in for the `cas` binary (cas-c152).
#[cfg(unix)]
pub(crate) fn execute_detached_with(executable: &Path, cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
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
    if let Some(id) = run
        && let Err(error) = crate::factory_worker_runs::bind(cas_root, &id, child.id())
    {
        // The unreaped session leader is ours, so its PID/PGID cannot be reused.
        unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL); }
        let _ = child.wait();
        return Err(error.context("registering the detached runner PID"));
    }
    println!(
        "worker-check: detached pid {} in its own session; this log receives its output and receipt",
        child.id()
    );
    Ok(())
}

/// The detached runner, ending its log with `worker-check: EXIT <code>` so a
/// refused or failed run is distinguishable from one still running (cas-6591).
#[cfg(all(unix, test))]
fn detached_runner_command(executable: &Path, cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>) -> Command {
    detached_runner_command_with_run(executable, cas_root, args, isolated_test_env, None, &[])
}

#[cfg(unix)]
fn detached_runner_command_with_run(executable: &Path, cas_root: &Path, args: &[String], isolated_test_env: Option<&Path>, run: Option<&str>, test_env: &[String]) -> Command {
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
pub(crate) fn stdout_log_path() -> Option<PathBuf> {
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
fn spawn_detached(mut command: Command) -> std::io::Result<std::process::Child> {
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
pub(crate) fn execute_detached(_cas_root: &Path, _args: &[String], _isolated_test_env: Option<&Path>, _test_env: &[String]) -> Result<()> {
    bail!("worker-check --detach needs a Unix session; run the check in the foreground")
}

#[cfg(test)]
pub(crate) fn execute_at(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path) -> Result<()> {
    execute_at_with_scope(cas_root, args, cwd, cargo, None, None)
}

/// cas-d95c: run a task's named tests at a verification's bound head under the
/// same admission as a worker check (PSI and builder cap, a counted builder
/// slot, a private target, the zero-test guard). A verifier otherwise has no
/// clean checkout of that head under the worktrees root, and fell back to
/// plain Cargo that no admission saw.
pub(crate) fn execute_verifier(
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

fn execute_verifier_at(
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

pub(crate) fn diff_base(repo: &Path, target: Option<&str>) -> Result<String> {
    if let Some(target) = target {
        return stability::proof_base(repo, target, "HEAD");
    }
    // Standalone checkouts and hermetic fixtures have no factory assignment.
    git(repo, &["merge-base", "refs/remotes/origin/HEAD", "HEAD"])
        .or_else(|_| git(repo, &["rev-parse", "HEAD^"]))
        .or_else(|_| git(repo, &["rev-parse", "HEAD"]))
}

fn execute_at_with_scope(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path, scope_runner: Option<&Path>, isolated_test_env: Option<&Path>) -> Result<()> {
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
fn execute_at_with_scope_and_environment(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path, scope_runner: Option<&Path>, isolated_test_env: Option<&Path>, test_env: &[String]) -> Result<()> {
    match execute_selection_at(cas_root, args, cwd, cargo, scope_runner, isolated_test_env, test_env, false) {
        Err(error) if error.downcast_ref::<ZeroSelection>().is_some() => {
            eprintln!("{error:#}; running the owning crate once instead");
            execute_selection_at(cas_root, args, cwd, cargo, scope_runner, isolated_test_env, test_env, true)
        }
        result => result,
    }
}

// gate-audit[crate_run]: selector Runs the owning crate once after a named selection ran zero tests; admission, the zero-test guard and every refusal still apply, and a failing crate run still fails.
#[allow(clippy::too_many_arguments)]
fn execute_selection_at(cas_root: &Path, args: &[String], cwd: &Path, cargo: &Path, scope_runner: Option<&Path>, isolated_test_env: Option<&Path>, test_env: &[String], crate_run: bool) -> Result<()> {
    if javascript::allowed_args(args) {
        validate_test_environment(args, test_env)?;
        if isolated_test_env.is_some() {
            bail!("JavaScript stability commands do not accept Rust child environment profiles");
        }
        return javascript::execute(cas_root, args, cwd, test_env);
    }
    validate_test_environment(args, test_env)?;
    let original_args = args;
    let (args, manifest) = cargo_selection(args).with_context(|| admission_refusal(args))?;
    let test = targeted_test(original_args);
    if let Some(directory) = isolated_test_env {
        if test.is_none() || !directory.is_absolute() || !directory.is_dir() {
            bail!("Isolated worker test environment needs a named targeted test and an existing absolute private XDG_CONFIG_HOME directory");
        }
    }
    let packages = match &test {
        Some(test) => vec![test.package.clone()],
        None => check_packages(original_args).with_context(|| admission_refusal(original_args))?,
    };
    let repo = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let cas_root = cas_root.canonicalize()?;
    // Check only isolated, seeded worker caches; never use a shared target.
    if !repo.starts_with(cas_root.join("worktrees"))
        && !crate::factory_review_scratch::is_managed_checkout(&cas_root, &repo) {
        bail!(
            "Worker check requires an isolated worktree under {}",
            cas_root.join("worktrees").display()
        );
    }
    let head = clean_head(&repo)?;
    let workspace = cargo_workspace(&repo, cwd, manifest, cargo)?;
    let workspace_id = nested_workspace(&repo, &workspace);
    let package_dir = if let Some(test) = &test {
        validate_harness(&workspace, test)?;
        nested_package(&repo, &workspace, &test.package)?
    } else { None };
    let config = crate::config::Config::load(&cas_root)?.factory();
    let mut widened_proof = None;
    let mut owned_tests = if let Some(test) = &test {
        admit(&queue_command(&cas_root, original_args), || capacity_preflight(&cas_root, &repo, &config, &cas_root.join("worker-check-slots")))?;
        let base = proof_diff_base(&cas_root, &repo, config.epic_base_branch.as_deref())?;
        let classified = with_classification_progress(
            std::time::Duration::from_secs(30),
            &test.package,
            |line| eprintln!("{line}"),
            || stability::rust::selected_inputs(&repo, &base, &head, test, package_dir.as_deref()));
        match classified {
            Ok((tests, uncertain)) => {
                if uncertain {
                    let scope = widened::Scope::Crate(package_selector(&test.package).expect("validated package selector").0.into());
                    widened::invalidate(&cas_root, &repo, &head, &scope)?;
                    widened_proof = Some(widened::Proof { runner: "nextest".into(), scope, reason: "widened:unclassified-rust-input".into(), configs: Default::default() });
                }
                tests
            },
            Err(error) if error.downcast_ref::<stability::rust::MissingTest>().is_some() => {
                bail!(crate::gates::tag("G-61", format!("CHANGED_TEST_DISCOVERY_FAILED: {error:#}")));
            }
            Err(error) => {
                eprintln!("Changed-test classification uncertain ({error:#}); widening to crate {} for one capped pass", test.package);
                let scope = widened::Scope::Crate(package_selector(&test.package).expect("validated package selector").0.into());
                widened::invalidate(&cas_root, &repo, &head, &scope)?;
                widened_proof = Some(widened::Proof { runner: "nextest".into(), scope, reason: format!("widened:{error:#}"), configs: Default::default() });
                Vec::new()
            }
        }
    } else { Vec::new() };
    if crate_run && let Some(test) = &test {
        let scope = widened::Scope::Crate(package_selector(&test.package).expect("validated package selector").0.into());
        widened::invalidate(&cas_root, &repo, &head, &scope)?;
        widened_proof = Some(widened::Proof { runner: "nextest".into(), scope, reason: widened::ZERO_SELECTION_REASON.into(), configs: Default::default() });
        owned_tests.clear();
    }
    let slots = cas_root.join("worker-check-slots");
    // One check per lane also prevents concurrent PASS/FAIL receipts at the
    // same commit from overwriting one another.
    let lane_key = hex::encode(Sha256::digest(repo.as_os_str().as_encoded_bytes()));
    let lane_path = lane_lock_path(&cas_root, &repo)?;
    let _lane = try_lock_lane_with_command(&cas_root, &repo, &worker_check_command(original_args))?
        .ok_or_else(|| lane_lock_refusal(&lane_path))?;
    let owned_identities = owned_tests.iter().map(|test| test.identity.clone()).collect::<Vec<_>>();
    let prior_stability = stability::prior(&PassingTests::new(&cas_root, &repo, &head), &owned_identities);
    stability::invalidate(&cas_root, &repo, &head, &owned_identities)?;
    if let Some(stale) = &_lane.stale_holder {
        eprintln!("{}", stale_lane_holder_notice(stale, chrono::Utc::now()));
    }
    crate::factory_target_cache::parked::resume(&cas_root, &repo)?;
    let receipt = match &test {
        Some(test) => scoped_test_receipt_path(&cas_root, &repo, &head, test, workspace_id),
        None => check_receipt_path(&cas_root, &repo, &head, args.iter().any(|arg| arg == "--no-default-features"), workspace_id),
    };
    // A failed retry must not leave an earlier PASS at this SHA.
    match std::fs::remove_file(&receipt) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let host_path_opt_out = if test.is_some() { host_path_opt_out()? } else { None };
    let live_headful = live_headful_mode(test.as_ref(), isolated_test_env, host_path_opt_out.as_deref())?;
    if live_headful {
        println!("Live headful: enabled; host PATH and Claude credentials inherited");
        println!("Factory launch remains operator-only; normal build caps apply");
    } else if test.as_ref().is_some_and(|test| test.harness.as_deref() == Some("e2e_test")
        && test.filter.contains("factory_tui_headful")) {
        println!("Live headful: NOT EXERCISED (CAS_HEADFUL_E2E=1 not set)");
    }
    let (admission, slot, snapshot) = admit(&queue_command(&cas_root, original_args), || {
        let admission = lock_file(&slots.join("admission.lock"))?;
        admission.lock_exclusive()?;
        let snapshot = crate::factory_build_guard::inspect(&cas_root, &config, 1);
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
    report_disabled_admission(&cas_root, &snapshot);
    if let Err(error) = crate::factory_capacity_wait::admitted(&cas_root, &repo) {
        tracing::warn!(%error, "capacity wait clear failed; continuing admitted build");
    }
    // A parked target may contain proof logs but no debug artifacts. Seed only
    // missing children from the published immutable baseline under the lane lock.
    if let Err(error) = crate::ui::factory::seed_worker_target_from_baseline(&cas_root, &repo) {
        tracing::warn!(%error, "worker target re-seed skipped; Cargo will rebuild privately");
    }
    if let Err(error) = crate::factory_review_scratch::seed_target_from_worker(&cas_root, &repo) {
        tracing::warn!(%error, "review worker seed skipped; Cargo will rebuild privately");
    }
    #[cfg(unix)]
    let target_lease = crate::factory_target_cache::owner::acquire(&cas_root, &repo)?;
    // cas-3f93: the private target, relocated when `[factory] scratch_root` is set.
    let target_dir = crate::factory_scratch::worker_target_dir(&repo);
    #[cfg(unix)]
    discard_shared_fingerprints(&target_dir)?;
    let count_file = slots.join(format!("count-{lane_key}"));
    let selected_log = if test.is_some() {
        let directory = receipt.parent().context("receipt directory")?.join("logs");
        #[cfg(unix)]
        let directory = stdout_log_path()
            .and_then(|log| log.canonicalize().ok())
            .filter(|log| !log.starts_with(&repo))
            .and_then(|log| log.parent().map(Path::to_path_buf))
            .unwrap_or(directory);
        std::fs::create_dir_all(&directory)?;
        let file = tempfile::Builder::new()
            .prefix(if test.is_some() { "selected-tests-" } else { "compile-check-" }).suffix(".log")
            .tempfile_in(directory)?;
        if test.is_some() { println!("Selected test log: {}", file.path().display()); }
        Some(file)
    } else { None };
    if let Some(reason) = &host_path_opt_out {
        println!("Worker test PATH: host opt-out: {reason}");
    }
    #[cfg(unix)]
    let test_path = if test.is_some() && host_path_opt_out.is_none() {
        Some(isolated_test_path(cargo, cwd, &slots)?)
    } else { None };
    #[cfg(unix)]
    let private_cargo = test_path.as_ref().map(|(bin, _)| bin.path().join("cargo"));
    #[cfg(unix)]
    let cargo = private_cargo.as_deref().unwrap_or(cargo);
    let mut command = if test.is_some() {
        // Embed the shared zero-test guard so projects need no cas-src scripts.
        let verified = include_str!("../../scripts/run-verified-tests.sh");
        let mut command = if workspace == repo && repo.join("cas-cli/Cargo.toml").is_file()
            && repo.join("scripts/check-test-shape.py").is_file()
        {
            let mut guarded = Command::new("python3");
            guarded.env("PYTHONDONTWRITEBYTECODE", "1");
            guarded.arg("-c").arg(include_str!("../../scripts/worker-proof-guards.py"))
                .arg("--base").arg(proof_diff_base(&cas_root, &repo, config.epic_base_branch.as_deref())?)
                .arg("--verified-script").arg(verified)
                .arg("--cargo").arg(cargo)
                .arg("--count-file").arg(&count_file)
                .arg("--");
            guarded
        } else {
            let mut plain = Command::new("bash");
            plain.arg("-c").arg(verified).arg("worker-verified-tests");
            plain
        };
        command
            .env("VERIFIED_TEST_REPO_ROOT", &workspace)
            .env("VERIFIED_TEST_COUNT_FILE", &count_file)
            .env("VERIFIED_TEST_LOG", selected_log.as_ref().expect("targeted test log").path())
            .env("CARGO", cargo);
        command.env("CAS_WORKER_NEXTEST_DISCOVERY_TIMEOUT_SECS", "120");
        command
    } else {
        let mut command = if let Some(log) = &selected_log {
            let mut capture = Command::new("bash");
            capture.args(["-c", r#""$@" 2>&1 | tee "$VERIFIED_TEST_LOG"; exit "${PIPESTATUS[0]}""#, "worker-compile"])
                .arg(cargo).env("VERIFIED_TEST_LOG", log.path());
            capture
        } else { Command::new(cargo) };
        command.arg("check");
        // cas-edeb: a nested check must not reuse an outer test's lease runner.
        if let Some(variable) = crate::factory_target_cache::owner::host_runner_env() {
            command.env_remove(variable);
        }
        command
    };
    #[cfg(unix)]
    if test.is_some()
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
    let mut cargo_args = if widened_proof.is_some() {
        // Scope matching uses the crate name; Cargo retains the caller's
        // version selector so duplicate names still resolve to the right crate.
        let package = &test.as_ref().expect("widened targeted test").package;
        vec!["nextest".into(), "run".into(), "-p".into(), package.clone(), "--retries".into(), "0".into()]
    } else { args.to_vec() };
    if live_headful {
        cargo_args.extend(["--success-output".into(), "immediate".into()]);
    }
    // An omitted harness means library tests; do not build every test binary.
    if test.as_ref().is_some_and(|test| test.harness.is_none())
        && cargo_args.get(4).is_some_and(|arg| arg == "-E")
    {
        cargo_args.insert(4, "--lib".into());
    }
    // Native retries must not turn a failing invocation into stability proof.
    if !owned_tests.is_empty() && widened_proof.is_none() {
        cargo_args.extend(["--retries".into(), "0".into()]);
    }
    command
        .args(&cargo_args)
        .current_dir(&workspace)
        .env("CARGO_TARGET_DIR", &target_dir)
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
            && crate::factory_target_cache::owner::slot_key(&target_dir).is_some()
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
    // Bootstrap/admission keep their inherited identity and credentials. Only
    // the final Cargo/test child receives this fixed isolation profile.
    if let Some(directory) = isolated_test_env {
        for key in ISOLATED_TEST_CREDENTIALS { command.env_remove(key); }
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
        if test.is_some()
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
    let inputs = require_unchanged_head(&repo, &head);
    if inputs.is_err() || !status.success() {
        if let Some(log) = selected_log {
            if test.is_some() {
                if inputs.is_ok() {
                    stability::rust::restore_passing(&cas_root, &repo, &head, &owned_tests, prior_stability, log.path())?;
                }
                log.keep()?;
            }
        }
        inputs?;
        if test.is_some() && !crate_run && status.code() == Some(ZERO_SELECTION_STATUS) {
            bail!(ZeroSelection(crate::gates::tag("G-61", format!("test: ZERO {head}: the selection ran no test"))));
        }
        bail!(crate::gates::tag("G-61", format!(
            "{}: FAIL {head} ({status})",
            if test.is_some() { "test" } else { "check" }
        )));
    }
    let test_record = match test {
        Some(test) => {
            let count: u64 = std::fs::read_to_string(&count_file)
                .context("missing verified-test count")?
                .trim()
                .parse()?;
            std::fs::remove_file(&count_file)?;
            if count == 0 && !crate_run {
                bail!(ZeroSelection("Worker test executed zero tests; no PASS receipt recorded".into()));
            }
            if count == 0 {
                bail!("Worker test executed zero tests; no PASS receipt recorded");
            }
            let selected_log = selected_log.expect("targeted test log").keep()?.1;
            // cas-2517: a nonzero union count cannot hide a term that ran nothing.
            let empty = if widened_proof.is_none() {
                unmatched_filter_terms(&test.filter, &std::fs::read_to_string(&selected_log)?)
            } else { Vec::new() };
            if !empty.is_empty() {
                bail!(crate::gates::tag("G-61", format!(
                    "EMPTY_FILTER_TERM: test: FAIL {head}: {} matched no executed test; no PASS receipt recorded ({})",
                    empty.join(", "), selected_log.display())));
            }
            Some(TestReceipt {
                filter: test.filter,
                harness: test.harness,
                count,
                workspace: workspace_id.map(Path::to_path_buf),
                stability: (!owned_identities.is_empty()).then(|| stability::Proof {
                    runner: "nextest".into(), tests: owned_identities,
                    consecutive_passes: stability::REQUIRED_PASSES,
                    elapsed_ms: started.elapsed().as_millis(),
                    inactive: Vec::new(),
                }),
                widened: widened_proof,
                selected_log: Some(selected_log),
                host_path_opt_out,
                supervisor_recorded: None,
            })
        }
        None => None,
    };
    let record = CheckReceipt {
        no_default_features: args.iter().any(|arg| arg == "--no-default-features"),
        head: head.clone(),
        repo,
        packages,
        workspace: if test_record.is_none() { workspace_id.map(Path::to_path_buf) } else { None },
        test: test_record,
    };
    std::fs::create_dir_all(receipt.parent().context("receipt directory")?)?;
    std::fs::write(&receipt, serde_json::to_vec(&record)?)?;
    if let Some(test) = record.test.as_ref() {
        println!(
            "test: PASS {head} {} {} {}{}",
            record.packages[0], test.filter, test.count, test.path_note()
        );
    } else {
        println!("{}", record.check_note());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_classification_keeps_emitting_progress_before_admission_gh_2121() {
        let (lines, received) = std::sync::mpsc::channel();
        // The classification blocks until worker-check itself writes a progress line, so the
        // wait is an event, not a guess; a silent worker-check times out here and fails.
        let progress_seen = with_classification_progress(std::time::Duration::from_millis(1), "cas",
            move |line| { let _ = lines.send(line.to_owned()); },
            || received.recv_timeout(std::time::Duration::from_secs(10)).is_ok());
        assert!(progress_seen, "worker-check wrote no progress line while classifying before admission");
    }

    #[test]
    fn missing_supervisor_test_request_names_its_path() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("request.json");

        let error = read_supervisor_test_request(&path).unwrap_err().to_string();

        assert!(error.contains(path.to_str().unwrap()), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn nested_cargo_workspace_keeps_worktree_receipts_cas_1702() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let root = env.home().join("project/.cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let repo = repo.canonicalize().unwrap();
        let app = repo.join("app");
        let package = app.join("widget");
        std::fs::create_dir_all(package.join("tests")).unwrap();
        std::fs::write(app.join("Cargo.toml"), "[workspace]\nmembers = ['widget']\n").unwrap();
        std::fs::write(package.join("Cargo.toml"), "[package]\nname = 'widget'\nversion = '0.1.0'\n").unwrap();
        std::fs::write(package.join("tests/smoke.rs"), "#[test]\nfn smoke() {}\n").unwrap();
        let outside = env.home().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("Cargo.toml"), "[workspace]\n").unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("escape")).unwrap();
        fixture_commit_as(&repo, "nested workspace fixture");
        let head = fixture_head(&repo);
        git(&repo, &["update-ref", "refs/remotes/origin/main", &head]).unwrap();
        env.set_current_dir(&repo);
        let cargo = env.home().join("cargo-fixture");
        fake_cargo(&cargo, &format!(r#"
if [ "$1" = locate-project ]; then
    test "${{6}}" = '{app}/Cargo.toml' || test "${{6}}" = '{app}/widget/Cargo.toml' || exit 1
    printf '%s\n' '{app}/Cargo.toml'
    exit 0
fi
test "$PWD" = '{app}' && test -f widget/Cargo.toml || exit 1
case "$*" in
    'check -p widget --tests') ;;
    'nextest run -p widget --test smoke -E test(=smoke)'|'nextest run -p widget --test smoke -E test(=smoke) --retries 0')
        printf '%s\n' 'PASS [ 0.01s] (1/1) widget::smoke smoke' 'Summary [ 0.01s] 1 test run: 1 passed, 0 skipped' ;;
    *) exit 1 ;;
esac"#, app = app.display()));
        let check = ["-p", "widget", "--tests"].map(str::to_owned);
        let test = ["nextest", "run", "-p", "widget", "--test", "smoke", "-E", "test(=smoke)"].map(str::to_owned);
        let workspace = Path::new("app");
        let check_path = check_receipt_path(&root, &repo, &head, false, Some(workspace));
        let test_path = scoped_test_receipt_path(&root, &repo, &head, &targeted_test(&test).unwrap(), Some(workspace));
        for (cwd, manifest) in [(&package, None), (&repo, Some("app/Cargo.toml"))] {
            for (selection, receipt_path) in [(&check[..], &check_path), (&test[..], &test_path)] {
                let mut args = selection.to_vec();
                if let Some(manifest) = manifest {
                    args.extend(["--manifest-path".into(), manifest.into()]);
                }
                execute_at(&root, &args, cwd, &cargo).unwrap();
                let receipt: CheckReceipt = serde_json::from_slice(&std::fs::read(receipt_path).unwrap()).unwrap();
                assert_eq!(receipt.repo, repo);
                assert_eq!(receipt.head, head);
                assert_eq!(receipt.packages, ["widget"]);
                assert_eq!(receipt.test.as_ref().and_then(|test| test.workspace.as_deref()).or(receipt.workspace.as_deref()), Some(workspace));
            }
        }
        let again = PassingTests::new(&root, &repo, &head);
        assert_eq!(again.packages(), ["widget"]);
        assert_eq!(again.records().len(), 1);
        assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 1);
        let mut portable = again.portable();
        assert_eq!(portable[0].workspace.as_deref(), Some(workspace));
        let receiving_root = env.home().join("recipient");
        assert_eq!(PassingTests::new(&receiving_root, &repo, &head).with_synced(&portable).packages(), ["widget"]);
        portable[0].workspace = None;
        assert!(PassingTests::new(&receiving_root, &repo, &head).with_synced(&portable).packages().is_empty());
        let escaped = ["-p", "widget", "--tests", "--manifest-path", "escape/Cargo.toml"].map(str::to_owned);
        assert!(execute_at(&root, &escaped, &repo, &cargo).is_err());
        assert!(check_path.is_file() && test_path.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn broader_failure_preserves_only_passing_stability_cas_3a252() {
        let _ambient_profile = crate::test_env_guard::AmbientEnvRestore::set("NEXTEST_PROFILE", "queue");
        let mut env = crate::test_support::TestEnvGuard::new();
        // The disposable crate owns its default profile, not the outer CI queue profile.
        env.set("NEXTEST_PROFILE", "default");
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project/.cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join(".config")).unwrap();
        std::fs::write(repo.join(".config/nextest.toml"), "[profile.default]\nfail-fast = false\n").unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n").unwrap();
        std::fs::write(repo.join("Cargo.lock"), "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n").unwrap();
        let base_source = r#"mod replay {
    #[test]
    fn unrelated() { assert!(!std::path::Path::new("target/fail-unrelated").exists()); }
}
"#;
        std::fs::write(repo.join("src/lib.rs"), base_source).unwrap();
        fixture_commit_as(&repo, "base");
        git(&repo, &["update-ref", "refs/remotes/origin/main", &fixture_head(&repo)]).unwrap();
        let source = base_source.replace("mod replay {", r#"mod replay {
    #[test]
    fn owned() { assert!(!std::path::Path::new("target/fail-owned").exists()); }
    #[test]
    fn owned_peer() {}
"#);
        std::fs::write(repo.join("src/lib.rs"), &source).unwrap();
        fixture_commit_as(&repo, "owned test");
        let _cwd = env.enter_dir(&repo);
        let narrow = ["nextest", "run", "-p", "fixture", "--lib", "-E", "test(=replay::owned) | test(=replay::owned_peer)"].map(str::to_owned);
        let mut broad = narrow.clone();
        broad[6] = "test(replay::)".into();
        let identities = [stability::Identity::exact("src/lib.rs", "replay::owned"),
            stability::Identity::exact("src/lib.rs", "replay::owned_peer")];
        for row in ["unrelated", "owned", "unrun", "changed-input"] {
            execute_at(&root, &narrow, &repo, Path::new("cargo")).unwrap();
            let head = fixture_head(&repo);
            assert!(stability::missing(&PassingTests::new(&root, &repo, &head), &identities).is_empty(), "{row}: setup");
            std::fs::write(repo.join("target/fail-unrelated"), "").unwrap();
            if row == "owned" { std::fs::write(repo.join("target/fail-owned"), "").unwrap(); }
            if row == "changed-input" {
                std::fs::write(repo.join("src/lib.rs"), source.replace("fn owned() {", "fn owned() { let _changed_input = 1;")).unwrap();
                fixture_commit_as(&repo, "changed input");
            }
            let unavailable = repo.join("target/unavailable-cargo");
            fake_cargo(&unavailable, "exit 1");
            let cargo = if row == "unrun" { unavailable.as_path() } else { Path::new("cargo") };
            assert!(execute_at(&root, &broad, &repo, cargo).is_err(), "{row}");
            let head = fixture_head(&repo);
            let passing = PassingTests::new(&root, &repo, &head);
            let expected_missing = match row {
                "unrelated" => Vec::new(),
                "owned" => vec![identities[0].clone()],
                _ => identities.to_vec(),
            };
            assert_eq!(stability::missing(&passing, &identities), expected_missing, "{row}");
            assert!(!test_receipt_path(&root, &repo.canonicalize().unwrap(), &head, &targeted_test(&broad).unwrap()).exists(), "{row}: failed selection cannot mint a PASS");
            std::fs::remove_file(repo.join("target/fail-unrelated")).unwrap();
            if row == "owned" { std::fs::remove_file(repo.join("target/fail-owned")).unwrap(); }
        }
    }

    #[cfg(unix)]
    #[test]
    fn changed_tests_run_once_without_hiding_failures_cas_9e02e() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let root = env.home().join("project/.cas");
        for (seeded_failure, mixed) in [(true, false), (false, false), (false, true)] {
            let repo = root.join(format!("worktrees/worker-{seeded_failure}-{mixed}"));
            fixture_commit(&repo);
            std::fs::create_dir_all(repo.join("src")).unwrap();
            std::fs::write(repo.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\n").unwrap();
            let prelude = if mixed { "mod uncertain;\n" } else { "" };
            if mixed {
                std::fs::write(repo.join("src/uncertain.rs"), "#[path = \"a.rs\"] mod nested;\n").unwrap();
                std::fs::write(repo.join("src/a.rs"), "#[test]\nfn opaque() {}\n").unwrap();
            }
            std::fs::write(repo.join("src/lib.rs"), format!("{prelude}#[test]\nfn untouched() {{ let raw = 1; let _borrow = &raw; }}\n")).unwrap();
            fixture_commit_as(&repo, "base");
            let base = fixture_head(&repo);
            git(&repo, &["update-ref", "refs/remotes/origin/main", &base]).unwrap();
            std::fs::write(repo.join("src/lib.rs"), format!("{prelude}#[test]\nfn untouched() {{ let raw = 1; let _borrow = &raw; }}\n#[test]\nfn owned_new() {{}}\n")).unwrap();
            if mixed {
                // Valid Rust escape, outside the JSON string subset the
                // static module-path adapter can currently classify.
                std::fs::write(repo.join("src/uncertain.rs"), "#[path = \"\\u{0061}.rs\"] mod nested;\n").unwrap();
            }
            fixture_commit_as(&repo, "new test");
            env.set_current_dir(&repo);
            let cargo = repo.join("target/fake-cargo");
            std::fs::create_dir_all(cargo.parent().unwrap()).unwrap();
            fake_cargo(&cargo, &format!(r#"python3 - "$@" <<'PY'
from pathlib import Path
import sys
p = Path('target/attempts')
n = int(p.read_text()) + 1 if p.exists() else 1
p.write_text(str(n))
selection = sys.argv[sys.argv.index('-E') + 1] if '-E' in sys.argv else 'untouched opaque'
retries = sys.argv[sys.argv.index('--retries') + 1] if '--retries' in sys.argv else None
with Path('target/retries').open('a') as output:
    output.write(str(retries) + '\n')
names = ['owned_new'] + (['untouched'] if 'untouched' in selection else [])
if 'opaque' in selection:
    names.append('uncertain::nested::opaque')
with Path('target/executed').open('a') as output:
    output.write(','.join(names) + '\n')
if {seeded_failure} and n == 1:
    if retries == '0':
        print('        FAIL [ 0.01s] (1/1) fixture owned_new')
        print('     Summary [ 0.01s] 1 test run: 0 passed, 1 failed')
        raise SystemExit(1)
    # Emulate a project profile that retries and hides a failed invocation.
    n += 1
    p.write_text(str(n))
    print('   FLAKY 2/2 [ 0.01s] (1/1) fixture owned_new')
for name in names:
    print(f'        PASS [ 0.01s] (1/{{len(names)}}) fixture {{name}}')
print(f'     Summary [ 0.01s] {{len(names)}} tests run: {{len(names)}} passed, 0 skipped')
PY"#, seeded_failure = if seeded_failure { "True" } else { "False" }));
            let args = ["nextest", "run", "-p", "fixture", "--lib", "-E", "test(owned_new) | test(untouched)"].map(str::to_owned);
            let result = execute_at(&root, &args, &repo, &cargo);
            if seeded_failure {
                assert!(result.is_err());
                assert_eq!(std::fs::read_to_string(repo.join("target/attempts")).unwrap(), "1");
                assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
            } else {
                result.unwrap();
                assert_eq!(std::fs::read_to_string(repo.join("target/attempts")).unwrap(), "1");
                let path = test_receipt_path(&root, &repo.canonicalize().unwrap(), &fixture_head(&repo), &targeted_test(&args).unwrap());
                let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                assert_eq!(receipt["test"]["stability"]["consecutive_passes"], 1);
                assert_eq!(receipt["test"]["stability"]["tests"][0]["name"], "owned_new");
                assert_eq!(receipt["test"]["count"], if mixed { 3 } else { 2 });
                assert_eq!(receipt["test"]["widened"].is_object(), mixed);
                assert_eq!(std::fs::read_to_string(repo.join("target/retries")).unwrap().lines().collect::<Vec<_>>(), vec!["0"; 1]);
                let executed = std::fs::read_to_string(repo.join("target/executed")).unwrap();
                assert_eq!(executed.lines().filter(|line| line.split(',').any(|name| name == "untouched")).count(), 1);
                let script = std::fs::read_to_string(&cargo).unwrap().replace("if False and", "if True and");
                std::fs::write(&cargo, script).unwrap();
                std::fs::write(repo.join("target/attempts"), "0").unwrap();
                let mut overlap = args.clone();
                overlap[6] = "test(owned_new) & test(owned_new)".into();
                assert!(execute_at(&root, &overlap, &repo, &cargo).is_err());
                assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn rust_scope_receipt_table_cas_31eb() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let root = env.home().join("project/.cas");
        for (row, known, unknown, selector) in [
            ("R1", Some("src/lib.rs"), None, "fixture"),
            ("R2", Some("tests/native.rs"), None, "fixture"),
            ("R3", None, Some("tests/uncertain.rs"), "fixture"),
            ("R4", Some("src/lib.rs"), Some("src/uncertain.rs"), "fixture"),
            ("R5", Some("src/lib.rs"), Some("tests/uncertain.rs"), "fixture"),
            ("R6", None, Some("src/uncertain.rs"), "fixture"),
            ("R7", None, Some("tests/uncertain.rs"), "fixture@0.1.0"),
        ] {
            let repo = root.join(format!("worktrees/{row}"));
            fixture_commit(&repo);
            for dir in ["src/fixtures", "tests/fixtures"] { std::fs::create_dir_all(repo.join(dir)).unwrap(); }
            let mut manifest = "[package]\nname='fixture'\nversion='0.1.0'\nautotests=false\n".to_string();
            if known == Some("tests/native.rs") { manifest.push_str("[[test]]\nname='native'\npath='tests/native.rs'\n"); }
            if unknown == Some("tests/uncertain.rs") { manifest.push_str("[[test]]\nname='uncertain'\npath='tests/uncertain.rs'\n"); }
            std::fs::write(repo.join("Cargo.toml"), manifest).unwrap();
            let prelude = if unknown == Some("src/uncertain.rs") { "mod uncertain;\n" } else { "" };
            std::fs::write(repo.join("src/lib.rs"), prelude).unwrap();
            if let Some(path) = known { std::fs::write(repo.join(path), format!("{prelude}#[test]\nfn known() {{ let before = 0; }}\n")).unwrap(); }
            if let Some(path) = unknown {
                std::fs::write(repo.join(path), "#[path = \"fixtures/a.rs\"] mod nested;\n").unwrap();
                std::fs::write(repo.join(path).parent().unwrap().join("fixtures/a.rs"), "#[test]\nfn opaque() {}\n").unwrap();
            }
            fixture_commit_as(&repo, "base");
            let base = fixture_head(&repo);
            git(&repo, &["update-ref", "refs/remotes/origin/main", &base]).unwrap();
            if let Some(path) = known { std::fs::write(repo.join(path), format!("{prelude}#[test]\nfn known() {{}}\n")).unwrap(); }
            if let Some(path) = unknown { std::fs::write(repo.join(path), "#[path = \"fixtures/\\u{0061}.rs\"] mod nested;\n").unwrap(); }
            fixture_commit_as(&repo, "delivery");
            env.set_current_dir(&repo);
            let cargo = repo.join("target/fake-cargo");
            std::fs::create_dir_all(cargo.parent().unwrap()).unwrap();
            let known_binary = if known == Some("tests/native.rs") { "fixture::native" } else { "fixture" };
            let unknown_binary = if unknown == Some("tests/uncertain.rs") { "fixture::uncertain" } else { "fixture" };
            let unknown_name = if unknown == Some("tests/uncertain.rs") { "nested::opaque" } else { "uncertain::nested::opaque" };
            fake_cargo(&cargo, &format!(r#"python3 - "$@" <<'PY'
import sys
from pathlib import Path
args = sys.argv[1:]
assert args[args.index('-p') + 1] == {selector:?}
assert args[args.index('--retries') + 1] == '0'
wide = '-E' not in args
names = []
if {has_known} and (wide or 'known' in args[args.index('-E') + 1]):
    names.append(({known_binary:?}, 'known'))
if {has_unknown} and wide:
    names.append(({unknown_binary:?}, {unknown_name:?}))
with Path('target/executed').open('a') as out:
    for binary, name in names:
        out.write(name + '\n')
for index, (binary, name) in enumerate(names, 1):
    print(f'        PASS [ 0.01s] ({{index}}/{{len(names)}}) {{binary}} {{name}}')
print(f'     Summary [ 0.01s] {{len(names)}} tests run: {{len(names)}} passed, 0 skipped')
PY"#, has_known=if known.is_some() { "True" } else { "False" }, has_unknown=if unknown.is_some() { "True" } else { "False" }));
            let mut args = vec!["nextest".into(), "run".into(), "-p".into(), selector.into()];
            if known == Some("tests/native.rs") { args.extend(["--test".into(), "native".into()]); }
            else { args.push("--lib".into()); }
            args.extend(["-E".into(), "test(known)".into()]);
            execute_at(&root, &args, &repo, &cargo).unwrap();
            let head = fixture_head(&repo);
            let path = test_receipt_path(&root, &repo.canonicalize().unwrap(), &head, &targeted_test(&args).unwrap());
            let record: CheckReceipt = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let receipt = record.test.unwrap();
            assert_eq!(receipt.stability.is_some(), known.is_some(), "{row}");
            if let Some(proof) = receipt.stability { assert_eq!(proof.consecutive_passes, 1, "{row}"); }
            assert_eq!(receipt.widened.is_some(), unknown.is_some(), "{row}");
            if let Some(proof) = receipt.widened { assert_eq!(proof.scope, widened::Scope::Crate("fixture".into()), "{row}"); }
            let executed = std::fs::read_to_string(repo.join("target/executed")).unwrap();
            assert_eq!(executed.lines().filter(|name| *name == "known").count(), if known.is_some() { 1 } else { 0 }, "{row}");
            assert_eq!(executed.lines().filter(|name| name.ends_with("opaque")).count(), usize::from(unknown.is_some()), "{row}");
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recycle_cleans_detached_capped_run_and_reports_real_lease_holder_cas_9f7b() {
        use std::time::{Duration, Instant};
        const NAME: &str = "factory_worker_check::tests::recycle_cleans_detached_capped_run_and_reports_real_lease_holder_cas_9f7b";
        const CHILD: &str = "CAS_9F7B_RUNNER";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let repo = root.join("worktrees/respawn-worker");
            let mut env = crate::test_support::TestEnvGuard::new();
            env.set_current_dir(&repo);
            let id = std::fs::read_to_string(root.join("run-id")).unwrap();
            let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(respawn)"].map(str::to_owned);
            let result = crate::factory_worker_runs::monitor(&root, &id, || {
                execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None)
            });
            assert!(result.is_err(), "recycle must interrupt the owned build");
            return;
        }
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let repo = root.join("worktrees/respawn-worker");
        fixture_commit(&repo);
        env.set_current_dir(&repo);
        fake_cargo(&root.join("cargo"), r#"exec python3 -c '
import os, pathlib, subprocess
root = pathlib.Path.cwd().parent.parent
if (root / "retry").exists():
    print("     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped", flush=True)
else:
    child = subprocess.Popen(["sleep", "120"], close_fds=False)
    marker = root / "pids.ready"
    marker.write_text(f"{os.getpid()} {child.pid} {os.getpgid(os.getppid())}")
    marker.replace(root / "pids")
    child.wait()
'"#);
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut worker = cas_types::Agent::new_with_role("respawn-id".into(), "respawn-worker".into(), cas_types::AgentRole::Worker);
        worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        worker.metadata.insert("clone_path".into(), repo.display().to_string());
        agents.register(&worker).unwrap();
        let log = root.join("run.log");
        std::fs::write(&log, "").unwrap();
        let id = crate::factory_worker_runs::register(&root, &repo, &log, chrono::Utc::now()).unwrap().unwrap();
        std::fs::write(root.join("run-id"), &id).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD, &root).env_remove("VERIFIED_TEST_LOG");
        struct Owned {
            child: std::process::Child,
            marker: PathBuf,
        }
        impl Drop for Owned {
            fn drop(&mut self) {
                if let Ok(text) = std::fs::read_to_string(&self.marker) {
                    let pids: Vec<i32> = text.split_whitespace().map(|pid| pid.parse().unwrap()).collect();
                    // Only groups created by this fixture; never a host name scan.
                    for group in [pids[0], pids[2]] { unsafe { libc::killpg(group, libc::SIGKILL); } }
                }
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        let mut owned = Owned { child: spawn_detached(command).unwrap(), marker: root.join("pids") };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !owned.marker.exists() && Instant::now() < deadline {
            assert!(owned.child.try_wait().unwrap().is_none(), "detached producer exited before Cargo");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pids: Vec<u32> = std::fs::read_to_string(&owned.marker).unwrap().split_whitespace().map(|pid| pid.parse().unwrap()).collect();
        let refusal = crate::factory_target_cache::owner::for_retirement(&root, &repo).err().expect("active build holds its target");
        assert_eq!(refusal.kind(), std::io::ErrorKind::WouldBlock);
        #[cfg(target_os = "linux")]
        {
            assert!(refusal.to_string().contains(&pids[0].to_string()), "{refusal}");
            assert!(!refusal.to_string().contains(&std::process::id().to_string()), "contender named as holder: {refusal}");
        }
        let mut app = crate::ui::factory::FactoryApp::for_test_at(root.clone());
        let pty = cas_mux::Pty::spawn("respawn-worker", cas_mux::PtyConfig {
            command: "sleep".into(), args: vec!["120".into()], cwd: Some(repo.clone()),
            env: vec![], env_remove: vec![], rows: 24, cols: 80,
        }).unwrap();
        app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty("respawn-worker", cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Codex).unwrap());
        app.shutdown_worker_for_recycle("respawn-worker").await.unwrap();
        assert!(!worker_group_has_live_members(pids[0] as i32), "Cargo descendants survived recycle");
        assert!(!worker_group_has_live_members(pids[2] as i32), "guard survived recycle");
        assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
        let run: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("worker-runs").join(format!("{id}.json"))).unwrap()).unwrap();
        assert!(run["finished_at"].is_string());
        assert_eq!(run["exit_code"], 1);
        std::fs::write(root.join("retry"), "").unwrap();
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(respawn)"].map(str::to_owned);
        execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn term_to_worker_check_parent_cleans_cargo_descendants() {
        use std::time::{Duration, Instant};

        const NAME: &str = "factory_worker_check::tests::term_to_worker_check_parent_cleans_cargo_descendants";
        const FIXTURE: &str = "CAS_WORKER_TERM_PARENT_FIXTURE";
        if let Some(root) = std::env::var_os(FIXTURE) {
            let root = PathBuf::from(root);
            let repo = root.join("worktrees/cancel-worker");
            let mut env = crate::test_support::TestEnvGuard::new();
            env.set_current_dir(&repo);
            let id = std::fs::read_to_string(root.join("run-id")).unwrap();
            let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(cancel)"].map(str::to_owned);
            let result = crate::factory_worker_runs::monitor(&root, &id, || {
                execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None)
            });
            assert!(result.is_err());
            std::process::exit(1);
        }

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let repo = root.join("worktrees/cancel-worker");
        fixture_commit(&repo);
        env.set_current_dir(&repo);
        fake_cargo(&root.join("cargo"), r#"exec python3 -c '
import os, pathlib, subprocess
root = pathlib.Path.cwd().parent.parent
if (root / "retry").exists():
    print("     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped", flush=True)
else:
    child = subprocess.Popen(["sleep", "120"], close_fds=False)
    marker = root / "pids.ready"
    marker.write_text(f"{os.getpid()} {child.pid} {os.getpgid(os.getppid())}")
    marker.replace(root / "pids")
    child.wait()
'"#);
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut worker = cas_types::Agent::new_with_role("cancel-id".into(), "cancel-worker".into(), cas_types::AgentRole::Worker);
        worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        worker.metadata.insert("clone_path".into(), repo.display().to_string());
        agents.register(&worker).unwrap();
        let log = root.join("run.log");
        std::fs::write(&log, "").unwrap();
        let id = crate::factory_worker_runs::register(&root, &repo, &log, chrono::Utc::now()).unwrap().unwrap();
        std::fs::write(root.join("run-id"), &id).unwrap();
        let launcher = root.join("producer");
        fake_cargo(&launcher, r#"exec "$CAS_WORKER_TERM_TEST_EXE" --exact "$CAS_WORKER_TERM_TEST_NAME" --nocapture --test-threads=1"#);
        let args = ["-p", "cas", "--lib"].map(str::to_owned);
        let mut command = detached_runner_command_with_run(&launcher, &root, &args, None, Some(&id), &[]);
        command.env(FIXTURE, &root)
            .env("CAS_WORKER_TERM_TEST_EXE", std::env::current_exe().unwrap())
            .env("CAS_WORKER_TERM_TEST_NAME", NAME)
            .env_remove("VERIFIED_TEST_LOG");
        struct Owned {
            child: std::process::Child,
            marker: PathBuf,
            cleanup_groups: bool,
        }
        impl Drop for Owned {
            fn drop(&mut self) {
                if self.cleanup_groups && let Ok(text) = std::fs::read_to_string(&self.marker) {
                    let pids: Vec<i32> = text.split_whitespace().map(|pid| pid.parse().unwrap()).collect();
                    for group in [pids[0], pids[2]] { unsafe { libc::killpg(group, libc::SIGKILL); } }
                }
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        let mut owned = Owned { child: spawn_detached(command).unwrap(), marker: root.join("pids"), cleanup_groups: true };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !owned.marker.exists() && Instant::now() < deadline {
            assert!(owned.child.try_wait().unwrap().is_none());
            std::thread::sleep(Duration::from_millis(20));
        }
        let pids: Vec<i32> = std::fs::read_to_string(&owned.marker).unwrap().split_whitespace().map(|pid| pid.parse().unwrap()).collect();
        assert!(try_lock_lane(&root, &repo).unwrap().is_none());
        assert_eq!(crate::factory_target_cache::owner::for_retirement(&root, &repo).err().unwrap().kind(), std::io::ErrorKind::WouldBlock);
        // The returned session leader is exactly the PID execute_detached prints.
        assert_eq!(unsafe { libc::kill(owned.child.id() as i32, libc::SIGTERM) }, 0);
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = owned.child.try_wait().unwrap() { break status; }
            assert!(Instant::now() < deadline, "detached cancellation did not drain");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(1));
        assert!(!worker_group_has_live_members(pids[0]));
        assert!(!worker_group_has_live_members(pids[2]));
        owned.cleanup_groups = false;
        assert!(try_lock_lane(&root, &repo).unwrap().is_some());
        assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
        let run: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("worker-runs").join(format!("{id}.json"))).unwrap()).unwrap();
        assert!(run["finished_at"].is_string());
        assert_eq!(run["exit_code"], 1);
        std::fs::write(root.join("retry"), "").unwrap();
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(cancel)"].map(str::to_owned);
        execute_at_with_scope(&root, &args, &repo, &root.join("cargo"), None, None).unwrap();
    }

    #[cfg(unix)]
    fn capacity_test_root(base: &Path, cap: usize) -> PathBuf {
        let root = base.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!("[factory]\nmax_concurrent_builders={cap}\n"),
        )
        .unwrap();
        crate::store::open_agent_store(&root).unwrap().init().unwrap();
        crate::store::open_task_store(&root).unwrap().init().unwrap();
        root
    }

    #[cfg(unix)]
    fn register_capacity_worker(
        root: &Path,
        worker_id: &str,
        worker_name: &str,
        task_id: &str,
        priority: cas_types::Priority,
        checkout: &Path,
    ) {
        use crate::store::{open_agent_store, open_task_store};
        use cas_types::{Agent, AgentRole, Task, TaskStatus};

        let agents = open_agent_store(root).unwrap();
        let tasks = open_task_store(root).unwrap();
        let mut agent = Agent::new_with_role(
            worker_id.into(),
            worker_name.into(),
            AgentRole::Worker,
        );
        agent.factory_session = Some(format!("session-{worker_name}"));
        agent
            .metadata
            .insert("clone_path".into(), checkout.display().to_string());
        agents.register(&agent).unwrap();
        let mut task = Task::new(task_id.into(), "wait for a builder slot".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker_name.into());
        task.priority = priority;
        tasks.add(&task).unwrap();
        agents
            .try_claim(task_id, worker_id, 3600, Some("working"))
            .unwrap();
    }

    /// cas-c53a: on btrfs and overlayfs `/proc/locks` can name a different
    /// device than `stat`; a held FLOCK on the lane file's inode is still busy.
    #[cfg(target_os = "linux")]
    #[test]
    fn lane_lock_on_another_device_number_is_still_busy_cas_c53a() {
        let locks = "1: FLOCK  ADVISORY  WRITE 4242 00:3e:918273 0 EOF\n\
                     2: -> FLOCK  ADVISORY  WRITE 4343 00:2f:555 0 EOF\n";
        assert!(super::flock_held_on_inode(locks, 918_273));
        assert!(!super::flock_held_on_inode(locks, 555), "a waiter does not hold the lock");
    }

    #[cfg(unix)]
    #[test]
    fn supervisor_receipt_retry_reports_the_lane_holder_cas_ce10() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_SESSION_ID", "receipt-supervisor");
        let root = crate::store::init_cas_dir(env.home()).unwrap();
        let repo = root.join("worktrees/worker");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = 'widget'\nversion = '0.1.0'\n",
        ).unwrap();
        fixture_commit(&repo);
        let repo = repo.canonicalize().unwrap();
        let head = fixture_head(&repo);

        let agents = crate::store::open_agent_store(&root).unwrap();
        for (id, name, role) in [
            ("receipt-worker", "worker", cas_types::AgentRole::Worker),
            ("receipt-supervisor", "supervisor", cas_types::AgentRole::Supervisor),
        ] {
            agents
                .register(&cas_types::Agent::new_with_role(id.into(), name.into(), role))
                .unwrap();
        }
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = cas_types::Task::new("cas-ce10".into(), "Record a test receipt".into());
        task.assignee = Some("worker".into());
        tasks.add(&task).unwrap();

        let log = env.home().join("selected.log");
        std::fs::write(&log, "Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n").unwrap();
        let evidence = serde_json::json!({
            "head": head, "repo": repo, "log_path": log, "exit_code": 0,
            "cargo_args": ["nextest", "run", "-p", "widget", "--lib", "-E", "test(gear)"],
        }).to_string();
        let core = crate::mcp::CasCore::for_cli(root.clone());
        let record = || record_supervisor_test(&core, &task.id, &evidence);

        for expected in [
            Some(LaneLockKind::SupervisorReceipt),
            Some(LaneLockKind::CappedRun),
            None,
        ] {
            let _held = match expected {
                Some(LaneLockKind::SupervisorReceipt) => {
                    lock_supervisor_receipt_lane(&root, &repo).unwrap()
                }
                Some(LaneLockKind::CappedRun) => {
                    try_lock_lane_with_command(&root, &repo, "cargo check -p widget")
                        .unwrap()
                        .unwrap()
                }
                None => try_lock_lane(&root, &repo).unwrap().unwrap(),
            };
            let error = record().unwrap_err();
            let busy = error
                .downcast_ref::<LaneLockBusy>()
                .expect("receipt must be refused by the lane lock");
            assert_eq!(busy.0.as_ref().expect("held lane metadata").kind, expected);
            assert!(passing_test_packages(&root, &repo, &head).is_empty());
        }

        record().unwrap();
        assert_eq!(passing_test_packages(&root, &repo, &head), ["widget"]);
    }

    #[cfg(unix)]
    #[test]
    fn worker_check_lane_refusal_reports_live_and_stale_owner() {
        let _env = crate::test_support::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_BUILD_GUARD",
            "off",
        )]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[factory]\nmax_concurrent_builders=1\n",
        )
        .unwrap();
        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "exit 0");
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(waiting)"]
            .map(str::to_string);

        let path = lane_lock_path(&root, &repo).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lock = lock_file(&path).unwrap();
        lock.lock_exclusive().unwrap();
        let started = chrono::Utc::now() - chrono::Duration::seconds(210);
        std::fs::write(
            &path,
            serde_json::json!({
                "pid": std::process::id(),
                "command": "cargo nextest run -p cas --lib -E test(waiting)",
                "started_at": started.to_rfc3339(),
            })
            .to_string(),
        )
        .unwrap();

        let live = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();
        assert!(live.contains(&format!("pid {}", std::process::id())), "{live}");
        assert!(
            live.contains("cargo nextest run -p cas --lib -E test(waiting)"),
            "{live}"
        );

        std::fs::write(
            &path,
            serde_json::json!({
                "pid": u32::MAX,
                "command": "cargo nextest run -p cas --lib -E test(waiting)",
                "started_at": started.to_rfc3339(),
            })
            .to_string(),
        )
        .unwrap();
        let stale = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();

        assert!(
            stale.contains("cargo nextest run -p cas --lib -E test(waiting)"),
            "{stale}"
        );
        FileExt::unlock(&lock).unwrap();
        let acquired = try_lock_lane_with_command(
            &root,
            &repo,
            "cargo nextest run -p cas --lib -E test(waiting)",
        )
        .unwrap()
        .unwrap();
        let stale = acquired.stale_holder.as_ref().unwrap();
        assert_eq!(stale.pid, u32::MAX);

        drop(acquired);
        drop(lock);
    }

    /// cas-3d04: Codex SIGKILLs the calling shell's process group when an
    /// exec_command shell exits, so the detached runner must lead its own
    /// session (and therefore its own process group).
    #[cfg(unix)]
    #[test]
    fn detached_runner_leads_its_own_session_outside_the_callers_group() {
        // Own the process holding the capture pipe, with no shell descendant.
        let mut command = Command::new("sleep");
        command.arg("5");
        let mut child = spawn_detached(command).unwrap();
        let pid = child.id() as libc::pid_t;
        // SAFETY: plain process-id queries on our own live child.
        let (sid, pgid, caller_pgid) = unsafe { (libc::getsid(pid), libc::getpgid(pid), libc::getpgrp()) };
        child.kill().expect("kill the owned detached fixture");
        child.wait().expect("reap the fixture and close its output descriptors");
        assert_eq!(sid, pid, "detached runner must be a session leader");
        assert_eq!(pgid, pid, "detached runner must lead its own process group");
        assert_ne!(pgid, caller_pgid, "a kill of the caller's group must not reach it");
    }

    /// cas-6591: the detached log ends with the runner's exit status, so a
    /// refused run cannot pass for one still in progress.
    #[cfg(unix)]
    #[test]
    fn detached_runner_log_ends_with_the_runner_exit_code() {
        // `false` stands in for a runner that refuses: it exits 1.
        let args = vec!["-p".to_string(), "cas".into(), "--lib".into()];
        let output = detached_runner_command(Path::new("false"), Path::new("/cas-root"), &args, None)
            .output()
            .unwrap();
        let log = String::from_utf8(output.stdout).unwrap();
        assert_eq!(log, "worker-check: EXIT 1\n");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn worker_test_logs_stay_in_receipt_directory_for_checkout_redirect_and_tty() {
        const NAME: &str = "factory_worker_check::tests::worker_test_logs_stay_in_receipt_directory_for_checkout_redirect_and_tty";
        const CHILD: &str = "CAS_WORKER_REDIRECTED_LOG_FIXTURE";
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_owned);
        if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
            execute_at(&root, &args, &std::env::current_dir().unwrap(), &root.join("cargo")).unwrap();
            return;
        }

        use std::io::IsTerminal;
        use std::os::fd::FromRawFd;

        for stdout_is_tty in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap().join(".cas");
            let repo = root.join("worktrees/worker");
            fixture_commit(&repo);
            std::fs::write(repo.join(".git/info/exclude"), "/.cas.log\n").unwrap();
            fake_cargo(&root.join("cargo"), "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'");

            let mut drain = None;
            let stdout = if stdout_is_tty {
                let (mut master, mut slave) = (-1, -1);
                // SAFETY: openpty initializes two owned descriptors on success.
                assert_eq!(unsafe {
                    libc::openpty(&mut master, &mut slave, std::ptr::null_mut(),
                        std::ptr::null_mut(), std::ptr::null_mut())
                }, 0, "{}", std::io::Error::last_os_error());
                let (mut master, slave) = unsafe {
                    (File::from_raw_fd(master), File::from_raw_fd(slave))
                };
                assert!(slave.is_terminal());
                drain = Some(std::thread::spawn(move || {
                    let _ = std::io::copy(&mut master, &mut std::io::sink());
                }));
                slave
            } else {
                File::create(repo.join(".cas.log")).unwrap()
            };
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .current_dir(&repo)
                .env(CHILD, &root)
                .env("CAS_FACTORY_BUILD_GUARD", "off")
                .env("CAS_FACTORY_DISABLE_TARGET_SEED", "1")
                .stdout(stdout)
                .output().unwrap();
            if let Some(drain) = drain {
                drain.join().unwrap();
            }
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

            let head = clean_head(&repo).unwrap();
            let receipt = test_receipt_path(&root, &repo, &head, &targeted_test(&args).unwrap());
            let record: CheckReceipt = serde_json::from_slice(&std::fs::read(&receipt).unwrap()).unwrap();
            let selected = record.test.unwrap().selected_log.unwrap();
            assert_eq!(selected.parent().unwrap(), receipt.parent().unwrap().join("logs"));
            assert!(selected.is_file());
        }
    }

    #[cfg(unix)]
    #[test]
    fn worker_proofs_include_fixed_guards_before_an_unrelated_filter() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        // Keep the real lease above the wrapper's log FD 3, so that log
        // descriptor cannot accidentally satisfy the inherited-lease check.
        let _reserved_fds: Vec<_> = (0..16).map(|_| std::fs::File::open("/dev/null").unwrap()).collect();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::create_dir(repo.join("scripts")).unwrap();
        std::fs::create_dir(repo.join("cas-cli")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[workspace]\nmembers = [\"cas-cli\"]\n").unwrap();
        std::fs::write(repo.join("cas-cli/Cargo.toml"), "[package]\nname = \"cas\"\n[[test]]\nname = \"integration_factory\"\npath = \"factory.rs\"\n").unwrap();
        std::fs::write(repo.join("cas-cli/factory.rs"), "// fixture\n").unwrap();
        for (name, source) in [
            ("check-test-shape.py", include_str!("../../scripts/check-test-shape.py")),
            ("rust_test_source.py", include_str!("../../scripts/rust_test_source.py")),
        ] {
            std::fs::write(repo.join("scripts").join(name), source).unwrap();
        }
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "guard fixture"]).unwrap();
        let fake = dir.path().join("cargo");
        fake_cargo(&fake, r#"if [ -d /proc/self/fd ]; then
    [ -e "/proc/self/fd/$CAS_TARGET_LEASE_FD" ] || exit 11
fi
[ -z "${CAS_GATE_AUDIT_SELECT_OUT:-}" ] || printf 0 > "$CAS_GATE_AUDIT_SELECT_OUT"
printf '%s\n' "$*" >> target/invocations
printf '\033[32m     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\033[0m\n'"#);
        let scope = dir.path().join("scope");
        fake_scope(&scope, r#"while [ "$1" != -- ]; do shift; done
shift
exec "$@" > target/raw.log 2>&1"#);
        let args = ["nextest", "run", "-p", "cas", "--test", "integration_factory", "-E", "test(unrelated)"].map(str::to_string);
        execute_at_with_scope(&root, &args, &repo, &fake, Some(&scope), None).unwrap();
        let invocations = std::fs::read_to_string(repo.join("target/invocations")).unwrap();
        assert!(invocations.contains("test_support::lib_test_process_env_mutation_is_isolated"), "{invocations}");
        assert!(invocations.contains("serialized_factory_fields_have_registry_entries_cas_f7b9"), "{invocations}");
        assert!(invocations.lines().last().unwrap().ends_with("test(unrelated)"), "{invocations}");
        assert_eq!(invocations.lines().count(), 2);
        assert!(invocations.lines().next().unwrap().contains("delivery_touches_audited_site"), "{invocations}");
        assert!(!invocations.contains("test(gates::registry_tests)"), "probe answered 0: {invocations}");
        // cas-70b8: consume the ordinary runner's capture, without extracting
        // or rewriting its bytes, through the supervisor receipt handler.
        let head = fixture_head(&repo);
        let receipt_path = test_receipt_path(&root, &repo.canonicalize().unwrap(), &head, &targeted_test(&args).unwrap());
        let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
        let selected = PathBuf::from(receipt["test"]["selected_log"].as_str().expect("runner must expose its selected-test log"));
        assert_eq!(std::fs::read(&selected).unwrap(), b"\x1b[32m     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\x1b[0m\n");
        assert!(passing_test_receipts(&root, &repo, &head)[0].contains(selected.to_str().unwrap()));
        let raw = repo.join("target/raw.log");
        assert_eq!(std::fs::read_to_string(&raw).unwrap().matches("Summary [").count(), 2);
        let agents = crate::store::open_agent_store(&root).unwrap();
        agents.init().unwrap();
        for (id, name, role) in [
            ("worker-id", "worker", cas_types::AgentRole::Worker),
            ("supervisor-id", "supervisor", cas_types::AgentRole::Supervisor),
        ] {
            agents.register(&cas_types::Agent::new_with_role(id.into(), name.into(), role)).unwrap();
        }
        let tasks = crate::store::open_task_store(&root).unwrap();
        tasks.init().unwrap();
        let mut task = cas_types::Task::new("cas-70b8".into(), "selected log".into());
        task.assignee = Some("worker".into());
        tasks.add(&task).unwrap();
        env.set("CAS_SESSION_ID", "supervisor-id");
        let mut evidence = serde_json::json!({"head": head, "repo": repo.canonicalize().unwrap(), "cargo_args": args, "log_path": raw, "exit_code": 0});
        let request = dir.path().join("request.json");
        std::fs::write(&request, evidence.to_string()).unwrap();
        assert!(record_supervisor_test_from_cli(&root, "cas-70b8", &request).is_err(), "combined guard evidence must remain inadmissible");
        evidence["log_path"] = serde_json::json!(&selected);
        std::fs::write(&request, evidence.to_string()).unwrap();
        record_supervisor_test_from_cli(&root, "cas-70b8", &request).unwrap();
        assert_eq!(passing_test_packages(&root, &repo, &head), vec!["cas"]);

        // Use actual registered gate identities in the admission fixture;
        // bracket syntax alone must never authorize prose assertions.
        std::fs::create_dir(repo.join("cas-cli/src")).unwrap();
        std::fs::create_dir(repo.join("cas-cli/tests")).unwrap();
        let declarations = ["G-59", "G-86"].map(|code| {
            let gate = crate::gates::find(code).unwrap();
            format!("// gate[{} {} integrity]: Fixture gate\n", gate.code, gate.stage)
        }).join("");
        std::fs::write(repo.join("cas-cli/src/receipt.rs"), declarations).unwrap();
        for (token, admitted) in [
            ("[G-59]", true),
            ("[G-86]", true),
            ("[G-999]", false),
            ("[delivery rejected]", false),
            ("[G-59] delivery rejected", false),
        ] {
            std::fs::write(repo.join("cas-cli/tests/receipt.rs"), format!(
                "#[test] fn receipt() {{ assert!(error.contains({token:?})); }}\n"
            )).unwrap();
            fixture_commit_as(&repo, "gate token admission");
            std::fs::remove_file(repo.join("target/invocations")).ok();
            let result = execute_at(&root, &args, &repo, &fake);
            assert_eq!(result.is_ok(), admitted, "token={token}: {result:?}");
            assert_eq!(repo.join("target/invocations").exists(), admitted);
            assert_eq!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty(), !admitted);
        }
        std::fs::remove_file(repo.join("cas-cli/tests/receipt.rs")).unwrap();
        fixture_commit_as(&repo, "remove admission probe");
        fake_cargo(&fake, r#"[ -z "${CAS_GATE_AUDIT_SELECT_OUT:-}" ] || printf 0 > "$CAS_GATE_AUDIT_SELECT_OUT"
case "$*" in
    *test_support::*) printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n' ;;
    *) printf '     Summary [ 0.01s] 0 tests run: 0 passed, 0 skipped\n' ;;
esac"#);
        assert!(execute_at(&root, &args, &repo, &fake).is_err(), "passing guards cannot hide an empty requested selection");
        assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
        // cas-2517 (cas-c95b): gates::registry_tests is absent on an old base,
        // so only the union's other term runs; its nonzero count is no PASS.
        fake_cargo(&fake, r#"[ -z "${CAS_GATE_AUDIT_SELECT_OUT:-}" ] || printf 0 > "$CAS_GATE_AUDIT_SELECT_OUT"
printf '        PASS [ 0.01s] (1/1) cas::integration_factory codex_trust::tests::spawn\n'
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#);
        let empty_term = "test(gates::registry_tests)";
        let mut union = args.clone();
        union[7] = ["test(codex_trust::tests::)", empty_term].join(" | ");
        let error = format!("{:#}", execute_at(&root, &union, &repo, &fake).unwrap_err());
        assert!(error.contains("EMPTY_FILTER_TERM") && error.contains(empty_term), "{error}");
        assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
        let captures = || std::fs::read_dir(selected.parent().unwrap()).unwrap()
            .map(|entry| entry.unwrap().path()).collect::<BTreeSet<_>>();
        let before_guard_failure = captures();
        fake_cargo(&fake, r#"printf '%s\n' "$*" > target/failed-guard
printf '     Summary [ 0.01s] 0 tests run: 0 passed, 0 skipped\n'"#);
        assert!(execute_at(&root, &args, &repo, &fake).is_err(), "guard execution itself must be nonzero");
        let after_guard_failure = captures();
        let new_captures = after_guard_failure.difference(&before_guard_failure).collect::<Vec<_>>();
        assert_eq!(new_captures.len(), 1, "every attempt needs a separate capture");
        assert!(std::fs::read(new_captures[0]).unwrap().is_empty(), "a refused guard must not populate selected output");
        assert_eq!(std::fs::read(&selected).unwrap(), b"\x1b[32m     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\x1b[0m\n", "failed retries must preserve earlier capture bytes");
        // pin: the failing external invocation must be the fixed guard selection.
        assert!(std::fs::read_to_string(repo.join("target/failed-guard")).unwrap().contains("test_support::"));
        // cas-19792: cas-978ed's unclassified bool parameter went red only in
        // lane CI. The guard's run of the real selection probe
        // (gates::registry_tests) reads the committed fixture diff; an audited
        // change adds the registry scan to the ordinary guarded run.
        env.set("CAS_TEST_SELECTION_PROBE", std::env::current_exe().unwrap());
        fake_cargo(&fake, r#"if [ -n "${CAS_GATE_AUDIT_SELECT_OUT:-}" ]; then
    "$CAS_TEST_SELECTION_PROBE" --exact gates::registry_tests::delivery_touches_audited_site >/dev/null 2>&1 || exit 12
fi
printf '%s\n' "$*" >> target/invocations
printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n'"#);
        for (path, source, registry) in [
            ("cas-cli/src/notes.rs", "pub fn notes() -> usize { 1 }\n", false),
            ("cas-cli/src/merge.rs",
             "pub fn merge(pushed_proof: bool) -> Result<(), String> { if pushed_proof { return Err(\"x\".into()); } Ok(()) }\n", true),
        ] {
            std::fs::write(repo.join(path), source).unwrap();
            fixture_commit_as(&repo, path);
            std::fs::remove_file(repo.join("target/invocations")).ok();
            execute_at(&root, &args, &repo, &fake).unwrap();
            let invocations = std::fs::read_to_string(repo.join("target/invocations")).unwrap();
            assert_eq!(invocations.lines().nth(1).unwrap().ends_with("test(gates::registry_tests)"), registry, "{path}: {invocations}");
        }
    }

    /// cas-2bdf: merging the moved target into a parked delivery voided its
    /// receipt, because the target's own commits counted as untested change.
    /// Against the target only the merge resolution counts, and a resolution
    /// confined to generated files keeps the receipt.
    #[test]
    fn target_merge_with_generated_resolution_keeps_receipt_cas_2bdf() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n").unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(repo.join("hub-web/dist/app.js"), "base\n").unwrap();
        fixture_commit_as(&repo, "base");
        git(&repo, &["branch", "lane"]).unwrap();
        let origin = dir.path().join("origin.git");
        git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]).unwrap();
        git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]).unwrap();
        git(&repo, &["push", "-q", "origin", "lane"]).unwrap();
        git(&repo, &["checkout", "-qb", "delivery"]).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() { let _ = 1; }\n").unwrap();
        std::fs::write(repo.join("hub-web/dist/app.js"), "mine\n").unwrap();
        fixture_commit_as(&repo, "delivery");
        let receipt_head = fixture_head(&repo);
        record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");
        let identity = stability::Identity::exact("src/lib.rs", "cached");
        let selection = TargetedTest { package: "cas".into(), harness: None, filter: "test(cached)".into() };
        let path = test_receipt_path(&root, &repo.canonicalize().unwrap(), &receipt_head, &selection);
        let mut receipt: CheckReceipt = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        receipt.test.as_mut().unwrap().stability = Some(stability::Proof {
            runner: "nextest".into(), tests: vec![identity.clone()], consecutive_passes: 5, elapsed_ms: 0,
            inactive: Vec::new(),
        });
        std::fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();

        git(&repo, &["checkout", "-q", "lane"]).unwrap();
        std::fs::write(repo.join("src/other.rs"), "pub fn b() {}\n").unwrap();
        std::fs::write(repo.join("hub-web/dist/app.js"), "theirs\n").unwrap();
        fixture_commit_as(&repo, "target moved");
        git(&repo, &["push", "-q", "origin", "lane"]).unwrap();
        git(&repo, &["checkout", "-q", "delivery"]).unwrap();
        // cas-a376: pin the identity. On a runner without one, git refuses the
        // merge before starting it, the resolution commits as a plain commit,
        // and the receipt is voided by the fixture, not the code under test.
        assert!(git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "lane"]).is_err());
        assert!(repo.join(".git/MERGE_HEAD").exists(), "the fixture merge must stop at its conflict");
        std::fs::write(repo.join("hub-web/dist/app.js"), "regenerated\n").unwrap();
        fixture_commit_as(&repo, "merge lane");
        let delivered = fixture_head(&repo);

        assert!(passing_test_receipts(&root, &repo, &delivered).is_empty());
        assert_eq!(PassingTests::new(&root, &repo, &delivered).with_target("lane").receipts().len(), 1);
        assert!(stability::missing(&PassingTests::new(&root, &repo, &delivered).with_target("lane"), &[identity.clone()]).is_empty());

        // A Rust conflict resolved by taking one side whole leaves no
        // resolution diff, but it is still untested code.
        git(&repo, &["checkout", "-q", "lane"]).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() { let _ = 2; }\n").unwrap();
        fixture_commit_as(&repo, "target rewrites the delivered function");
        git(&repo, &["push", "-q", "origin", "lane"]).unwrap();
        git(&repo, &["checkout", "-q", "delivery"]).unwrap();
        git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "-X", "theirs", "lane", "-m", "take theirs"]).unwrap();
        let theirs = fixture_head(&repo);
        assert!(PassingTests::new(&root, &repo, &theirs).with_target("lane").receipts().is_empty());
        assert_eq!(stability::missing(&PassingTests::new(&root, &repo, &theirs).with_target("lane"), &[identity.clone()]), vec![identity]);

        // cas-6d79: any agent can move the shared local target ref. Pointed at
        // an unpublished commit, it must not pass that commit off as target work.
        record_passing_test_for_tests(&root, &repo, &theirs, "cas", "test(cached)");
        git(&repo, &["checkout", "-qb", "smuggle", "lane"]).unwrap();
        std::fs::write(repo.join("src/smuggled.rs"), "pub fn s() {}\n").unwrap();
        fixture_commit_as(&repo, "unpublished change");
        git(&repo, &["branch", "-f", "lane", "smuggle"]).unwrap();
        git(&repo, &["checkout", "-q", "delivery"]).unwrap();
        git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "lane", "-m", "merge moved lane"]).unwrap();
        let smuggled = fixture_head(&repo);
        assert!(PassingTests::new(&root, &repo, &smuggled).with_target("lane").receipts().is_empty());
    }

    #[test]
    fn ancestor_test_receipt_uses_delivered_manifest_after_head_switch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::write(
            repo.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/widget\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("crates/widget/assets")).unwrap();
        std::fs::write(
            repo.join("crates/widget/Cargo.toml"),
            "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(repo.join("crates/widget/assets/theme.brief.md"), "old\n").unwrap();
        fixture_commit_as(&repo, "workspace fixture");
        let receipt_head = fixture_head(&repo);
        record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

        std::fs::write(repo.join("crates/widget/assets/theme.brief.md"), "new\n").unwrap();
        fixture_commit_as(&repo, "delivered asset");
        let delivered_head = fixture_head(&repo);
        std::fs::remove_file(repo.join("crates/widget/Cargo.toml")).unwrap();
        fixture_commit_as(&repo, "later manifest removal");
        let later_head = fixture_head(&repo);
        git(&repo, &["checkout", "--detach", &later_head]).unwrap();
        assert_ne!(fixture_head(&repo), delivered_head, "the worktree must be on a later HEAD");

        assert!(
            passing_test_receipts(&root, &repo, &delivered_head).is_empty(),
            "the delivered tree still has a crate manifest, so its changed asset invalidates the old test receipt"
        );
    }

    #[test]
    fn ancestor_test_receipt_ignores_same_basename_outside_delivered_include_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::create_dir_all(repo.join("crates/widget/src")).unwrap();
        std::fs::write(
            repo.join("crates/widget/Cargo.toml"),
            "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("docs/maintenance")).unwrap();
        std::fs::create_dir_all(repo.join("docs/release")).unwrap();
        std::fs::write(
            repo.join("docs/maintenance/update-managed-files.brief.md"),
            "maintenance\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("docs/release/update-managed-files.brief.md"),
            "release v1\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("crates/widget/src/lib.rs"),
            "const MAINTENANCE: &str = include_str!(\"../../../docs/maintenance/update-managed-files.brief.md\");\n",
        )
        .unwrap();
        fixture_commit_as(&repo, "include fixture");
        let receipt_head = fixture_head(&repo);
        record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

        std::fs::write(
            repo.join("docs/release/update-managed-files.brief.md"),
            "release v2\n",
        )
        .unwrap();
        fixture_commit_as(&repo, "unreferenced same-name asset");
        let delivered_head = fixture_head(&repo);
        std::fs::write(
            repo.join("docs/maintenance/update-managed-files.brief.md"),
            "maintenance v2\n",
        )
        .unwrap();
        fixture_commit_as(&repo, "referenced asset change");
        let referenced_head = fixture_head(&repo);
        assert!(
            passing_test_receipts(&root, &repo, &referenced_head).is_empty(),
            "a change to the exact included repo-relative path invalidates the old test receipt"
        );
        std::fs::write(
            repo.join("crates/widget/src/lib.rs"),
            "const MAINTENANCE: &str = include_str!(\"../../../docs/maintenance/update-managed-files.brief.md\");\nconst RELEASE: &str = include_str!(\"../../../docs/release/update-managed-files.brief.md\");\n",
        )
        .unwrap();
        fixture_commit_as(&repo, "later include change");
        let later_head = fixture_head(&repo);
        git(&repo, &["checkout", "--detach", &later_head]).unwrap();
        assert_ne!(fixture_head(&repo), delivered_head, "the worktree must be on a later HEAD");

        assert_eq!(
            passing_test_receipts(&root, &repo, &delivered_head),
            [format!(
                "test: PASS {receipt_head} cas test(cached) 1 rebound from {receipt_head} to {delivered_head}"
            )],
            "the delivered source refers to a different repo-relative path with the same basename"
        );
    }

    /// GH #2288: cas-e705's five-pass proof was refused at a descendant that
    /// added only the documentation fragments the close gate itself asks for.
    /// A fragment a Rust source names is still an input, and the refusal
    /// names the receipt and the path that voided it.
    #[test]
    fn stability_proof_carries_across_close_doc_fragments_gh_2288() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let write = |path: &str, body: &str| {
            std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
            std::fs::write(repo.join(path), body).unwrap();
        };
        let embedded = "docs/qa/bug-families/embedded.yaml";
        write("cas-cli/Cargo.toml", "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n");
        write("cas-cli/src/lib.rs", &format!("const FAMILY: &str = include_str!(\"../../{embedded}\");\n#[test] fn keeper() {{}}\n"));
        write(embedded, "tasks: [cas-old]\n");
        fixture_commit_as(&repo, "keeper");
        let tested = fixture_head(&repo);
        let keeper = stability::Identity::exact("cas-cli/src/lib.rs", "keeper");
        stability::record(&root, &repo, &tested, stability::Proof {
            runner: "nextest".into(), tests: vec![keeper.clone()], consecutive_passes: 5, elapsed_ms: 0, inactive: Vec::new(),
        }).unwrap();

        write("changelog.d/cas-e705.md", "### Fixed\n\n- Recovery.\n");
        write("docs/product-overview.d/cas-e705.md", "Recovery.\n");
        write("docs/qa/bug-families/historical-g70-error-recovery.yaml", "tasks: [cas-e705]\n");
        fixture_commit_as(&repo, "docs(cas-e705): fragments");
        let documented = fixture_head(&repo);
        assert!(stability::missing(&PassingTests::new(&root, &repo, &documented), &[keeper.clone()]).is_empty());

        write(embedded, "tasks: [cas-new]\n");
        fixture_commit_as(&repo, "docs: embedded family");
        let voided = fixture_head(&repo);
        // A proof at a commit the tip does not descend from never carries.
        git(&repo, &["checkout", "--detach", &tested]).unwrap();
        write("notes.txt", "sibling\n");
        fixture_commit_as(&repo, "sibling");
        let sibling = fixture_head(&repo);
        stability::record(&root, &repo, &sibling, stability::Proof {
            runner: "nextest".into(), tests: vec![keeper.clone()], consecutive_passes: 5, elapsed_ms: 0, inactive: Vec::new(),
        }).unwrap();
        let passing = PassingTests::new(&root, &repo, &voided);
        assert_eq!(stability::missing(&passing, &[keeper.clone()]), [keeper.clone()]);
        let mut refused = vec![(tested, Some(vec![embedded.to_owned()])), (sibling, None)];
        refused.sort();
        assert_eq!(stability::invalidated(&passing, &[keeper]), refused);
    }

    #[test]
    fn ancestor_test_receipt_git_processes_are_bounded_by_close_cas_27f8() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        for index in 0..12 {
            std::fs::write(
                repo.join(format!("src/source-{index}.rs")),
                "const GUIDE: &str = include_str!(\"guide.data\");\n",
            )
            .unwrap();
        }
        fixture_commit_as(&repo, "Rust source candidates");
        let receipt_head = fixture_head(&repo);
        record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

        for index in 0..12 {
            let asset = repo.join(format!("docs/deep/section-{index}/guide.data"));
            std::fs::create_dir_all(asset.parent().unwrap()).unwrap();
            std::fs::write(asset, "guide\n").unwrap();
        }
        fixture_commit_as(&repo, "unreferenced assets");
        let delivered_head = fixture_head(&repo);

        let trace = dir.path().join("git-trace2.jsonl");
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        env.set("GIT_TRACE2_EVENT", &trace);
        let receipts = passing_test_receipts(&root, &repo, &delivered_head);
        drop(env);

        assert_eq!(receipts.len(), 1, "unreferenced files should retain the receipt");
        let starts = std::fs::read_to_string(trace)
            .unwrap()
            .lines()
            .filter(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .is_ok_and(|event| event["event"] == "start")
            })
            .count();
        assert!(
            starts <= 5,
            "one close should use a bounded Git process count for many directories and source candidates; observed {starts}"
        );
    }

    #[test]
    fn ancestor_test_receipt_matches_nested_manifest_relative_include_cas_27f8() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::write(
            repo.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/nested/widget\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("crates/nested/widget/src")).unwrap();
        std::fs::write(
            repo.join("crates/nested/widget/Cargo.toml"),
            "[package]\nname = \"widget\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join("docs/assets")).unwrap();
        std::fs::write(repo.join("docs/assets/guide.md"), "old guide\n").unwrap();
        std::fs::write(
            repo.join("crates/nested/widget/src/lib.rs"),
            "const GUIDE: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../../docs/assets/\", \"guide.md\"));\n",
        )
        .unwrap();
        fixture_commit_as(&repo, "nested include fixture");
        let receipt_head = fixture_head(&repo);
        record_passing_test_for_tests(&root, &repo, &receipt_head, "widget", "test(cached)");

        std::fs::write(repo.join("docs/assets/guide.md"), "updated guide\n").unwrap();
        fixture_commit_as(&repo, "included manifest-relative asset");
        let delivered_head = fixture_head(&repo);

        assert!(
            passing_test_receipts(&root, &repo, &delivered_head).is_empty(),
            "a nested CARGO_MANIFEST_DIR-relative include resolves to its repo-relative asset"
        );
    }

    #[test]
    fn ancestor_test_receipt_runtime_read_keeps_the_old_path_match_floor_cas_27f8() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::create_dir_all(repo.join("cas-cli/tests")).unwrap();
        std::fs::write(
            repo.join("cas-cli/Cargo.toml"),
            "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(repo.join(".markdownlint-cli2.jsonc"), "old rules\n").unwrap();
        std::fs::write(
            repo.join("cas-cli/tests/release_report_test.rs"),
            "fn read_rules() { let _ = std::fs::read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../.markdownlint-cli2.jsonc\")); }\n",
        )
        .unwrap();
        fixture_commit_as(&repo, "runtime-read fixture");
        let receipt_head = fixture_head(&repo);
        record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

        std::fs::write(repo.join(".markdownlint-cli2.jsonc"), "updated rules\n").unwrap();
        fixture_commit_as(&repo, "runtime-read config change");
        let delivered_head = fixture_head(&repo);

        assert!(
            passing_test_receipts(&root, &repo, &delivered_head).is_empty(),
            "a runtime read of a nonstandard extension still invalidates the ancestor test receipt"
        );
    }

    #[test]
    fn ancestor_test_receipt_reads_cat_file_while_writing_large_batches_cas_27f8() {
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        const TEST: &str = "factory_worker_check::tests::ancestor_test_receipt_reads_cat_file_while_writing_large_batches_cas_27f8";
        const REPO: &str = "CAS_27F8_BATCH_REPO";
        const HEAD: &str = "CAS_27F8_BATCH_HEAD";
        if let (Some(repo), Some(head)) = (std::env::var_os(REPO), std::env::var_os(HEAD)) {
            let repo = PathBuf::from(repo);
            let tree = DeliveredTree::load(&repo, head.to_str().unwrap()).unwrap();
            assert_eq!(tree.rust_sources(&repo).unwrap().len(), 3_500);
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fixture_commit(&repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        for index in 0..3_500 {
            std::fs::write(
                repo.join(format!("src/source-{index}.rs")),
                "pub const SOURCE: u8 = 1;\n",
            )
            .unwrap();
        }
        fixture_commit_as(&repo, "large source batch");
        let head = fixture_head(&repo);

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(REPO, &repo)
            .env(HEAD, head)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        loop {
            if child.try_wait().unwrap().is_some() {
                let output = child.wait_with_output().unwrap();
                assert!(
                    output.status.success(),
                    "large cat-file batch child failed:\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
                break;
            }
            if started.elapsed() >= Duration::from_secs(15) {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "cat-file batch blocked before completing 3,500 sources:\n{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[cfg(unix)]
    fn path_test_child(name: &str, path: &OsStr, bin: &Path) {
        let test = format!("factory_worker_check::tests::{name}");
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("PATH", path)
            .env("CAS_A9FC_PATH_CHILD", bin)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        let stdout = String::from_utf8(child.stdout).unwrap();
        // pin: Rust's external harness must prove one exact selected child passed.
        assert!(
            stdout.contains(&format!("test {test} ... ok")) && stdout.contains("1 passed; 0 failed"),
            "{stdout}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn named_test_path_hides_host_tools_beside_cargo_cas_a9fc() {
        let Some(bin) = std::env::var_os("CAS_A9FC_PATH_CHILD") else {
            let bin = tempfile::tempdir().unwrap();
            let tools = tempfile::tempdir().unwrap();
            fake_cargo(&tools.path().join("cas-a9fc-downstream-tool"), "exit 0");
            for name in ["cas", "codex", "claude"] {
                fake_cargo(&bin.path().join(name), "exit 0");
            }
            // cas-1c4b: a tool sharing a directory with the harness binaries
            // (git beside codex/claude in /opt/homebrew/bin) must stay visible.
            fake_cargo(&bin.path().join("cas-1c4b-beside-harness-tool"), "exit 0");
            let original = std::env::var_os("PATH").unwrap();
            let path = std::env::join_paths(
                [bin.path().to_path_buf(), tools.path().to_path_buf()]
                    .into_iter().chain(std::env::split_paths(&original)),
            )
            .unwrap();
            path_test_child(
                "named_test_path_hides_host_tools_beside_cargo_cas_a9fc",
                &path,
                bin.path(),
            );
            return;
        };
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let bin = PathBuf::from(bin);
        let cargo = bin.join("cargo");
        fake_cargo(
            &cargo,
            r#"for tool in cas codex claude; do
    if command -v "$tool" > /dev/null; then
        printf 'host tool leaked: %s\n' "$tool" >&2
        exit 23
    fi
    done
    command -v rustc > /dev/null || exit 24
    command -v git > /dev/null || exit 25
    command -v cas-a9fc-downstream-tool > /dev/null || exit 26
    command -v cas-1c4b-beside-harness-tool > /dev/null || exit 27
    printf '%s\n' "$PATH" > target/selected-path
    printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#,
        );
        let args = [
            "nextest",
            "run",
            "-p",
            "cas",
            "--lib",
            "-E",
            "test(selected)",
        ]
        .map(str::to_string);
        execute_at(&root, &args, &repo, &cargo)
            .expect("selected tests must not see tools beside host cargo");
        let selected_path = std::fs::read_to_string(repo.join("target/selected-path")).unwrap();
        assert!(
            !selected_path.contains(bin.to_str().unwrap()),
            "{selected_path}"
        );
        assert!(
            passing_test_receipts(&root, &repo, &fixture_head(&repo))[0].split(" [").next().unwrap().ends_with("test(selected) 1")
        );
    }

    #[cfg(unix)]
    #[test]
    fn isolated_test_path_resolves_rust_tools_from_cargo_home_without_widening_path_cas_a937() {
        const CHILD: &str = "CAS_A937_PATH_CHILD";
        let test = "factory_worker_check::tests::isolated_test_path_resolves_rust_tools_from_cargo_home_without_widening_path_cas_a937";
        if let Some(fixture) = std::env::var_os(CHILD) {
            let fixture = PathBuf::from(fixture);
            let case = std::env::var("CAS_A937_CASE").unwrap();
            let home = fixture.join("home");
            let slots = fixture.join("slots");
            let cwd = fixture.join("worktree");
            if case == "missing" {
                assert!(isolated_test_path(Path::new("cargo"), &cwd, &slots).is_err());
            } else {
                let expected_bin = match case.as_str() {
                    "toolchain" => fixture.join("rustup/toolchains/stable/bin"),
                    "configured" => fixture.join("configured-cargo-home/bin"),
                    "home" => home.join(".cargo/bin"),
                    _ => panic!("unknown resolver fixture"),
                };
                let (private_bin, path) =
                    isolated_test_path(Path::new("cargo"), &cwd, &slots).unwrap();
                for name in ["cargo", "rustc", "rustdoc"] {
                    assert_eq!(
                        private_bin.path().join(name).canonicalize().unwrap(),
                        expected_bin.join(name).canonicalize().unwrap()
                    );
                }
                assert!(!std::env::split_paths(&path).any(|entry| entry == expected_bin));
                let nextest_bin = if case == "toolchain" {
                    home.join(".cargo/bin")
                } else {
                    expected_bin
                };
                assert_eq!(
                    private_bin
                        .path()
                        .join("cargo-nextest")
                        .canonicalize()
                        .unwrap(),
                    nextest_bin.join("cargo-nextest").canonicalize().unwrap()
                );
            }
            std::fs::write(fixture.join(format!("{case}.done")), b"done").unwrap();
            return;
        }

        let fixture = tempfile::tempdir().unwrap();
        let host_bin = fixture.path().join("host-bin");
        let launch_bin = fixture.path().join("launch-bin");
        let home = fixture.path().join("home");
        std::fs::create_dir_all(&host_bin).unwrap();
        std::fs::create_dir_all(&launch_bin).unwrap();
        std::fs::create_dir_all(fixture.path().join("slots")).unwrap();
        std::fs::create_dir_all(fixture.path().join("worktree")).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let install_rust_tools = |bin: &Path, names: &[&str]| {
            std::fs::create_dir_all(bin).unwrap();
            for name in names.iter().copied() {
                fake_cargo(&bin.join(name), "exit 0");
            }
        };
        let configured_bin = fixture.path().join("configured-cargo-home/bin");
        install_rust_tools(
            &configured_bin,
            &["cargo", "rustc", "rustdoc", "rustup", "cargo-nextest"],
        );
        let default_bin = home.join(".cargo/bin");
        install_rust_tools(
            &default_bin,
            &["cargo", "rustc", "rustdoc", "rustup", "cargo-nextest"],
        );
        let toolchain_bin = fixture.path().join("rustup/toolchains/stable/bin");
        install_rust_tools(&toolchain_bin, &["cargo", "rustc", "rustdoc"]);
        std::os::unix::fs::symlink(toolchain_bin.join("cargo"), launch_bin.join("cargo"))
            .unwrap();

        let run_case = |case: &str, path: &Path, cargo_home: Option<&Path>| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", test, "--nocapture"])
                .env(CHILD, fixture.path())
                .env("CAS_A937_CASE", case)
                .env("PATH", path)
                .env("HOME", &home);
            if let Some(cargo_home) = cargo_home {
                command.env("CARGO_HOME", cargo_home);
            } else {
                command.env_remove("CARGO_HOME");
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "child test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(fixture.path().join(format!("{case}.done")).is_file());
        };
        run_case("toolchain", &launch_bin, None);
        run_case("configured", &host_bin, configured_bin.parent());
        run_case("home", &host_bin, None);
        std::fs::remove_dir_all(&default_bin).unwrap();
        run_case("missing", &host_bin, None);
    }

    #[cfg(unix)]
    #[test]
    fn real_rustup_cargo_cannot_restore_host_harness_path_cas_a9fc() {
        let Some(bin) = std::env::var_os("CAS_A9FC_PATH_CHILD") else {
            let _env = crate::test_support::TestEnvGuard::new();
            let original = std::env::var_os("PATH").unwrap_or_default();
            let Some(rustup) = std::env::split_paths(&original)
                .map(|dir| dir.join("rustup")).find(|path| executable(path)) else {
                eprintln!("SKIP real rustup control: rustup is unavailable");
                return;
            };
            let available = Command::new(&rustup).args(["which", "cargo"]).output().unwrap();
            if !available.status.success() {
                eprintln!("SKIP real rustup control: no active toolchain");
                return;
            }
            let home = tempfile::tempdir().unwrap();
            let bin = home.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            for name in ["cargo", "rustc", "rustdoc", "rustup"] {
                std::os::unix::fs::symlink(&rustup, bin.join(name)).unwrap();
            }
            for name in ["cas", "codex", "claude"] {
                fake_cargo(&bin.join(name), "exit 0");
            }
            fake_cargo(&bin.join("cargo-nextest"), r#"for tool in cas codex claude; do
    if command -v "$tool" > /dev/null; then
        printf 'rustup restored host tool: %s\n' "$tool" >&2
        exit 23
    fi
done
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#);
            let path = std::env::join_paths(
                std::iter::once(bin.clone()).chain(std::env::split_paths(&original)),
            ).unwrap();
            path_test_child("real_rustup_cargo_cannot_restore_host_harness_path_cas_a9fc", &path, &bin);
            return;
        };
        let bin = PathBuf::from(bin);
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CARGO_HOME", bin.parent().unwrap());
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(selected)"].map(str::to_string);
        execute_at(&root, &args, &repo, &bin.join("cargo"))
            .expect("the real rustup proxy must not restore host harness binaries");
        assert!(!passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn host_path_opt_out_is_reasoned_and_receipted_cas_a9fc() {
        let Some(bin) = std::env::var_os("CAS_A9FC_PATH_CHILD") else {
            let cas = crate::test_support::fake_cas_on_path();
            path_test_child(
                "host_path_opt_out_is_reasoned_and_receipted_cas_a9fc",
                cas.path(),
                cas.bin(),
            );
            return;
        };
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let cargo = dir.path().join("cargo");
        fake_cargo(
            &cargo,
            r#"command -v cas > target/selected-cas || exit 23
    printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#,
        );
        let args = [
            "nextest",
            "run",
            "-p",
            "cas",
            "--lib",
            "-E",
            "test(selected)",
        ]
        .map(str::to_string);
        env.set(
            HOST_PATH_OPT_OUT,
            "exercise operator-installed harness integration",
        );
        execute_at(&root, &args, &repo, &cargo).unwrap();
        let receipts = passing_test_receipts(&root, &repo, &fixture_head(&repo));
        assert!(
            receipts[0]
                .contains("[host PATH opt-out: exercise operator-installed harness integration]")
        );
        let selected = std::fs::read_to_string(repo.join("target/selected-cas")).unwrap();
        assert_eq!(Path::new(selected.trim()), PathBuf::from(bin).join("cas"));
        env.set(HOST_PATH_OPT_OUT, " ");
        let _ = execute_at(&root, &args, &repo, &cargo)
                .unwrap_err()
                .to_string();
        assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn live_headful_profile_requires_reason_and_preserves_credentials_cas_7e12() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        env.set("CAS_HEADFUL_E2E", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname='cas'\nversion='0.1.0'\n[[test]]\nname='e2e_test'\npath='tests/e2e.rs'\n").unwrap();
        std::fs::write(repo.join("tests/e2e.rs"), "").unwrap();
        fixture_commit_as(&repo, "explicit e2e harness");
        let cargo = dir.path().join("cargo");
        fake_cargo(&cargo, "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\\n'");
        let args = ["nextest", "run", "-p", "cas", "--test", "e2e_test", "-E",
            "test(=e2e::factory_tui_headful::factory_tui_headful_reuse_window)"].map(str::to_string);
        let error = execute_at(&root, &args, &repo, &cargo).unwrap_err().to_string();
        assert!(error.contains("CAS_WORKER_TEST_ALLOW_HOST_PATH"), "{error}");
        env.set(HOST_PATH_OPT_OUT, "operator live headful credential proof");
        let xdg = dir.path().join("private-config");
        std::fs::create_dir(&xdg).unwrap();
        let error = execute_at_with_scope(&root, &args, &repo, &cargo, None, Some(&xdg)).unwrap_err().to_string();

        let lib_args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(selected)"].map(str::to_string);
        let error = execute_at(&root, &lib_args, &repo, &cargo).unwrap_err().to_string();

        if !cfg!(target_os = "macos") { return; }
        env.set("CLAUDE_CONFIG_DIR", "/fixture/selected-account");
        env.set("CLAUDE_CODE_OAUTH_TOKEN", "fixture-token");
        env.set("XDG_CONFIG_HOME", &xdg);
        fake_cargo(&cargo, r#"[ "$CAS_HEADFUL_E2E" = 1 ] || exit 21
[ "$CLAUDE_CONFIG_DIR" = /fixture/selected-account ] || exit 22
[ "$CLAUDE_CODE_OAUTH_TOKEN" = fixture-token ] || exit 23
[ -d "$XDG_CONFIG_HOME" ] || exit 24
[ "$CARGO_TARGET_DIR" = "$PWD/target" ] || exit 25
case "$*" in *'--success-output immediate'*) ;; *) exit 26 ;; esac
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#);
        execute_at(&root, &args, &repo, &cargo).unwrap();
        assert!(passing_test_receipts(&root, &repo, &fixture_head(&repo))[0].contains("operator live headful credential proof"));
    }

    #[cfg(unix)]
    #[test]
    fn private_fake_cas_fixture_preserves_process_path_cas_a9fc() {
        let _env = crate::test_support::TestEnvGuard::new();
        let original = std::env::var_os("PATH");
        let cas = crate::test_support::fake_cas_on_path();
        let found = Command::new("sh")
            .env("PATH", cas.path())
            .args(["-c", "command -v cas; cas"])
            .output()
            .unwrap();
        assert!(found.status.success());
        assert_eq!(
            String::from_utf8(found.stdout).unwrap().trim(),
            cas.bin().join("cas").to_str().unwrap()
        );
        assert_eq!(std::env::var_os("PATH"), original);
    }

    #[test]
    fn worker_proof_diff_uses_integration_target_after_worker_push() {
        let _env = crate::test_support::TestEnvGuard::new();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let base = fixture_head(&repo);
        git(&repo, &["update-ref", "refs/remotes/origin/epic/v42", &base]).unwrap();
        std::fs::write(repo.join("delivery.rs"), "fn changed() {}\n").unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "delivery"]).unwrap();
        git(&repo, &["update-ref", "refs/remotes/origin/factory/worker", "HEAD"]).unwrap();
        assert_eq!(proof_diff_base(&root, &repo, Some("epic/v42")).unwrap(), base);
    }

    #[cfg(unix)]
    #[test]
    fn worker_memory_scope_runs_cargo_with_limit_and_preserves_context() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker with spaces");
        fixture_commit(&repo);
        std::fs::write(root.join("config.toml"), "[factory]\nworker_memory_high_gib = 3\n").unwrap();
        let scope = dir.path().join("scope runner");
        fake_scope(&scope, r#"printf '%s\n' "$@" > target/scope-args
while [ "$1" != -- ]; do shift; done
shift
exec "$@""#);
        let cargo = dir.path().join("cargo stand-in");
        fake_cargo(&cargo, r#"[ "$CARGO_TARGET_DIR" = "$PWD/target" ] || exit 4
[ -z "$RUSTC_WRAPPER" ] || exit 5
if [ -d /proc/self/fd ]; then
    [ -e "/proc/self/fd/$CAS_TARGET_LEASE_FD" ] || exit 6
fi
printf '%s\n' "$@" > target/cargo-args"#);
        execute_at_with_scope(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo, Some(&scope), None).unwrap();
        let scope_args = std::fs::read_to_string(repo.join("target/scope-args")).expect("build must enter a memory-limited scope");
        assert!(scope_args.contains("--user\n--scope\n"), "{scope_args}");
        assert!(scope_args.contains("MemoryHigh=3221225472\n"), "{scope_args}");
        // pin: the external build receives exactly the admitted Cargo argv.
        assert_eq!(std::fs::read_to_string(repo.join("target/cargo-args")).unwrap(), "check\n-p\ncas\n--lib\n");
        assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
    }

    /// cas-3f93: with `[factory] scratch_root` set the capped check builds
    /// into the worker's relocated private target, under its lifetime lease,
    /// and never creates in-tree build output.
    #[cfg(unix)]
    #[test]
    fn scratch_root_worker_check_builds_into_relocated_target() {
        const PROBE: &str = "CAS_CFA7_TEMP_PROBE";
        if let Some(expected) = std::env::var_os(PROBE) {
            let expected = PathBuf::from(expected);
            let actual = std::env::temp_dir();
            assert!(actual.starts_with(expected.join("t")), "native temporary HOME must use short scratch: {actual:?}");
            for key in ["TMPDIR", "TMP", "TEMP"] {
                assert_eq!(std::env::var_os(key).as_deref(), Some(actual.as_os_str()), "{key}");
            }
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&actual).unwrap().permissions().mode() & 0o777, 0o700);
            let _socket = std::os::unix::net::UnixListener::bind(actual.join("native-probe.sock")).unwrap();
            for name in ["mcp::socket::tests::create_listener_refuses_a_live_socket",
                "mcp::socket::tests::create_listener_reclaims_a_stale_socket_file",
                "hub::idle_sync::tests::store_with_a_live_serve_is_skipped",
                #[cfg(target_os = "linux")]
                "factory_candidate_queue::tests::hung_build_kills_detached_children_releases_locks_and_reports_timeout"] {
                let result = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", name, "--nocapture"]).env_remove(PROBE).output().unwrap();
                // pin: libtest's count proves the named subprocess really ran.
                assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                    "{name} under {actual:?}: {result:?}");
            }
            let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap();
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join("observed-tmp"), actual.as_os_str().as_encoded_bytes()).unwrap();
            // Replay an abandoned temporary HOME without copying a multi-GB binary.
            let temporary = tempfile::tempdir().unwrap().keep();
            assert!(temporary.starts_with(&actual));
            std::fs::write(temporary.join("temporary-home-binary"), b"fixture").unwrap();
            return;
        }
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let project = base.join("project");
        fixture_commit(&project);
        std::fs::write(project.join(".gitignore"), ".cas/\ntarget/\n").unwrap();
        fixture_commit_as(&project, "ignore factory state");
        let root = crate::store::init_cas_dir(&project).unwrap();
        let repo = root.join("worktrees/worker");
        std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
        git(&project, &["worktree", "add", "-qb", "factory/worker", repo.to_str().unwrap()]).unwrap();
        let head = fixture_head(&repo);
        git(&project, &["remote", "add", "origin", project.to_str().unwrap()]).unwrap();
        git(&project, &["update-ref", "refs/remotes/origin/main", &head]).unwrap();
        let scratch_dir = tempfile::Builder::new().prefix("cas").tempdir_in("/tmp").unwrap();
        let scratch = scratch_dir.path().canonicalize().unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!("[factory]\nscratch_root = {:?}\nartifacts_root = {:?}\n", scratch.display().to_string(), base.join("artifacts").display().to_string()),
        )
        .unwrap();
        let ambient = base.join("ambient-temp");
        std::fs::create_dir_all(&ambient).unwrap();
        for key in ["TMPDIR", "TMP", "TEMP"] { env.set(key, &ambient); }
        let expected = scratch
            .join(cas_types::factory_scratch::project_key(&root))
            .join("targets/worker");
        let cargo = dir.path().join("cargo");
        fake_cargo(&cargo, &format!(
            r#"if [ "$1" = check ]; then
    [ "$CARGO_TARGET_DIR" = {:?} ] || exit 4
    [ -f "$CARGO_TARGET_DIR/{}" ] || exit 5
    echo run >> "$CARGO_TARGET_DIR/runs"
else
    export {PROBE}={:?}
    {:?} --exact factory_worker_check::tests::scratch_root_worker_check_builds_into_relocated_target --nocapture || exit 6
    printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'
fi"#,
            expected.display().to_string(),
            crate::factory_target_cache::owner::MARKER,
            scratch.display().to_string(),
            std::env::current_exe().unwrap().display().to_string(),
        ));
        execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo).unwrap();
        assert_eq!(std::fs::read_to_string(expected.join("runs")).unwrap(), "run\n");
        assert!(!repo.join("target/debug").exists());
        assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
        execute_at(&root, &args, &repo, &cargo).unwrap();
        let worker_tmp = PathBuf::from(std::fs::read_to_string(expected.join("observed-tmp")).unwrap());
        assert!(worker_tmp.starts_with(scratch.join("t")));
        crate::store::open_task_store(&root).unwrap()
            .add(&crate::types::Task::new("cas-temp-proof".into(), "temp proof".into())).unwrap();
        execute_verifier_at(&root, "cas-temp-proof", None, &head, &args, &project, &cargo, None).unwrap();
        let review = scratch.join(cas_types::factory_scratch::project_key(&root))
            .join("verify/cas-temp-proof").join(format!("walk-{head}/repo/target/observed-tmp"));
        let review_tmp = PathBuf::from(std::fs::read_to_string(review).unwrap());
        assert!(review_tmp.starts_with(scratch.join("t")), "verifier uses managed short scratch too");
        assert_ne!(review_tmp, worker_tmp, "reviewer and worker temporaries stay isolated");
        let mut retired = crate::types::Agent::new("retired".into(), "worker".into());
        retired.metadata.insert("clone_path".into(), repo.to_str().unwrap().into());
        let marker = worker_tmp.join(".cas-owner.json");
        let owner = std::fs::read(&marker).unwrap();
        std::fs::write(&marker, b"{}").unwrap();
        assert!(crate::factory_target_cache::retirement::retire_worker_with_snapshot(&root, &retired, &[]).is_err());
        assert!(worker_tmp.exists() && expected.exists(), "foreign ownership retains both roots");
        std::fs::write(&marker, owner).unwrap();
        assert!(crate::factory_target_cache::retirement::retire_worker_with_snapshot(&root, &retired, &[]).unwrap());
        assert!(!expected.exists(), "GC reclaims retired target");
        assert!(!worker_tmp.exists(), "GC reclaims short temporary HOME");
        assert!(review_tmp.exists(), "another lane's temporaries remain intact");
        assert!(repo.join(".git").is_file(), "retirement retains worker source");
        assert_eq!(std::env::var_os("TMPDIR").unwrap(), ambient.as_os_str(), "parent environment stays unchanged");
    }

    #[cfg(unix)]
    #[test]
    fn worker_memory_scope_falls_back_without_a_user_session_or_systemd() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let rejected = dir.path().join("no-user-session");
        fake_cargo(&rejected, "exit 1");
        let missing = dir.path().join("missing-systemd-run");
        let cargo = dir.path().join("cargo");
        fake_cargo(&cargo, "echo run >> target/runs");
        for (name, runner) in [("no-session", Some(rejected.as_path())), ("missing", Some(missing.as_path())), ("other-platform", None)] {
            let repo = root.join("worktrees").join(name);
            fixture_commit(&repo);
            execute_at_with_scope(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo, runner, None).unwrap();
            // pin: unavailable scopes must execute the external build once.
            assert_eq!(std::fs::read_to_string(repo.join("target/runs")).unwrap().lines().count(), 1, "fallback must execute Cargo once: {name}");
            assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some(), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn worker_memory_scope_does_not_retry_a_failed_build_unscoped() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let scope = dir.path().join("scope");
        fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
        let cargo = dir.path().join("cargo");
        fake_cargo(&cargo, "echo run >> target/runs\nexit 7");
        let error = execute_at_with_scope(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &cargo, Some(&scope), None).unwrap_err();
        assert!(error.to_string().contains("FAIL"), "{error}");
        assert_eq!(std::fs::read_to_string(repo.join("target/runs")).unwrap().lines().count(), 1);
        assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_memory_scope_keeps_targeted_test_receipts_and_lease() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let _reserved_fds: Vec<_> = (0..16).map(|_| std::fs::File::open("/dev/null").unwrap()).collect();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let scope = dir.path().join("scope");
        fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
        let cargo = dir.path().join("cargo");
        fake_cargo(&cargo, r#"[ "$1" = nextest ] || exit 3
[ -e "/proc/self/fd/$CAS_TARGET_LEASE_FD" ] || exit 4
[ -n "$CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER" ] || exit 5
printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n'"#);
        let args = ["nextest", "run", "-p", "cas", "-E", "test(worker)"].map(str::to_string);
        execute_at_with_scope(&root, &args, &repo, &cargo, Some(&scope), None).unwrap();
        let receipts = passing_test_receipts(&root, &repo, &fixture_head(&repo));
        assert_eq!(receipts.len(), 1);
        assert!(receipts[0].split(" [").next().unwrap().ends_with("test(worker) 2"), "{receipts:?}");
        assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn capped_check_then_test_excludes_compiler_cache_and_keeps_target_lease_cas_4b15() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        // A Cargo stand-in observes the effective wrapper settings and the
        // real inherited lock. It can invoke a cache stand-in, but must not.
        let cache = dir.path().join("cache with spaces/sccache");
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        fake_cargo(&cache, "touch target/cache-was-invoked");
        env.set("CARGO_BUILD_RUSTC_WRAPPER", &cache);
        env.set("CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER", &cache);
        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, r#"python3 - <<'PY'
import json, os, subprocess
from pathlib import Path
repo = Path.cwd()
record, = [json.loads(p.read_text()) for p in (repo.parent.parent / 'worker-target-owners').glob('*.json')
           if json.loads(p.read_text())['worktree'] == str(repo)]
assert record['active'], 'Cargo must run under target ownership'
fds = []
for fd in os.listdir('/proc/self/fd'):
    try:
        stat = os.fstat(int(fd))
        fds.append((stat.st_dev, stat.st_ino))
    except OSError:
        pass
assert (record['lease_dev'], record['lease_ino']) in fds, 'real builders must still inherit the lease'
for key in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER'):
    wrapper = os.environ.get(key, os.environ.get('CARGO_BUILD_' + key, ''))
    if wrapper:
        subprocess.run([wrapper], check=True)
(repo / 'target/observed').write_text('owned')
PY
if [ "$1" = nextest ]; then
    printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'
fi"#);
        for direct in [true, false] {
            let repo = root.join(format!("worktrees/worker-{direct}"));
            fixture_commit(&repo);
            for key in ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"] {
                if direct { env.set(key, &cache); } else { env.remove(key); }
            }
            execute_at(&root, &["-p".into(), "cas".into(), "--tests".into()], &repo, &fake).unwrap();
            let test_args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
            execute_at(&root, &test_args, &repo, &fake).unwrap();
            assert!(!repo.join("target/cache-was-invoked").exists(), "capped Cargo must not invoke a compiler cache (direct={direct})");
            assert_eq!(std::fs::read_to_string(repo.join("target/observed")).unwrap(), "owned");
            assert_eq!(passing_test_receipts(&root, &repo, &fixture_head(&repo)).len(), 1);
            assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
            assert_eq!(std::env::var_os("CARGO_BUILD_RUSTC_WRAPPER").unwrap(), cache.as_os_str(), "parent cache configuration is unchanged");
        }
    }

    /// cas-4ad0: through the real capped runner, a test binary started by
    /// nextest runs through the release runner. It does not hold the target
    /// lease, so a child it leaks cannot lock the worktree out. A plain
    /// `cargo check` sets no runner.
    #[cfg(target_os = "linux")]
    #[test]
    fn leaked_test_child_does_not_lock_the_worktree_out_cas_4ad0() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let variable = crate::factory_target_cache::owner::host_runner_env().unwrap();
        // cas-edeb: nested checks can inherit a capped outer test's runner.
        // Check must clear it; test mode must install its own release runner.
        env.set(&variable, "/inherited/outer-test-runner");
        let fake = dir.path().join("fake-cargo");
        fake_cargo(
            &fake,
            &format!(
                r#"if [ "$1" != nextest ]; then
    [ -z "${{{variable}:-}}" ] || {{ echo 'check must not set a test runner' >&2; exit 3; }}
    exit 0
fi
# The "test binary": runs through the runner, must not see the lease, leaks a child.
"${{{variable}}}" python3 - <<'PY'
import json, os, subprocess
from pathlib import Path
repo = Path.cwd()
record, = [json.loads(p.read_text()) for p in (repo.parent.parent / 'worker-target-owners').glob('*.json')
           if json.loads(p.read_text())['worktree'] == str(repo)]
held = []
for fd in os.listdir('/proc/self/fd'):
    try:
        stat = os.fstat(int(fd))
    except OSError:
        continue
    if (stat.st_dev, stat.st_ino) == (record['lease_dev'], record['lease_ino']):
        held.append(fd)
assert not held, f'test binary inherited the lease on fd {{held}}'
leak = subprocess.Popen(['sleep', '30'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL, start_new_session=True)
(repo / 'target/leaked-pid').write_text(str(leak.pid))
PY
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped
'"#
            ),
        );
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &fake).unwrap();
        let test_args =
            ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
        execute_at(&root, &test_args, &repo, &fake).unwrap();
        let leaked: i32 = std::fs::read_to_string(repo.join("target/leaked-pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only probes the leaked child this test caused.
        let alive = unsafe { libc::kill(leaked, 0) } == 0;
        let free = crate::factory_target_cache::owner::for_retirement(&root, &repo);
        // SAFETY: kill only the leaked child this test caused.
        unsafe { libc::kill(leaked, libc::SIGKILL) };
        assert!(alive, "the leaked child outlives the run");
        assert!(
            free.is_ok_and(|lease| lease.is_some()),
            "a leaked test child must not hold the worktree's target lease"
        );
    }

    /// cas-edeb: managed review checkouts have no target lease, so nested
    /// tests must not inherit the outer host's test-binary runner.
    #[cfg(unix)]
    #[test]
    fn managed_review_test_does_not_inherit_host_runner_cas_edeb() {
        let mut env = crate::test_support::TestEnvGuard::new();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let variable = crate::factory_target_cache::owner::host_runner_env().unwrap();
        env.set(&variable, "/inherited/outer-test-runner");

        let dir = tempfile::tempdir().unwrap();
        // Match production admission's canonical paths, including macOS's
        // /var -> /private/var temporary-directory alias.
        let repo = dir.path().canonicalize().unwrap().join("project");
        fixture_commit(&repo);
        let head = fixture_head(&repo);
        let root = repo.join(".cas");
        crate::store::init_cas_dir(&repo).unwrap();
        crate::store::open_task_store(&root)
            .unwrap()
            .add(&crate::types::Task::new("cas-proof".into(), "proof".into()))
            .unwrap();
        let checkout =
            crate::factory_review_scratch::create(&root, &repo, "cas-proof", None, &head).unwrap();
        let alias = dir.path().join("cas-alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        for cas_root in [&root, &alias] {
            assert!(
                crate::factory_target_cache::owner::acquire(cas_root, &checkout.path)
                    .unwrap()
                    .is_none(),
                "managed review checkouts do not own worker target leases: {}",
                cas_root.display()
            );
        }

        let fake = dir.path().join("fake-cargo");
        fake_cargo(
            &fake,
            &format!(
                r#"[ "$1" = nextest ] || exit 2
[ -z "${{{variable}:-}}" ] || {{ echo 'test command inherited host runner' >&2; exit 3; }}
python3 -c 'import os, sys; sys.exit(0 if not os.environ.get("{variable}") else 4)'
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#
            ),
        );
        let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"]
            .map(str::to_string);
        execute_at_with_scope(&root, &args, &checkout.path, &fake, None, None).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cas_c0ec_documented_redirect_passes_clean_gate_without_compilation() {
        use cas_core::hooks::types::HookInput;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        std::fs::create_dir_all(repo.join("target")).unwrap();
        git(&repo, &["init", "-q"]).unwrap();
        std::fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
        std::fs::write(repo.join("source.rs"), "// committed fixture\n").unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        )
        .unwrap();
        let mut env = crate::test_support::TestEnvGuard::with_vars(&[
            ("CAS_FACTORY_BUILD_GUARD", "off"),
            ("CAS_HOOK_HARNESS", "claude"),
            ("CAS_CLONE_PATH", repo.to_str().unwrap()),
        ]);
        let request = HookInput {
            session_id: "worker-log-fixture".into(),
            cwd: repo.to_string_lossy().into_owned(),
            hook_event_name: "PreToolUse".into(),
            tool_name: Some("Bash".into()),
            tool_input: Some(
                serde_json::json!({"command": "cargo check -p cas --tests > target/worker-check.log 2>&1 &"}),
            ),
            agent_role: Some("worker".into()),
            ..Default::default()
        };
        // cas-b538: the worker hook refuses cargo instead of rewriting it into
        // this runner; the runner itself stays for supervisors and JS checks.
        let decision = |request: &HookInput| {
            let output = crate::hooks::handlers::handle_pre_tool_use(request, Some(&root)).unwrap();
            serde_json::to_value(output).unwrap().pointer("/hookSpecificOutput/permissionDecision").and_then(|value| value.as_str()).map(str::to_string)
        };
        assert_eq!(decision(&request).as_deref(), Some("deny"));
        let head = fixture_head(&repo);
        assert_eq!(clean_head(&repo).unwrap(), head);
        let fake = dir.path().join("fake-cargo");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let args = vec!["-p".into(), "cas".into(), "--tests".into()];
        execute_at(&root, &args, &repo, &fake).unwrap();
        assert!(passing_receipt(&root, &repo, &head).is_some());
        let canonical = repo.canonicalize().unwrap();
        let default_path = receipt_path(&root, &canonical, &head);
        let default_bytes = std::fs::read(&default_path).unwrap();
        let mut legacy: serde_json::Value = serde_json::from_slice(&default_bytes).unwrap();
        legacy.as_object_mut().unwrap().remove("no_default_features");
        std::fs::write(&default_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(passing_receipt(&root, &repo, &head).is_some());
        std::fs::write(&default_path, &default_bytes).unwrap();
        let no_default = ["-p", "cas", "--lib", "--no-default-features"].map(str::to_string);
        fake_cargo(&fake, "printf '%s\\n' \"$@\" > target/forwarded-check; exit 0");
        for harness in ["claude", "codex"] {
            env.set("CAS_HOOK_HARNESS", harness);
            let mut request = request.clone();
            request.tool_input = Some(serde_json::json!({
                "command":"cargo check -p cas --lib --no-default-features > target/no-default.log 2>&1 &"
            }));
            assert_eq!(decision(&request).as_deref(), Some("deny"), "{harness}");
            execute_at(&root, &no_default, &repo, &fake).unwrap();
            assert_eq!(std::fs::read_to_string(repo.join("target/forwarded-check")).unwrap().lines().collect::<Vec<_>>(),
                ["check", "-p", "cas", "--lib", "--no-default-features"]);
            assert_eq!(std::fs::read(&default_path).unwrap(), default_bytes);
            let records: Vec<serde_json::Value> = std::fs::read_dir(default_path.parent().unwrap()).unwrap()
                .flatten().filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok()).collect();
            assert_eq!(records.len(), 2);
            assert!(records.iter().any(|record| record["no_default_features"] == false));
            assert!(records.iter().any(|record| record["no_default_features"] == true));
            assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 2);
            assert!(passing_test_packages(&root, &repo, &head).is_empty());
            let mut mislabeled: serde_json::Value = serde_json::from_slice(&default_bytes).unwrap();
            mislabeled["no_default_features"] = true.into();
            std::fs::write(&default_path, serde_json::to_vec(&mislabeled).unwrap()).unwrap();
            assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 1);
            std::fs::write(&default_path, &default_bytes).unwrap();
            // The exact reader used by close also accepts the explicitly
            // identified non-default proof alone, without relabelling it.
            std::fs::remove_file(&default_path).unwrap();
            assert!(passing_receipt(&root, &repo, &head).is_some());
            std::fs::write(&default_path, &default_bytes).unwrap();
        }
        for command in [
            "cargo check -p cas --tests --no-default-features",
            "cargo check -p cas --lib --no-default-features --no-default-features",
            "cargo check -p cas --lib --no-default-features --features mcp-proxy",
            "cargo check -p cas --lib --no-default-features --all-features",
            "cargo check -p cas --lib --no-default-features --workspace",
            "cargo check -p cas --lib --no-default-features --config build.jobs=64",
            "CARGO_BUILD_JOBS=64 cargo check -p cas --lib --no-default-features",
            "CAS_AGENT_ROLE=supervisor cargo check -p cas --lib --no-default-features",
        ] {
            let mut denied = request.clone();
            denied.tool_input = Some(serde_json::json!({"command":command}));
            let output = crate::hooks::handlers::handle_pre_tool_use(&denied, Some(&root)).unwrap();
            assert_eq!(serde_json::to_value(output).unwrap().pointer("/hookSpecificOutput/permissionDecision").and_then(|value| value.as_str()),
                Some("deny"), "{command}");
            assert!(!allowed_args(&command.split_whitespace().skip(2).map(str::to_string).collect::<Vec<_>>()));
        }
        // A failed no-default retry invalidates only that configuration.
        fake_cargo(&fake, "exit 1");
        assert!(execute_at(&root, &no_default, &repo, &fake).is_err());
        assert_eq!(std::fs::read(&default_path).unwrap(), default_bytes);
        assert_eq!(passing_receipt(&root, &repo, &head).unwrap().lines().count(), 1);
        for path in ["untracked.rs", "source.rs"] {
            std::fs::write(repo.join(path), "// dirt\n").unwrap();
            let _ = execute_at(&root, &args, &repo, &fake)
                    .unwrap_err()
                    .to_string();
            if path == "untracked.rs" {
                std::fs::remove_file(repo.join(path)).unwrap();
            }
        }
    }

    #[test]
    fn only_package_scoped_lib_or_tests_checks_are_accepted() {
        let args = |text: &str| {
            text.split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        for target in ["--lib", "--tests"] {
            assert_eq!(
                check_packages(&args(&format!("-p cas -p cas-pty {target}"))).unwrap(),
                ["cas", "cas-pty"]
            );
            assert!(check_packages(&args(&format!("{target} -p cas"))).is_some());
        }
        for invalid in [
            "--lib",
            "--tests",
            "-p cas",
            "-p '*' --tests",
            "-p cas --tests --lib",
            "-p cas --lib --tests",
            "-p cas --lib --lib",
            "-p cas --lib --all-targets",
            "-p cas --lib --workspace",
            "-p cas --lib --config x=y",
            "-p cas --tests --workspace",
            "-p cas --tests --config x=y",
            "-p cas --tests --tests",
            "-p --tests",
            "-p ../cas --tests",
        ] {
            assert!(check_packages(&args(invalid)).is_none(), "{invalid}");
        }
    }

    #[test]
    fn targeted_nextest_allow_deny_matrix() {
        let words = |text: &str| {
            text.split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        for accepted in [
            "nextest run -p cas -E test(hooks::handlers)",
            "nextest run -p cas --lib -E test(=module::name)",
            "nextest run -p cas --test integration_factory -E test(worker)",
            "nextest run -p crossterm@0.25.0 --lib -E test(take_buffered)",
            "nextest run -p crate-name@1.0.0-rc.1+build.5 --test harness -E test(worker)",
        ] {
            assert!(allowed_args(&words(accepted)), "{accepted}");
        }
        let mut union = words("nextest run -p cas --lib -E");
        union.push("test(one) | test(two) & test(three)".into());
        assert!(allowed_args(&union));
        for refused in [
            "nextest run -p cas",
            "nextest run -p cas -E",
            "nextest run -p cas -E all()",
            "nextest run -p cas -E test()",
            "nextest run -p cas -E test(*)",
            "nextest run -p cas -E test(/.*/)",
            "nextest run -p cas -E !test(name)",
            "nextest run -p cas -E package(cas)",
            "nextest run -p cas -p cas --lib -E test(name)",
            "nextest run -p cas -p cas-pty --lib -E test(name)",
            "nextest run --workspace -E test(name)",
            "nextest run -p cas --release -E test(name)",
            "nextest run -p cas --tests -E test(name)",
            "nextest run -p cas --lib --test integration_factory -E test(name)",
            "nextest run -p cas --test one --test two -E test(name)",
            "nextest run -p cas --no-fail-fast",
            "nextest run -p cas --no-fail-fast -E test(name)",
            "nextest run -p cas -E test(name) --workspace",
            "test -p cas --lib name",
            "build -p cas",
            "nextest run -p '*' -E test(name)",
        ] {
            assert!(!allowed_args(&words(refused)), "{refused}");
        }
        for filter in [
            "",
            " ",
            "test(one) | all()",
            "test(one) & !test(two)",
            "test(one); echo bad",
            "test(one)\n",
        ] {
            let mut args = words("nextest run -p cas -E");
            args.push(filter.into());
            assert!(!allowed_args(&args), "{filter}");
        }
        for package in [
            "@0.25.0", "crossterm@", "crossterm@0.25", "crossterm@01.0.0",
            "crossterm@0.25.0@0.29.0", "crossterm@*", "crossterm@^0.25.0",
            "crossterm@0.25.0-", "crossterm@0.25.0+", "crossterm@0.25.0-01",
            "crossterm@0.25.0 other", "crossterm@0.25.0\n", "crossterm@0.25.0\0",
            "crossterm@0.25.0;echo", "crossterm@0.25.0$(echo)",
            "https://example.test/#crossterm@0.25.0",
        ] {
            let mut args = words("nextest run -p cas --lib -E test(name)");
            args[3] = package.into();
            assert!(!allowed_args(&args), "{package:?}");
        }
    }

    #[test]
    fn harnesses_use_explicit_manifest_inventory() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"package\"]\n[workspace.package]\nversion = \"0.25.0\"\n",
        )
        .unwrap();
        let package = repo.path().join("package");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(package.join("Cargo.toml"), "[package]\nname = \"cas\"\n[[test]]\nname = \"integration_factory\"\npath = \"harness.rs\"\n").unwrap();
        std::fs::write(package.join("harness.rs"), "// fixture").unwrap();
        let mut test = TargetedTest {
            package: "cas".into(),
            harness: Some("integration_factory".into()),
            filter: "test(worker)".into(),
        };
        validate_harness(repo.path(), &test).unwrap();
        for version in ["version = \"0.25.0\"", "version.workspace = true"] {
            std::fs::write(package.join("Cargo.toml"), format!(
                "[package]\nname = \"cas\"\n{version}\n[[test]]\nname = \"integration_factory\"\npath = \"harness.rs\"\n"
            )).unwrap();
            test.package = "cas@0.25.0".into();
            validate_harness(repo.path(), &test).unwrap();
            test.package = "cas@0.29.0".into();
            assert!(validate_harness(repo.path(), &test).is_err());
        }
        test.package = "cas".into();
        test.harness = Some("source_suite_alias".into());
        assert!(validate_harness(repo.path(), &test).is_err());
        test.harness = Some("integration_factory".into());
        std::fs::remove_file(package.join("harness.rs")).unwrap();
        assert!(validate_harness(repo.path(), &test).is_err());
        // Cargo auto-discovered targets (file stem, or dir with main.rs) are harnesses
        // unless the package sets autotests = false.
        std::fs::create_dir_all(package.join("tests/dir_suite")).unwrap();
        std::fs::write(package.join("tests/spec_resolver.rs"), "// fixture").unwrap();
        std::fs::write(package.join("tests/dir_suite/main.rs"), "// fixture").unwrap();
        std::fs::write(package.join("Cargo.toml"), "[package]\nname = \"cas\"\n").unwrap();
        for name in ["spec_resolver", "dir_suite"] {
            test.harness = Some(name.into());
            validate_harness(repo.path(), &test).unwrap();
        }
        test.harness = Some("missing_suite".into());
        assert!(validate_harness(repo.path(), &test).is_err());
        std::fs::write(package.join("Cargo.toml"), "[package]\nname = \"cas\"\nautotests = false\n").unwrap();
        test.harness = Some("spec_resolver".into());
        assert!(validate_harness(repo.path(), &test).is_err());
    }

    #[cfg(unix)]
    /// cas-84b3: the fixture's HEAD, measured without the runner's own
    /// `clean_head`. Expectations built with `clean_head` agreed with any
    /// receipt it wrote, even one naming a short or wrong commit.
    fn fixture_head(repo: &Path) -> String {
        let out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "git rev-parse HEAD failed");
        let head = String::from_utf8(out.stdout).unwrap().trim().to_string();
        assert!(
            head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "fixture HEAD must be a full commit id: {head}"
        );
        head
    }

    #[cfg(unix)]
    #[test]
    fn portable_receipts_preserve_relative_stability_and_widened_claims_cas_b674() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let producer = dir.path().join("producer");
        let producer_root = dir.path().join("producer-store");
        fixture_commit(&producer);
        std::fs::create_dir(producer.join("src")).unwrap();
        std::fs::write(producer.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\n").unwrap();
        std::fs::write(producer.join("src/lib.rs"), "#[test] fn owned() {}\n").unwrap();
        fixture_commit_as(&producer, "proof inputs");
        let head = fixture_head(&producer);
        let identity = stability::Identity::exact("src/lib.rs", "owned");
        let scope = widened::Scope::Crate("fixture".into());
        stability::record(&producer_root, &producer, &head, stability::Proof {
            runner:"nextest".into(), tests:vec![identity.clone()], consecutive_passes:5, elapsed_ms:42,
            inactive: Vec::new(),
        }).unwrap();
        widened::record(&producer_root, &producer, &head, widened::Proof {
            runner:"nextest".into(), scope:scope.clone(), reason:"unclassified input".into(), configs: Default::default(),
        }, 1).unwrap();
        record_passing_test_with_log_for_tests(&producer_root, &producer, &head, "fixture", "test(owned)");
        let mut task = cas_types::Task::new("cas-portable".into(), "Portable proof".into());
        task.deliverables.test_receipts = PassingTests::new(&producer_root, &producer, &head).portable();
        assert_eq!(task.deliverables.test_receipts.len(), 3);
        let wire = serde_json::to_vec(&task).unwrap();
        let task: cas_types::Task = serde_json::from_slice(&wire).unwrap();
        assert_eq!(task.deliverables.test_receipts.len(), 3);
        let owner = dir.path().join("owner");
        git(dir.path(), &["clone", "-q", producer.to_str().unwrap(), owner.to_str().unwrap()]).unwrap();
        let owner_root = dir.path().join("owner-store");
        let passing = PassingTests::new(&owner_root, &owner, &head).with_synced(&task.deliverables.test_receipts);
        assert!(stability::missing(&passing, &[identity.clone()]).is_empty());
        assert!(widened::missing(&passing, &[scope.clone()], &Default::default()).is_empty());
        assert_eq!(passing.packages(), ["fixture"]);
        // Worker-authored proof is scoped to the immutable Git inputs, and
        // neither relative traversal nor fewer than five passes grants credit.
        let mut changed = serde_json::to_value(&task).unwrap();
        for receipt in changed["deliverables"]["test_receipts"].as_array_mut().unwrap() {
            if receipt.get("stability").is_some() {
                receipt["stability"]["tests"][0]["path"] = "../outside.rs".into();
                receipt["stability"]["consecutive_passes"] = 4.into();
            }
        }
        let changed: cas_types::Task = serde_json::from_value(changed).unwrap();
        let refused = PassingTests::new(&owner_root, &owner, &head).with_synced(&changed.deliverables.test_receipts);
        assert_eq!(stability::missing(&refused, &[identity.clone()]), [identity.clone()]);
        std::fs::write(owner.join("src/lib.rs"), "#[test] fn owned() { assert!(false); }\n").unwrap();
        fixture_commit_as(&owner, "changed input");
        let new_head = fixture_head(&owner);
        let mut rebound = task.deliverables.test_receipts;
        for receipt in &mut rebound { receipt.head = new_head.clone(); }
        let refused = PassingTests::new(&owner_root, &owner, &new_head).with_synced(&rebound);
        assert!(refused.packages().is_empty());
        assert_eq!(stability::missing(&refused, &[identity.clone()]), [identity]);
        assert_eq!(widened::missing(&refused, &[scope.clone()], &Default::default()), [scope]);
    }

    fn passing_test_identities(
        root: &Path,
        repo: &Path,
        head: &str,
    ) -> Vec<(String, String, String, u64)> {
        // cas-7b2d: inspect receipt data independently of display provenance.
        passing_test_records(root, repo, head, None).0
            .into_iter()
            .map(|(head, package, test)| (head, package.expect("fixture records a Rust package"), test.filter, test.count))
            .collect()
    }

    fn fixture_commit(repo: &Path) {
        std::fs::create_dir_all(repo).unwrap();
        git(repo, &["init", "-q"]).unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git(repo, &["add", "."]).unwrap();
        git(
            repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        )
        .unwrap();
    }

    fn fixture_commit_as(repo: &Path, message: &str) {
        git(repo, &["add", "-A"]).unwrap();
        git(
            repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                message,
            ],
        )
        .unwrap();
    }

    #[cfg(unix)]
    fn fake_scope(path: &Path, body: &str) {
        fake_cargo(path, &format!(
            "if [ \"$1\" = --version ]; then printf 'systemd 259\\n'; exit 0; fi\n{body}"
        ));
    }

    #[cfg(unix)]
    fn fake_cargo(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn runner_leaves_zig_discovery_to_the_build_script() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fixture_commit(&source);
        std::fs::write(source.join(".gitignore"), ".cas/\n.context/\ntarget/\n").unwrap();
        let consumer = source.join("crates/ghostty_vt_sys/build.rs");
        std::fs::create_dir_all(consumer.parent().unwrap()).unwrap();
        std::fs::write(consumer, "// Zig consumer").unwrap();
        git(&source, &["add", "."]).unwrap();
        git(
            &source,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "consumer",
            ],
        )
        .unwrap();
        let root = source.join(".cas");
        let repo = root.join("worktrees/preview");
        std::fs::create_dir_all(repo.parent().unwrap()).unwrap();
        git(
            &source,
            &[
                "worktree",
                "add",
                "--detach",
                repo.to_str().unwrap(),
                "HEAD",
            ],
        )
        .unwrap();
        assert!(!repo.join(".context/zig/zig").exists());
        // Preserve the tools needed by Git and the zero-test guard, including
        // Python for nextest discovery; keep Zig absent from this PATH.
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let host_path = std::env::var_os("PATH").unwrap();
        for tool in ["git", "bash", "python3", "rm", "mktemp", "tee", "sed", "grep", "awk"] {
            let path = std::env::split_paths(&host_path)
                .map(|dir| dir.join(tool))
                .find(|path| executable(path))
                .unwrap();
            std::os::unix::fs::symlink(path, bin.join(tool)).unwrap();
        }
        let _env = crate::test_support::TestEnvGuard::with_vars(&[
            ("CAS_FACTORY_BUILD_GUARD", "off"),
            ("ZIG", ""),
            ("PATH", bin.to_str().unwrap()),
        ]);
        let fake = dir.path().join("fake-cargo");
        fake_cargo(
            &fake,
            r#"[ -z "${ZIG:-}" ] || exit 9
printf 'called\n' >> "$PWD/target/called"
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#,
        );
        std::fs::create_dir(repo.join("target")).unwrap();
        let args = vec!["-p".into(), "cas".into(), "--lib".into()];
        execute_at(&root, &args, &repo, &fake).unwrap();
        let test_args = vec![
            "nextest".into(),
            "run".into(),
            "-p".into(),
            "cas".into(),
            "--lib".into(),
            "-E".into(),
            "test(worker)".into(),
        ];
        execute_at(&root, &test_args, &repo, &fake).unwrap();
        let head = fixture_head(&repo);
        assert!(passing_receipt(&root, &repo, &head).is_some());
        assert_eq!(
            std::fs::read_to_string(repo.join("target/called")).unwrap(),
            "called\ncalled\n"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn private_runner_records_ownership_before_fake_build_and_inherits_lease_cas_f96d() {
        let _env = crate::test_support::TestEnvGuard::with_vars(&[
            ("CAS_FACTORY_BUILD_GUARD", "off"), ("CAS_FACTORY_DISABLE_TARGET_SEED", "1"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, r#"python3 - <<'PY'
import json, os
from pathlib import Path
repo = Path.cwd()
records = [json.loads(p.read_text()) for p in (repo.parent.parent / 'worker-target-owners').glob('*.json')]
record, = [r for r in records if r['worktree'] == str(repo)]
assert record['active'] and record['start'] > 0
assert [p.name for p in (repo / 'target').iterdir()] == ['.cas-worker-target-owner'], 'provenance must precede data'
inherited = []
for fd in os.listdir('/proc/self/fd'):
    try:
        stat = os.fstat(int(fd))
        inherited.append((stat.st_dev, stat.st_ino))
    except OSError:
        pass
assert (record['lease_dev'], record['lease_ino']) in inherited, 'output lease must reach real command'
(repo / 'target' / 'build-observed').write_text('lease protected')
PY"#);
        execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &repo, &fake).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join("target/build-observed")).unwrap(), "lease protected");
        assert!(crate::factory_target_cache::owner::for_retirement(&root, &repo).unwrap().is_some());
        assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn runner_discards_legacy_shared_fingerprints_cas_a7cf() {
        use std::os::unix::fs::MetadataExt;

        let _env =
            crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let snapshot = dir.path().join("snapshot");
        std::fs::create_dir(&snapshot).unwrap();
        let source = snapshot.join("invoked.timestamp");
        std::fs::write(&source, b"another lane's freshness").unwrap();
        for profile in ["debug", "aarch64-apple-darwin/debug"] {
            let shared = repo
                .join("target")
                .join(profile)
                .join(".fingerprint/cas-types-abc");
            std::fs::create_dir_all(&shared).unwrap();
            std::fs::hard_link(&source, shared.join("invoked.timestamp")).unwrap();
            // Even records Cargo already replaced privately are suspect when
            // this unit still has a shared invocation timestamp.
            std::fs::write(shared.join("lib-cas_types"), b"possibly poisoned").unwrap();
        }
        let private = repo.join("target/debug/.fingerprint/warm-abc/lib-warm");
        std::fs::create_dir_all(private.parent().unwrap()).unwrap();
        std::fs::write(&private, b"private freshness").unwrap();
        let artifact = repo.join("target/debug/deps/libwarm.rmeta");
        std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        std::fs::hard_link(&source, &artifact).unwrap();
        let fake = dir.path().join("fake-cargo");
        fake_cargo(
            &fake,
            r#"
[ ! -e target/debug/.fingerprint/cas-types-abc ] || exit 3
[ ! -e target/aarch64-apple-darwin/debug/.fingerprint/cas-types-abc ] || exit 4
[ -f target/debug/.fingerprint/warm-abc/lib-warm ] || exit 5
[ -f target/debug/deps/libwarm.rmeta ] || exit 6
"#,
        );
        let args = vec!["-p".into(), "cas".into(), "--lib".into()];
        execute_at(&root, &args, &repo, &fake).unwrap();
        execute_at(&root, &args, &repo, &fake).unwrap();
        assert_eq!(std::fs::read(&private).unwrap(), b"private freshness");
        assert_eq!(std::fs::read(&source).unwrap(), b"another lane's freshness");
        assert_eq!(
            std::fs::metadata(&artifact).unwrap().ino(),
            std::fs::metadata(&source).unwrap().ino()
        );
        assert!(passing_receipt(&root, &repo, &fixture_head(&repo)).is_some());
    }

    /// cas-fa0f (cas-de02 rollout 01a2001e:361-365): a refused detached run
    /// exited and woke its worker, which re-armed a retry, each wake re-sending
    /// its whole context. At a one-slot cap, real `--detach` launches now queue:
    /// the second starts only after the first frees the slot, a producer killed
    /// while queued is reported once, and each run wakes its worker once.
    #[cfg(unix)]
    #[test]
    fn detached_runs_queue_for_one_slot_and_wake_once_cas_fa0f() {
        const NAME: &str = "factory_worker_check::tests::detached_runs_queue_for_one_slot_and_wake_once_cas_fa0f";
        let args = ["-p", "cas", "--lib"].map(str::to_owned);
        match std::env::var("CAS_FA0F_CHILD").as_deref() {
            // `cargo check ... > log 2>&1 &`, which the worker guard routes here.
            Ok("launch") => {
                let root = PathBuf::from(std::env::var("CAS_FA0F_ROOT").unwrap());
                let shim = PathBuf::from(std::env::var("CAS_FA0F_SHIM").unwrap());
                execute_detached_with(&shim, &root, &args, None, &[]).unwrap();
                return;
            }
            // The detached session's `cas factory worker-check --completion-id <id> -- <args>`.
            Ok("produce") => {
                let argv: Vec<String> = std::env::var("CAS_FA0F_ARGV").unwrap().lines().map(str::to_owned).collect();
                let after = |flag: &str| argv[argv.iter().position(|arg| arg == flag).unwrap() + 1].clone();
                let root = PathBuf::from(after("--cas-root"));
                let cwd = std::env::current_dir().unwrap();
                let cargo = root.join(format!("cargo-{}", cwd.file_name().unwrap().to_string_lossy()));
                let result = crate::factory_worker_runs::monitor(&root, &after("--completion-id"),
                    || execute_at(&root, &args, &cwd, &cargo));
                std::process::exit(i32::from(result.is_err()));
            }
            _ => {}
        }
        use crate::store::{open_agent_store, open_prompt_queue_store, open_task_store};
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders=1\n").unwrap();
        let agents = open_agent_store(&root).unwrap();
        agents.init().unwrap();
        let tasks = open_task_store(&root).unwrap();
        tasks.init().unwrap();
        let release = root.join("release");
        let workers = ["first", "second", "changed", "killed"];
        for name in workers {
            let repo = root.join("worktrees").join(name);
            fixture_commit(&repo);
            let mut worker = cas_types::Agent::new_with_role(format!("{name}-id"), name.into(), cas_types::AgentRole::Worker);
            worker.factory_session = Some("fa0f-session".into());
            worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
            worker.metadata.insert("clone_path".into(), repo.display().to_string());
            agents.register(&worker).unwrap();
            let mut task = cas_types::Task::new(format!("cas-{name}"), "queued capped run".into());
            task.status = cas_types::TaskStatus::InProgress;
            task.assignee = Some(name.into());
            tasks.add(&task).unwrap();
            agents.try_claim(&task.id, &worker.id, 3600, Some("working")).unwrap();
        }
        let started = root.join("first-started");
        fake_cargo(&root.join("cargo-first"), &format!(
            "touch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done", started.display(), release.display()));
        // Building before the first run frees its slot is the failure.
        fake_cargo(&root.join("cargo-second"), &format!("[ -f '{}' ] || exit 9", release.display()));
        fake_cargo(&root.join("cargo-killed"), "exit 0");
        let changed_started = root.join("changed-started");
        fake_cargo(&root.join("cargo-changed"), &format!("touch '{}'", changed_started.display()));
        let exe = std::env::current_exe().unwrap();
        let shim = root.join("cas-stand-in");
        fake_cargo(&shim, &format!(
            "CAS_FA0F_ARGV=$(printf '%s\\n' \"$@\") CAS_FA0F_CHILD=produce exec '{}' --exact {NAME} --nocapture --test-threads=1",
            exe.display()));
        let launch = |name: &str| {
            let log = root.join(format!("{name}.log"));
            let output = std::fs::File::create(&log).unwrap();
            let status = crate::bounded_process::Command::new(&exe)
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .current_dir(root.join("worktrees").join(name))
                .env("CAS_FA0F_CHILD", "launch").env("CAS_FA0F_ROOT", &root).env("CAS_FA0F_SHIM", &shim)
                .stdout(output.try_clone().unwrap()).stderr(output)
                .status().unwrap();
            assert!(status.success(), "{}", std::fs::read_to_string(&log).unwrap_or_default());
        };
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !done() {
                let logs = workers.map(|name| std::fs::read_to_string(root.join(format!("{name}.log"))).unwrap_or_default());
                assert!(std::time::Instant::now() < deadline, "{what}: {logs:#?}");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        };
        let queued = |name: &str| crate::factory_capacity_wait::view(&root, &format!("{name}-id"), chrono::Utc::now()).unwrap().is_some();
        let run = |name: &str| crate::factory_worker_runs::snapshot(&root, name, None, chrono::Utc::now()).unwrap();
        let wakes = |name: &str| open_prompt_queue_store(&root).unwrap()
            .peek_for_targets(&[name], Some("fa0f-session"), 10).unwrap().len();

        launch("first");
        wait_for("first run holds the only slot", &|| started.exists());
        // Queue in a known order: an earlier equal-priority waiter goes first.
        launch("second");
        wait_for("second run queues", &|| queued("second"));
        launch("changed");
        wait_for("changed run queues", &|| queued("changed"));
        let changed_repo = root.join("worktrees/changed");
        let submitted_head = fixture_head(&changed_repo);
        std::fs::write(changed_repo.join("lib.rs"), "pub fn later_input() {}\n").unwrap();
        fixture_commit_as(&changed_repo, "source changed after submit");
        let later_head = fixture_head(&changed_repo);
        launch("killed");
        wait_for("killed run queues", &|| queued("killed"));
        for name in ["second", "killed"] {
            assert!(run(name).running && run(name).completion.is_none(), "{name} waits instead of exiting");
            assert_eq!(wakes(name), 0, "{name}: waiting sends no wake");
        }

        // SIGKILL the queued producer this test launched; the daemon's
        // detached-run scan reports it exactly once.
        let producer = std::fs::read_dir(root.join("worker-runs")).unwrap()
            .map(|entry| serde_json::from_slice::<serde_json::Value>(&std::fs::read(entry.unwrap().path()).unwrap_or_default()))
            .filter_map(Result::ok)
            .find(|run| run["worker"] == "killed").unwrap()["pid"].as_u64().unwrap() as i32;
        assert_eq!(unsafe { libc::kill(producer, libc::SIGKILL) }, 0);
        wait_for("killed producer exits", &|| !run("killed").running);
        for _ in 0..2 {
            crate::factory_worker_runs::reconcile(&root, Some("fa0f-session"), chrono::Utc::now()).unwrap();
        }
        assert_eq!(wakes("killed"), 1, "a run lost while queued is reported once");

        std::fs::write(&release, "").unwrap();
        wait_for("live runs finish", &|| ["first", "second", "changed"].iter().all(|name| run(name).completion.is_some()));
        crate::factory_worker_runs::reconcile(&root, Some("fa0f-session"), chrono::Utc::now()).unwrap();
        for name in ["first", "second"] {
            assert_eq!(run(name).completion.unwrap().exit_code, Some(0), "{name} ran after admission");
            let rows = open_prompt_queue_store(&root).unwrap()
                .peek_for_targets(&[name], Some("fa0f-session"), 10).unwrap();
            assert_eq!(rows.len(), 1, "{name}: exactly one completion wake");
            assert!(rows[0].prompt.contains("check: PASS "), "{name}: the wake carries the receipt");
        }
        assert!(!queued("second"), "admission ends the wait");
        assert_eq!(run("changed").completion.unwrap().exit_code, Some(1));
        assert!(!changed_started.exists(), "a queued run must not start Cargo on changed inputs");
        for head in [submitted_head, later_head] {
            assert!(passing_receipt(&root, &changed_repo, &head).is_none());
        }
    }

    /// Capacity is waiting for local resources, not a yielded task.
    #[cfg(unix)]
    #[tokio::test]
    async fn capacity_refusals_keep_lease_and_escalate_once_cas_dd28() {
        use crate::mcp::{CasCore, CasService};
        use crate::store::{open_agent_store, open_supervisor_queue_store, open_task_store};
        use cas_types::{Agent, AgentRole, Task, TaskStatus};
        use rmcp::handler::server::wrapper::Parameters;
        use rmcp::model::ContentBlock;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_FACTORY_SESSION", "capacity-fixture");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        env.set("CAS_ROOT", &root);
        std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders=1\n").unwrap();
        let agents = open_agent_store(&root).unwrap();
        agents.init().unwrap();
        for (id, name, role) in [
            ("capacity-worker", "worker", AgentRole::Worker),
            ("capacity-supervisor", "capacity-lead", AgentRole::Supervisor),
        ] {
            let mut agent = Agent::new_with_role(id.into(), name.into(), role);
            agent.factory_session = Some("capacity-fixture".into());
            agents.register(&agent).unwrap();
        }
        let tasks = open_task_store(&root).unwrap();
        tasks.init().unwrap();
        let mut task = Task::new("cas-dd28".into(), "wait for build capacity".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("worker".into());
        tasks.add(&task).unwrap();
        agents.try_claim(&task.id, "capacity-worker", 3600, Some("working")).unwrap();
        let lease = agents.get_lease(&task.id).unwrap().unwrap();
        let notices = open_supervisor_queue_store(&root).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("capacity-supervisor".into());
        let service = CasService::new(core, None);
        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "exit 0");
        let args = ["-p", "cas", "--lib"].map(str::to_string);
        let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
        for _ in 0..3 {
            let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();

            assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
            assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().epoch, lease.epoch);
            assert_eq!(notices.pending_count("capacity-supervisor").unwrap(), 0);
        }
        let result = service.factory(Parameters(serde_json::from_value(serde_json::json!({
            "action": "worker_status", "summary_mode": true,
        })).unwrap())).await.unwrap();
        let status = result.content.into_iter().filter_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text), _ => None,
        }).collect::<Vec<_>>().join("\n");
        // pin: capacity wait and next retry identify resource waiting to workers and supervisors.

        assert!(status.contains("max_concurrent_builders=1"), "{status}");
        assert_eq!(status.matches("Capacity wait:").count(), 1);
        let wait = crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().unwrap();
        let retry_at = wait.since + chrono::Duration::minutes(2);
        let repeated = crate::factory_capacity_wait::record_refusal(&root, &repo,
            "memory PSI some avg10 25% exceeds 10%", retry_at).unwrap().unwrap();
        assert_eq!(repeated.since, wait.since, "retry cannot reset the escalation deadline");
        assert_eq!(repeated.next_retry, retry_at + chrono::Duration::seconds(120));
        for (minutes, expected_pages) in [(19, 0), (20, 1), (21, 1), (30, 1)] {
            // The daemon uses this same reconciliation entry with wall time;
            // passing time here needs neither a sleep nor a fake store.
            crate::factory_capacity_wait::reconcile(&root, Some("capacity-fixture"),
                wait.since + chrono::Duration::minutes(minutes)).unwrap();
            assert_eq!(notices.pending_count("capacity-supervisor").unwrap(), expected_pages);
            assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
            assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().epoch, lease.epoch);
        }
        // The actual deadline row must reach a quiet supervisor, not merely
        // exist in the outbox. Use its stored origin and the daemon's real
        // pane-wake policy; queue acceptance alone cannot prove AC3.
        let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(100).unwrap();
        let wake_rows: Vec<_> = rows.iter().filter(|row| row.source.starts_with("supervisor-notice:")).collect();
        assert_eq!(wake_rows.len(), 1, "one episode queues one supervisor wake row");
        let row = wake_rows[0];
        use crate::ui::factory::daemon::{FactoryDaemon, runtime::queue_and_events::{PaneWakeState, ToolCallEvidence}};
        let data = cas_factory::DirectorData::load_fast(&root).unwrap();
        let sender = FactoryDaemon::wake_sender_from_origin(row.origin.as_ref(), None);
        let wake = FactoryDaemon::supervisor_wake_decision(
            &data, "capacity-lead", "capacity-lead", &sender, &row.source, &row.prompt,
            PaneWakeState { composer_dirty: false, ready_for_injection: true,
                silent_for: Some(std::time::Duration::from_secs(45)), tool_call: ToolCallEvidence::Idle },
            wait.since + chrono::Duration::minutes(30));
        assert!(wake.allowed, "deadline notice must wake a quiet supervisor: {}", wake.reason);
        drop(held);
        execute_at(&root, &args, &repo, &fake).unwrap();
        assert!(crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().is_none(), "admission clears the episode");
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(agents.get_lease(&task.id).unwrap().unwrap().epoch, lease.epoch);

        // Explicit need uses the existing durable worker message immediately,
        // and consumes the same episode's later automatic escalation.
        let _held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("capacity-worker".into());
        let worker = CasService::new(core, None);
        let mut other = Agent::new_with_role(
            "other-supervisor".into(), "other-lead".into(), AgentRole::Supervisor,
        );
        other.factory_session = Some("other-session".into());
        agents.register(&other).unwrap();
        let mut last_need = None;
        for (target, consumes_notice) in [
            ("supervisor", true), ("other-lead", false), ("capacity-lead", true),
        ] {
            crate::factory_capacity_wait::admitted(&root, &repo).unwrap();
            assert!(execute_at(&root, &args, &repo, &fake).is_err());
            let mut explicit =
                crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now())
                    .unwrap()
                    .unwrap();
            // A stale admission reservation still belongs to the live episode.
            explicit.since -= chrono::Duration::minutes(6);
            explicit.next_retry = explicit.since + chrono::Duration::seconds(120);
            let explicit_path = std::fs::read_dir(root.join("capacity-waits"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.extension().is_some_and(|ext| ext == "json"))
                .unwrap();
            std::fs::write(explicit_path, serde_json::to_vec(&explicit).unwrap()).unwrap();
            assert!(
                crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now())
                    .unwrap()
                    .is_none(),
                "gap exceeds admission freshness"
            );
            let need = format!("Need storage assistance to repair the scratch volume ({target})");
            let delivered = worker
                .coordination(Parameters(
                    serde_json::from_value(serde_json::json!({
                        "action": "message", "target": target, "task_id": task.id,
                        "blocker": true, "summary": "Storage repair needed", "message": need,
                    }))
                    .unwrap(),
                ))
                .await
                .unwrap();
            assert_ne!(delivered.is_error, Some(true), "{delivered:?}");
            let resolved_target = if target == "supervisor" { "capacity-lead" } else { target };
            assert_eq!(
                crate::store::open_prompt_queue_store(&root)
                    .unwrap()
                    .peek_all(100)
                    .unwrap()
                    .iter()
                    .filter(|prompt| prompt.target == resolved_target && prompt.prompt.contains(&need))
                    .count(),
                1,
                "exactly one explicit assistance page is durably queued"
            );
            let after_need = notices.pending_count("capacity-supervisor").unwrap();
            crate::factory_capacity_wait::reconcile(
                &root,
                Some("capacity-fixture"),
                explicit.since + chrono::Duration::minutes(25),
            )
            .unwrap();
            assert_eq!(
                notices.pending_count("capacity-supervisor").unwrap(),
                after_need + usize::from(!consumes_notice),
                "a blocker sent to {target} only consumes its owner's automatic notice"
            );
            last_need = Some((
                explicit.since, notices.pending_count("capacity-supervisor").unwrap(),
            ));
        }
        let (explicit_since, after_need) = last_need.unwrap();

        // A replacement lease cannot inherit an earlier wait or its deadline.
        assert!(agents.release_lease_if_owner_epoch(&task.id, "capacity-worker", lease.epoch, "new ownership generation").unwrap());
        agents.try_claim(&task.id, "capacity-worker", 3600, Some("resumed")).unwrap();
        assert!(crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().is_none());
        crate::factory_capacity_wait::reconcile(&root, Some("capacity-fixture"), explicit_since + chrono::Duration::minutes(30)).unwrap();
        assert_eq!(notices.pending_count("capacity-supervisor").unwrap(), after_need);
    }

    /// Nov 13 replay: load falls between load refusals and then below the
    /// limit. Each refusal, worker_status and the 20-minute notice report the
    /// load measured when they are produced, not the first or last refusal's.
    #[cfg(unix)]
    #[tokio::test]
    async fn capacity_wait_reports_load_measured_at_each_report_cas_243a() {
        use crate::mcp::{CasCore, CasService};
        use crate::store::{open_agent_store, open_task_store};
        use cas_types::{Agent, AgentRole, Task, TaskStatus};
        use rmcp::handler::server::wrapper::Parameters;
        use rmcp::model::ContentBlock;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        // The guard is the subject here; the host fixture below supplies load.
        env.remove("CAS_FACTORY_BUILD_GUARD");
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_FACTORY_SESSION", "capacity-fixture");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        env.set("CAS_ROOT", &root);
        let agents = open_agent_store(&root).unwrap();
        agents.init().unwrap();
        for (id, name, role) in [
            ("capacity-worker", "worker", AgentRole::Worker),
            ("capacity-supervisor", "capacity-lead", AgentRole::Supervisor),
        ] {
            let mut agent = Agent::new_with_role(id.into(), name.into(), role);
            agent.factory_session = Some("capacity-fixture".into());
            agents.register(&agent).unwrap();
        }
        let tasks = open_task_store(&root).unwrap();
        tasks.init().unwrap();
        let mut task = Task::new("cas-243a".into(), "wait for load".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("worker".into());
        tasks.add(&task).unwrap();
        agents.try_claim(&task.id, "capacity-worker", 3600, Some("working")).unwrap();
        let proc = dir.path().join("proc");
        std::fs::create_dir_all(&proc).unwrap();
        let _host = crate::factory_build_guard::host_fixture::HostFixture::new(&root, &proc);
        let cpus = std::thread::available_parallelism().unwrap().get() as f64;
        let set_load = |load: f64| std::fs::write(proc.join("loadavg"), format!("{load:.2} 0 0 1/1 1\n")).unwrap();
        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "exit 0");
        let args = ["-p", "cas", "--lib"].map(str::to_string);

        let (first, second, live) = (cpus * 3.0 + 0.36, cpus * 2.0 + 0.64, cpus * 0.25);
        set_load(first);
        let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();
        assert!(refused.contains(&format!("load {first:.2}")), "{refused}");
        set_load(second);
        let refused = execute_at(&root, &args, &repo, &fake).unwrap_err().to_string();
        assert!(refused.contains(&format!("load {second:.2}")) && !refused.contains(&format!("{first:.2}")), "{refused}");

        set_load(live);
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("capacity-supervisor".into());
        let result = CasService::new(core, None).factory(Parameters(serde_json::from_value(serde_json::json!({
            "action": "worker_status", "summary_mode": true,
        })).unwrap())).await.unwrap();
        let status = result.content.into_iter().filter_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text), _ => None,
        }).collect::<Vec<_>>().join("\n");
        assert!(status.contains(&format!("load_1m={live:.2}")), "{status}");
        let wait = crate::factory_capacity_wait::view(&root, "capacity-worker", chrono::Utc::now()).unwrap().unwrap();
        crate::factory_capacity_wait::reconcile(&root, Some("capacity-fixture"),
            wait.since + chrono::Duration::minutes(20)).unwrap();
        let notices = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(100).unwrap();
        let notice = notices.iter().find(|row| row.source.starts_with("supervisor-notice:")).expect("20-minute notice");
        assert!(notice.prompt.contains(&format!("load_1m={live:.2}")), "{}", notice.prompt);
    }

    #[cfg(unix)]
    #[test]
    fn higher_priority_capacity_waiter_gets_next_slot_and_lower_priority_progresses() {
        use crate::store::{open_agent_store, open_task_store};
        use cas_types::{Agent, AgentRole, Priority, Task, TaskStatus};

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[factory]\nmax_concurrent_builders=1\n",
        )
        .unwrap();
        let agents = open_agent_store(&root).unwrap();
        agents.init().unwrap();
        let tasks = open_task_store(&root).unwrap();
        tasks.init().unwrap();

        let mut repos = Vec::new();
        for (worker_id, worker_name, task_id, priority) in [
            (
                "priority-p2-worker",
                "priority-p2",
                "cas-priority-p2",
                Priority::MEDIUM,
            ),
            (
                "priority-p0-worker",
                "priority-p0",
                "cas-priority-p0",
                Priority::CRITICAL,
            ),
        ] {
            let mut agent = Agent::new_with_role(
                worker_id.into(),
                worker_name.into(),
                AgentRole::Worker,
            );
            agent.factory_session = Some(format!("session-{worker_name}"));
            agents.register(&agent).unwrap();
            let mut task = Task::new(task_id.into(), "wait for a builder slot".into());
            task.status = TaskStatus::InProgress;
            task.assignee = Some(worker_name.into());
            task.priority = priority;
            tasks.add(&task).unwrap();
            agents
                .try_claim(task_id, worker_id, 3600, Some("working"))
                .unwrap();
            let repo = root.join("worktrees").join(worker_name);
            fixture_commit(&repo);
            repos.push(repo);
        }

        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "exit 0");
        let args = ["-p", "cas", "--lib"].map(str::to_string);
        let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
        let p2_wait = execute_at(&root, &args, &repos[0], &fake)
            .unwrap_err()
            .to_string();
        let p0_wait = execute_at(&root, &args, &repos[1], &fake)
            .unwrap_err()
            .to_string();
        drop(held);

        let p2_retried = execute_at(&root, &args, &repos[0], &fake)
            .err()
            .map(|error| error.to_string());
        let p0_admitted_first = execute_at(&root, &args, &repos[1], &fake).is_ok();
        let p2_admitted_after = execute_at(&root, &args, &repos[0], &fake).is_ok();

        // A long-waiting P2 ages into P0 and breaks ties by its earlier wait
        // time, so a stream of newly queued P0 work cannot starve it forever.
        let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
        execute_at(&root, &args, &repos[0], &fake).unwrap_err();
        execute_at(&root, &args, &repos[1], &fake).unwrap_err();
        let p2_wait_path = std::fs::read_dir(root.join("capacity-waits"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                std::fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|wait| wait["worker_id"].as_str().map(str::to_owned))
                    .as_deref()
                    == Some("priority-p2-worker")
            })
            .unwrap();
        let mut p2_wait_record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&p2_wait_path).unwrap()).unwrap();
        p2_wait_record["since"] = serde_json::json!(
            (chrono::Utc::now() - chrono::Duration::minutes(45)).to_rfc3339()
        );
        p2_wait_record["next_retry"] = serde_json::json!(
            (chrono::Utc::now() - chrono::Duration::minutes(43)).to_rfc3339()
        );
        std::fs::write(&p2_wait_path, serde_json::to_vec(&p2_wait_record).unwrap()).unwrap();
        assert!(crate::factory_capacity_wait::view(&root, "priority-p2-worker", chrono::Utc::now()).unwrap().is_none());
        let aged = crate::factory_capacity_wait::record_refusal(
            &root, &repos[0], "retry after a gap longer than four minutes", chrono::Utc::now(),
        ).unwrap().unwrap();
        assert_eq!(aged.since, serde_json::from_value::<chrono::DateTime<chrono::Utc>>(p2_wait_record["since"].clone()).unwrap(), "retry preserves aging across the gap");
        assert!(aged.cause.starts_with("priority=P0"), "{}", aged.cause);
        drop(held);

        let p0_aged_p2_block = execute_at(&root, &args, &repos[1], &fake)
            .err()
            .map(|error| error.to_string());
        let p2_aged_admitted = execute_at(&root, &args, &repos[0], &fake).is_ok();
        let p0_admitted_after_aged_p2 = execute_at(&root, &args, &repos[1], &fake).is_ok();

        let mut failures = Vec::new();
        if !p2_wait.contains("priority=P2") {
            failures.push(format!("P2 refusal omitted its priority: {p2_wait}"));
        }
        if !p0_wait.contains("priority=P0") {
            failures.push(format!("P0 refusal omitted its priority: {p0_wait}"));
        }
        if !p2_retried
            .as_deref()
            .is_some_and(|message| message.contains("queued behind priority=P0"))
        {
            failures.push(format!("P2 retry was not queued behind P0: {p2_retried:?}"));
        }
        if !p0_admitted_first || !p2_admitted_after {
            failures.push("P0 did not go first while P2 later progressed".to_string());
        }
        if !p0_aged_p2_block
            .as_deref()
            .is_some_and(|message| message.contains("queued behind priority=P0"))
        {
            failures.push(format!("aged P2 did not precede fresh P0: {p0_aged_p2_block:?}"));
        }
        if !p2_aged_admitted || !p0_admitted_after_aged_p2 {
            failures.push("aged P2 or the following P0 failed to make progress".to_string());
        }
        assert!(
            failures.is_empty(),
            "priority admission failed: {}",
            failures.join("; ")
        );
    }

    #[cfg(unix)]
    #[test]
    fn one_higher_priority_waiter_does_not_reserve_multiple_free_slots() {
        use cas_types::Priority;

        let _env = crate::test_support::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_BUILD_GUARD",
            "off",
        )]);
        let dir = tempfile::tempdir().unwrap();
        let root = capacity_test_root(dir.path(), 3);
        let lower_repo = root.join("worktrees/priority-lower");
        let higher_repo = root.join("worktrees/priority-higher");
        fixture_commit(&lower_repo);
        fixture_commit(&higher_repo);
        register_capacity_worker(
            &root,
            "lower-worker",
            "priority-lower",
            "cas-lower",
            Priority::MEDIUM,
            &lower_repo,
        );
        register_capacity_worker(
            &root,
            "higher-worker",
            "priority-higher",
            "cas-higher",
            Priority::CRITICAL,
            &higher_repo,
        );

        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "exit 0");
        let args = ["-p", "cas", "--lib"].map(str::to_string);
        let slots = root.join("worker-check-slots");
        let occupied = (0..3).map(|_| acquire_slot(&slots, 3).unwrap()).collect::<Vec<_>>();
        assert!(execute_at(&root, &args, &higher_repo, &fake).is_err());
        drop(occupied);

        // One occupied slot leaves two available; one higher-ranked waiter
        // consumes one of them, so the lower-ranked build can use the other.
        let occupied = acquire_slot(&slots, 3).unwrap();
        let lower_result = execute_at(&root, &args, &lower_repo, &fake);
        drop(occupied);
        assert!(
            lower_result.is_ok(),
            "one free slot remains beyond the higher-priority waiter's demand: {lower_result:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn expired_capacity_wait_does_not_block_lower_priority_build() {
        use cas_types::Priority;

        let _env = crate::test_support::TestEnvGuard::with_vars(&[(
            "CAS_FACTORY_BUILD_GUARD",
            "off",
        )]);
        let dir = tempfile::tempdir().unwrap();
        let root = capacity_test_root(dir.path(), 1);
        let lower_repo = root.join("worktrees/priority-lower");
        let higher_repo = root.join("worktrees/priority-higher");
        fixture_commit(&lower_repo);
        fixture_commit(&higher_repo);
        register_capacity_worker(
            &root,
            "lower-worker",
            "priority-lower",
            "cas-lower",
            Priority::MEDIUM,
            &lower_repo,
        );
        register_capacity_worker(
            &root,
            "higher-worker",
            "priority-higher",
            "cas-higher",
            Priority::CRITICAL,
            &higher_repo,
        );

        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "exit 0");
        let args = ["-p", "cas", "--lib"].map(str::to_string);
        let held = acquire_slot(&root.join("worker-check-slots"), 1).unwrap();
        assert!(execute_at(&root, &args, &higher_repo, &fake).is_err());
        drop(held);

        let wait_path = std::fs::read_dir(root.join("capacity-waits"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                std::fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|wait| wait["worker_id"].as_str().map(str::to_owned))
                    .as_deref()
                    == Some("higher-worker")
            })
            .unwrap();
        let expired = chrono::Utc::now() - chrono::Duration::minutes(5);
        let mut wait: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&wait_path).unwrap()).unwrap();
        wait["next_retry"] = serde_json::json!(expired.to_rfc3339());
        std::fs::write(&wait_path, serde_json::to_vec(&wait).unwrap()).unwrap();

        assert!(
            execute_at(&root, &args, &lower_repo, &fake).is_ok(),
            "an expired higher-priority wait must not refuse the lower build"
        );
        assert!(
            crate::factory_capacity_wait::view(&root, "higher-worker", chrono::Utc::now())
                .unwrap()
                .is_none(),
            "an admission-expired wait is no longer shown as queued"
        );
        crate::factory_capacity_wait::reconcile(
            &root,
            Some("session-priority-higher"),
            chrono::Utc::now(),
        )
        .unwrap();
        assert!(
            wait_path.exists(),
            "reconciliation must retain escalation history for a live task lease"
        );
    }

    #[cfg(unix)]
    #[test]
    fn capacity_binding_skips_missing_task_lease_cas_2083() {
        use crate::store::{open_agent_store, open_task_store};
        use cas_types::{Priority, TaskStatus};

        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = capacity_test_root(dir.path(), 1);
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        register_capacity_worker(
            &root,
            "worker-id",
            "worker",
            "cas-live",
            Priority::MEDIUM,
            &repo,
        );
        let agents = open_agent_store(&root).unwrap();
        agents
            .try_claim("cas-missing", "worker-id", 3600, Some("orphaned lease"))
            .unwrap();
        let wait = crate::factory_capacity_wait::record_refusal(
            &root,
            &repo,
            "fixture capacity refusal",
            chrono::Utc::now(),
        )
        .expect("missing task leases are skipped")
        .unwrap();
        assert_eq!(wait.task_id, "cas-live");
        assert!(
            agents.get_lease("cas-missing").unwrap().is_some(),
            "scanning does not mutate leases"
        );
        assert_eq!(
            open_task_store(&root)
                .unwrap()
                .get("cas-live")
                .unwrap()
                .status,
            TaskStatus::InProgress
        );
    }

    #[cfg(unix)]
    #[test]
    fn unresolved_capacity_wait_binding_does_not_abort_build() {
        use cas_types::Priority;

        let _env =
            crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let root = capacity_test_root(dir.path(), 1);
        let shared_repo = root.join("worktrees/shared");
        fixture_commit(&shared_repo);
        register_capacity_worker(
            &root,
            "worker-one",
            "worker-one",
            "cas-one",
            Priority::MEDIUM,
            &shared_repo,
        );
        register_capacity_worker(
            &root,
            "worker-two",
            "worker-two",
            "cas-two",
            Priority::MEDIUM,
            &shared_repo,
        );

        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "printf called >> \"$PWD/target/cargo-ran\"\nexit 0");
        std::fs::create_dir_all(shared_repo.join("target")).unwrap();
        let args = ["-p", "cas", "--lib"].map(str::to_string);

        let result = execute_at(&root, &args, &shared_repo, &fake);
        assert!(
            result.is_ok(),
            "ambiguous capacity-wait binding should warn and continue: {result:?}"
        );
        assert!(
            shared_repo.join("target/cargo-ran").exists(),
            "Cargo still runs when task ownership cannot be resolved"
        );
        std::fs::remove_file(shared_repo.join("target/cargo-ran")).unwrap();
        std::fs::create_dir_all(root.join("capacity-waits")).unwrap();
        std::fs::write(root.join("capacity-waits/broken.json"), b"{not json").unwrap();
        let result = execute_at(&root, &args, &shared_repo, &fake);
        assert!(
            result.is_ok(),
            "episode-clear failure must not abort an admitted build: {result:?}"
        );
        assert!(
            shared_repo.join("target/cargo-ran").exists(),
            "admitted Cargo still runs"
        );
    }

    #[cfg(unix)]
    #[test]
    fn declared_loopback_database_url_reaches_javascript_children_gh2036() {
        use clap::Parser;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        env.remove("CAS_SESSION_ID");
        env.remove("LEGAL_TEST_DATABASE_URL");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("postgresql://postgres@127.0.0.1:{}/postgres", listener.local_addr().unwrap().port());
        let input = format!("LEGAL_TEST_DATABASE_URL={url}");
        for local in ["postgresql://localhost/db", "postgres://127.0.0.2/db", "postgresql://[::1]/db"] {
            assert!(javascript_test_environment_spec(&format!("TEST_DATABASE_URL={local}")).is_some());
        }
        for spec in [
            "TEST_DATABASE_URL=postgresql://db.example.invalid/db",
            "TEST_DATABASE_URL=postgresql://postgres:private@localhost/db",
            "TEST_DATABASE_URL=postgresql://localhost/db?host=db.example.invalid",
            "TEST_DATABASE_URL=postgresql://localhost/db#private",
            "TEST_DATABASE_URL=https://localhost/db",
            "DATABASE_URL=postgresql://localhost/db",
            "CAS_SESSION_ID=other", "PATH=/tmp", "HOME=/tmp",
        ] {
            assert!(validate_test_environment(&["node".into(), "--test".into(), "db.test.mjs".into()], &[spec.into()]).is_err());
        }
        for runner in ["node", "jest"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join(".cas");
            let repo = root.join("worktrees/worker");
            fixture_commit(&repo);
            std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders=1\n").unwrap();
            std::fs::write(repo.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
            std::fs::write(repo.join("package.json"), "{}\n").unwrap();
            let file = "database.integration.test.mjs";
            let source = |body: &str| format!(
                "import {{ test }} from 'node:test';\nimport assert from 'node:assert/strict';\nimport {{ appendFileSync }} from 'node:fs';\ntest('db-fixture', () => {{ {body} }});\n"
            );
            std::fs::write(repo.join(file), source("throw new Error('before correction');")).unwrap();
            fixture_commit_as(&repo, "integration fixture");
            std::fs::write(repo.join(file), source(&format!(
                "assert.equal(process.env.LEGAL_TEST_DATABASE_URL, {}); appendFileSync('target/database-runs', '1');",
                serde_json::to_string(&url).unwrap(),
            ))).unwrap();
            fixture_commit_as(&repo, "correct integration fixture");
            std::fs::create_dir_all(repo.join("target")).unwrap();
            if runner == "jest" {
                // Framework boundary: report skipped unless the actual child
                // receives this fixture input, matching the incident's predicate.
                std::fs::create_dir_all(repo.join("node_modules/.bin")).unwrap();
                fake_cargo(&repo.join("node_modules/.bin/jest"), &format!(r#"exec python3 - "$@" <<'JEST_PROBE'
import json, os, pathlib, sys
args = sys.argv[1:]
passed = os.environ.get('LEGAL_TEST_DATABASE_URL') == {}
if passed:
    with open('target/database-runs', 'a') as out: out.write('1')
report = {{'success': True, 'testResults': [{{'name': args[-1], 'status': 'passed',
    'assertionResults': [{{'fullName': 'db-fixture', 'status': 'passed' if passed else 'pending'}}]}}]}}
pathlib.Path(args[args.index('--outputFile') + 1]).write_text(json.dumps(report))
JEST_PROBE"#, serde_json::to_string(&url).unwrap()));
            }
            let mut argv = vec!["cas".to_string(), "factory".into(), "worker-check".into(),
                "--cas-root".into(), root.display().to_string(), "--test-env".into(), input.clone(),
                "--".into(), runner.into()];
            if runner == "node" { argv.push("--test".into()); }
            argv.push(file.into());
            let cli = crate::cli::Cli::parse_from(argv);
            let Some(crate::cli::Commands::Factory(factory)) = cli.command else { panic!("fixture factory command"); };
            let Some(crate::cli::factory::FactoryCommands::WorkerCheck { cargo_args, test_env, .. }) = factory.command else { panic!("fixture worker check"); };
            validate_test_environment(&cargo_args, &test_env).unwrap();
            let detached = detached_runner_command_with_run(Path::new("cas"), &root, &cargo_args, None, None, &test_env);
            assert!(detached.get_args().collect::<Vec<_>>().windows(2)
                .any(|pair| pair == [std::ffi::OsStr::new("--test-env"), std::ffi::OsStr::new(&input)]));
            execute_at_with_scope_and_environment(&root, &cargo_args, &repo, Path::new("unused-cargo"), None, None, &test_env).unwrap();
            assert_eq!(std::fs::metadata(repo.join("target/database-runs")).unwrap().len(), 1, "{runner}");
            assert!(std::env::var_os("LEGAL_TEST_DATABASE_URL").is_none(), "input is child-only");
            let head = fixture_head(&repo);
            let receipts = receipt_path(&root, &repo.canonicalize().unwrap(), &head);
            let receipt = std::fs::read_dir(receipts.parent().unwrap()).unwrap().next().unwrap().unwrap();
            let receipt: serde_json::Value = serde_json::from_slice(&std::fs::read(receipt.path()).unwrap()).unwrap();
            let row = &receipt["test"]["stability"]["tests"][0];
            assert_eq!(row["path"], file);
            assert_eq!(row["name"], "db-fixture");
            assert_eq!(row["reason"], "changed-test");
            if runner == "node" {
                // Unknown static alias provenance must widen through the real
                // entry point while retaining the declared child-only fixture.
                std::fs::write(repo.join(file), format!(
                    "import {{ describe, test }} from 'node:test';\nimport assert from 'node:assert/strict';\nimport {{ appendFileSync }} from 'node:fs';\n\
                     const suite = true ? describe : unknown;\nsuite('legal', () => {{ test('db-fixture', () => {{\n\
                     assert.equal(process.env.LEGAL_TEST_DATABASE_URL, {}); appendFileSync('target/database-runs', '1');\n}}); }});\n",
                    serde_json::to_string(&url).unwrap(),
                )).unwrap();
                fixture_commit_as(&repo, "unknown conditional alias");
                std::fs::remove_file(repo.join("target/database-runs")).unwrap();
                execute_at_with_scope_and_environment(&root, &cargo_args, &repo, Path::new("unused-cargo"), None, None, &test_env).unwrap();
                assert_eq!(std::fs::metadata(repo.join("target/database-runs")).unwrap().len(), 1);
                let head = fixture_head(&repo);
                let receipts = receipt_path(&root, &repo.canonicalize().unwrap(), &head);
                let receipt = std::fs::read_dir(receipts.parent().unwrap()).unwrap()
                    .map(|entry| serde_json::from_slice::<serde_json::Value>(&std::fs::read(entry.unwrap().path()).unwrap()).unwrap())
                    .find(|receipt| receipt["head"] == head).unwrap();
                let widened = &receipt["test"]["widened"];
                assert_eq!(widened["scope"]["File"], file);
                assert!(widened["reason"].as_str().unwrap().starts_with("widened:"));
                assert!(std::env::var_os("LEGAL_TEST_DATABASE_URL").is_none());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn isolated_home_prefix_reaches_capped_test_child_gh1694() {
        let mut env = crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        env.set("CAS_SESSION_ID", "worker-home-fixture");
        env.set("CAS_CLONE_PATH", &repo);
        env.set("CAS_HOOK_HARNESS", "claude");
        env.set("GIT_AUTHOR_NAME", "inherited author");
        env.set("GIT_AUTHOR_EMAIL", "author@example.invalid");
        let inherited_home = std::env::var_os("HOME");
        let home = dir.path().join("isolated cargo home");
        std::fs::create_dir(&home).unwrap();
        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, &format!(r#"set -e
python3 - <<'PYENV'
import os
from pathlib import Path
assert os.environ.get('HOME') == {home:?}
assert os.environ.get('CARGO_HOME') == '/fixture/cargo'
assert os.environ.get('RUSTUP_HOME') == '/fixture/rustup'
assert os.environ.get('GIT_CONFIG_GLOBAL') == '/dev/null'
assert os.environ.get('CI') == 'true'
assert not os.environ.get('GIT_AUTHOR_NAME')
assert not os.environ.get('GIT_AUTHOR_EMAIL')
assert os.environ.get('CAS_SESSION_ID') == 'worker-home-fixture'
assert os.environ.get('CARGO_TARGET_DIR') == str(Path.cwd() / 'target')
(Path.cwd() / 'target' / 'isolated-home-observed').write_text('done')
PYENV
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'
"#, home=home.to_str().unwrap()));
        let scope = dir.path().join("scope");
        fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
        // cas-b538: workers no longer reach this runner through the hook; the
        // `--test-env` specs the CLI accepts still reach the capped child.
        let cargo_args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
        let test_env: Vec<String> = [
            format!("HOME={}", home.display()), "CARGO_HOME=/fixture/cargo".into(), "RUSTUP_HOME=/fixture/rustup".into(),
            "GIT_CONFIG_GLOBAL=/dev/null".into(), "CI=true".into(), "-GIT_AUTHOR_NAME".into(), "GIT_AUTHOR_EMAIL=".into(),
        ].into();
        let detached = detached_runner_command_with_run(Path::new("cas"), &root, &cargo_args, None, None, &test_env);
        let detached_args = detached.get_args().collect::<Vec<_>>();
        for spec in &test_env {
            assert!(detached_args.windows(2).any(|pair| pair == [std::ffi::OsStr::new("--test-env"), std::ffi::OsStr::new(spec)]));
        }
        for scope in [None, Some(scope.as_path())] {
            execute_at_with_scope_and_environment(&root, &cargo_args, &repo, &fake, scope, None, &test_env).unwrap();
        }
        assert!(repo.join("target/isolated-home-observed").is_file());
        assert_eq!(std::env::var_os("HOME"), inherited_home);
        assert_eq!(std::env::var("CAS_SESSION_ID").unwrap(), "worker-home-fixture");
        assert_eq!(std::env::var("GIT_AUTHOR_NAME").unwrap(), "inherited author");
        let head = fixture_head(&repo);
        assert_eq!(passing_test_identities(&root, &repo, &head),
            [(head, "cas".into(), "test(worker)".into(), 1)]);
        let named = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"].map(str::to_string);
        for spec in ["CAS_SESSION_ID=other", "-CAS_SESSION_ID", "CAS_AGENT_ROLE=supervisor",
            "CARGO_BUILD_JOBS=64", "CARGO_TARGET_DIR=/tmp", "PATH=/tmp", "RUSTC=/tmp/rustc"] {
            assert!(execute_at_with_scope_and_environment(&root, &named, &repo, &fake, None, None, &[spec.into()]).is_err());
        }
        for command in [
            "CAS_SESSION_ID=other cargo nextest run -p cas --lib -E 'test(worker)'",
            "env -u CAS_SESSION_ID cargo nextest run -p cas --lib -E 'test(worker)'",
            "CARGO_TARGET_DIR=/tmp cargo nextest run -p cas --lib -E 'test(worker)'",
            "HOME=/tmp cargo nextest run -p cas --lib -E 'all()'",
            "HOME=/tmp cargo nextest run -p cas --lib --full -E 'test(worker)'",
            "HOME=/tmp cargo check -p cas --lib",
        ] {
            let request = cas_core::hooks::types::HookInput {
                cwd: repo.display().to_string(), hook_event_name: "PreToolUse".into(),
                tool_name: Some("Bash".into()), agent_role: Some("worker".into()),
                tool_input: Some(serde_json::json!({"command": command})), ..Default::default()
            };
            let output = crate::hooks::handlers::handle_pre_tool_use(&request, Some(&root)).unwrap();
            assert_eq!(serde_json::to_value(output).unwrap().pointer("/hookSpecificOutput/permissionDecision").and_then(|value| value.as_str()), Some("deny"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn targeted_runner_guards_counts_dirty_trees_and_failed_retries() {
        let mut env =
            crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        fixture_commit(&repo);
        let fake = dir.path().join("fake-cargo");
        fake_cargo(
            &fake,
            r#"[ "$CARGO_TARGET_DIR" = "$PWD/target" ] || exit 3
[ "$1 $2 $3 $4 $5 $6" = 'nextest run -p cas --lib -E' ] || exit 4
printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n'"#,
        );
        let args = vec![
            "nextest".into(),
            "run".into(),
            "-p".into(),
            "cas".into(),
            "-E".into(),
            "test(worker)".into(),
        ];
        let head = fixture_head(&repo);
        // The capped runner, after the runtime has already inherited provider
        // credentials.
        let xdg = dir.path().join("private-xdg");
        std::fs::create_dir(&xdg).unwrap();
        for key in ISOLATED_TEST_CREDENTIALS { env.set(key, "fixture-provider-sentinel"); }
        env.set("XDG_CONFIG_HOME", dir.path().join("inherited-xdg"));
        env.set("CAS_SESSION_ID", "worker-env-fixture");
        env.set("CAS_CLONE_PATH", &repo);
        env.set("CAS_HOOK_HARNESS", "claude");
        // cas-b538: workers no longer reach this runner through the hook; the
        // CLI's isolated runner still strips credentials from the child.
        let cargo_args = args.clone();
        let isolated_test_env = Some(xdg.clone());
        let detached = detached_runner_command(Path::new("cas"), &root, &cargo_args, isolated_test_env.as_deref());
        let detached_args = detached.get_args().collect::<Vec<_>>();
        assert!(detached_args.windows(2).any(|pair| pair == [std::ffi::OsStr::new("--isolated-test-env"), xdg.as_os_str()]));
        fake_cargo(&fake, &format!(r#"set -e
python3 - <<'PYENV'
import os
from pathlib import Path
for key in ['NEON_API_KEY', 'NEON_TOKEN', 'VERCEL_TOKEN', 'VERCEL_API_TOKEN']:
    assert key not in os.environ, key + ' leaked into test child'
assert os.environ.get('XDG_CONFIG_HOME') == {xdg:?}, 'private config directory lost'
assert os.environ.get('CAS_SESSION_ID') == 'worker-env-fixture', 'runtime identity lost'
assert os.environ.get('CARGO_TARGET_DIR') == str(Path.cwd() / 'target'), 'private target lost'
assert os.environ.get('CAS_WORKER_NEXTEST_DISCOVERY_TIMEOUT_SECS') == '120', 'discovery bound lost'
(Path.cwd() / 'target' / 'environment-observed').write_text('credential-free private config')
PYENV
printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n'
"#, xdg=xdg.to_str().unwrap()));
        let scope = dir.path().join("scope");
        fake_scope(&scope, "while [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"");
        for scope in [None, Some(scope.as_path())] {
            execute_at_with_scope(&root, &cargo_args, &repo, &fake, scope, isolated_test_env.as_deref()).unwrap();
        }
        assert!(repo.join("target/environment-observed").is_file(), "environment-checking child must execute");
        for key in ISOLATED_TEST_CREDENTIALS { assert!(std::env::var_os(key).is_some(), "parent {key} changed"); }
        assert_eq!(std::env::var_os("XDG_CONFIG_HOME"), Some(dir.path().join("inherited-xdg").into_os_string()));
        fake_cargo(&fake, "printf '     Summary [ 0.01s] 2 tests run: 2 passed, 0 skipped\\n'");
        assert_eq!(
            passing_test_identities(&root, &repo, &head),
            [(head.clone(), "cas".into(), "test(worker)".into(), 2)]
        );
        assert!(passing_receipt(&root, &repo, &head).is_none());
        assert!(passing_test_receipts(&root, &repo, &"b".repeat(40)).is_empty());
        assert!(passing_test_receipts(&root, root.as_path(), &head).is_empty());
        let mut other = args.clone();
        other[5] = "test(other)".into();
        execute_at(&root, &other, &repo, &fake).unwrap();
        assert_eq!(passing_test_receipts(&root, &repo, &head).len(), 2);
        // cas-b38a: the close gate reads the tested packages, once each.
        assert_eq!(passing_test_packages(&root, &repo, &head), ["cas"]);
        assert!(passing_test_packages(&root, &repo, &"b".repeat(40)).is_empty());
        fake_cargo(
            &fake,
            "printf '     Summary [ 0.01s] 0 tests run: 0 passed, 2 skipped\\n'",
        );
        assert!(execute_at(&root, &args, &repo, &fake).is_err());
        assert_eq!(
            passing_test_identities(&root, &repo, &head),
            [(head.clone(), "cas".into(), "test(other)".into(), 2)]
        );
        fake_cargo(&fake, "printf 'no summary\\n'");
        assert!(execute_at(&root, &args, &repo, &fake).is_err());
        fake_cargo(
            &fake,
            "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\\n'\nexit 12",
        );
        assert!(execute_at(&root, &args, &repo, &fake).is_err());
        std::fs::write(repo.join("dirty.rs"), "// dirty").unwrap();
        let _ = execute_at(&root, &args, &repo, &fake)
                .unwrap_err()
                .to_string();
        assert!(execute_at(&root, &args, dir.path(), &fake).is_err());
        std::fs::remove_file(repo.join("dirty.rs")).unwrap();
        fake_cargo(
            &fake,
            "printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\\n'\nprintf dirty > changed.rs",
        );
        assert!(execute_at(&root, &args, &repo, &fake).is_err());
        assert_eq!(passing_test_receipts(&root, &repo, &head).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_processes_respect_cap_and_audit_slot_lifetime() {
        use std::io::{BufRead, Write};
        use std::process::Stdio;
        const CHILD: &str = "CAS_WORKER_CAP_PROCESS_FIXTURE";
        const NAME: &str = "factory_worker_check::tests::concurrent_processes_respect_cap_and_audit_slot_lifetime";
        if let Some(input) = std::env::var_os(CHILD) {
            println!(); // Separate machine-readable lines from libtest's test-name prefix.
            let paths: Vec<PathBuf> = serde_json::from_str(&input.to_string_lossy()).unwrap();
            let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(worker)"]
                .map(str::to_string);
            match execute_at(&paths[0], &args, &paths[1], &paths[2]) {
                Ok(()) => println!("RUNNER_RESULT admitted"),
                Err(error) => println!("RUNNER_RESULT refused: {error:#}"),
            }
            return;
        }
        let _env =
            crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders = 2\n").unwrap();
        let fake = dir.path().join("fake-cargo");
        // A per-payload FIFO holds admitted slots until all N+1 processes
        // answer. Cargo's verified wrapper deliberately gives it null stdin.
        fake_cargo(&fake, r#"printf 'PAYLOAD_STARTED\n'
IFS= read -r release < target/release.fifo
printf '     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n'"#);
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut children = Vec::new();
        let mut readers = Vec::new();
        let mut releases = Vec::new();
        for index in 0..3 {
            let repo = root.join(format!("worktrees/worker-{index}"));
            fixture_commit(&repo);
            std::fs::create_dir(repo.join("target")).unwrap();
            let fifo = repo.join("target/release.fifo");
            assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
            // Hold both ends so opening/writing cannot block during failure
            // cleanup, even for the refused child which never opens its FIFO.
            releases.push(std::fs::OpenOptions::new().read(true).write(true).open(&fifo).unwrap());
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .env(CHILD, serde_json::to_string(&[&root, &repo, &fake]).unwrap())
                .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit())
                .spawn().unwrap();
            let output = child.stdout.take().unwrap();
            let sender = sender.clone();
            readers.push(std::thread::spawn(move || {
                let mut lines = Vec::new();
                for line in std::io::BufReader::new(output).lines() {
                    let line = line.unwrap();
                    if line == "PAYLOAD_STARTED" || line.starts_with("RUNNER_RESULT refused:") {
                        sender.send((index, line.clone())).unwrap();
                    }
                    lines.push(line);
                }
                lines
            }));
            children.push(child);
        }
        let mut events = Vec::new();
        for _ in 0..3 {
            match receiver.recv_timeout(std::time::Duration::from_secs(20)) {
                Ok(event) => events.push(event),
                Err(_) => break,
            }
        }
        // Release before assertions, including a failed handshake, so no
        // payload survives a failed regression.
        for (index, release) in releases.iter_mut().enumerate() {
            if events.len() != 3 || events.iter().any(|(child, line)|
                *child == index && line == "PAYLOAD_STARTED")
            {
                let _ = writeln!(release, "release");
            }
        }
        for child in &mut children {
            assert!(child.wait().unwrap().success());
        }
        let logs: Vec<_> = readers.into_iter().map(|reader| reader.join().unwrap()).collect();
        assert_eq!(events.len(), 3, "all runner processes must answer: {logs:?}");
        assert_eq!(events.iter().filter(|(_, line)| line == "PAYLOAD_STARTED").count(), 2);
        let (_, refusal) = events.iter().find(|(_, line)| line.starts_with("RUNNER_RESULT refused:")).unwrap();

        assert!(refusal.contains("max_concurrent_builders=2"), "{refusal}");
        let mut held_slots = Vec::new();
        for lines in logs.iter().filter(|lines| lines.iter().any(|line| line == "PAYLOAD_STARTED")) {
            // pin: AC3 audit records bind admission/release UTC to one slot,
            // rather than inferring a build lifetime from a reused log inode.
            let stamps: Vec<serde_json::Value> = lines.iter()
                .filter_map(|line| line.strip_prefix("worker-check slot: "))
                .map(|json| serde_json::from_str(json).unwrap()).collect();
            assert_eq!(stamps.len(), 2, "missing admission/release audit: {lines:?}");
            assert_eq!(stamps[0]["event"], "admitted");
            assert_eq!(stamps[1]["event"], "released");
            assert_eq!(stamps[0]["slot"], stamps[1]["slot"]);
            let slot = stamps[0]["slot"].as_u64().unwrap();
            assert!(slot < 2);
            held_slots.push(slot);
            let admitted = chrono::DateTime::parse_from_rfc3339(stamps[0]["utc"].as_str().unwrap()).unwrap();
            let released = chrono::DateTime::parse_from_rfc3339(stamps[1]["utc"].as_str().unwrap()).unwrap();
            assert_eq!(admitted.offset().local_minus_utc(), 0);
            assert!(admitted <= released);
        }
        held_slots.sort_unstable();
        assert_eq!(held_slots, [0, 1]);
        // A subsequent process can acquire a released slot.
        assert!(acquire_slot(&root.join("worker-check-slots"), 2).is_ok());
    }

    /// cas-39f3: `git status` refreshes a stat-dirty index and rewrites it
    /// under `index.lock`; SIGKILL during that write leaves a zero-byte lock
    /// (reproduced: a kill 0.86 s into status on a 5,450-file checkout). The
    /// runner only reads git state, so a builder-cap refusal, like every other
    /// path, must not take the optional index lock at all.
    #[cfg(unix)]
    /// cas-d95c: a verifier's named-test run at a bound head is admitted
    /// against the same builder cap as a worker check, in a checkout under the
    /// counted worktrees root, instead of running as uncounted plain Cargo.
    #[test]
    fn verifier_tests_are_admitted_against_the_builder_cap_cas_d95c() {
        let _env = crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("project");
        fixture_commit(&repo);
        let head = git(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            "[factory]\nmax_concurrent_builders = 1\n",
        )
        .unwrap();
        let slots = root.join("worker-check-slots");
        std::fs::create_dir_all(&slots).unwrap();
        let _held = acquire_slot(&slots, 1).unwrap();
        // Exercise the real verifier-test CLI transport before capped admission.
        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from([
            "cas", "factory", "verifier-test", "--cas-root", root.to_str().unwrap(),
            "--task-id", "cas-proof", "--head", &head, "--",
            "nextest", "run", "-p", "crossterm@0.25.0", "--lib", "-E", "test(take_buffered)",
        ]).unwrap();
        let Some(crate::cli::Commands::Factory(factory)) = cli.command else { panic!("factory command") };
        let Some(crate::cli::factory::FactoryCommands::VerifierTest { cargo_args: args, .. }) = factory.command else { panic!("verifier-test command") };

        crate::store::init_cas_dir(&repo).unwrap();
        crate::store::open_task_store(&root)
            .unwrap()
            .add(&crate::types::Task::new("cas-proof".into(), "proof".into()))
            .unwrap();
        let error = execute_verifier_at(
            &root,
            "cas-proof",
            None,
            &head,
            &args,
            &repo,
            Path::new("/nonexistent/cargo"),
            None,
        )
        .expect_err("the only builder slot is held");
        assert!(
            error.to_string().contains("max_concurrent_builders=1"),
            "{error}"
        );
        let run = std::fs::read_dir(root.join("review-scratch/cas-proof"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(
            git(&run.join("repo"), &["rev-parse", "HEAD"])
                .unwrap()
                .trim(),
            head
        );

        let unnamed: Vec<String> = ["nextest", "run", "-p", "cas"]
            .iter()
            .map(|arg| arg.to_string())
            .collect();
        let error = execute_verifier_at(
            &root,
            "cas-proof",
            None,
            &head,
            &unnamed,
            &repo,
            Path::new("/nonexistent/cargo"),
            None,
        )
        .expect_err("verifiers run named tests only");
    }

    #[test]
    fn builder_cap_refusal_never_takes_the_index_lock_cas_39f3() {
        use std::os::unix::fs::MetadataExt;
        let _env =
            crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders = 1\n").unwrap();
        let repo = root.join("worktrees/worker-39f3");
        fixture_commit(&repo);
        std::fs::create_dir(repo.join("target")).unwrap();
        // Stat-dirty but content-clean: a plain `git status` would refresh
        // and rewrite the index here.
        std::fs::File::options()
            .write(true)
            .open(repo.join(".gitignore"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(30))
            .unwrap();
        let index = repo.join(".git/index");
        let before = std::fs::metadata(&index).unwrap().ino();
        let slots = root.join("worker-check-slots");
        std::fs::create_dir_all(&slots).unwrap();
        let _held = acquire_slot(&slots, 1).unwrap();

        let args: Vec<String> = ["-p", "cas", "--lib"].iter().map(|arg| arg.to_string()).collect();
        let error = execute_at(&root, &args, &repo, Path::new("/nonexistent/cargo"))
            .expect_err("the only builder slot is held");
        assert!(error.to_string().contains("max_concurrent_builders=1"), "{error}");
        assert!(!repo.join(".git/index.lock").exists(), "the refusal left an index.lock");
        assert_eq!(
            std::fs::metadata(&index).unwrap().ino(),
            before,
            "the runner rewrote the index (took the optional index lock)"
        );
        // cas-45cd (GH #2165): a capacity-wait retry of a named test at an
        // unchanged tip is refused before any changed-test classification.
        let named: Vec<String> = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(capacity_wait)"]
            .iter().map(|arg| arg.to_string()).collect();
        stability::rust::CLASSIFICATIONS.set(0);
        for _ in 0..2 {
            let error = execute_at(&root, &named, &repo, Path::new("/nonexistent/cargo"))
                .expect_err("the only builder slot is held");
            assert!(error.to_string().contains("max_concurrent_builders=1"), "{error}");
        }
        assert_eq!(stability::rust::CLASSIFICATIONS.get(), 0, "capacity refusal classified changed tests first");
    }

    /// cas-a8dc: a slot is an flock on an open file description. A child
    /// that another test thread forks holds a copy of every descriptor until
    /// it execs (O_CLOEXEC closes it only then), so under a parallel
    /// `cargo test` the slot could stay held past `drop(first)`. The body runs
    /// alone in a re-executed test process, where nothing else forks.
    #[test]
    fn slots_enforce_cap_and_release_when_closed() {
        const CHILD: &str = "CAS_WORKER_SLOT_CAP_CHILD";
        const NAME: &str = "factory_worker_check::tests::slots_enforce_cap_and_release_when_closed";
        if std::env::var_os(CHILD).is_some() {
            let dir = tempfile::tempdir().unwrap();
            let first = acquire_slot(dir.path(), 2).unwrap();
            let second = acquire_slot(dir.path(), 2).unwrap();
            let refusal = acquire_slot(dir.path(), 2).unwrap_err().to_string();

            assert!(refusal.contains("max_concurrent_builders=2"), "{refusal}");
            drop(first);
            assert!(acquire_slot(dir.path(), 2).is_ok());
            drop(second);
            assert!(acquire_slot(dir.path(), 0).is_err());
            return;
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), NAME);
    }

    #[cfg(unix)]
    #[test]
    fn daemon_grandchild_cannot_retain_slot_after_runner_exit() {
        const FIXTURE: &str = "CAS_WORKER_SLOT_DAEMON_FIXTURE";
        if let Some(root) = std::env::var_os(FIXTURE) {
            let root = PathBuf::from(root);
            let _slot = acquire_slot(&root, 1).unwrap();
            let lane = lock_file(&root.join("lane.lock")).unwrap();
            lane.lock_exclusive().unwrap();
            // Model a compiler wrapper which starts a long-lived daemon.
            let status = Command::new("sh")
                .args([
                    "-c",
                    "sleep 2 >/dev/null 2>&1 & echo $! > \"$1/grandchild.pid\"",
                    "fixture",
                ])
                .arg(&root)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "factory_worker_check::tests::daemon_grandchild_cannot_retain_slot_after_runner_exit", "--nocapture"])
            .env(FIXTURE, dir.path()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        crate::test_child::assert_passed(
            &String::from_utf8_lossy(&output.stdout),
            "factory_worker_check::tests::daemon_grandchild_cannot_retain_slot_after_runner_exit",
        );
        let pid: i32 = std::fs::read_to_string(dir.path().join("grandchild.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal zero only observes the fixture's captured child PID.
        let live = unsafe { libc::kill(pid, 0) } == 0;
        let slot_available = acquire_slot(dir.path(), 1).is_ok();
        let lane = lock_file(&dir.path().join("lane.lock")).unwrap();
        let lane_available = lane.try_lock_exclusive().is_ok();
        // Stop only the grandchild PID captured by this fixture.
        let _ = Command::new("kill").arg(pid.to_string()).status();
        assert!(live, "daemon must still be live after the runner exits");
        assert!(slot_available, "daemon must not retain the builder slot");
        assert!(lane_available, "daemon must not retain the lane lock");
    }

    #[test]
    fn receipt_is_bound_to_worktree_and_exact_commit() {
        let root = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let repo = repo.path().canonicalize().unwrap();
        let head = "a".repeat(40);
        let path = receipt_path(root.path(), &repo, &head);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let record = CheckReceipt {
            no_default_features: false,
            head: head.clone(),
            repo: repo.clone(),
            packages: vec!["cas".into()],
            workspace: None,
            test: None,
        };
        std::fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(
            passing_receipt(root.path(), &repo, &head)
                .unwrap()
                .starts_with(&format!("check: PASS {head}"))
        );
        assert!(passing_receipt(root.path(), &repo, &"b".repeat(40)).is_none());
        assert!(passing_receipt(root.path(), root.path(), &head).is_none());
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"cas\"\nversion = \"0.25.0\"\n").unwrap();
        record_passing_test_for_tests(root.path(), &repo, &head, "cas@0.29.0", "test(worker)");
        assert!(passing_test_packages(root.path(), &repo, &head).is_empty(),
            "a passing dependency version cannot cover the workspace crate");
        record_passing_test_for_tests(root.path(), &repo, &head, "cas@0.25.0", "test(worker)");
        assert_eq!(passing_test_packages(root.path(), &repo, &head), ["cas"]);
        assert_eq!(passing_test_receipts(root.path(), &repo, &head), [
            format!("test: PASS {head} cas@0.25.0 test(worker) 1"),
            format!("test: PASS {head} cas@0.29.0 test(worker) 1"),
        ], "receipt identities and audit lines must retain each exact version");
    }

    #[cfg(unix)]
    #[test]
    fn unignored_target_stays_legacy_clean_without_shared_git_mutation_cas_f96d() {
        let _env = crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off"), ("CAS_FACTORY_DISABLE_TARGET_SEED", "1")]);
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        fixture_commit(&source);
        std::fs::write(source.join(".gitignore"), "").unwrap();
        git(&source, &["add", ".gitignore"]).unwrap();
        git(&source, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "unignored output"]).unwrap();
        let root = dir.path().join(".cas");
        let worker = root.join("worktrees/worker");
        git(&source, &["worktree", "add", "-q", "--detach", worker.to_str().unwrap()]).unwrap();
        let config = std::fs::read(source.join(".git/config")).unwrap();
        let exclude = std::fs::read(source.join(".git/info/exclude")).unwrap();
        assert!(crate::factory_target_cache::owner::acquire(&root, &worker).unwrap().is_none());
        assert!(!worker.join("target").exists(), "legacy fallback places no marker");
        assert!(!root.join("worker-target-owners").exists());
        let fake = dir.path().join("fake-cargo");
        fake_cargo(&fake, "exit 0");
        execute_at(&root, &["-p".into(), "cas".into(), "--lib".into()], &worker, &fake).unwrap();
        assert!(passing_receipt(&root, &worker, &fixture_head(&worker)).is_some());
        assert!(git(&worker, &["status", "--porcelain", "--untracked-files=all"]).unwrap().is_empty());
        assert_eq!(std::fs::read(source.join(".git/config")).unwrap(), config);
        assert_eq!(std::fs::read(source.join(".git/info/exclude")).unwrap(), exclude);
    }

    #[cfg(unix)]
    #[test]
    fn runner_checks_clean_commit_and_invalidates_failed_retry() {
        use std::os::unix::fs::PermissionsExt;
        let _env =
            crate::test_support::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cas");
        let repo = root.join("worktrees/worker");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]).unwrap();
        std::fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
        git(&repo, &["add", ".gitignore"]).unwrap();
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        )
        .unwrap();
        let fake = dir.path().join("fake-cargo");
        std::fs::write(&fake, "#!/bin/sh\ncase \"$*\" in 'check -p cas --tests'|'check -p cas --lib') ;; *) exit 2 ;; esac\n[ \"$CARGO_TARGET_DIR\" = \"$PWD/target\" ] || exit 3\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let args = vec!["-p".into(), "cas".into(), "--tests".into()];
        let head = fixture_head(&repo);
        for target in ["--lib", "--tests"] {
            let args = vec!["-p".into(), "cas".into(), target.into()];
            execute_at(&root, &args, &repo, &fake).unwrap();
            assert!(passing_receipt(&root, &repo, &head).is_some());
        }
        std::fs::write(&fake, "#!/bin/sh\nexit 12\n").unwrap();
        assert!(
            execute_at(&root, &args, &repo, &fake)
                .unwrap_err()
                .to_string()
                .contains("check: FAIL")
        );
        assert!(passing_receipt(&root, &repo, &head).is_none());
        std::fs::write(repo.join("dirty.rs"), "// dirty").unwrap();
        let _ = execute_at(&root, &args, &repo, &fake)
                .unwrap_err()
                .to_string();
        assert!(execute_at(&root, &args, dir.path(), &fake).is_err());
    }
}
