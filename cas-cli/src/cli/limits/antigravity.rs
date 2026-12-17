//! Antigravity subscription usage from the official CLI's `agy usage --json`.
//!
//! Cassy runs the unmodified `agy` binary found on PATH and reads its stdout.
//! It never opens Antigravity's tokens or state databases, and never signs in.
//! Unlike Claude and Codex there is no account folder: one machine-wide read.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Stdio;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{AccountLimit, AccountUsage, LimitWindow};
use crate::account_registry::UsageWindow;

const PROGRAM: &str = "agy";
const CACHE_PROVIDER: &str = "antigravity";
const TIMEOUT: Duration = Duration::from_secs(3);
/// Each `agy usage` starts a whole agy language server and writes a log file.
/// The hub reads usage for every Commander poll of a running agy session, so a
/// one-minute answer meant one launch a minute, all day (cas-6c6a). Its
/// windows are five hours and longer; five minutes is the age Cassy already
/// accepts for a Claude reading (`CLAUDE_SNAPSHOT_MAX_AGE`).
const CACHE_TTL_SECS: i64 = 5 * 60;

/// Documented shape, not published by Google; fields we don't use are ignored.
#[derive(Deserialize)]
struct Payload {
    status: String,
    command: Option<AgyCommand>,
}
#[derive(Deserialize)]
struct AgyCommand {
    data: Option<Data>,
}
#[derive(Deserialize)]
struct Data {
    #[serde(default)]
    groups: Vec<Group>,
}
#[derive(Deserialize)]
struct Group {
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<Bucket>,
}
#[derive(Deserialize)]
struct Bucket {
    window: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    Missing,
    TimedOut,
    /// Signed out, or signed in with an API key: `agy usage` reports no subscription.
    NoSubscription,
    Empty,
}

impl Failure {
    fn detail(&self) -> &'static str {
        match self {
            Self::Missing => "Antigravity CLI (agy) is not installed or cannot be run on this machine.",
            Self::TimedOut => "agy usage did not answer in time; usage unknown until the next read.",
            Self::NoSubscription => "agy usage returned no subscription usage. Sign in to Antigravity with a subscription; signed-out and API-key logins have none.",
            Self::Empty => "agy usage reported no usage groups for this account.",
        }
    }
}

fn sanitized_label(raw: Option<&str>) -> String {
    raw.unwrap_or_default().chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned()
}

/// RFC 3339 instant. The epoch is how a never-used bucket says it has no reset.
fn reset(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text.trim()).ok()
        .map(|at| at.with_timezone(&Utc))
        .filter(|at| at.timestamp() > 0)
}

/// One window per group × bucket, named "<group> <window>". A window other than
/// `5h` or `weekly` keeps the CLI's own word rather than being dropped.
pub(super) fn parse(text: &str) -> Result<Vec<UsageWindow>, Failure> {
    let payload: Payload = serde_json::from_str(text).map_err(|_| Failure::NoSubscription)?;
    if payload.status != "SUCCESS" {
        return Err(Failure::NoSubscription);
    }
    let groups = payload.command.and_then(|command| command.data).map(|data| data.groups).unwrap_or_default();
    let mut windows = Vec::new();
    for group in groups {
        let group_name = sanitized_label(group.name.as_deref());
        for bucket in group.buckets {
            let window = sanitized_label(bucket.window.as_deref());
            let name = [group_name.as_str(), window.as_str()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
            windows.push(UsageWindow {
                name: if name.is_empty() { "usage".into() } else { name },
                used_percent: bucket.remaining_fraction.filter(|left| left.is_finite())
                    .map(|left| ((1.0 - left.clamp(0.0, 1.0)) * 1000.0).round() / 10.0),
                resets_at: bucket.reset_time.as_deref().and_then(reset),
            });
        }
    }
    if windows.is_empty() { Err(Failure::Empty) } else { Ok(windows) }
}

/// The PATH an agy probe needs, or `None` to inherit this process's own.
///
/// agy starts every MCP server in `~/.gemini/config/mcp_config.json` for any
/// command, `agy usage` included, and Cassy's runs as plain `cas`. The hub is a
/// user service whose PATH lacks `~/.local/bin`, so each probe it made logged
/// `exec: "cas": executable file not found in $PATH` (cas-6c6a). When no PATH
/// folder holds `cas`, the running binary's folder goes last, if it holds one.
fn probe_path(path: Option<OsString>, running: Option<PathBuf>) -> Option<OsString> {
    let dirs: Vec<PathBuf> = path.iter().flat_map(std::env::split_paths).collect();
    if dirs.iter().any(|dir| holds_cas(dir)) {
        return None;
    }
    let own = running?.parent().filter(|dir| holds_cas(dir))?.to_path_buf();
    std::env::join_paths(dirs.into_iter().chain([own])).ok()
}

/// Whether this user may run `dir/cas`, asked as agy's own PATH search asks
/// (access(2) `X_OK`): an execute bit that grants this user nothing is no `cas`.
fn holds_cas(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let cas = dir.join("cas");
    cas.is_file() && std::ffi::CString::new(cas.as_os_str().as_bytes())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
}

fn run(program: &str, args: &[&str], timeout: Duration) -> Result<String, Failure> {
    use std::io::Read;
    let mut command = Command::new(program);
    if let Some(path) = probe_path(std::env::var_os("PATH"), std::env::current_exe().ok()) {
        command.env("PATH", path);
    }
    let mut child = command.args(args)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().map_err(|_| Failure::Missing)?;
    let mut stdout = child.stdout.take().ok_or(Failure::Missing)?;
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let _ = sender.send(text);
    });
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return receiver.recv_timeout(remaining).map_err(|_| Failure::TimedOut),
            Ok(Some(_)) => return Err(Failure::NoSubscription),
            Ok(None) if !remaining.is_zero() => std::thread::sleep(remaining.min(Duration::from_millis(20))),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::TimedOut);
            }
        }
    }
}

