//! cas-0cd56: the `gh` an agent's shell finds first on PATH.
//!
//! Agent shells polled `gh run watch`, `gh run view`, `gh run list` and
//! `gh api` loops straight at GitHub, about 1,570 of the 5,000 hourly core
//! calls in the Dec 8 exhaustion. A read here is answered from the shared
//! conditional cache the CI watch uses: GitHub answers an unchanged resource
//! 304, which costs no quota, and every agent on the machine shares one stored
//! answer. A `gh run` read asks about the run or list it names (one request)
//! and runs `gh` only when that changed. Writes and every other command exec
//! the real `gh`. `--exit-status` keeps `gh`'s own exit code, stored with the
//! answer.
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use crate::bounded_process::Command;
use std::process::{ExitCode, Output};
use std::time::Duration;

use crate::bounded_process::{BoundedCommandError, Deadline, run_command};
use crate::gh_budget::{Conditional, conditional_read_by, included};

const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const WATCH_EVERY: Duration = Duration::from_secs(20);
const RUNS_PAGE: &str = "20";
const IDENTITY: [&str; 7] =
    ["GH_HOST", "GH_REPO", "GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN", "GH_CONFIG_DIR"];

/// What a read asks GitHub, and what its answer is.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// `gh api` GET: the request is its own probe and its body the answer.
    Api,
    /// `gh run list|view`: the probe names what changes; `gh` answers on a change.
    /// An `exit_status` view stores `gh`'s exit code as the first byte of its answer.
    Run { probe: Vec<String>, repo: Option<String>, exit_status: bool },
    /// `gh run watch`: probes the run until it completes, then lets `gh` report it.
    Watch { probe: Vec<String>, repo: Option<String> },
}

pub fn run(args: Vec<OsString>) -> ExitCode {
    let gh = crate::github_repo::gh_binary();
    let words: Option<Vec<String>> = args.iter().map(|arg| arg.to_str().map(str::to_string)).collect();
    let cached = !std::io::stdout().is_terminal() && std::env::var_os("GH_FORCE_TTY").is_none();
    let planned = words.as_ref().filter(|_| cached).and_then(|words| plan(words).map(|plan| (words, plan)));
    let Some((words, plan)) = planned else { return exec(&gh, &args) };
    let Some(key) = key(words, &plan) else { return exec(&gh, &args) };
    if matches!(plan, Plan::Watch { .. }) {
        while answer(&gh, words, &plan, &key).is_ok_and(|run| !completed(&run)) {
            std::thread::sleep(WATCH_EVERY);
        }
        return exec(&gh, &args);
    }
    match answer(&gh, words, &plan, &key) {
        Ok(body) => {
            let (out, code) = reply(&plan, &body);
            print(out, &[], code)
        }
        Err(output) => print(&output.stdout, &output.stderr, output.status.code().unwrap_or(1)),
    }
}

fn exec(gh: &Path, args: &[OsString]) -> ExitCode {
    let error = Command::new(gh).args(args).exec();
    eprintln!("gh: {error}");
    ExitCode::from(127)
}

fn print(stdout: &[u8], stderr: &[u8], code: i32) -> ExitCode {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(stdout).and_then(|()| out.flush());
    let _ = std::io::stderr().write_all(stderr);
    ExitCode::from(code.clamp(0, 255) as u8)
}

/// What a cached read prints and exits with: a `--exit-status` view keeps the
/// exit code `gh` gave it, the first byte of its stored answer.
fn reply<'a>(plan: &Plan, body: &'a [u8]) -> (&'a [u8], i32) {
    match (plan, body.split_first()) {
        (Plan::Run { exit_status: true, .. }, Some((code, body))) => (body, i32::from(*code)),
        _ => (body, 0),
    }
}

fn completed(run: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(run).is_ok_and(|run| run["status"] == "completed")
}

