//! Frontier provider quota headroom model shared across hub inventory,
//! unpinned worker lane balancing, daemon pre-merge verifier selection, and
//! supervisor status surfaces (`worker_status` / `<cas-state>`).

use std::collections::BTreeMap;
use std::path::Path;

use cas_mux::SupervisorCli;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::account_registry::UsageWindow;

/// Frontier providers balanced automatically via live Home Gateway headroom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaProvider {
    Claude,
    Codex,
    Agy,
}

impl QuotaProvider {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Agy];

    pub fn from_cli(cli: SupervisorCli) -> Option<Self> {
        match cli {
            SupervisorCli::Claude => Some(Self::Claude),
            SupervisorCli::Codex => Some(Self::Codex),
            SupervisorCli::Agy => Some(Self::Agy),
            _ => None,
        }
    }

    pub fn from_hub_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" | "gemini" => Some(Self::Agy),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
}

/// Where a provider's live quota reading came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderQuotaSource {
    Hub,
    AgyUsage,
}

/// Overall state of the Home Gateway dashboard quota read.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HubQuotaStatus {
    #[default]
    Off,
    Ok,
    Unreachable {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_read_at: Option<DateTime<Utc>>,
    },
}

/// Live per-provider headroom summary derived from active hub accounts
/// (with Antigravity `agy usage` fusion when the hub omits Agy signals).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderQuotaState {
    /// At least one routable non-cooldown account is below the exhaustion threshold.
    Available {
        headroom_percent: f64,
        used_percent: f64,
        binding_window: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_at: Option<DateTime<Utc>>,
        assumed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed_at: Option<DateTime<Utc>>,
        source: ProviderQuotaSource,
    },
    /// Every routable account hit or exceeded the configured exhaustion threshold.
    Exhausted {
        peak_used_percent: f64,
        threshold: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_at: Option<DateTime<Utc>>,
    },
    /// Every remaining routable account is in an active hub cooldown.
    Cooldown { until: DateTime<Utc> },
    /// Active routable account(s) exist with no observed quota signals yet.
    Unknown,
    /// No active/routable hub account exists for this provider.
    Unavailable { reason: String },
}

/// Model-scoped hub cooldown when every otherwise-eligible account for a
/// provider is cooled down on that specific model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCooldown {
    pub provider: QuotaProvider,
    pub model: String,
    pub until: DateTime<Utc>,
}

/// Normalized input for one hub account passed to [`score_hub_accounts`].
#[derive(Debug, Clone, PartialEq)]
pub struct HubAccountQuotaInput {
    pub provider: QuotaProvider,
    pub routable: bool,
    pub disabled: bool,
    pub cooldown_until: Option<DateTime<Utc>>,
    pub model_cooldowns: Vec<(String, DateTime<Utc>)>,
    pub windows: Vec<UsageWindow>,
    pub observed_at: Option<DateTime<Utc>>,
    pub source: ProviderQuotaSource,
}

/// Provider eligibility verdict for frontier worker / verifier selection.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEligibility {
    Eligible {
        headroom_percent: f64,
        resets_at: Option<DateTime<Utc>>,
        assumed: bool,
    },
    Unknown,
    Excluded(String),
}

/// Live quota headroom across Claude, Codex, and Antigravity.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProviderQuotaSnapshot {
    pub status: HubQuotaStatus,
    pub threshold: u8,
    pub providers: BTreeMap<QuotaProvider, ProviderQuotaState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_cooldowns: Vec<ModelCooldown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<DateTime<Utc>>,
}

impl ProviderQuotaSnapshot {
    pub fn off(threshold: u8) -> Self {
        Self {
            status: HubQuotaStatus::Off,
            threshold: normalize_threshold(threshold),
            providers: BTreeMap::new(),
            model_cooldowns: Vec::new(),
            observed_at: None,
        }
    }

    pub fn unreachable(threshold: u8, reason: String, last_read_at: Option<DateTime<Utc>>) -> Self {
        Self {
            status: HubQuotaStatus::Unreachable { reason, last_read_at },
            threshold: normalize_threshold(threshold),
            providers: BTreeMap::new(),
            model_cooldowns: Vec::new(),
            observed_at: None,
        }
    }

