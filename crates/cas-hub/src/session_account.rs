//! The account a session's supervisor runs on, as the session catalog and the
//! models route name it. The key is the one `GET /v1/accounts` gives the same
//! login, so no path leaves the machine. A usage reading comes from the
//! sources `cas limits` already reads (the home gateway's quota when this
//! machine has one, else its own native snapshots), when the catalog is read,
//! and is reused for [`READING_TTL`]; the gateway is asked once per
//! [`GATEWAY_TTL`] for every session together. Nothing here runs on a timer.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cas_mux::SupervisorCli;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::account_registry::UsageWindow;
use crate::accounts::Provider;
use super::{HubRuntimeHooks, SharedQuota, UsageReading};

const READING_TTL: Duration = Duration::from_secs(10);
const GATEWAY_TTL: Duration = Duration::from_secs(60);

/// One account's windows with where and when they were read. Windows are
/// whatever the provider reports, one to four; none is a sentence in `reason`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct SessionUsage {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<DateTime<Utc>>,
    pub windows: Vec<UsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub(super) fn provider(cli: SupervisorCli) -> Option<Provider> {
    match cli {
        SupervisorCli::Claude => Some(Provider::Claude),
        SupervisorCli::Codex => Some(Provider::Codex),
        _ => None,
    }
}

/// `claude:main`, `codex:work`, `grok:default`, `antigravity:default`.
pub(super) fn key(cli: SupervisorCli, home: &Path, dir: Option<&Path>) -> Option<String> {
    match (provider(cli), cli) {
        (Some(provider), _) => {
            let name = super::launch_env::profile_name_from_dir(cli, home, dir?)?;
            Some(format!("{}:{name}", provider.name()))
        }
        (None, SupervisorCli::Grok) => Some("grok:default".into()),
        (None, SupervisorCli::Agy) => Some("antigravity:default".into()),
        _ => None,
    }
}

/// The profile folder a Claude or Codex key names.
pub(super) fn dir(home: &Path, key: &str) -> Option<PathBuf> {
    let (provider, name) = key.split_once(':')?;
    let provider = Provider::ALL.into_iter().find(|candidate| candidate.name() == provider)?;
    Some(if name == "main" {
        home.join(format!(".{}", provider.name()))
    } else {
        home.join(format!("{}{name}", provider.prefix()))
    })
}

type Readings = Mutex<HashMap<(SupervisorCli, PathBuf, bool), (Instant, Option<SessionUsage>)>>;

/// The home gateway's quota for every login, read once per [`GATEWAY_TTL`] and
/// shared by all sessions; `None` when this machine has no gateway dashboard.
fn gateway_quota(home: &Path) -> Option<Arc<SharedQuota>> {
    static READS: OnceLock<Mutex<HashMap<PathBuf, (Instant, Arc<SharedQuota>)>>> = OnceLock::new();
    if !super::quota_on(home) {
        return None;
    }
    let mut reads = READS.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((at, quota)) = reads.get(home)
        && at.elapsed() < GATEWAY_TTL
    {
        return Some(quota.clone());
    }
    let quota = Arc::new(super::shared_quota(home));
    reads.insert(home.to_path_buf(), (Instant::now(), quota.clone()));
    Some(quota)
}

pub(super) fn usage(
    cli: SupervisorCli,
    home: &Path,
    dir: Option<&Path>,
    hooks: &HubRuntimeHooks,
) -> Option<SessionUsage> {
    static READINGS: OnceLock<Readings> = OnceLock::new();
    let readings = READINGS.get_or_init(Default::default);
    let quota = provider(cli).and_then(|_| gateway_quota(home));
    let slot = (cli, dir.unwrap_or(home).to_path_buf(), quota.is_some());
    if let Some((at, reading)) = readings.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&slot)
        && at.elapsed() < READING_TTL
    {
        return reading.clone();
    }
    let reading = match provider(cli) {
        Some(provider) => dir.map(|dir| match &quota {
            Some(quota) => gateway(quota, home, provider, dir, hooks),
            None => native(provider, (hooks.account_usage)(provider, dir)),
        }),
        None => match cli {
            SupervisorCli::Grok => Some(read("Grok's usage panel", (hooks.grok_usage)(home))),
            SupervisorCli::Agy => Some(read("agy usage", (hooks.antigravity_usage)())),
            _ => None,
        },
    };
    readings.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(slot, (Instant::now(), reading.clone()));
    reading
}

/// The gateway's number for this login, matched the way the Accounts panel
/// matches it, or why the gateway has none.
fn gateway(
    quota: &SharedQuota,
    home: &Path,
    provider: Provider,
    dir: &Path,
    hooks: &HubRuntimeHooks,
) -> SessionUsage {
    let mut accounts = [crate::account_registry::account(provider, home, dir.to_path_buf())];
    quota.apply(&mut accounts);
    let [account] = accounts;
    SessionUsage {
        source: "Home gateway".into(),
        read_at: account.usage_observed_at,
        reason: (hooks.gateway_reason)(&account.usage_source),
        windows: account.windows,
    }
}

fn native(provider: Provider, usage: UsageReading) -> SessionUsage {
    let known = usage.windows.iter().any(|window| window.used_percent.is_some());
    SessionUsage {
        source: match provider {
            Provider::Claude => "Claude Code statusline snapshot",
            Provider::Codex => "Codex session snapshot",
        }
        .into(),
        read_at: usage.observed_at,
        reason: usage.note.or_else(|| (!known).then(|| "No usage reading yet. Open a session on this account to refresh.".into())),
        windows: usage.windows,
    }
}

fn read(source: &str, usage: UsageReading) -> SessionUsage {
    SessionUsage { source: source.into(), read_at: usage.observed_at, windows: usage.windows, reason: usage.note }
}
