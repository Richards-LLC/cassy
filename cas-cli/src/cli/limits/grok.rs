//! Grok's plan usage, read from the snapshot Cassy writes next to Grok's own
//! files when it reads Grok's `/usage` panel. Grok prints plan usage nowhere
//! else, so there is no live reader here: a missing snapshot is unknown.
//!
//! `~/.grok/.cas-grok-usage.json`:
//! `{"observed_at": RFC3339, "windows": [{"name": "weekly", "used_percent": 0.0, "reset_at": RFC3339}]}`

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{AccountUsage, LimitWindow, expired};
use crate::account_registry::UsageWindow;

const SNAPSHOT_FILE: &str = ".cas-grok-usage.json";

#[derive(Deserialize)]
struct Snapshot {
    observed_at: DateTime<Utc>,
    windows: Vec<LimitWindow>,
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
}