pub(crate) fn models_text() -> Option<String> {
    run(PROGRAM, &["models"], TIMEOUT).ok()
}

/// The one live read, through `usage_cache` and bounded by `TIMEOUT`.
pub(crate) fn usage() -> AccountUsage {
    cached(Path::new(""), || run(PROGRAM, &["usage", "--json"], TIMEOUT))
}

fn cached(key_dir: &Path, read: impl FnOnce() -> Result<String, Failure>) -> AccountUsage {
    // One probe at a time: concurrent Commander reads each launched agy. A
    // caller that waited takes the answer the probe before it just stored.
    static PROBE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _probe = PROBE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (CACHE_PROVIDER, key_dir.to_owned());
    let hit = super::usage_cache().lock().ok().and_then(|cache| cache.get(&key).cloned()).filter(|usage| {
        usage.observed_at.is_some_and(|at| (0..CACHE_TTL_SECS).contains(&Utc::now().signed_duration_since(at).num_seconds()))
    });
    if let Some(usage) = hit {
        return usage;
    }
    let observed_at = Some(Utc::now());
    let usage = match read().and_then(|text| parse(&text)) {
        Ok(windows) => AccountUsage { observed_at, plan: None, windows, rejected: false, authenticated: false, note: None },
        Err(failure) => AccountUsage {
            observed_at, plan: None, windows: Vec::new(), authenticated: false,
            rejected: failure == Failure::NoSubscription, note: Some(failure.detail().into()),
        },
    };
    if let Ok(mut cache) = super::usage_cache().lock() {
        cache.insert(key, usage.clone());
    }
    usage
}

pub(crate) fn state(usage: &AccountUsage) -> &'static str {
    if !usage.windows.is_empty() { "active" } else if usage.rejected { "auth-needed" } else { "unavailable" }
}

