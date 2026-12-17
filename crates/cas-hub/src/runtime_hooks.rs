//! Application services used by the hub. The CLI supplies the callbacks and
//! the defaults for callers of the standalone catalog and sweep APIs.
use std::path::Path;

use anyhow::Result;
use cas_types::Agent;
use chrono::{DateTime, Utc};

use crate::account_registry::usage::AccountUsage;
use crate::account_registry::{Account, UsageSource, UsageWindow};
use crate::accounts::Provider;

pub struct UsageReading {
    pub observed_at: Option<DateTime<Utc>>,
    pub windows: Vec<UsageWindow>,
    pub rejected: bool,
    pub note: Option<String>,
}

impl From<AccountUsage> for UsageReading {
    fn from(usage: AccountUsage) -> Self {
        Self {
            observed_at: usage.observed_at,
            windows: usage.windows,
            rejected: usage.rejected,
            note: usage.note,
        }
    }
}

#[derive(Clone, Copy)]
pub struct HubRuntimeHooks {
    #[cfg(unix)]
    pub socket_path: fn(&Path) -> std::path::PathBuf,
    pub authoritative_agents: fn(Vec<Agent>) -> Vec<Agent>,
    pub supervisor_live: fn(&Agent) -> bool,
    pub worker_stale_secs: i64,
    pub quality_reports: fn(&Path, usize) -> Result<serde_json::Value>,
    pub end_session: fn(&super::factory_wire::SessionMetadata) -> Result<Option<super::EndSessionReceiptOutcome>>,
    pub validate_profile: fn(&str, &str) -> Result<(), String>,
    pub summarize_account: fn(&Account, DateTime<Utc>) -> Option<String>,
    pub check_usage: fn(&Path, Provider, &Path) -> axum::response::Response,
    pub gateway_reason: fn(&UsageSource) -> Option<String>,
    pub account_usage: fn(Provider, &Path) -> UsageReading,
    pub grok_usage: fn(&Path) -> UsageReading,
    pub antigravity_usage: fn() -> UsageReading,
}

static RUNTIME: std::sync::OnceLock<HubRuntimeHooks> = std::sync::OnceLock::new();

pub fn install_runtime_host(hooks: HubRuntimeHooks) {
    let _ = RUNTIME.set(hooks);
}

impl Default for HubRuntimeHooks {
    fn default() -> Self {
        *RUNTIME.get().expect("Cassy hub runtime host is not installed")
    }
}