    pub fn is_ok(&self) -> bool {
        self.status == HubQuotaStatus::Ok
    }

    pub fn has_expired_cooldown(&self, now: DateTime<Utc>) -> bool {
        self.providers.values().any(|state| {
            matches!(state, ProviderQuotaState::Cooldown { until } if *until <= now)
        }) || self.model_cooldowns.iter().any(|entry| entry.until <= now)
    }

    pub fn model_cooldown_until(
        &self,
        provider: QuotaProvider,
        model: &str,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let needle = model.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        let base = if provider == QuotaProvider::Agy {
            agy_base_model(&needle)
        } else {
            needle.as_str()
        };
        self.model_cooldowns
            .iter()
            .filter(|entry| {
                entry.provider == provider
                    && entry.until > now
                    && (entry.model == needle || entry.model == base)
            })
            .map(|entry| entry.until)
            .min()
    }

    pub fn eligibility(
        &self,
        provider: QuotaProvider,
        model: Option<&str>,
        now: DateTime<Utc>,
    ) -> ProviderEligibility {
        if let Some(model) = model
            && let Some(until) = self.model_cooldown_until(provider, model, now)
        {
            return ProviderEligibility::Excluded(format!(
                "{} model {model} in hub cooldown ({})",
                provider.label(),
                format_remaining(until, now)
            ));
        }
        match self.providers.get(&provider) {
            Some(ProviderQuotaState::Available {
                headroom_percent,
                resets_at,
                assumed,
                ..
            }) => ProviderEligibility::Eligible {
                headroom_percent: *headroom_percent,
                resets_at: *resets_at,
                assumed: *assumed,
            },
            Some(ProviderQuotaState::Exhausted {
                peak_used_percent,
                threshold,
                resets_at,
            }) => {
                let reset = resets_at
                    .filter(|at| *at > now)
                    .map(|at| format!(", resets in {}", format_remaining(at, now)))
                    .unwrap_or_default();
                ProviderEligibility::Excluded(format!(
                    "{} at {:.0}% (threshold {}%{reset})",
                    provider.label(),
                    peak_used_percent,
                    threshold
                ))
            }
            Some(ProviderQuotaState::Cooldown { until }) if *until > now => {
                ProviderEligibility::Excluded(format!(
                    "{} in hub cooldown ({})",
                    provider.label(),
                    format_remaining(*until, now)
                ))
            }
            Some(ProviderQuotaState::Unavailable { reason }) => {
                ProviderEligibility::Excluded(format!("{} unavailable ({reason})", provider.label()))
            }
            Some(ProviderQuotaState::Cooldown { .. }) | Some(ProviderQuotaState::Unknown) | None => {
                ProviderEligibility::Unknown
            }
        }
    }

    /// Order candidate harnesses by live remaining headroom (skipping providers
    /// at/above threshold or in hub cooldown). Preserves the supplied candidate
    /// order when hub quota is off or unreachable, and as a deterministic tie-break.
    pub fn order_harnesses(
        &self,
        candidates: &[(SupervisorCli, Option<&str>)],
        now: DateTime<Utc>,
    ) -> (Vec<SupervisorCli>, Vec<(SupervisorCli, String)>) {
        let mut unique = Vec::new();
        for &(cli, model) in candidates {
            if !unique.iter().any(|(seen, _)| *seen == cli) {
                unique.push((cli, model));
            }
        }
        if !self.is_ok() {
            return (unique.into_iter().map(|(cli, _)| cli).collect(), Vec::new());
        }

        let mut eligible: Vec<(SupervisorCli, bool, f64, Option<DateTime<Utc>>, usize)> = Vec::new();
        let mut unknown: Vec<SupervisorCli> = Vec::new();
        let mut excluded: Vec<(SupervisorCli, String)> = Vec::new();

        for (index, (cli, model)) in unique.into_iter().enumerate() {
            let Some(provider) = QuotaProvider::from_cli(cli) else {
                unknown.push(cli);
                continue;
            };
            match self.eligibility(provider, model, now) {
                ProviderEligibility::Eligible {
                    headroom_percent,
                    resets_at,
                    assumed,
                } => eligible.push((cli, assumed, headroom_percent, resets_at, index)),
                ProviderEligibility::Unknown => unknown.push(cli),
                ProviderEligibility::Excluded(reason) => excluded.push((cli, reason)),
            }
        }

        eligible.sort_by(|left, right| {
            left.1
                .cmp(&right.1)
                .then_with(|| {
                    quantized_headroom(right.2).cmp(&quantized_headroom(left.2))
                })
                .then_with(|| left.3.is_none().cmp(&right.3.is_none()))
                .then_with(|| left.3.cmp(&right.3))
                .then_with(|| left.4.cmp(&right.4))
        });

        let mut ordered: Vec<SupervisorCli> = eligible.into_iter().map(|entry| entry.0).collect();
        ordered.extend(unknown);
        (ordered, excluded)
    }