pub(super) fn limit(usage: AccountUsage) -> AccountLimit {
    let state = state(&usage);
    if usage.windows.is_empty() {
        return super::unavailable("antigravity", "antigravity", state, usage.note.as_deref().unwrap_or("usage unknown; agy gave no reading"));
    }
    AccountLimit {
        account: "antigravity".into(), provider: "antigravity".into(), plan: usage.plan,
        state: state.into(), source: "agy usage".into(), observed_at: usage.observed_at,
        windows: usage.windows.into_iter().map(|window| LimitWindow {
            name: window.name, used_percent: window.used_percent,
            reset_at: window.resets_at.map(|at| at.to_rfc3339()), spend_dollars: None,
        }).collect(),
        detail: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::limits::{LimitsReport, render_human};

    const FIXTURE: &str = include_str!("agy-usage.json");

    #[test]
    fn documented_payload_gives_one_window_per_group_and_window() {
        let rows: Vec<_> = parse(FIXTURE).unwrap().into_iter()
            .map(|window| (window.name, window.used_percent, window.resets_at.map(|at| at.to_rfc3339()))).collect();
        let at = |text: &str| Some(text.to_owned());
        assert_eq!(rows, vec![
            ("Gemini models 5h".to_owned(), Some(25.0), at("2026-12-07T23:30:00+00:00")),
            ("Gemini models weekly".to_owned(), Some(50.0), at("2026-12-11T14:00:00+00:00")),
            // Epoch reset: never used, so no reset time.
            ("Claude and GPT models 5h".to_owned(), Some(0.0), None),
            ("Claude and GPT models weekly".to_owned(), Some(10.0), at("2026-12-12T09:00:00+00:00")),
            // A window Cassy has no name for keeps the CLI's word.
            ("Claude and GPT models monthly".to_owned(), Some(80.0), at("2026-12-31T00:00:00+00:00")),
        ]);
    }

    #[test]
    fn limits_row_lists_every_window_and_a_failure_is_a_plain_unavailable_row() {
        let key = tempfile::tempdir().unwrap();
        let active = limit(cached(key.path(), || Ok(FIXTURE.to_owned())));
        assert_eq!((active.provider.as_str(), active.state.as_str()), ("antigravity", "active"));
        let human = render_human(&LimitsReport { accounts: vec![active.clone()] });
        assert_eq!(human.lines().filter(|line| line.starts_with("  ")).count(), 5, "{human}");
        assert!(human.contains("Claude and GPT models 5h 0%, reset time unknown"), "{human}");
        assert!(serde_json::to_value(&active).unwrap()["windows"][2]["reset_at"].is_null());

        for (text, failure) in [
            (r#"{"status":"ERROR"}"#, Failure::NoSubscription),
            ("not json", Failure::NoSubscription),
            (r#"{"status":"SUCCESS"}"#, Failure::Empty),
        ] {
            assert_eq!(parse(text).unwrap_err(), failure, "{text}");
        }
        for (failure, state) in [
            (Failure::Missing, "unavailable"), (Failure::TimedOut, "unavailable"),
            (Failure::Empty, "unavailable"), (Failure::NoSubscription, "auth-needed"),
        ] {
            let key = tempfile::tempdir().unwrap();
            let row = limit(cached(key.path(), || Err(failure)));
            assert!(row.windows.is_empty() && row.state == state && row.detail.is_some(), "{row:?}");
        }
    }

    #[test]
    fn live_call_is_cached_and_never_outlasts_its_timeout() {
        let key = tempfile::tempdir().unwrap();
        let calls = std::cell::Cell::new(0);
        let read = || -> Result<String, Failure> { calls.set(calls.get() + 1); Err(Failure::TimedOut) };
        let first = cached(key.path(), &read);
        let second = cached(key.path(), &read);
        assert_eq!(calls.get(), 1, "a failure is an answer too");
        assert!(first.windows.is_empty() && first.note == second.note);
        let cache_key = (CACHE_PROVIDER, key.path().to_owned());
        let age = |seconds| super::super::usage_cache().lock().unwrap().get_mut(&cache_key).unwrap().observed_at = Some(Utc::now() - chrono::Duration::seconds(seconds));
        // cas-6c6a: a one-minute answer launched agy once a minute, all day.
        age(2 * 60);
        cached(key.path(), &read);
        assert_eq!(calls.get(), 1, "a two-minute-old answer still serves");
        age(CACHE_TTL_SECS + 1);
        cached(key.path(), &read);
        assert_eq!(calls.get(), 2, "an answer older than five minutes is read again");

        // Overlapping Commander reads each launched agy; a read that overlaps
        // the probe in flight waits for its answer.
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let key = tempfile::tempdir().unwrap();
        let launches = AtomicUsize::new(0);
        let (started, probing) = std::sync::mpsc::channel();
        let slow = || -> Result<String, Failure> {
            launches.fetch_add(1, SeqCst);
            let _ = started.send(());
            std::thread::sleep(Duration::from_millis(200));
            Err(Failure::TimedOut)
        };
        std::thread::scope(|scope| {
            scope.spawn(|| cached(key.path(), &slow));
            probing.recv().unwrap();
            scope.spawn(|| cached(key.path(), &slow));
        });
        assert_eq!(launches.load(SeqCst), 1, "one probe per window, however many readers");

        assert_eq!(run("agy-is-not-installed-here", &[], Duration::from_secs(1)), Err(Failure::Missing));
        #[cfg(unix)]
        {
            for script in ["sleep 5", "sleep 5 & exit 0"] {
                let started = Instant::now();
                assert_eq!(run("sh", &["-c", script], Duration::from_millis(200)), Err(Failure::TimedOut), "{script}");
                assert!(started.elapsed() < Duration::from_secs(1), "{script}: {:?}", started.elapsed());
            }
            assert_eq!(run("false", &[], Duration::from_secs(2)), Err(Failure::NoSubscription));
        }
    }

    /// cas-6c6a: the hub's service PATH has no `cas` it can run, so the agy it
    /// probed with could not start Cassy's MCP server.
    #[test]
    fn probe_finds_cas_when_the_service_path_lacks_it() {
        use std::os::unix::fs::PermissionsExt;
        let (service, install) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let place = |dir: &Path, mode| {
            let cas = dir.join("cas");
            std::fs::write(&cas, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(mode)).unwrap();
            cas
        };
        let cas = place(install.path(), 0o755);
        let service_path = OsString::from(service.path());
        // No cas on the service PATH, then one whose execute bits grant this
        // user nothing (root may run any execute bit, so it skips that case).
        for unusable in [None, Some(0o011)] {
            match unusable {
                Some(_) if nix::unistd::Uid::effective().is_root() => continue,
                Some(mode) => { place(service.path(), mode); }
                None => {}
            }
            let path = probe_path(Some(service_path.clone()), Some(cas.clone())).expect("cas joins the probe's PATH");
            let found = std::process::Command::new("/bin/sh").args(["-c", "command -v cas"]).env("PATH", &path).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&found.stdout).trim(), cas.to_str().unwrap(), "{unusable:?}");
            assert_eq!(std::env::split_paths(&path).next().as_deref(), Some(service.path()), "the service's own folders still come first");
        }

        let with_cas = std::env::join_paths([install.path(), service.path()]).unwrap();
        assert_eq!(probe_path(Some(with_cas), Some(cas.clone())), None, "a PATH that finds cas is left alone");
        assert_eq!(probe_path(Some(service_path), Some(service.path().join("cas-test"))), None, "a binary with no cas beside it adds nothing");
    }
}
