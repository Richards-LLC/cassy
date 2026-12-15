//! Application services used by the hub. The CLI supplies the callbacks and
//! the defaults for callers of the standalone catalog and sweep APIs.
use std::path::Path;

use anyhow::Result;
use cas_types::Agent;
use chrono::{DateTime, Utc};

use crate::account_registry::{Account, UsageSource, UsageWindow};
use crate::accounts::Provider;

pub(crate) struct UsageReading {
    pub observed_at: Option<DateTime<Utc>>,
    pub windows: Vec<UsageWindow>,
    pub rejected: bool,
    pub note: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct HubRuntimeHooks {
    #[cfg(unix)]
    pub socket_path: fn(&Path) -> std::path::PathBuf,
    pub authoritative_agents: fn(Vec<Agent>) -> Vec<Agent>,
    pub supervisor_live: fn(&Agent) -> bool,
    pub worker_stale_secs: i64,
    pub quality_reports: fn(&Path, usize) -> Result<serde_json::Value>,
    pub end_session: fn(&str) -> Result<Option<super::EndSessionReceiptOutcome>>,
    pub validate_profile: fn(&str, &str) -> Result<(), String>,
    pub summarize_account: fn(&Account, DateTime<Utc>) -> Option<String>,
    pub check_usage: fn(&Path, Provider, &Path) -> axum::response::Response,
    pub gateway_reason: fn(&UsageSource) -> Option<String>,
    pub account_usage: fn(Provider, &Path) -> UsageReading,
    pub grok_usage: fn(&Path) -> UsageReading,
    pub antigravity_usage: fn() -> UsageReading,
}