    /// Ordinary workers prefer eligible Claude. Headroom ranks the fallbacks.
    pub fn order_standard_workers(
        &self,
        candidates: &[(SupervisorCli, Option<&str>)],
        now: DateTime<Utc>,
    ) -> (Vec<SupervisorCli>, Vec<(SupervisorCli, String)>) {
        let (mut ordered, excluded) = self.order_harnesses(candidates, now);
        ordered.sort_by_key(|cli| *cli != SupervisorCli::Claude);
        (ordered, excluded)
    }

    /// Compact one-line per-provider headroom summary (no prefix) for
    /// `worker_status` and `<cas-state>`. Returns `None` when hub quota is off.
    pub fn format_compact_summary(&self, now: DateTime<Utc>) -> Option<String> {
        match &self.status {
            HubQuotaStatus::Off => None,
            HubQuotaStatus::Unreachable { last_read_at, .. } => Some(match last_read_at {
                Some(at) => format!("hub unreachable (last read {} ago)", coarse_age(*at, now)),
                None => "hub unreachable".to_string(),
            }),
            HubQuotaStatus::Ok => {
                let parts: Vec<String> = QuotaProvider::ALL
                    .into_iter()
                    .map(|provider| match self.providers.get(&provider) {
                        Some(ProviderQuotaState::Available { headroom_percent, .. }) => {
                            format!("{} {:.0}% left", provider.label(), headroom_percent)
                        }
                        Some(ProviderQuotaState::Exhausted { peak_used_percent, .. }) => {
                            format!("{} full ({:.0}%)", provider.label(), peak_used_percent)
                        }
                        Some(ProviderQuotaState::Cooldown { until }) if *until > now => {
                            format!("{} cooldown ({})", provider.label(), format_remaining(*until, now))
                        }
                        Some(ProviderQuotaState::Unavailable { .. }) => {
                            format!("{} unavailable", provider.label())
                        }
                        Some(ProviderQuotaState::Cooldown { .. })
                        | Some(ProviderQuotaState::Unknown)
                        | None => format!("{} unknown", provider.label()),
                    })
                    .collect();
                Some(parts.join(" · "))
            }
        }
    }
}

/// Read the live (or short-TTL cached) provider quota snapshot for a project root.
pub fn read_for_root(cas_root: Option<&Path>, use_cache: bool) -> ProviderQuotaSnapshot {
    let policy = crate::account_selection::load_policy(cas_root);
    let Some(home) = dirs::home_dir() else {
        return ProviderQuotaSnapshot::off(policy.threshold);
    };
    let Some(host) = crate::host::try_host() else {
        return ProviderQuotaSnapshot::off(policy.threshold);
    };
    read_for_root_with(cas_root, use_cache, &home, policy.threshold, host)
}

fn read_for_root_with(
    cas_root: Option<&Path>,
    use_cache: bool,
    home: &Path,
    threshold: u8,
    host: &dyn crate::account_registry::AccountWorkflowHooks,
) -> ProviderQuotaSnapshot {
    host.provider_quota(home, cas_root, threshold, use_cache)
}

