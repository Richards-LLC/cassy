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
pub(crate) use super::agy_cli::models_text;
use super::agy_cli::{Failure, PROGRAM, TIMEOUT, run};
use crate::account_registry::UsageWindow;

const CACHE_PROVIDER: &str = "antigravity";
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
}
