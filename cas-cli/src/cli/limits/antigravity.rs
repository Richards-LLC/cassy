//! Antigravity subscription usage from the official CLI's `agy usage --json`.
//!
//! Cassy runs the unmodified `agy` binary found on PATH and reads its stdout.
//! It never opens Antigravity's tokens or state databases, and never signs in.
//! Unlike Claude and Codex there is no account folder: one machine-wide read.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{AccountLimit, AccountUsage, LimitWindow};
use crate::account_registry::UsageWindow;

const PROGRAM: &str = "agy";
const CACHE_PROVIDER: &str = "antigravity";
/// A live call holds a usage read no longer than this.
const TIMEOUT: Duration = Duration::from_secs(3);
/// An answer, including a failure, is reused for this long, so a hung or
/// signed-out `agy` costs one timeout per minute rather than one per read.
const FRESH_SECS: i64 = 60;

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

/// A label from the CLI, without control characters.
fn label(raw: Option<&str>) -> String {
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
        let group_name = label(group.name.as_deref());
        for bucket in group.buckets {
            let window = label(bucket.window.as_deref());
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

/// Stdout of one bounded run. A child still running at the deadline is killed.
fn run(program: &str, args: &[&str], timeout: Duration) -> Result<String, Failure> {
    use std::io::Read;
    let mut child = Command::new(program).args(args)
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
        match child.try_wait() {
            Ok(Some(status)) => {
                let wait = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100));
                let text = receiver.recv_timeout(wait).unwrap_or_default();
                return if status.success() { Ok(text) } else { Err(Failure::NoSubscription) };
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::TimedOut);
            }
        }
    }
}

/// The one live read, through `usage_cache` and bounded by `TIMEOUT`.
pub(crate) fn usage() -> AccountUsage {
    cached(Path::new(""), || run(PROGRAM, &["usage", "--json"], TIMEOUT))
}

fn cached(key_dir: &Path, read: impl FnOnce() -> Result<String, Failure>) -> AccountUsage {
    let key = (CACHE_PROVIDER, key_dir.to_owned());
    let hit = super::usage_cache().lock().ok().and_then(|cache| cache.get(&key).cloned()).filter(|usage| {
        usage.observed_at.is_some_and(|at| (0..FRESH_SECS).contains(&Utc::now().signed_duration_since(at).num_seconds()))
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

/// The `cas limits` row: one window per group × window, or a plain unavailable row.
pub(super) fn limit(usage: AccountUsage) -> AccountLimit {
    if usage.windows.is_empty() {
        let state = if usage.rejected { "auth-needed" } else { "unavailable" };
        return super::unavailable("antigravity", "antigravity", state, usage.note.as_deref().unwrap_or("usage unknown; agy gave no reading"));
    }
    AccountLimit {
        account: "antigravity".into(), provider: "antigravity".into(), plan: usage.plan,
        state: "active".into(), source: "agy usage".into(), observed_at: usage.observed_at,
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

        for (text, state, words) in [
            (r#"{"status":"ERROR","error":{"message":"not signed in"}}"#, "auth-needed", "Sign in"),
            ("Please sign in with Antigravity.", "auth-needed", "Sign in"),
            (r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[]}}}"#, "unavailable", "no usage groups"),
        ] {
            let key = tempfile::tempdir().unwrap();
            let row = limit(cached(key.path(), || Ok(text.to_owned())));
            assert!(row.windows.is_empty() && row.state == state && row.detail.as_deref().is_some_and(|d| d.contains(words)), "{text}: {row:?}");
        }
        for (failure, state, words) in [(Failure::Missing, "unavailable", "not installed"), (Failure::TimedOut, "unavailable", "did not answer")] {
            let key = tempfile::tempdir().unwrap();
            let row = limit(cached(key.path(), || Err(failure)));
            assert!(row.windows.is_empty() && row.state == state && row.detail.as_deref().is_some_and(|d| d.contains(words)), "{row:?}");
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
        super::super::usage_cache().lock().unwrap().get_mut(&cache_key).unwrap().observed_at = Some(Utc::now() - chrono::Duration::seconds(FRESH_SECS + 1));
        cached(key.path(), &read);
        assert_eq!(calls.get(), 2, "an answer older than a minute is read again");

        assert_eq!(run("agy-is-not-installed-here", &[], Duration::from_secs(1)), Err(Failure::Missing));
        #[cfg(unix)]
        {
            let started = Instant::now();
            assert_eq!(run("sleep", &["5"], Duration::from_millis(200)), Err(Failure::TimedOut));
            assert!(started.elapsed() < Duration::from_secs(3));
            assert_eq!(run("false", &[], Duration::from_secs(2)), Err(Failure::NoSubscription));
        }
    }
}