/// The shared cache key: the same read, repository, host and credentials.
fn key(args: &[String], plan: &Plan) -> Option<String> {
    let (kind, repo, placeholders) = match plan {
        Plan::Api => ("api", None, args.iter().any(|arg| arg.contains('{'))),
        Plan::Run { repo, .. } => ("run", repo.as_deref(), true),
        Plan::Watch { repo, .. } => ("watch", repo.as_deref(), true),
    };
    let repo = match repo {
        Some(repo) => repo.to_string(),
        None if !placeholders => String::new(),
        None => std::env::var("GH_REPO").ok().filter(|repo| !repo.is_empty()).or_else(|| {
            crate::github_repo::origin_slug(&std::env::current_dir().ok()?, Duration::from_secs(5)).ok().flatten()
        })?,
    };
    let identity: Vec<String> = IDENTITY.iter().map(|name| std::env::var(name).unwrap_or_default()).collect();
    Some(format!("agent-gh {kind} {repo} {} {}", identity.join("\u{1f}"), args.join("\u{1f}")))
}

fn answer(gh: &Path, args: &[String], plan: &Plan, key: &str) -> Result<Vec<u8>, Output> {
    conditional_read_by(key, |_| Duration::ZERO, |etag| {
        let mut probe = match plan {
            Plan::Api => args.to_vec(),
            Plan::Run { probe, .. } | Plan::Watch { probe, .. } => probe.clone(),
        };
        probe.push("--include".into());
        if let Some(etag) = etag {
            probe.extend(["-H".into(), format!("If-None-Match: {etag}")]);
        }
        let output = call(gh, &probe)?;
        let (status, etag, body) = included(&output.stdout);
        let body = body.to_vec();
        if status == Some(304) {
            return Ok(Conditional::NotModified);
        }
        if !output.status.success() {
            return Err(output);
        }
        let body = match plan {
            Plan::Run { exit_status, .. } => {
                let answer = call(gh, args)?;
                let code = answer.status.code().unwrap_or(1);
                // `--exit-status` prints a run that did not succeed, then fails: that is the answer.
                if code != 0 && !(*exit_status && !answer.stdout.is_empty()) {
                    return Err(answer);
                }
                if *exit_status {
                    [code.clamp(0, 255) as u8].into_iter().chain(answer.stdout).collect::<Vec<u8>>()
                } else {
                    answer.stdout
                }
            }
            Plan::Api | Plan::Watch { .. } => body,
        };
        Ok(Conditional::Modified { body, etag })
    })
}

fn call(gh: &Path, args: &[String]) -> Result<Output, Output> {
    let mut command = Command::new(gh);
    command.args(args);
    run_command(&mut command, Deadline::after(CALL_TIMEOUT), CALL_TIMEOUT).map_err(|error| {
        let message = match error {
            BoundedCommandError::TimedOut => "gh timed out",
            BoundedCommandError::Io => "gh could not start",
        };
        Output { status: std::process::ExitStatus::from_raw(1 << 8), stdout: Vec::new(), stderr: format!("{message}\n").into_bytes() }
    })
}

/// `--name=value` or `--name value`, `-n value`: the flag and its inline value.
fn flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((name, value)) if arg.starts_with("--") => (name, Some(value)),
        _ => (arg, None),
    }
}

/// A read worth caching, or `None` for a write or any command or flag this
/// does not know (the real `gh` runs it).
fn plan(args: &[String]) -> Option<Plan> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["api", rest @ ..] => api_read(rest).then_some(Plan::Api),
        ["run", "list", rest @ ..] => run_list(rest),
        ["run", verb @ ("view" | "watch"), rest @ ..] => run_one(*verb == "watch", rest),
        _ => None,
    }
}

/// A `gh api` GET answered as one JSON body: no fields without an explicit
/// GET, no input, pagination, extra headers or response headers.
fn api_read(args: &[&str]) -> bool {
    let (mut method, mut fields, mut endpoint) = (None, false, None);
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        let (name, inline) = flag(arg);
        match name {
            "-X" | "--method" => method = inline.or_else(|| it.next()).map(str::to_ascii_uppercase),
            "-f" | "-F" | "--field" | "--raw-field" => {
                fields = true;
                if inline.is_none() {
                    it.next();
                }
            }
            "-q" | "--jq" | "-t" | "--template" | "--hostname" => {
                if inline.is_none() {
                    it.next();
                }
            }
            other if other.starts_with('-') => return false,
            other if endpoint.is_none() => endpoint = Some(other),
            _ => return false,
        }
    }
    let get = method.as_deref().map_or(!fields, |method| method == "GET");
    get && endpoint.is_some_and(|endpoint| !endpoint.starts_with("graphql") && !endpoint.starts_with("rate_limit"))
}