/// Score hub accounts directly into a [`ProviderQuotaSnapshot`] with zero
/// local `~/.claude-*` / `~/.codex-*` folder dependency.
pub fn score_hub_accounts(
    accounts: &[HubAccountQuotaInput],
    threshold: u8,
    now: DateTime<Utc>,
) -> ProviderQuotaSnapshot {
    let threshold = normalize_threshold(threshold);
    let mut providers = BTreeMap::new();
    let mut provider_model_cooldowns = Vec::new();
    let mut newest_observed: Option<DateTime<Utc>> = None;

    for provider in QuotaProvider::ALL {
        let matching: Vec<&HubAccountQuotaInput> = accounts
            .iter()
            .filter(|account| account.provider == provider)
            .collect();
        if matching.is_empty() {
            providers.insert(
                provider,
                ProviderQuotaState::Unavailable {
                    reason: "no account on hub".to_string(),
                },
            );
            continue;
        }

        let mut eligible: Vec<(&HubAccountQuotaInput, WindowEvaluation)> = Vec::new();
        let mut unknown_accounts: Vec<&HubAccountQuotaInput> = Vec::new();
        let mut earliest_cooldown: Option<DateTime<Utc>> = None;
        let mut best_exhausted: Option<(f64, Option<DateTime<Utc>>)> = None;

        for account in &matching {
            if let Some(at) = account.observed_at {
                newest_observed = Some(newest_observed.map_or(at, |prev| prev.max(at)));
            }
            if account.disabled {
                continue;
            }
            let active_cooldown = account.cooldown_until.filter(|until| *until > now);
            if let Some(until) = active_cooldown {
                earliest_cooldown = Some(earliest_cooldown.map_or(until, |prev| prev.min(until)));
                continue;
            }
            if !account.routable {
                continue;
            }
            match evaluate_windows(provider, &account.windows, threshold, now) {
                WindowOutcome::Eligible(eval) => eligible.push((account, eval)),
                WindowOutcome::Unknown => unknown_accounts.push(account),
                WindowOutcome::Exhausted { peak_used, resets_at } => {
                    let replace = match best_exhausted {
                        None => true,
                        Some((prev_used, prev_reset)) => {
                            peak_used < prev_used
                                || ((peak_used - prev_used).abs() < 0.05 && resets_at < prev_reset)
                        }
                    };
                    if replace {
                        best_exhausted = Some((peak_used, resets_at));
                    }
                }
            }
        }

        // A model cooldown blocks a provider on that model only when EVERY
        // otherwise-usable account for that provider is cooled down on it.
        let usable_accounts: Vec<&HubAccountQuotaInput> = eligible
            .iter()
            .map(|(account, _)| *account)
            .chain(unknown_accounts.iter().copied())
            .collect();
        if !usable_accounts.is_empty() {
            let mut models: BTreeMap<String, Vec<DateTime<Utc>>> = BTreeMap::new();
            for account in &usable_accounts {
                let mut seen_for_account: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
                for (model, until) in &account.model_cooldowns {
                    if *until > now {
                        let key = model.trim().to_ascii_lowercase();
                        if !key.is_empty() {
                            seen_for_account
                                .entry(key)
                                .and_modify(|prev| *prev = (*prev).max(*until))
                                .or_insert(*until);
                        }
                    }
                }
                for (model, until) in seen_for_account {
                    models.entry(model).or_default().push(until);
                }
            }
            for (model, untils) in models {
                if untils.len() == usable_accounts.len()
                    && let Some(earliest) = untils.into_iter().min()
                {
                    provider_model_cooldowns.push(ModelCooldown {
                        provider,
                        model,
                        until: earliest,
                    });
                }
            }
        }

        let state = if !eligible.is_empty() {
            eligible.sort_by(|(_, left), (_, right)| {
                left.assumed
                    .cmp(&right.assumed)
                    .then_with(|| {
                        quantized_headroom(right.headroom_percent)
                            .cmp(&quantized_headroom(left.headroom_percent))
                    })
                    .then_with(|| left.resets_at.is_none().cmp(&right.resets_at.is_none()))
                    .then_with(|| left.resets_at.cmp(&right.resets_at))
            });
            let (account, best) = &eligible[0];
            ProviderQuotaState::Available {
                headroom_percent: best.headroom_percent,
                used_percent: best.used_percent,
                binding_window: best.binding_window.clone(),
                resets_at: best.resets_at,
                assumed: best.assumed,
                observed_at: account.observed_at,
                source: account.source,
            }
        } else if !unknown_accounts.is_empty() {
            ProviderQuotaState::Unknown
        } else if let Some(until) = earliest_cooldown {
            ProviderQuotaState::Cooldown { until }
        } else if let Some((peak_used_percent, resets_at)) = best_exhausted {
            ProviderQuotaState::Exhausted {
                peak_used_percent,
                threshold,
                resets_at,
            }
        } else {
            ProviderQuotaState::Unavailable {
                reason: "no active hub account".to_string(),
            }
        };
        providers.insert(provider, state);
    }

    ProviderQuotaSnapshot {
        status: HubQuotaStatus::Ok,
        threshold,
        providers,
        model_cooldowns: provider_model_cooldowns,
        observed_at: newest_observed,
    }
}

