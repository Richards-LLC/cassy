//! Application services used by the hub. The CLI supplies the callbacks and
//! the defaults for callers of the standalone catalog and sweep APIs.
use std::path::Path;

use anyhow::Result;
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
    pub worker_stale_secs: i64,
    pub quality_reports: fn(&Path, usize) -> Result<serde_json::Value>,
    pub end_session: fn(&super::factory_wire::SessionMetadata) -> Result<Option<super::EndSessionReceiptOutcome>>,
    pub summarize_account: fn(&Account, DateTime<Utc>) -> Option<String>,
    pub check_usage: fn(&Path, Provider, &Path) -> axum::response::Response,
    pub gateway_reason: fn(&UsageSource) -> Option<String>,
    pub account_usage: fn(Provider, &Path) -> UsageReading,
    pub grok_usage: fn(&Path) -> UsageReading,
    pub antigravity_usage: fn() -> UsageReading,
    /// How full a supervisor's context is, for a harness with no account windows: the project's
    /// Cassy folder and the supervisor's session ID.
    pub opencode_usage: fn(&Path, &str) -> UsageReading,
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