fn run_list(args: &[&str]) -> Option<Plan> {
    let (mut query, mut limit, mut repo, mut workflow) = (Vec::new(), RUNS_PAGE, None, None);
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        let (name, inline) = flag(arg);
        let mut value = || inline.or_else(|| it.next());
        match name {
            "-b" | "--branch" => query.push(("branch", value()?)),
            "-s" | "--status" => query.push(("status", value()?)),
            "-e" | "--event" => query.push(("event", value()?)),
            "-c" | "--commit" => query.push(("head_sha", value()?)),
            "-u" | "--user" => query.push(("actor", value()?)),
            "-L" | "--limit" => limit = value().filter(|text| text.parse::<u8>().is_ok_and(|n| (1..=100).contains(&n)))?,
            "-R" | "--repo" => repo = Some(value()?),
            "-w" | "--workflow" => workflow = Some(value().filter(|name| workflow_file(name))?),
            "--json" | "-q" | "--jq" | "-t" | "--template" => {
                value()?;
            }
            _ => return None,
        }
    }
    let repo = repo_path(repo)?;
    let runs = workflow.map_or_else(|| "runs".to_string(), |name| format!("workflows/{name}/runs"));
    let mut probe = vec!["api".to_string(), "-X".into(), "GET".into(), format!("repos/{}/actions/{runs}", repo.0), "-f".into(), format!("per_page={limit}")];
    for (name, value) in query {
        probe.extend(["-f".into(), format!("{name}={value}")]);
    }
    Some(Plan::Run { probe, repo: repo.1, exit_status: false })
}

/// A workflow the runs endpoint takes by name in its path: a numeric id or a
/// file name. A display name needs a lookup, so `gh` resolves that one itself.
fn workflow_file(name: &str) -> bool {
    let plain = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    plain && (name.bytes().all(|byte| byte.is_ascii_digit()) || name.ends_with(".yml") || name.ends_with(".yaml"))
}

fn run_one(watch: bool, args: &[&str]) -> Option<Plan> {
    let (mut id, mut repo, mut exit_status) = (None, None, false);
    let mut it = args.iter().copied();
    while let Some(arg) = it.next() {
        let (name, inline) = flag(arg);
        let mut value = || inline.or_else(|| it.next());
        match name {
            "-R" | "--repo" => repo = Some(value()?),
            "-v" | "--verbose" if !watch => {}
            "--json" | "-q" | "--jq" | "-t" | "--template" if !watch => {
                value()?;
            }
            "--exit-status" if watch || inline.is_none() => exit_status = true,
            "--compact" if watch => {}
            "-i" | "--interval" if watch => {
                value()?;
            }
            number if id.is_none() && !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) => id = Some(number),
            _ => return None,
        }
    }
    let repo = repo_path(repo)?;
    let probe = vec!["api".to_string(), "-X".into(), "GET".into(), format!("repos/{}/actions/runs/{}", repo.0, id?)];
    Some(if watch { Plan::Watch { probe, repo: repo.1 } } else { Plan::Run { probe, repo: repo.1, exit_status } })
}

/// The `repos/...` path segment: the named `OWNER/REPO`, or gh's own
/// placeholders for the current checkout.
fn repo_path(repo: Option<&str>) -> Option<(String, Option<String>)> {
    match repo {
        Some(repo) if repo.matches('/').count() == 1 => Some((repo.to_string(), Some(repo.to_string()))),
        Some(_) => None,
        None => Some(("{owner}/{repo}".to_string(), None)),
    }
}

#[cfg(test)]
#[path = "gh_shim_tests.rs"]
mod tests;
