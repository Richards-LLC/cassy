//! Grok's plan usage, read from the snapshot Cassy writes next to Grok's own
//! files when it reads Grok's `/usage` panel. Grok prints plan usage nowhere
//! else, so there is no live reader here: a missing snapshot is unknown.
//!
//! `~/.grok/.cas-grok-usage.json`:
//! `{"observed_at": RFC3339, "windows": [{"name": "weekly", "used_percent": 0.0, "reset_at": RFC3339}], "credits_dollars": 100.0}`

use std::path::Path;

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use super::{AccountUsage, LimitWindow, expired};
use crate::account_registry::UsageWindow;

const SNAPSHOT_FILE: &str = ".cas-grok-usage.json";

#[derive(Deserialize)]
struct Snapshot {
    observed_at: DateTime<Utc>,
    windows: Vec<LimitWindow>,
}

#[derive(Serialize)]
struct Written {
    observed_at: DateTime<Utc>,
    windows: [LimitWindow; 1],
    credits_dollars: Option<f64>,
}

/// The weekly limit, as Grok's `/usage` panel prints it: `Weekly limit (plan)`, a bar with
/// its percent, `Resets: December 17, 08:25` in local time with no year, and `Credits: $100.00`.
fn read_panel(panel: &str, now: DateTime<Local>) -> Option<(f64, DateTime<Utc>, Option<f64>)> {
    let lines: Vec<&str> = panel.lines().map(|line| line.trim_matches(|ch: char| ch == '│' || ch.is_whitespace())).collect();
    let weekly = lines.iter().position(|line| line.starts_with("Weekly limit"))?;
    let after = &lines[weekly + 1..];
    let percent = after.iter().find_map(|line| line.split_whitespace().find_map(|word| word.strip_suffix('%')?.parse::<f64>().ok()))?;
    let resets = after.iter().find_map(|line| line.strip_prefix("Resets:"))?;
    let (date, time) = resets.split_once(',')?;
    let time = NaiveTime::parse_from_str(time.trim(), "%H:%M").ok()?;
    let at = |year: i32| NaiveDate::parse_from_str(&format!("{} {year}", date.trim()), "%B %d %Y").ok()
        .and_then(|day| Local.from_local_datetime(&day.and_time(time)).earliest());
    let reset = at(now.year()).filter(|reset| *reset > now - chrono::Duration::days(1)).or_else(|| at(now.year() + 1))?;
    let credits = after.iter().find_map(|line| line.strip_prefix("Credits:"))
        .and_then(|amount| amount.trim().strip_prefix('$')?.replace(',', "").parse::<f64>().ok());
    Some((percent, reset.with_timezone(&Utc), credits))
}

