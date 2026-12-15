//! Machine-local capacity from native Claude and Codex usage records.

use std::fs;
use std::path::Path;

use chrono::{DateTime, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use walkdir::WalkDir;

// An observation without a known reset cannot establish capacity indefinitely.
// Known future windows remain useful after an idle session, with their age shown.
pub(crate) const CLAUDE_SNAPSHOT_MAX_AGE: i64 = 5 * 60;
pub(crate) const CLAUDE_SNAPSHOT_FILE: &str = ".cas-claude-usage.json";

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct AccountLimit {
    pub(crate) account: String,
    pub(crate) provider: String,
    pub(crate) plan: Option<String>,
    pub(crate) state: String,
    pub(crate) source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) observed_at: Option<DateTime<Utc>>,
    pub(crate) windows: Vec<LimitWindow>,
    pub(crate) detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct LimitWindow {
    pub(crate) name: String,
    pub(crate) used_percent: Option<f64>,
    pub(crate) reset_at: Option<String>,
    pub(crate) spend_dollars: Option<f64>,
}

/// Only documented, non-secret fields from Claude Code's statusline stdin.
/// Unknown fields are discarded during deserialization and never cached.
#[derive(Debug, Deserialize)]
pub(crate) struct ClaudeRateLimits {
    five_hour: Option<ClaudeRateWindow>,
    seven_day: Option<ClaudeRateWindow>,
}

#[derive(Debug, Deserialize)]
struct ClaudeRateWindow {
    used_percentage: Option<f64>,
    resets_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ClaudeSnapshot {
    identity: Option<String>,
    pub(crate) observed_at: DateTime<Utc>,
    pub(crate) windows: Vec<LimitWindow>,
}

fn claude_snapshot_identity(config_dir: &Path) -> Option<String> {
    // Registry's Claude branch reads only .claude.json account metadata, never
    // .credentials.json. Re-login must not reuse another subscription's cache.
    let home = config_dir.parent()?;
    let account = crate::account_registry::account(
        crate::accounts::Provider::Claude,
        home,
        config_dir.to_owned(),
    );
    account
        .identity
        .and_then(|identity| serde_json::to_string(&identity).ok())
}

/// Cache only the native binary's documented capacity fields, scoped to the
/// exact profile that emitted them. This is not an authentication signal.
pub(crate) fn record_claude_statusline(config_dir: &Path, limits: ClaudeRateLimits) {
    let snapshot = ClaudeSnapshot {
        identity: claude_snapshot_identity(config_dir),
        observed_at: Utc::now(),
        windows: [("5h", limits.five_hour), ("weekly", limits.seven_day)]
            .into_iter()
            .filter_map(|(name, window)| {
                let window = window?;
                let used_percent = window
                    .used_percentage
                    .filter(|used| used.is_finite() && (0.0..=100.0).contains(used));
                let reset_at = window.resets_at.and_then(local_unix);
                (used_percent.is_some() || reset_at.is_some()).then(|| LimitWindow {
                    name: name.into(),
                    used_percent,
                    reset_at,
                    spend_dollars: None,
                })
            })
            .collect(),
    };
    // Atomic replacement avoids partial JSON when statuslines overlap.
    let write = || -> anyhow::Result<()> {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new_in(config_dir)?;
        serde_json::to_writer(&mut file, &snapshot)?;
        file.flush()?;
        file.persist(config_dir.join(CLAUDE_SNAPSHOT_FILE))?;
        Ok(())
    };
    let _ = write(); // Status display must still work on read-only profiles.
}
pub(crate) fn collect_claude(account: &str, config_dir: &Path) -> AccountLimit {
    collect_claude_snapshot(account, config_dir).0
}

pub(crate) fn collect_claude_snapshot(
    account: &str,
    config_dir: &Path,
) -> (AccountLimit, Option<DateTime<Utc>>) {
    let snapshot = fs::read(config_dir.join(CLAUDE_SNAPSHOT_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ClaudeSnapshot>(&bytes).ok());
    let Some(mut snapshot) = snapshot else {
        return (
            unavailable(
                account,
                "claude",
                "unavailable",
                "usage unknown; no Claude Code statusline snapshot",
            ),
            None,
        );
    };
    if snapshot.identity != claude_snapshot_identity(config_dir) {
        return (
            unavailable(
                account,
                "claude",
                "unavailable",
                "usage unknown; account changed since Claude Code statusline snapshot",
            ),
            None,
        );
    }
    let age = Utc::now()
        .signed_duration_since(snapshot.observed_at)
        .num_seconds();
    if age < 0 || snapshot.windows.is_empty() {
        return (
            unavailable(
                account,
                "claude",
                "unavailable",
                "usage unknown; Claude Code statusline snapshot empty or from the future",
            ),
            Some(snapshot.observed_at),
        );
    }
    for window in &mut snapshot.windows {
        let reset = window
            .reset_at
            .as_deref()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok());
        if expired(window.reset_at.as_deref())
            || (age > CLAUDE_SNAPSHOT_MAX_AGE && !reset.is_some_and(|at| at > Utc::now()))
        {
            window.used_percent = None;
        }
    }
    (
        AccountLimit {
            account: account.into(),
            provider: "claude".into(),
            plan: None,
            state: "active".into(),
            source: "Claude Code statusline".into(),
            observed_at: Some(snapshot.observed_at),
            windows: snapshot.windows,
            detail: None,
        },
        Some(snapshot.observed_at),
    )
}

pub(crate) fn collect_codex(account: &str, root: &Path) -> AccountLimit {
    collect_codex_snapshot(account, root).0
}

pub(crate) fn collect_codex_snapshot(
    account: &str,
    root: &Path,
) -> (AccountLimit, Option<DateTime<Utc>>) {
    let Some((plan, mut windows, observed_at)) = latest_codex_limits(root) else {
        return (
            unavailable(account, "codex", "absent", "no rollout rate_limits found"),
            None,
        );
    };
    for window in &mut windows {
        if expired(window.reset_at.as_deref()) {
            window.used_percent = None;
        }
    }
    (
        AccountLimit {
            account: account.to_string(),
            provider: "codex".to_string(),
            plan,
            state: "active".to_string(),
            source: "live transcript".to_string(),
            observed_at: Some(observed_at),
            windows,
            detail: None,
        },
        Some(observed_at),
    )
}

pub(crate) fn expired(reset: Option<&str>) -> bool {
    reset
        .and_then(|reset| DateTime::parse_from_rfc3339(reset).ok())
        .is_some_and(|reset| reset <= Utc::now())
}
/// Structured account usage for the shared registry. The collector remains
/// provider-owned and consumes only native harness usage metadata.
#[derive(Clone)]
pub(crate) struct AccountUsage {
    pub observed_at: Option<DateTime<Utc>>,
    pub plan: Option<String>,
    pub windows: Vec<crate::account_registry::UsageWindow>,
    pub rejected: bool,
    pub authenticated: bool,
    /// Why there are no windows, when a live reader knows.
    pub note: Option<String>,
}

pub(crate) type UsageCache =
    std::sync::Mutex<std::collections::HashMap<(&'static str, std::path::PathBuf), AccountUsage>>;
pub(crate) fn usage_cache() -> &'static UsageCache {
    static CACHE: std::sync::OnceLock<UsageCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub(crate) fn cached_account_usage(
    provider: crate::accounts::Provider,
    dir: &Path,
) -> Option<AccountUsage> {
    if provider == crate::accounts::Provider::Claude {
        // Status reads the small native snapshot too, so an old in-process
        // entry cannot bypass its freshness or account-identity checks.
        return Some(account_usage(provider, dir));
    }
    usage_cache()
        .lock()
        .ok()?
        .get(&(
            provider.name(),
            dir.canonicalize().unwrap_or_else(|_| dir.to_owned()),
        ))
        .cloned()
}

/// Structured transcript capacity, when a harness actually published it.
pub(crate) fn transcript_windows(record: &Value) -> Vec<crate::account_registry::UsageWindow> {
    find_rate_limits(record)
        .map(|limits| {
            report_windows(&AccountLimit {
                account: String::new(),
                provider: String::new(),
                plan: None,
                state: String::new(),
                source: String::new(),
                observed_at: None,
                windows: parse_codex_limits(limits),
                detail: None,
            })
        })
        .unwrap_or_default()
}

pub(crate) fn account_usage(provider: crate::accounts::Provider, dir: &Path) -> AccountUsage {
    let (limit, observed_at) = match provider {
        crate::accounts::Provider::Claude => collect_claude_snapshot("account", dir),
        crate::accounts::Provider::Codex => collect_codex_snapshot("account", dir),
    };
    let usage = AccountUsage {
        observed_at,
        plan: limit.plan,
        rejected: limit.state == "auth-needed",
        authenticated: false, // Cached usage cannot establish a current login.
        note: None,
        windows: limit
            .windows
            .into_iter()
            .map(|window| crate::account_registry::UsageWindow {
                name: window.name,
                used_percent: window.used_percent,
                resets_at: window.reset_at.as_deref().and_then(|value| {
                    DateTime::parse_from_rfc3339(value)
                        .ok()
                        .map(|time| time.with_timezone(&Utc))
                }),
            })
            .collect(),
    };
    if let Ok(mut cache) = usage_cache().lock() {
        cache.insert(
            (
                provider.name(),
                dir.canonicalize().unwrap_or_else(|_| dir.to_owned()),
            ),
            usage.clone(),
        );
    }
    usage
}
/// Human reset text; the stored/JSON instant stays UTC RFC3339.
pub(crate) fn format_reset(reset: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    format_reset_in(reset, now)
}

fn format_reset_in(reset: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(reset) = reset else {
        return "reset time unknown".into();
    };
    let now_eastern = crate::fs_stamp::eastern(now);
    let reset_eastern = crate::fs_stamp::eastern(reset);
    let seconds = reset.signed_duration_since(now).num_seconds();
    let minutes = (seconds + 59) / 60;
    if reset <= now {
        return "reset, usage unknown until next session".into();
    }
    let tomorrow = now_eastern.date_naive().succ_opt();
    let stamp = if reset_eastern.date_naive() == now_eastern.date_naive()
        || Some(reset_eastern.date_naive()) == tomorrow
    {
        reset_eastern.format("%a %-I:%M %p ET").to_string()
    } else {
        reset_eastern.format("%a %b %-d %-I:%M %p ET").to_string()
    };
    let relative = if minutes < 60 {
        format!("{}m", minutes.max(1))
    } else if seconds < 24 * 3600 {
        format!("{}h", (minutes + 59) / 60)
    } else {
        let days = seconds / (24 * 3600);
        let hours = seconds / 3600 % 24;
        if hours == 0 {
            format!("{days}d")
        } else {
            format!("{days}d {hours}h")
        }
    };
    format!("resets {stamp} (in {relative})")
}

pub(crate) fn window_summary(
    window: &crate::account_registry::UsageWindow,
    now: DateTime<Utc>,
) -> String {
    let reset = format_reset(window.resets_at, now);
    if window.resets_at.is_some_and(|at| at <= now) {
        return format!("{} {reset}", window.name);
    }
    let used = match window.used_percent {
        Some(used) if used >= 100. => "limit hit".into(),
        Some(used) => format!("{used:.0}%"),
        None => "usage unknown".into(),
    };
    format!("{} {used}, {reset}", window.name)
}
pub(crate) fn report_windows(limit: &AccountLimit) -> Vec<crate::account_registry::UsageWindow> {
    limit
        .windows
        .iter()
        .filter(|window| window.name != "extra usage")
        .map(|window| crate::account_registry::UsageWindow {
            name: window.name.clone(),
            used_percent: window.used_percent,
            resets_at: window
                .reset_at
                .as_deref()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc)),
        })
        .collect()
}
pub(crate) fn unavailable(
    account: &str,
    provider: &str,
    state: &str,
    detail: &str,
) -> AccountLimit {
    unavailable_with_plan(account, provider, None, state, detail)
}

fn unavailable_with_plan(
    account: &str,
    provider: &str,
    plan: Option<String>,
    state: &str,
    detail: &str,
) -> AccountLimit {
    AccountLimit {
        account: account.to_string(),
        provider: provider.to_string(),
        plan,
        state: state.to_string(),
        source: "none".to_string(),
        observed_at: None,
        windows: Vec::new(),
        detail: Some(detail.to_string()),
    }
}

fn latest_codex_limits(root: &Path) -> Option<(Option<String>, Vec<LimitWindow>, DateTime<Utc>)> {
    let sessions = root.join("sessions");
    let (modified, newest) = WalkDir::new(sessions)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_file()
                && entry.path().extension().is_some_and(|ext| ext == "jsonl")
        })
        .filter_map(|entry| {
            entry.metadata().ok().and_then(|meta| {
                meta.modified()
                    .ok()
                    .map(|modified| (modified, entry.into_path()))
            })
        })
        .max_by_key(|(modified, _)| *modified)?;
    let contents = fs::read_to_string(newest).ok()?;
    for line in contents.lines().rev() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(limits) = find_rate_limits(&value) else {
            continue;
        };
        let windows = parse_codex_limits(limits);
        if !windows.is_empty() {
            return Some((
                limits
                    .get("plan_type")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                windows,
                value
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
                    .map(|time| time.with_timezone(&Utc))
                    .unwrap_or_else(|| modified.into()),
            ));
        }
    }
    None
}

pub(crate) fn find_rate_limits(value: &Value) -> Option<&Value> {
    value
        .get("rate_limits")
        .or_else(|| value.pointer("/payload/rate_limits"))
}

pub(crate) fn parse_codex_limits(limits: &Value) -> Vec<LimitWindow> {
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| {
            let window = limits.get(key)?;
            let minutes = window.get("window_minutes")?.as_i64()?;
            Some(LimitWindow {
                name: if minutes == 300 {
                    "5h".to_string()
                } else if minutes == 10080 {
                    "weekly".to_string()
                } else {
                    format!("{minutes}m")
                },
                used_percent: window.get("used_percent").and_then(Value::as_f64),
                reset_at: window
                    .get("resets_at")
                    .and_then(Value::as_i64)
                    .and_then(local_unix),
                spend_dollars: None,
            })
        })
        .collect()
}

pub(crate) fn local_unix(timestamp: i64) -> Option<String> {
    Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map(|time| time.with_timezone(&Utc).to_rfc3339())
}