struct WindowEvaluation {
    headroom_percent: f64,
    used_percent: f64,
    binding_window: String,
    resets_at: Option<DateTime<Utc>>,
    assumed: bool,
}

fn quantized_headroom(headroom_percent: f64) -> i64 {
    if headroom_percent.is_finite() {
        (headroom_percent * 10.0).round() as i64
    } else {
        i64::MIN
    }
}

enum WindowOutcome {
    Eligible(WindowEvaluation),
    Exhausted {
        peak_used: f64,
        resets_at: Option<DateTime<Utc>>,
    },
    Unknown,
}

fn evaluate_windows(
    provider: QuotaProvider,
    windows: &[UsageWindow],
    threshold: u8,
    now: DateTime<Utc>,
) -> WindowOutcome {
    let relevant: Vec<&UsageWindow> = match provider {
        QuotaProvider::Agy => {
            let gemini: Vec<&UsageWindow> = windows
                .iter()
                .filter(|window| window.name.to_ascii_lowercase().contains("gemini"))
                .collect();
            if gemini.is_empty() {
                windows.iter().collect()
            } else {
                gemini
            }
        }
        QuotaProvider::Claude | QuotaProvider::Codex => {
            let standard: Vec<&UsageWindow> = windows
                .iter()
                .filter(|window| matches!(window.name.as_str(), "5h" | "weekly"))
                .collect();
            if standard.is_empty() {
                windows.iter().collect()
            } else {
                standard
            }
        }
    };

    if !relevant
        .iter()
        .any(|window| window.used_percent.is_some() || window.resets_at.is_some())
    {
        return WindowOutcome::Unknown;
    }

    let mut binding: Option<(f64, String, Option<DateTime<Utc>>)> = None;
    let mut saw_expired = false;

    for window in &relevant {
        if window.resets_at.is_some_and(|at| at <= now) {
            saw_expired = true;
            continue;
        }
        let Some(used) = window
            .used_percent
            .filter(|used| used.is_finite() && (0.0..=100.0).contains(used))
        else {
            continue;
        };
        let replace = match &binding {
            None => true,
            Some((prev_used, _, prev_reset)) => {
                used > *prev_used
                    || ((used - *prev_used).abs() < 0.05
                        && window.resets_at.is_some()
                        && (prev_reset.is_none() || window.resets_at < *prev_reset))
            }
        };
        if replace {
            binding = Some((used, window.name.clone(), window.resets_at));
        }
    }

    match binding {
        Some((used_percent, binding_window, resets_at)) => {
            if used_percent >= f64::from(threshold) {
                WindowOutcome::Exhausted {
                    peak_used: used_percent,
                    resets_at,
                }
            } else {
                WindowOutcome::Eligible(WindowEvaluation {
                    headroom_percent: (100.0 - used_percent).clamp(0.0, 100.0),
                    used_percent,
                    binding_window,
                    resets_at,
                    assumed: false,
                })
            }
        }
        None if saw_expired => WindowOutcome::Eligible(WindowEvaluation {
            headroom_percent: 100.0,
            used_percent: 0.0,
            binding_window: relevant
                .first()
                .map(|window| window.name.clone())
                .unwrap_or_else(|| "window".to_string()),
            resets_at: None,
            assumed: true,
        }),
        None => WindowOutcome::Unknown,
    }
}