/// Records what the open `/usage` panel shows as the snapshot [`usage`] reads, and says what it
/// recorded. `None` when the screen is not the plan-limit view, so nothing is written.
pub(crate) fn record(home: &Path, panel: &str, now: DateTime<Local>) -> Option<String> {
    let (used_percent, reset, credits) = read_panel(panel, now)?;
    let written = Written {
        observed_at: now.with_timezone(&Utc),
        windows: [LimitWindow { name: "weekly".into(), used_percent: Some(used_percent), reset_at: Some(reset.to_rfc3339()), spend_dollars: None }],
        credits_dollars: credits,
    };
    let dir = home.join(".grok");
    let pending = dir.join(format!("{SNAPSHOT_FILE}.{}.tmp", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::write(&pending, serde_json::to_vec(&written).ok()?).ok()?;
    std::fs::rename(&pending, dir.join(SNAPSHOT_FILE)).inspect_err(|_| { let _ = std::fs::remove_file(&pending); }).ok()?;
    Some(format!("Weekly limit {used_percent}% used, resets {}{}.", reset.with_timezone(&Local).format("%b %-d at %-I:%M %p"),
        credits.map_or_else(String::new, |credits| format!("; credits ${credits:.2}"))))
}

pub(crate) fn usage(home: &Path) -> AccountUsage {
    let snapshot = std::fs::read(home.join(".grok").join(SNAPSHOT_FILE)).ok()
        .and_then(|bytes| serde_json::from_slice::<Snapshot>(&bytes).ok())
        .filter(|snapshot| !snapshot.windows.is_empty() && snapshot.observed_at <= Utc::now());
    let Some(snapshot) = snapshot else {
        return AccountUsage {
            observed_at: None, plan: None, windows: Vec::new(), rejected: false, authenticated: false,
            note: Some("Grok has not recorded a usage reading yet.".into()),
        };
    };
    AccountUsage {
        observed_at: Some(snapshot.observed_at), plan: None, rejected: false, authenticated: false, note: None,
        windows: snapshot.windows.into_iter().map(|window| {
            let reset = window.reset_at.as_deref().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
            UsageWindow {
                used_percent: window.used_percent.filter(|_| !expired(window.reset_at.as_deref())),
                resets_at: reset.map(|at| at.with_timezone(&Utc)),
                name: window.name,
            }
        }).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_future_snapshot_is_unknown_and_an_expired_window_loses_its_percent() {
        let home = tempfile::tempdir().unwrap();
        let missing = usage(home.path());
        assert!(missing.windows.is_empty() && missing.observed_at.is_none() && missing.note.is_some());

        let file = home.path().join(".grok").join(SNAPSHOT_FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"observed_at":"2999-01-01T00:00:00Z","windows":[{"name":"weekly","used_percent":1.0,"reset_at":null}]}"#).unwrap();
        assert!(usage(home.path()).windows.is_empty());

        std::fs::write(&file, r#"{"observed_at":"2026-01-01T00:00:00Z","windows":[{"name":"weekly","used_percent":40.0,"reset_at":"2026-01-02T00:00:00Z"},{"name":"credits","used_percent":3.5,"reset_at":"2999-01-01T00:00:00Z"}]}"#).unwrap();
        let read = usage(home.path());
        let rows: Vec<_> = read.windows.iter().map(|window| (window.name.as_str(), window.used_percent, window.resets_at.is_some())).collect();
        assert_eq!(rows, [("weekly", None, true), ("credits", Some(3.5), true)]);
        assert!(read.observed_at.is_some() && read.note.is_none());
    }

    #[test]
    fn grok_usage_panel_capture_is_recorded_and_read_back() {
        let panel = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/cas-factory-runtime/src/factory/daemon/runtime/fixtures/native-models/grok-083037-usage-full.txt"));
        let home = tempfile::tempdir().unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 3, 8, 30, 37).unwrap();
        let reset = Local.with_ymd_and_hms(2026, 12, 17, 8, 25, 0).unwrap().with_timezone(&Utc);
        assert_eq!(record(home.path(), "Weekly limit\n  Resets: soon", now), None);
        assert!(!home.path().join(".grok").exists(), "a screen that is not the panel writes nothing");
        assert!(record(home.path(), panel, now).is_some());
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(home.path().join(".grok").join(SNAPSHOT_FILE)).unwrap()).unwrap();
        assert_eq!((stored["windows"][0]["name"].as_str(), stored["windows"][0]["used_percent"].as_f64(), stored["credits_dollars"].as_f64()), (Some("weekly"), Some(0.0), Some(100.0)));
        assert_eq!(stored["windows"][0]["reset_at"], reset.to_rfc3339());
        let read = usage(home.path());
        assert_eq!((read.windows[0].name.as_str(), read.windows[0].resets_at, read.observed_at), ("weekly", Some(reset), Some(now.with_timezone(&Utc))));
        let late = Local.with_ymd_and_hms(2026, 12, 30, 8, 0, 0).unwrap();
        assert_eq!(read_panel(panel, late).unwrap().1, Local.with_ymd_and_hms(2027, 12, 17, 8, 25, 0).unwrap().with_timezone(&Utc), "a date already past means next year");
    }
}
