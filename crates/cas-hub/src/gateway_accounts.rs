//! Read-only hub account inventory for Commander's Accounts sheet.
//!
//! The machine's home gateway is described by its user-level
//! `[factory.gateway]` settings: readiness uses the worker probe, and the
//! upstream accounts come from the hub's existing dashboard. Neither key nor
//! address leaves this machine, and Codex Team accounts are never listed.
use crate::account_registry::{Account, QuotaReading, UsageSource, UsageWindow};
use crate::hub::{HubRuntimeHooks, UsageReading};
use crate::provider_quota::{
    HubAccountQuotaInput, ProviderQuotaSnapshot, ProviderQuotaSource, QuotaProvider,
    score_hub_accounts,
};
use cas_types::factory_gateway::FactoryGatewayConfig;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The only dashboard paths Cassy may request. Every request is a GET.
const READ_PATHS: &[&str] = &["/v0/management/auth-files", INSPECTION_RUNS];
/// The hub's latest codex-inspection runs: its timer reads each account's usage
/// through the provider's zero-cost usage endpoint. Cassy never starts a run.
const INSPECTION_RUNS: &str = "/v0/management/codex-inspection/runs?limit=5";
const INSPECTION_RUN: &str = "/v0/management/codex-inspection/runs/";

/// Allowlisted reads only: the fixed paths, or one inspection run by its numeric id.
fn is_read_path(path: &str) -> bool {
    READ_PATHS.contains(&path)
        || path.strip_prefix(INSPECTION_RUN).is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DashboardError {
    /// A path outside [`READ_PATHS`] was asked for; nothing was sent.
    NotReadOnly,
    Failed(String),
}

pub(crate) struct Dashboard {
    endpoint: String,
    key: String,
}

impl Dashboard {
    /// The single request method: GET of an allowlisted read path.
    pub(crate) fn get(&self, path: &str) -> Result<serde_json::Value, DashboardError> {
        if !is_read_path(path) {
            return Err(DashboardError::NotReadOnly);
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .redirects(0)
            .build();
        agent
            .get(&format!("{}{path}", self.endpoint))
            .set("Authorization", &format!("Bearer {}", self.key))
            .call()
            .map_err(|error| match error {
                ureq::Error::Status(code, _) => DashboardError::Failed(format!("dashboard answered {code}")),
                ureq::Error::Transport(error) => DashboardError::Failed(format!("dashboard unreachable ({})", error.kind())),
            })?
            .into_json()
            .map_err(|_| DashboardError::Failed("dashboard answered with unreadable JSON".into()))
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HubAccount {
    pub provider: String,
    /// Masked as the dashboard masks it: `pip***@example.com`.
    pub label: String,
    /// Unmasked account label for local CLI display only; never sent over HTTP.
    #[serde(skip_serializing)]
    pub raw_label: String,
    /// `active`, `disabled` or `unavailable`.
    pub state: &'static str,
    pub recent_requests: u64,
    pub recent_failed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recent_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<UsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_observed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_source: Option<&'static str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct GatewayInventory {
    /// `off` (gateway disabled), `ready` or `unavailable`.
    pub status: &'static str,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<&'static str>,
    /// `ok`, `off` (no dashboard configured) or `unavailable`.
    pub inventory: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory_reason: Option<String>,
    pub accounts: Vec<HubAccount>,
    /// Codex Team accounts present on the hub. Cassy does not use Team; they are counted, never listed.
    pub team_accounts: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_read_at: Option<DateTime<Utc>>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct RawGatewayConfig {
    enabled: Option<bool>,
    endpoint: Option<String>,
    key_file: Option<String>,
    clients: Option<Vec<String>>,
    dashboard: Option<String>,
    dashboard_key_file: Option<String>,
}

fn read_project_gateway(path: &Path) -> RawGatewayConfig {
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Factory {
        gateway: RawGatewayConfig,
    }
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Document {
        factory: Factory,
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| toml::from_str::<Document>(&raw).ok())
        .map(|document| document.factory.gateway)
        .unwrap_or_default()
}

/// Effective `[factory.gateway]` settings merging user `~/.cas/config.toml`,
/// optional project `<cas_root>/config.toml`, and `CAS_FACTORY_GATEWAY`.
/// An explicit project `enabled` overrides the user setting; otherwise user
/// `enabled` applies machine-wide.
pub fn effective_gateway_settings(
    home: &Path,
    project_cas_root: Option<&Path>,
) -> FactoryGatewayConfig {
    let user = cas_mux::gateway::user_settings(home);
    let user_cas = home.join(".cas");
    let project = project_cas_root
        .filter(|root| {
            let same = *root == user_cas.as_path()
                || root
                    .canonicalize()
                    .ok()
                    .zip(user_cas.canonicalize().ok())
                    .is_some_and(|(a, b)| a == b);
            !same
        })
        .map(|root| read_project_gateway(&root.join("config.toml")))
        .unwrap_or_default();
    let configured_enabled = project.enabled.unwrap_or(user.enabled);
    let enabled = match std::env::var(cas_mux::gateway::ROUTE_ENV)
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("gateway") => true,
        Some("direct") => false,
        _ => configured_enabled,
    };
    let (dashboard, dashboard_key_file) =
        if user.dashboard.as_deref().is_some_and(|url| !url.trim().is_empty()) {
            (user.dashboard, user.dashboard_key_file)
        } else if project.dashboard.as_deref().is_some_and(|url| !url.trim().is_empty()) {
            (project.dashboard, project.dashboard_key_file)
        } else {
            (None, None)
        };
    FactoryGatewayConfig {
        enabled,
        endpoint: project.endpoint.or(user.endpoint),
        key_file: project.key_file.or(user.key_file),
        clients: project.clients.or(user.clients),
        dashboard,
        dashboard_key_file,
    }
}

/// Whether machine-level Home Gateway unified mode is enabled.
pub fn machine_gateway_enabled(home: &Path) -> bool {
    effective_gateway_settings(home, None).enabled
}

pub(crate) fn inventory_with_hooks(hooks: &HubRuntimeHooks) -> GatewayInventory {
    let home = dirs::home_dir();
    let settings = home
        .as_deref()
        .map(|home| effective_gateway_settings(home, None))
        .unwrap_or_default();
    let stamp = home.as_deref().map(|home| home.join(LAST_READ));
    inventory_with(&settings, stamp.as_deref(), || Some((hooks.antigravity_usage)()))
}

/// Read Home Gateway readiness and hub account inventory (with live quota
/// windows and optional fused Antigravity headroom) for CLI callers.
pub fn inventory_for_cli(
    home: &Path,
    project_cas_root: Option<&Path>,
    antigravity: impl FnOnce() -> Option<UsageReading>,
) -> (FactoryGatewayConfig, GatewayInventory) {
    let settings = effective_gateway_settings(home, project_cas_root);
    let stamp = home.join(LAST_READ);
    let inventory = inventory_with(&settings, Some(&stamp), antigravity);
    (settings, inventory)
}

/// Routing readiness and the hub's accounts are independent: a machine with
/// only the dashboard keys (no endpoint) routes nothing, yet still lists the
/// hub's accounts read-only.
pub fn inventory_with(
    settings: &FactoryGatewayConfig,
    stamp: Option<&Path>,
    antigravity: impl FnOnce() -> Option<UsageReading>,
) -> GatewayInventory {
    let host = settings
        .endpoint
        .as_deref()
        .filter(|endpoint| !endpoint.trim().is_empty())
        .and_then(cas_mux::gateway::host_kind);
    let mut inventory = if !settings.enabled {
        GatewayInventory {
            status: "off",
            enabled: false,
            host,
            inventory: "off",
            ..Default::default()
        }
    } else {
        let readiness = cas_mux::gateway::readiness(settings);
        GatewayInventory {
            status: if readiness.is_ok() { "ready" } else { "unavailable" },
            enabled: true,
            reason: readiness.err().map(|reason| home_relative(&reason)),
            host,
            inventory: "off",
            ..Default::default()
        }
    };
    let Some(dashboard) = settings.dashboard.as_deref().filter(|url| !url.trim().is_empty()) else {
        return inventory;
    };
    let read = dashboard_client(dashboard, settings.dashboard_key_file.as_deref()).and_then(
        |client| {
            let files = client.get(READ_PATHS[0]).map_err(|error| match error {
                DashboardError::NotReadOnly => "refused a non-read dashboard path".to_string(),
                DashboardError::Failed(reason) => reason,
            })?;
            let inspection = latest_inspection(&client);
            Ok((files, inspection))
        },
    );
    match read {
        Ok((files, inspection)) => {
            if let Some(stamp) = stamp
                && let Some(parent) = stamp.parent()
                && std::fs::create_dir_all(parent).is_ok()
            {
                let _ = cas_runtime::fs_stamp::atomic_write(stamp, &Utc::now().to_rfc3339());
            }
            let (accounts, team) = project_with_quota(&files, inspection.as_ref(), antigravity);
            inventory.inventory = "ok";
            inventory.accounts = accounts;
            inventory.team_accounts = team;
        }
        Err(reason) => {
            inventory.inventory = "unavailable";
            inventory.inventory_reason = Some(home_relative(&reason));
            inventory.last_read_at = stamp
                .and_then(|path| std::fs::read_to_string(path).ok())
                .and_then(|at| at.trim().parse().ok());
        }
    }
    inventory
}

/// The quota the hub holds for each login: one number for one account on
/// every machine that reads this hub. Reading it needs only the user-level
/// dashboard keys, never the gateway endpoint, so pointing a machine's
/// Accounts here never routes its workers through the hub.
#[derive(Debug)]
pub enum SharedQuota {
    /// No dashboard configured: each machine shows its own read.
    Off,
    /// Configured but unreadable: no number is shown, only when the hub last answered.
    Unreachable { reason: String, last_read: Option<DateTime<Utc>> },
    Read(Vec<HubQuota>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubQuota {
    provider: String,
    /// Lowercased login email (or fallback label); matched server-side, never sent to Commander.
    email: String,
    /// The provider account id (Codex `id_token.chatgpt_account_id`); matched
    /// server-side against the login's own rollout identity, never rendered or logged.
    account_id: Option<String>,
    windows: Vec<UsageWindow>,
    observed_at: Option<DateTime<Utc>>,
    /// Active, non-disabled, non-unavailable, non-Team hub account eligible for pool routing.
    routable: bool,
    disabled: bool,
    /// Active credential-wide hub cooldown timestamp, if any.
    cooldown_until: Option<DateTime<Utc>>,
    /// Active model-scoped hub cooldown timestamps (`(lowercased_model, until)`).
    model_cooldowns: Vec<(String, DateTime<Utc>)>,
}

/// When this machine last read the hub's quota, for an unreachable hub's age.
const LAST_READ: &str = ".cas/cache/gateway-quota-read-at";
/// Short-TTL cache for `<cas-state>` and `worker_status` headroom lines.
const PROVIDER_QUOTA_CACHE: &str = ".cas/cache/provider-quota.json";
const PROVIDER_QUOTA_CACHE_TTL_SECS: i64 = 60;

#[derive(Debug, Serialize, Deserialize)]
struct CachedProviderQuota {
    dashboard_sha256: String,
    threshold: u8,
    cached_at: DateTime<Utc>,
    snapshot: ProviderQuotaSnapshot,
}

/// The one usage reader (cas-571f): with the user-level dashboard configured,
/// every account's capacity is the hub's; otherwise each machine reads its own.
pub fn shared_quota(home: &Path) -> SharedQuota {
    shared_quota_from_settings(&cas_mux::gateway::user_settings(home), &home.join(LAST_READ))
}

fn shared_quota_from_settings(settings: &FactoryGatewayConfig, stamp: &Path) -> SharedQuota {
    match shared_quota_with(settings) {
        None => SharedQuota::Off,
        Some(Ok(quotas)) => {
            // Only the age of an unreachable hub depends on it; a failed write loses no number.
            if let Some(parent) = stamp.parent()
                && std::fs::create_dir_all(parent).is_ok()
            {
                let _ = cas_runtime::fs_stamp::atomic_write(stamp, &Utc::now().to_rfc3339());
            }
            SharedQuota::Read(quotas)
        }
        Some(Err(reason)) => SharedQuota::Unreachable {
            reason,
            last_read: std::fs::read_to_string(stamp).ok().and_then(|at| at.trim().parse().ok()),
        },
    }
}

/// Read live per-provider quota headroom (Claude, Codex, Antigravity) directly
/// from the Home Gateway dashboard with zero local OAuth folder dependency,
/// respecting hub cooldowns and fusing local `agy usage` when the hub omits
/// Antigravity quota signals.
pub fn provider_quota(
    home: &Path,
    project_cas_root: Option<&Path>,
    threshold: u8,
    use_cache: bool,
    antigravity: impl FnOnce() -> Option<UsageReading>,
) -> ProviderQuotaSnapshot {
    let settings = effective_gateway_settings(home, project_cas_root);
    let Some(dashboard_url) = dashboard(&settings) else {
        return ProviderQuotaSnapshot::off(threshold);
    };
    let now = Utc::now();
    let cache_path = home.join(PROVIDER_QUOTA_CACHE);
    let dashboard_sha256 = hex::encode(Sha256::digest(dashboard_url.as_bytes()));
    if use_cache
        && let Ok(raw) = std::fs::read_to_string(&cache_path)
        && let Ok(cached) = serde_json::from_str::<CachedProviderQuota>(&raw)
        && cached.dashboard_sha256 == dashboard_sha256
        && cached.threshold == threshold
        && (0..PROVIDER_QUOTA_CACHE_TTL_SECS)
            .contains(&now.signed_duration_since(cached.cached_at).num_seconds())
        && !cached.snapshot.has_expired_cooldown(now)
    {
        return cached.snapshot;
    }

    let shared = shared_quota_from_settings(&settings, &home.join(LAST_READ));
    let snapshot = shared.provider_quota_snapshot(threshold, now, antigravity);
    if let Some(parent) = cache_path.parent()
        && std::fs::create_dir_all(parent).is_ok()
        && let Ok(payload) = serde_json::to_string(&CachedProviderQuota {
            dashboard_sha256,
            threshold,
            cached_at: now,
            snapshot: snapshot.clone(),
        })
    {
        let _ = cas_runtime::fs_stamp::atomic_write(&cache_path, &payload);
    }
    snapshot
}

/// Whether the user-level dashboard is configured, so the hub is the only usage source.
pub fn quota_on(home: &Path) -> bool {
    dashboard(&cas_mux::gateway::user_settings(home)).is_some()
}

fn dashboard(settings: &cas_types::factory_gateway::FactoryGatewayConfig) -> Option<&str> {
    settings.dashboard.as_deref().filter(|url| !url.trim().is_empty())
}

/// `None` when no dashboard is configured, else the hub's quotas or why they're unreadable.
fn shared_quota_with(settings: &cas_types::factory_gateway::FactoryGatewayConfig) -> Option<Result<Vec<HubQuota>, String>> {
    let dashboard = dashboard(settings)?;
    let client = match dashboard_client(dashboard, settings.dashboard_key_file.as_deref()) {
        Ok(client) => client,
        Err(reason) => return Some(Err(home_relative(&reason))),
    };
    Some(match client.get(READ_PATHS[0]) {
        // The inspection is a freshness top-up: without it, traffic signals still count.
        Ok(files) => Ok(quotas(&files, latest_inspection(&client).as_ref())),
        Err(DashboardError::NotReadOnly) => Err("refused a non-read dashboard path".into()),
        Err(DashboardError::Failed(reason)) => Err(home_relative(&reason)),
    })
}

/// The newest completed codex-inspection run, with its per-account results.
fn latest_inspection(client: &Dashboard) -> Option<serde_json::Value> {
    let runs = client.get(INSPECTION_RUNS).ok()?;
    let run = runs["items"].as_array()?.iter()
        .find(|run| run["status"] == "completed" && run["finishedAtMs"].as_i64().is_some_and(|at| at > 0))?;
    client.get(&format!("{INSPECTION_RUN}{}", run["id"].as_u64()?)).ok()
}

/// An inspection run's quota windows per auth index, with when they were read.
fn inspection_windows(run: &serde_json::Value) -> HashMap<String, (Vec<UsageWindow>, DateTime<Utc>)> {
    // CPA Manager Plus 1.14.10 run detail: {run: {id, status, finishedAtMs}, results}.
    let finished = run["run"]["finishedAtMs"].as_i64().filter(|at| *at > 0);
    let mut out = HashMap::new();
    for result in run["results"].as_array().into_iter().flatten() {
        let Some(index) = result["authIndex"].as_str().filter(|index| !index.is_empty()) else { continue };
        let Some(read) = result["createdAtMs"].as_i64().or(finished).and_then(DateTime::from_timestamp_millis) else { continue };
        let windows: Vec<UsageWindow> = result["quotaWindows"].as_array().into_iter().flatten().filter_map(|window| {
            let name = match window["limitWindowSeconds"].as_i64()? {
                18_000 => "5h",
                604_800 => "weekly",
                _ => return None,
            };
            Some(UsageWindow {
                name: name.into(),
                used_percent: window["usedPercent"].as_f64(),
                resets_at: window["resetAtMs"].as_i64().and_then(DateTime::from_timestamp_millis),
            })
        }).collect();
        if !windows.is_empty() {
            out.insert(index.to_string(), (windows, read));
        }
    }
    out
}

impl QuotaReading for SharedQuota {
    fn apply(&self, accounts: &mut [Account]) {
        SharedQuota::apply(self, accounts)
    }
}

impl SharedQuota {
    /// Off leaves each account's own read. Otherwise every number is the
    /// hub's: a login the hub doesn't hold, or an unreachable hub, shows
    /// none, never this machine's local read.
    pub fn apply(&self, accounts: &mut [Account]) {
        let now = Utc::now();
        for account in accounts.iter_mut() {
            let source = match self {
                SharedQuota::Off => continue,
                SharedQuota::Unreachable { reason, last_read } => UsageSource::HubUnreachable { reason: reason.clone(), last_read: *last_read },
                SharedQuota::Read(quotas) => {
                    // Codex has no local email source: it matches on the account id from its own
                    // newest rollout. Providers with a login email match on that.
                    let email = account.email.as_deref().map(|email| email.trim().to_lowercase());
                    let account_id = account.identity.as_ref().and_then(|identity| identity.account_id.as_deref());
                    let matches = |quota: &&HubQuota| quota.provider == account.provider.name() && match account.provider {
                        crate::accounts::Provider::Codex => account_id.is_some() && quota.account_id.as_deref() == account_id,
                        _ => Some(&quota.email) == email.as_ref(),
                    };
                    let matched = quotas
                        .iter()
                        .filter(|quota| matches(quota))
                        .max_by_key(|quota| {
                            let has_live_windows =
                                !quota.windows.is_empty() && quota.observed_at.is_some();
                            let active = quota.routable && !quota.disabled;
                            (
                                active && has_live_windows,
                                has_live_windows,
                                active,
                                quota.observed_at,
                            )
                        });
                    match matched {
                        Some(quota) => {
                            if let Some(until) = quota.cooldown_until.filter(|until| *until > now) {
                                account.flags.exhausted_until = Some(
                                    account
                                        .flags
                                        .exhausted_until
                                        .map_or(until, |existing| existing.max(until)),
                                );
                            }
                            if !quota.windows.is_empty() && quota.observed_at.is_some() {
                                account.windows = quota.windows.clone();
                                account.usage_observed_at = quota.observed_at;
                                account.usage_source = UsageSource::Hub;
                                continue;
                            }
                            UsageSource::NotOnHub
                        }
                        None => UsageSource::NotOnHub,
                    }
                }
            };
            account.windows.clear();
            account.usage_observed_at = None;
            account.usage_source = source;
        }
    }

    /// Score live per-provider headroom (Claude, Codex, Antigravity) straight
    /// from hub accounts — requires zero local `~/.claude-*`/`~/.codex-*`
    /// folders, respects hub cooldowns, and fuses real Antigravity headroom
    /// from local `agy usage` when the hub omits Antigravity quota signals.
    pub fn provider_quota_snapshot(
        &self,
        threshold: u8,
        now: DateTime<Utc>,
        antigravity: impl FnOnce() -> Option<UsageReading>,
    ) -> ProviderQuotaSnapshot {
        match self {
            SharedQuota::Off => ProviderQuotaSnapshot::off(threshold),
            SharedQuota::Unreachable { reason, last_read } => {
                ProviderQuotaSnapshot::unreachable(threshold, reason.clone(), *last_read)
            }
            SharedQuota::Read(quotas) => {
                let mut inputs: Vec<HubAccountQuotaInput> = quotas
                    .iter()
                    .filter_map(|quota| {
                        let provider = QuotaProvider::from_hub_name(&quota.provider)?;
                        Some(HubAccountQuotaInput {
                            provider,
                            routable: quota.routable,
                            disabled: quota.disabled,
                            cooldown_until: quota.cooldown_until,
                            model_cooldowns: quota.model_cooldowns.clone(),
                            windows: quota.windows.clone(),
                            observed_at: quota.observed_at,
                            source: ProviderQuotaSource::Hub,
                        })
                    })
                    .collect();

                // Only fuse local `agy usage` onto existing active, routable,
                // non-disabled, non-cooled-down hub Antigravity accounts whose
                // hub quota signals are empty; never synthesize a routable hub
                // Antigravity account when the hub has none.
                let needs_agy_fusion = inputs.iter().any(|input| {
                    input.provider == QuotaProvider::Agy
                        && input.routable
                        && !input.disabled
                        && input.cooldown_until.is_none_or(|until| until <= now)
                        && input.windows.is_empty()
                });

                if needs_agy_fusion
                    && let Some(reading) = antigravity().filter(|reading| !reading.windows.is_empty())
                {
                    for input in inputs.iter_mut().filter(|input| {
                        input.provider == QuotaProvider::Agy
                            && input.routable
                            && !input.disabled
                            && input.cooldown_until.is_none_or(|until| until <= now)
                            && input.windows.is_empty()
                    }) {
                        input.windows = reading.windows.clone();
                        input.observed_at = reading.observed_at;
                        input.source = ProviderQuotaSource::AgyUsage;
                    }
                }

                score_hub_accounts(&inputs, threshold, now)
            }
        }
    }

    /// Live hub pool usage for a provider when a gateway-routed supervisor runs
    /// on a neutral directory with no local OAuth identity (`~/.cas/claude-base`,
    /// `~/.cas/codex-base`, or unset). Picks the active, routable hub account
    /// with the lowest peak utilization (most headroom).
    pub(crate) fn provider_reading(
        &self,
        provider: crate::accounts::Provider,
        now: DateTime<Utc>,
    ) -> (Vec<UsageWindow>, Option<DateTime<Utc>>, UsageSource) {
        match self {
            SharedQuota::Off => (Vec::new(), None, UsageSource::Local),
            SharedQuota::Unreachable { reason, last_read } => (
                Vec::new(),
                None,
                UsageSource::HubUnreachable {
                    reason: reason.clone(),
                    last_read: *last_read,
                },
            ),
            SharedQuota::Read(quotas) => {
                let best = quotas
                    .iter()
                    .filter(|quota| {
                        quota.provider == provider.name()
                            && quota.routable
                            && !quota.disabled
                            && quota.cooldown_until.is_none_or(|until| until <= now)
                            && !quota.windows.is_empty()
                    })
                    .min_by(|left, right| {
                        peak_used_percent(left, now)
                            .total_cmp(&peak_used_percent(right, now))
                            .then_with(|| right.observed_at.cmp(&left.observed_at))
                            .then_with(|| left.email.cmp(&right.email))
                    });
                match best {
                    Some(quota) => (quota.windows.clone(), quota.observed_at, UsageSource::Hub),
                    None => (Vec::new(), None, UsageSource::NotOnHub),
                }
            }
        }
    }
}

fn peak_used_percent(quota: &HubQuota, now: DateTime<Utc>) -> f64 {
    quota
        .windows
        .iter()
        .filter(|window| window.resets_at.is_none_or(|at| at > now))
        .filter_map(|window| window.used_percent)
        .fold(None, |peak: Option<f64>, used| {
            Some(peak.map_or(used, |current| current.max(used)))
        })
        .unwrap_or_else(|| {
            if quota
                .windows
                .iter()
                .any(|window| window.resets_at.is_some_and(|at| at <= now))
            {
                0.0
            } else {
                100.0
            }
        })
}

fn file_quota(
    file: &serde_json::Value,
    provider: &str,
    inspected: &HashMap<String, (Vec<UsageWindow>, DateTime<Utc>)>,
) -> Option<(Vec<UsageWindow>, DateTime<Utc>)> {
    let quota = &file["quota"];
    let traffic_at = quota["observed_at"]
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    let signal = |key: &str| -> Option<f64> {
        let value = &quota["signals"][key];
        value.as_f64().or_else(|| value.as_str()?.trim().parse().ok())
    };
    let at = |key: &str| signal(key).and_then(|secs| DateTime::from_timestamp(secs as i64, 0));
    let windows: Vec<UsageWindow> = match provider {
        "claude" => [("5h", "5h"), ("7d", "weekly")]
            .into_iter()
            .filter_map(|(header, name)| {
                let used = signal(&format!("Anthropic-Ratelimit-Unified-{header}-Utilization"))?;
                Some(UsageWindow {
                    name: name.into(),
                    used_percent: Some(used * 100.0),
                    resets_at: at(&format!("Anthropic-Ratelimit-Unified-{header}-Reset")),
                })
            })
            .collect(),
        "codex" => ["Primary", "Secondary"]
            .into_iter()
            .filter_map(|which| {
                let name = match signal(&format!("X-Codex-{which}-Window-Minutes"))? as i64 {
                    300 => "5h",
                    10080 => "weekly",
                    _ => return None,
                };
                Some(UsageWindow {
                    name: name.into(),
                    used_percent: signal(&format!("X-Codex-{which}-Used-Percent")),
                    resets_at: at(&format!("X-Codex-{which}-Reset-At")),
                })
            })
            .collect(),
        _ => return None,
    };
    let traffic = traffic_at.filter(|_| !windows.is_empty()).map(|at| (windows, at));
    let inspection = file["auth_index"]
        .as_str()
        .and_then(|index| inspected.get(index))
        .cloned();
    match (traffic, inspection) {
        (Some(traffic), Some(inspection)) => {
            Some(if inspection.1 > traffic.1 { inspection } else { traffic })
        }
        (traffic, inspection) => traffic.or(inspection),
    }
}

/// Parse a positive RFC3339 string or unix timestamp (seconds or millis).
/// Go's zero `time.Time{}` (`0001-01-01T00:00:00Z`) has timestamp <= 0 and returns `None`.
fn parse_hub_timestamp(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    if let Some(raw) = value.as_str() {
        return DateTime::parse_from_rfc3339(raw.trim())
            .ok()
            .map(|at| at.with_timezone(&Utc))
            .filter(|at| at.timestamp() > 0);
    }
    let num = value.as_i64().or_else(|| value.as_f64().map(|f| f as i64))?;
    if num <= 0 {
        return None;
    }
    if num > 1_000_000_000_000 {
        DateTime::from_timestamp_millis(num)
    } else {
        DateTime::from_timestamp(num, 0)
    }
}

/// Extract active credential-wide and model-scoped hub cooldowns from an
/// `/v0/management/auth-files` entry (CLIProxyAPI `next_retry_after`,
/// `cooldowns[]`, `quota.exceeded`/`quota.next_recover_at`, and `model_states`).
fn file_cooldowns(
    file: &serde_json::Value,
    now: DateTime<Utc>,
) -> (Option<DateTime<Utc>>, Vec<(String, DateTime<Utc>)>) {
    let mut cred_until: Option<DateTime<Utc>> = None;
    let mut model_cooldowns: Vec<(String, DateTime<Utc>)> = Vec::new();
    let mut bump_cred = |ts: Option<DateTime<Utc>>| {
        if let Some(until) = ts.filter(|until| *until > now) {
            cred_until = Some(cred_until.map_or(until, |prev| prev.max(until)));
        }
    };

    bump_cred(parse_hub_timestamp(&file["next_retry_after"]));
    bump_cred(parse_hub_timestamp(&file["cooldown_until"]));
    if file["quota"]["exceeded"].as_bool() == Some(true) {
        bump_cred(parse_hub_timestamp(&file["quota"]["next_recover_at"]));
    }

    for entry in file["cooldowns"].as_array().into_iter().flatten() {
        let until = parse_hub_timestamp(&entry["retry_at"])
            .or_else(|| parse_hub_timestamp(&entry["next_retry_after"]))
            .or_else(|| parse_hub_timestamp(&entry["next_recover_at"]))
            .or_else(|| {
                entry["remaining_seconds"]
                    .as_i64()
                    .filter(|secs| *secs > 0)
                    .map(|secs| now + chrono::Duration::seconds(secs))
            });
        let Some(until) = until.filter(|until| *until > now) else {
            continue;
        };
        let scope = entry["scope"].as_str().unwrap_or_default().trim();
        let model_key = entry["model_key"]
            .as_str()
            .or_else(|| entry["model"].as_str())
            .map(str::trim)
            .filter(|model| !model.is_empty());
        if scope.eq_ignore_ascii_case("model")
            && let Some(model) = model_key
        {
            model_cooldowns.push((model.to_ascii_lowercase(), until));
        } else {
            bump_cred(Some(until));
        }
    }

    if let Some(states) = file["model_states"].as_object() {
        for (model, state) in states {
            let blocked = state["unavailable"].as_bool() == Some(true)
                || state["quota"]["exceeded"].as_bool() == Some(true);
            if !blocked {
                continue;
            }
            let until = [
                parse_hub_timestamp(&state["next_retry_after"]),
                parse_hub_timestamp(&state["quota"]["next_recover_at"]),
            ]
            .into_iter()
            .flatten()
            .filter(|until| *until > now)
            .max();
            if let Some(until) = until {
                model_cooldowns.push((model.trim().to_ascii_lowercase(), until));
            }
        }
    }

    (cred_until, model_cooldowns)
}

/// Auth-file `quota.signals` → usage windows, per provider's header family,
/// replaced by the hub's inspection read of the same account when that is newer.
/// Keeps frontier hub accounts even when quota signals are absent (so hub
/// cooldowns and Antigravity `agy usage` fusion work with zero local folders).
pub fn quotas(files: &serde_json::Value, inspection: Option<&serde_json::Value>) -> Vec<HubQuota> {
    quotas_at(files, inspection, Utc::now())
}

pub(crate) fn quotas_at(
    files: &serde_json::Value,
    inspection: Option<&serde_json::Value>,
    now: DateTime<Utc>,
) -> Vec<HubQuota> {
    let inspected = inspection.map(inspection_windows).unwrap_or_default();
    let mut out = Vec::new();
    for file in files["files"].as_array().into_iter().flatten() {
        let Some(provider) = file["provider"].as_str().map(str::trim).filter(|p| !p.is_empty()) else {
            continue;
        };
        if QuotaProvider::from_hub_name(provider).is_none() {
            continue;
        }
        let email = [file["email"].as_str(), file["label"].as_str(), file["account"].as_str()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|value| !value.is_empty())
            .unwrap_or_default()
            .to_lowercase();
        let (windows, observed_at) = match file_quota(file, provider, &inspected) {
            Some((windows, observed_at)) => (windows, Some(observed_at)),
            None => (Vec::new(), None),
        };
        let account_id = file["id_token"]["chatgpt_account_id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let plan = file["id_token"]["plan_type"]
            .as_str()
            .or_else(|| file["plan"].as_str())
            .unwrap_or_default();
        if provider == "codex" && plan.eq_ignore_ascii_case("team") {
            continue;
        }
        let status = file["status"].as_str().unwrap_or_default();
        let disabled = file["disabled"].as_bool() == Some(true)
            || status.eq_ignore_ascii_case("disabled");
        let unavailable = file["unavailable"].as_bool() == Some(true)
            || status.eq_ignore_ascii_case("unavailable")
            || status.eq_ignore_ascii_case("error");
        let (cooldown_until, model_cooldowns) = file_cooldowns(file, now);
        let routable = !disabled && !unavailable;
        out.push(HubQuota {
            provider: provider.into(),
            email,
            account_id,
            windows,
            observed_at,
            routable,
            disabled,
            cooldown_until,
            model_cooldowns,
        });
    }
    out
}

fn dashboard_client(url: &str, key_file: Option<&str>) -> Result<Dashboard, String> {
    let endpoint = cas_mux::gateway::validate_endpoint(url).map_err(|_| "dashboard must be loopback or tailnet".to_string())?;
    let key_file = key_file
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(cas_pty::expand_codex_home(path)))
        .ok_or("factory.gateway.dashboard_key_file is not set")?;
    let key = cas_pty::gateway_key::read_gateway_key(&key_file)?;
    Ok(Dashboard { endpoint, key })
}

fn provider_rank(provider: &str) -> u8 {
    match provider.to_ascii_lowercase().as_str() {
        "claude" => 0,
        "codex" => 1,
        "antigravity" | "agy" => 2,
        "xai" | "grok" => 3,
        _ => 4,
    }
}

fn project_with_quota(
    files: &serde_json::Value,
    inspection: Option<&serde_json::Value>,
    antigravity: impl FnOnce() -> Option<UsageReading>,
) -> (Vec<HubAccount>, usize) {
    let inspected = inspection.map(inspection_windows).unwrap_or_default();
    let mut agy_reader = Some(antigravity);
    let mut agy_cached: Option<Option<UsageReading>> = None;
    let mut team = 0;
    let mut accounts = Vec::new();
    for file in files["files"].as_array().into_iter().flatten() {
        let text = |key: &str| file[key].as_str().unwrap_or_default().trim().to_string();
        let provider = text("provider");
        let plan = file["id_token"]["plan_type"]
            .as_str()
            .or_else(|| file["plan"].as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if provider == "codex"
            && plan.as_deref().is_some_and(|p| p.eq_ignore_ascii_case("team"))
        {
            team += 1;
            continue;
        }
        let raw_label = [text("email"), text("label"), text("account")]
            .into_iter()
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| "unnamed account".into());
        let buckets = file["recent_requests"].as_array().cloned().unwrap_or_default();
        let count = |key: &str| buckets.iter().map(|bucket| bucket[key].as_u64().unwrap_or(0)).sum::<u64>();
        let state = if file["disabled"].as_bool() == Some(true)
            || file["status"]
                .as_str()
                .is_some_and(|status| status.eq_ignore_ascii_case("disabled"))
        {
            "disabled"
        } else if file["unavailable"].as_bool() == Some(true)
            || file["status"]
                .as_str()
                .is_some_and(|status| {
                    status.eq_ignore_ascii_case("unavailable")
                        || status.eq_ignore_ascii_case("error")
                })
        {
            "unavailable"
        } else {
            "active"
        };
        let (mut windows, mut usage_observed_at, mut usage_source) =
            match file_quota(file, &provider, &inspected) {
                Some((windows, observed_at)) => (windows, Some(observed_at), Some("hub")),
                None => (Vec::new(), None, None),
            };
        let (cooldown_until, _) = file_cooldowns(file, Utc::now());
        if matches!(provider.as_str(), "antigravity" | "agy")
            && state == "active"
            && cooldown_until.is_none()
            && windows.is_empty()
        {
            let reading = agy_cached.get_or_insert_with(|| agy_reader.take().and_then(|f| f()));
            if let Some(agy) = reading.as_ref().filter(|agy| !agy.windows.is_empty()) {
                windows = agy.windows.clone();
                usage_observed_at = agy.observed_at;
                usage_source = Some("agy_usage");
            }
        }
        let reason = cooldown_until
            .map(|until| format!("in hub cooldown until {}", until.to_rfc3339()));
        accounts.push(HubAccount {
            provider,
            label: mask(&raw_label),
            raw_label,
            state,
            recent_requests: count("success") + count("failed"),
            recent_failed: count("failed"),
            recent_minutes: bucket_minutes(&buckets),
            plan,
            windows,
            usage_observed_at,
            usage_source,
            reason,
        });
    }
    accounts.sort_by_key(|account| provider_rank(&account.provider));
    (accounts, team)
}

/// `"14:40-14:50"` buckets → the minutes they cover together.
fn bucket_minutes(buckets: &[serde_json::Value]) -> Option<u32> {
    let span = buckets.first()?["time"].as_str()?;
    let (start, end) = span.split_once('-')?;
    let minutes = |clock: &str| -> Option<i64> {
        let (hours, minutes) = clock.trim().split_once(':')?;
        Some(hours.parse::<i64>().ok()? * 60 + minutes.parse::<i64>().ok()?)
    };
    let width = (minutes(end)? - minutes(start)?).rem_euclid(24 * 60);
    u32::try_from(width * buckets.len() as i64).ok().filter(|total| *total > 0)
}

fn mask(label: &str) -> String {
    match label.split_once('@') {
        Some((local, domain)) => format!("{}***@{domain}", local.chars().take(3).collect::<String>()),
        None => label.to_string(),
    }
}

/// Readiness reasons may name the key file; keep only a home-relative form.
fn home_relative(reason: &str) -> String {
    match dirs::home_dir() {
        Some(home) => reason.replace(&home.display().to_string(), "~"),
        None => reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dashboard key is an admin key, so the client can only GET an
    /// allowlisted read path; anything else is refused before any request.
    #[test]
    fn dashboard_client_refuses_every_path_but_the_read_allowlist() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = Dashboard { endpoint: format!("http://{}", listener.local_addr().unwrap()), key: "k".into() };
        for path in ["/v0/management/auth-files/delete", "/v0/management/config", "/v0/management/api-keys", "/v0/management/auth-files?x=1"] {
            assert_eq!(client.get(path).unwrap_err(), DashboardError::NotReadOnly, "{path}");
        }
        assert!(listener.accept().is_err(), "a refused path must not reach the dashboard");
    }

    /// prowl's approved setup: dashboard keys, no routing endpoint. The real
    /// `/v1/accounts/gateway` body reports routing off and still lists the
    /// hub's accounts from the dashboard.
    #[test]
    fn a_dashboard_only_machine_lists_hub_accounts_with_routing_off() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dashboard = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).unwrap_or(0);
                let authorized = String::from_utf8_lossy(&request[..read]).contains("Bearer admin-key");
                let body = serde_json::json!({"files": [{"provider": "claude", "email": "hello@example.com", "recent_requests": []}]}).to_string();
                let status = if authorized { "200 OK" } else { "401 Unauthorized" };
                let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("admin.key");
        std::fs::write(&key, "admin-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let settings = cas_types::factory_gateway::FactoryGatewayConfig {
            dashboard: Some(dashboard),
            dashboard_key_file: Some(key.display().to_string()),
            ..Default::default()
        };
        let inventory = inventory_with(&settings, None, || None);
        assert_eq!((inventory.status, inventory.inventory, inventory.enabled), ("off", "ok", false));
        assert_eq!(inventory.accounts.len(), 1);
        assert!(cas_mux::gateway::readiness(&settings).is_err(), "no endpoint: this machine's workers stay direct");
    }

    /// cas-966b: with no Codex traffic for 9 h, the hub's own inspection read
    /// (its timer, zero-cost usage endpoint) refreshes the login through the
    /// real quota source; Cassy only GETs the runs and never starts one.
    #[test]
    fn a_newer_inspection_run_refreshes_a_login_with_no_traffic() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        let now = Utc::now();
        let stale = (now - chrono::Duration::hours(9)).to_rfc3339();
        let fresh_ms = (now - chrono::Duration::minutes(4)).timestamp_millis();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dashboard = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).unwrap_or(0);
                let line = String::from_utf8_lossy(&request[..read]).lines().next().unwrap_or_default().to_string();
                log.lock().unwrap().push(line.clone());
                let body = if line.starts_with("GET /v0/management/auth-files ") {
                    serde_json::json!({"files": [{"provider": "codex", "email": "pip@example.com", "auth_index": "fb45", "id_token": {"chatgpt_account_id": "acct-1"},
                        "quota": {"observed_at": stale, "signals": {"X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "88"}}}]})
                } else if line.starts_with("GET /v0/management/codex-inspection/runs?limit=5 ") {
                    serde_json::json!({"items": [{"id": 8, "status": "completed", "finishedAtMs": 0}, {"id": 7, "status": "running"}, {"id": 6, "status": "completed", "finishedAtMs": fresh_ms}]})
                } else if line.starts_with("GET /v0/management/codex-inspection/runs/6 ") {
                    serde_json::json!({"run": {"id": 6, "status": "completed", "finishedAtMs": fresh_ms}, "results": [{"authIndex": "fb45", "quotaWindows": [
                        {"limitWindowSeconds": 604800, "usedPercent": 90.0, "resetAtMs": 1795702350000i64},
                        {"limitWindowSeconds": 18000, "usedPercent": 12.0}]}]})
                } else {
                    serde_json::json!({"error": "unexpected"})
                }.to_string();
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("admin.key");
        std::fs::write(&key, "admin-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let settings = cas_types::factory_gateway::FactoryGatewayConfig {
            dashboard: Some(dashboard.clone()),
            dashboard_key_file: Some(key.display().to_string()),
            ..Default::default()
        };
        let Some(Ok(quotas)) = shared_quota_with(&settings) else { panic!("hub not read") };
        let login = &quotas[0];
        assert_eq!(login.observed_at.unwrap().timestamp_millis(), fresh_ms, "the newer inspection read wins over 9 h old traffic");
        let window = |name: &str| login.windows.iter().find(|window| window.name == name).and_then(|window| window.used_percent);
        assert_eq!((window("weekly"), window("5h")), (Some(90.0), Some(12.0)));
        assert!(seen.lock().unwrap().iter().all(|line| line.starts_with("GET ")), "{:?}", seen.lock().unwrap());
        // Starting a run is the hub's timer's job: the client refuses that path outright.
        let client = Dashboard { endpoint: dashboard, key: "k".into() };
        for path in ["/v0/management/codex-inspection/run", "/v0/management/codex-inspection/runs/6/cancel"] {
            assert_eq!(client.get(path).unwrap_err(), DashboardError::NotReadOnly, "{path}");
        }
    }

    #[test]
    fn inventory_drops_codex_team_masks_labels_and_fuses_antigravity_headroom() {
        let now = Utc::now();
        let observed = "2026-12-18T14:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let files = serde_json::json!({"files": [
            {"provider": "xai", "label": "xai-main", "disabled": false, "unavailable": false},
            {"provider": "antigravity", "email": "agy@example.com", "disabled": false, "unavailable": false},
            {"provider": "claude", "email": "hello@example.com", "disabled": false, "unavailable": false,
             "quota": {"observed_at": observed.to_rfc3339(), "signals": {
                 "Anthropic-Ratelimit-Unified-5h-Utilization": "0.15",
                 "Anthropic-Ratelimit-Unified-7d-Utilization": "0.42"
             }},
             "recent_requests": [{"time": "14:40-14:50", "success": 3, "failed": 1}, {"time": "14:50-15:00", "success": 2, "failed": 0}]},
            {"provider": "codex", "email": "team@example.com", "id_token": {"plan_type": "team"}},
            {"provider": "codex", "email": "pro@example.com", "id_token": {"plan_type": "pro"}, "disabled": true},
        ]});
        let agy_windows = vec![UsageWindow {
            name: "Gemini models 5h".into(),
            used_percent: Some(20.0),
            resets_at: Some(now + chrono::Duration::hours(2)),
        }];
        let (accounts, team) = project_with_quota(&files, None, || {
            Some(UsageReading {
                observed_at: Some(observed),
                windows: agy_windows.clone(),
                rejected: false,
                note: None,
            })
        });
        assert_eq!(team, 1);
        assert_eq!(
            accounts.iter().map(|a| (a.provider.as_str(), a.label.as_str(), a.state)).collect::<Vec<_>>(),
            vec![
                ("claude", "hel***@example.com", "active"),
                ("codex", "pro***@example.com", "disabled"),
                ("antigravity", "agy***@example.com", "active"),
                ("xai", "xai-main", "active"),
            ]
        );
        assert_eq!(accounts[0].recent_requests, 6);
        assert_eq!(accounts[0].recent_failed, 1);
        assert_eq!(accounts[0].recent_minutes, Some(20));
        assert_eq!(accounts[0].usage_source, Some("hub"));
        assert_eq!(accounts[0].windows.len(), 2);
        assert_eq!(accounts[0].windows[0].used_percent.map(f64::round), Some(15.0));
        assert_eq!(accounts[0].windows[1].used_percent.map(f64::round), Some(42.0));
        assert_eq!(accounts[1].plan.as_deref(), Some("pro"));
        assert_eq!(accounts[2].usage_source, Some("agy_usage"));
        assert_eq!(accounts[2].windows, agy_windows);
        let wire = serde_json::to_string(&accounts).unwrap();
        assert!(!wire.contains("hello@example.com") && !wire.contains("raw_label"), "{wire}");
    }

    /// cas-df20e: hub-only provider quota scores active accounts with zero local
    /// ~/.claude-*/~/.codex-* folders, fuses real Antigravity headroom from
    /// `agy usage` when the hub omits Agy signals, respects credential and
    /// model-scoped hub cooldowns, and caches cleanly on disk.
    #[test]
    fn hub_only_provider_quota_fuses_agy_usage_and_respects_cooldowns_cas_df20e() {
        use crate::provider_quota::{HubQuotaStatus, ProviderQuotaSource, ProviderQuotaState};
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let now = Utc::now();
        let reset = (now + chrono::Duration::hours(5)).timestamp();
        let observed = (now - chrono::Duration::minutes(2)).to_rfc3339();
        let cooldown_at = (now + chrono::Duration::minutes(15)).to_rfc3339();

        // Case 1: Hub has Claude (80% used -> 20% left), Codex (Team 5% ignored,
        // Pro 55% used -> 45% left), and active Antigravity with NO hub quota
        // signals. Local `agy usage` returns Gemini 20% used (80% left) plus
        // Claude/GPT monthly 95% (must not pollute Gemini headroom).
        let files_case_1 = serde_json::json!({"files": [
            {"provider": "claude", "email": "c@example.com", "disabled": false, "unavailable": false,
             "quota": {"observed_at": observed, "signals": {
                 "Anthropic-Ratelimit-Unified-5h-Utilization": "0.20",
                 "Anthropic-Ratelimit-Unified-5h-Reset": reset,
                 "Anthropic-Ratelimit-Unified-7d-Utilization": "0.80",
                 "Anthropic-Ratelimit-Unified-7d-Reset": reset
             }}},
            {"provider": "codex", "email": "team@example.com", "id_token": {"plan_type": "team"},
             "quota": {"observed_at": observed, "signals": {
                 "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "5"
             }}},
            {"provider": "codex", "email": "pro@example.com", "id_token": {"plan_type": "pro"},
             "quota": {"observed_at": observed, "signals": {
                 "X-Codex-Primary-Window-Minutes": "300", "X-Codex-Primary-Used-Percent": "55",
                 "X-Codex-Primary-Reset-At": reset
             }}},
            {"provider": "antigravity", "email": "agy@example.com", "disabled": false, "unavailable": false},
        ]});
        let agy_reading = || UsageReading {
            observed_at: Some(now),
            windows: vec![
                UsageWindow {
                    name: "Gemini models 5h".into(),
                    used_percent: Some(15.0),
                    resets_at: Some(now + chrono::Duration::hours(3)),
                },
                UsageWindow {
                    name: "Gemini models weekly".into(),
                    used_percent: Some(20.0),
                    resets_at: Some(now + chrono::Duration::days(3)),
                },
                UsageWindow {
                    name: "Claude and GPT models monthly".into(),
                    used_percent: Some(95.0),
                    resets_at: Some(now + chrono::Duration::days(10)),
                },
            ],
            rejected: false,
            note: None,
        };

        let shared = SharedQuota::Read(quotas_at(&files_case_1, None, now));
        let snap = shared.provider_quota_snapshot(90, now, || Some(agy_reading()));
        assert_eq!(snap.status, HubQuotaStatus::Ok);
        assert!(matches!(
            snap.providers.get(&QuotaProvider::Claude),
            Some(ProviderQuotaState::Available { headroom_percent, source: ProviderQuotaSource::Hub, .. })
                if (*headroom_percent - 20.0).abs() < 0.1
        ));
        assert!(matches!(
            snap.providers.get(&QuotaProvider::Codex),
            Some(ProviderQuotaState::Available { headroom_percent, source: ProviderQuotaSource::Hub, .. })
                if (*headroom_percent - 45.0).abs() < 0.1
        ));
        assert!(matches!(
            snap.providers.get(&QuotaProvider::Agy),
            Some(ProviderQuotaState::Available { headroom_percent, source: ProviderQuotaSource::AgyUsage, .. })
                if (*headroom_percent - 80.0).abs() < 0.1
        ));
        assert_eq!(
            snap.format_compact_summary(now).as_deref(),
            Some("claude 20% left · codex 45% left · agy 80% left")
        );

        // Case 2: Hub cooldowns (next_retry_after, credential cooldowns[],
        // model-scoped cooldowns) are respected and agy usage never overrides a
        // cooled-down or disabled hub Antigravity account.
        let files_case_2 = serde_json::json!({"files": [
            {"provider": "claude", "email": "hot@example.com", "quota": {
                "observed_at": observed, "signals": {
                    "Anthropic-Ratelimit-Unified-7d-Utilization": "0.95",
                    "Anthropic-Ratelimit-Unified-7d-Reset": reset
                }
            }},
            {"provider": "claude", "email": "cooling@example.com", "next_retry_after": cooldown_at, "quota": {
                "observed_at": observed, "signals": {
                    "Anthropic-Ratelimit-Unified-7d-Utilization": "0.10",
                    "Anthropic-Ratelimit-Unified-7d-Reset": reset
                }
            }},
            {"provider": "codex", "email": "pro@example.com", "id_token": {"plan_type": "pro"},
             "cooldowns": [{"scope": "model", "model_key": "gpt-6.3-astra", "retry_at": cooldown_at}],
             "quota": {"observed_at": observed, "signals": {
                 "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "30",
                 "X-Codex-Primary-Reset-At": reset
             }}},
            {"provider": "antigravity", "email": "agy@example.com",
             "cooldowns": [{"scope": "credential", "retry_at": cooldown_at}]},
        ]});
        let agy_called = AtomicUsize::new(0);
        let shared2 = SharedQuota::Read(quotas_at(&files_case_2, None, now));
        let snap2 = shared2.provider_quota_snapshot(90, now, || {
            agy_called.fetch_add(1, Ordering::SeqCst);
            Some(agy_reading())
        });
        assert_eq!(agy_called.load(Ordering::SeqCst), 0, "cooled-down hub agy account must not be overridden by local agy usage");
        assert!(matches!(snap2.providers.get(&QuotaProvider::Claude), Some(ProviderQuotaState::Cooldown { .. })));
        assert!(matches!(snap2.providers.get(&QuotaProvider::Agy), Some(ProviderQuotaState::Cooldown { .. })));
        assert!(snap2.model_cooldown_until(QuotaProvider::Codex, "gpt-6.3-astra", now).is_some());
        assert!(snap2.model_cooldown_until(QuotaProvider::Codex, "gpt-6.2-sol", now).is_none());

        // Case 2b: Zero Antigravity accounts on the hub must NOT fabricate a
        // routable Agy hub account from local `agy usage`; Agy reports
        // Unavailable and local `agy usage` is never invoked.
        let files_no_agy = serde_json::json!({"files": [
            {"provider": "claude", "email": "c@example.com", "disabled": false, "unavailable": false,
             "quota": {"observed_at": observed, "signals": {
                 "Anthropic-Ratelimit-Unified-7d-Utilization": "0.60",
                 "Anthropic-Ratelimit-Unified-7d-Reset": reset
             }}},
            {"provider": "codex", "email": "pro@example.com", "id_token": {"plan_type": "pro"},
             "quota": {"observed_at": observed, "signals": {
                 "X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "50",
                 "X-Codex-Primary-Reset-At": reset
             }}},
        ]});
        let no_agy_calls = AtomicUsize::new(0);
        let shared_no_agy = SharedQuota::Read(quotas_at(&files_no_agy, None, now));
        let snap_no_agy = shared_no_agy.provider_quota_snapshot(90, now, || {
            no_agy_calls.fetch_add(1, Ordering::SeqCst);
            Some(agy_reading())
        });
        assert_eq!(no_agy_calls.load(Ordering::SeqCst), 0, "zero hub agy accounts must not invoke local agy usage");
        assert!(matches!(
            snap_no_agy.providers.get(&QuotaProvider::Agy),
            Some(ProviderQuotaState::Unavailable { .. })
        ));
        assert_eq!(
            snap_no_agy.format_compact_summary(now).as_deref(),
            Some("claude 40% left · codex 50% left · agy unavailable")
        );

        // Case 2c: SharedQuota::apply prefers an active matching entry with live
        // windows over an earlier disabled/signal-less duplicate for the same email.
        let files_dup = serde_json::json!({"files": [
            {"provider": "claude", "email": "dup@example.com", "disabled": true},
            {"provider": "claude", "email": "dup@example.com", "disabled": false, "unavailable": false,
             "quota": {"observed_at": observed, "signals": {
                 "Anthropic-Ratelimit-Unified-7d-Utilization": "0.35",
                 "Anthropic-Ratelimit-Unified-7d-Reset": reset
             }}},
        ]});
        let shared_dup = SharedQuota::Read(quotas_at(&files_dup, None, now));
        let mut local_account = crate::account_registry::Account {
            provider: crate::accounts::Provider::Claude,
            name: "dup".into(),
            folder: std::path::PathBuf::from("/tmp/claude-dup"),
            email: Some("dup@example.com".into()),
            display_name: "dup@example.com".into(),
            identity: None,
            plan: None,
            login_state: crate::account_registry::LoginState::LoggedIn,
            login_observed_at: Some(now),
            windows: Vec::new(),
            usage_observed_at: None,
            usage_source: UsageSource::NotOnHub,
            flags: Default::default(),
        };
        shared_dup.apply(std::slice::from_mut(&mut local_account));
        assert_eq!(local_account.usage_source, UsageSource::Hub);
        assert_eq!(local_account.windows.len(), 1);
        assert!((local_account.windows[0].used_percent.unwrap() - 35.0).abs() < 0.1);

        // Case 3: End-to-end provider_quota() with ZERO local ~/.claude-*/~/.codex-*
        // folders hits loopback dashboard once and serves subsequent cached reads.
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            provider_quota(home.path(), None, 90, true, || None).status,
            HubQuotaStatus::Off
        );
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_server = hits.clone();
        let body = files_case_1.to_string();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dashboard = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let line = String::from_utf8_lossy(&req[..n]).lines().next().unwrap_or_default().to_string();
                let resp = if line.starts_with("GET /v0/management/auth-files ") {
                    hits_server.fetch_add(1, Ordering::SeqCst);
                    body.clone()
                } else {
                    r#"{"items":[]}"#.to_string()
                };
                let _ = stream.write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}", resp.len()).as_bytes(),
                );
            }
        });
        std::fs::create_dir_all(home.path().join(".cas")).unwrap();
        let key = home.path().join("admin.key");
        std::fs::write(&key, "admin-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(
            home.path().join(".cas/config.toml"),
            format!("[factory.gateway]\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n", key.display()),
        )
        .unwrap();

        let live = provider_quota(home.path(), None, 90, false, || Some(agy_reading()));
        assert_eq!(live.status, HubQuotaStatus::Ok);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let cached = provider_quota(home.path(), None, 90, true, || panic!("cached read must not re-run agy usage"));
        assert_eq!(cached.status, HubQuotaStatus::Ok);
        assert_eq!(hits.load(Ordering::SeqCst), 1, "cached read must not re-hit hub");
        assert_eq!(cached.providers, live.providers);

        // Case 4 (cas-bd5e0): Project-only `[factory.gateway] dashboard` +
        // `dashboard_key_file` (absent from user config) returns HubQuotaStatus::Ok.
        // Security negative control: a project `dashboard` without its own
        // `dashboard_key_file` never inherits a user-level `dashboard_key_file`.
        let empty_home = tempfile::tempdir().unwrap();
        let project_cas = tempfile::tempdir().unwrap();
        std::fs::write(
            project_cas.path().join("config.toml"),
            format!(
                "[factory.gateway]\ndashboard = \"{dashboard}\"\ndashboard_key_file = \"{}\"\n",
                key.display()
            ),
        )
        .unwrap();
        let proj_live = provider_quota(
            empty_home.path(),
            Some(project_cas.path()),
            90,
            false,
            || Some(agy_reading()),
        );
        assert_eq!(proj_live.status, HubQuotaStatus::Ok);
        assert_eq!(hits.load(Ordering::SeqCst), 2, "project-only dashboard must reach hub");

        let user_key_only_home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(user_key_only_home.path().join(".cas")).unwrap();
        std::fs::write(
            user_key_only_home.path().join(".cas/config.toml"),
            format!("[factory.gateway]\ndashboard_key_file = \"{}\"\n", key.display()),
        )
        .unwrap();
        let project_no_key = tempfile::tempdir().unwrap();
        std::fs::write(
            project_no_key.path().join("config.toml"),
            format!("[factory.gateway]\ndashboard = \"{dashboard}\"\n"),
        )
        .unwrap();
        let refused = provider_quota(
            user_key_only_home.path(),
            Some(project_no_key.path()),
            90,
            false,
            || None,
        );
        assert!(matches!(refused.status, HubQuotaStatus::Unreachable { .. }));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "project dashboard without its own key file must not inherit user dashboard_key_file"
        );
    }
}