fn normalize_threshold(threshold: u8) -> u8 {
    if (1..=100).contains(&threshold) {
        threshold
    } else {
        90
    }
}

fn agy_base_model(model: &str) -> &str {
    ["low", "medium", "high", "xhigh"]
        .iter()
        .find_map(|tier| model.strip_suffix(&format!("-{tier}")))
        .unwrap_or(model)
}

fn format_remaining(until: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = until.signed_duration_since(now).num_seconds().max(0);
    if secs < 60 {
        "<1m".to_string()
    } else if secs < 7200 {
        format!("{}m", (secs + 59) / 60)
    } else if secs < 172_800 {
        format!("{}h", (secs + 1800) / 3600)
    } else {
        format!("{}d", (secs + 43_200) / 86_400)
    }
}

fn coarse_age(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = now.signed_duration_since(at).num_seconds().max(0);
    if secs < 60 {
        "<1m".to_string()
    } else if secs < 7200 {
        format!("{}m", secs / 60)
    } else if secs < 172_800 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_registry::{Account, AccountWorkflowHooks, DaemonSession, LoginState, QuotaReading};
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct ProjectDashboardHost {
        seen_root: Mutex<Option<PathBuf>>,
    }

    impl AccountWorkflowHooks for ProjectDashboardHost {
        fn validate_new_profile_name(&self, _: &str, _: &str) -> Result<(), String> {
            unimplemented!()
        }
        fn take_typeahead_line(&self) -> Option<String> {
            unimplemented!()
        }
        fn read_answer(&self, _: &mut dyn std::io::BufRead, _: bool) -> std::io::Result<Option<String>> {
            unimplemented!()
        }
        fn quota_on(&self, _home: &Path) -> bool {
            panic!("read_for_root must not gate on user-only quota_on(&home)")
        }
        fn gateway_enabled(&self, _: &Path) -> bool {
            unimplemented!()
        }
        fn shared_quota(&self, _: &Path) -> Box<dyn QuotaReading + Send> {
            unimplemented!()
        }
        fn provider_quota(
            &self,
            _home: &Path,
            cas_root: Option<&Path>,
            threshold: u8,
            _use_cache: bool,
        ) -> ProviderQuotaSnapshot {
            *self.seen_root.lock().unwrap() = cas_root.map(Path::to_path_buf);
            ProviderQuotaSnapshot {
                status: HubQuotaStatus::Ok,
                threshold,
                providers: BTreeMap::new(),
                model_cooldowns: Vec::new(),
                observed_at: Some(Utc::now()),
            }
        }
        fn probe_login_state(&self, _: &Account) -> LoginState {
            unimplemented!()
        }
        fn session_for_pid(&self, _: &Path, _: u32) -> std::io::Result<DaemonSession> {
            unimplemented!()
        }
    }

    /// cas-bd5e0: `read_for_root` delegates directly to `host.provider_quota`
    /// with `cas_root` instead of short-circuiting on user-only `quota_on(&home)`,
    /// so project-only `[factory.gateway] dashboard` configurations work.
    #[test]
    fn read_for_root_delegates_without_user_only_quota_on_check_cas_bd5e0() {
        let host = ProjectDashboardHost {
            seen_root: Mutex::new(None),
        };
        let home = Path::new("/tmp/cas-bd5e0-empty-home");
        let root = Path::new("/tmp/cas-bd5e0-project/.cas");
        let snap = read_for_root_with(Some(root), false, home, 90, &host);
        assert_eq!(snap.status, HubQuotaStatus::Ok);
        assert_eq!(host.seen_root.lock().unwrap().as_deref(), Some(root));
    }
}
