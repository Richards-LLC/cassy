//! One account policy shared by launchers, factory workers and Commander.
use crate::account_registry::{Account, LoginState, UsageSource};
use crate::account_registry::usage::{CLAUDE_SNAPSHOT_MAX_AGE, format_reset};
use crate::accounts::Provider;
use crate::config::{AccountSelection, AccountsConfig};
use chrono::{DateTime, Utc};
use std::path::Path;

/// Shared wording for the login-state exclusion already shown by picker labels.
pub const LOGIN_UNAVAILABLE_REASON: &str = "not logged in or login unknown";

pub const EXHAUSTION_MARKER: &str = ".cas-launch-exhausted-until";

pub fn mark_exhausted(folder: &Path, now: DateTime<Utc>) -> anyhow::Result<()> {
    cas_runtime::fs_stamp::atomic_write(
        &folder.join(EXHAUSTION_MARKER),
        &(now + chrono::Duration::hours(1)).to_rfc3339(),
    )
}

pub fn exhausted_until(folder: &Path) -> Option<DateTime<Utc>> {
    std::fs::read_to_string(folder.join(EXHAUSTION_MARKER)).ok()?.parse().ok()
}

/// Whether a supervisor harness forgets a picked model when its session ends.
pub fn pick_is_session_only(cli: cas_mux::SupervisorCli) -> bool {
    matches!(cli, cas_mux::SupervisorCli::Codex | cas_mux::SupervisorCli::OpenCode)
}

#[derive(Debug)]
pub struct Recommendation<'a> {
    pub account: &'a Account,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct Selection<'a> {
    pub recommended: Option<Recommendation<'a>>,
    /// Each excluded account and the reason automatic selection cannot use it.
    pub excluded: Vec<(&'a Account, String)>,
    pub exhausted: Vec<&'a Account>,
    gateway_enabled: bool,
}

impl Selection<'_> {
    pub fn all_exhausted(&self) -> bool {
        !self.exhausted.is_empty() && self.excluded.iter().all(|(account, _)| {
            account.flags.disabled || account.flags.duplicate_of.is_some()
                || self.exhausted.iter().any(|full| full.folder == account.folder)
        }) && self.recommended.is_none()
    }

    pub fn excluded_notice(&self, now: DateTime<Utc>) -> String {
        self.excluded.iter()
            .filter(|(account, _)| account.flags.duplicate_of.is_none())
            .map(|(account, why)| format!("{}: {why}{}", account.folder.display(), evidence_for(account, now, self.gateway_enabled)))
            .collect::<Vec<_>>().join("; ")
    }

    pub fn exhausted_folder(&self, folder: &Path, now: DateTime<Utc>) -> bool {
        if exhausted_until(folder).is_some_and(|until| until > now) {
            return true;
        }
        let same_folder = |other: &Path| {
            other == folder || folder.canonicalize().ok().is_some_and(|path| other.canonicalize().ok() == Some(path))
        };
        self.exhausted.iter().any(|account| same_folder(&account.folder))
            || self.excluded.iter().any(|(account, _)| {
                account.flags.duplicate_of.as_ref().is_some_and(|canonical| {
                    same_folder(&account.folder) && self.exhausted.iter().any(|full| &full.folder == canonical)
                })
            })
    }
}

pub fn evidence(account: &Account, now: DateTime<Utc>) -> String {
    evidence_for(account, now, false)
}

pub fn evidence_for(account: &Account, now: DateTime<Utc>, gateway_enabled: bool) -> String {
    if account.flags.disabled {
        return String::new();
    }
    let (label, key, at) = if gateway_enabled || account.login_state == LoginState::LoggedIn {
        match &account.usage_source {
            UsageSource::Local => (format!("usage source={}", match account.provider {
                Provider::Claude => "claude_statusline",
                Provider::Codex => "codex_session",
            }), "observed_at", account.usage_observed_at),
            UsageSource::Hub => ("usage source=gateway".into(), "observed_at", account.usage_observed_at),
            UsageSource::NotOnHub => return " [usage source=gateway state=not_on_gateway]".into(),
            UsageSource::HubUnreachable { last_read, .. } => ("usage source=gateway state=unreachable".into(), "last_read", *last_read),
        }
    } else {
        let state = match account.login_state {
            LoginState::LoggedIn => "logged_in",
            LoginState::LoggedOut => "logged_out",
            LoginState::NeverLoggedIn => "never_logged_in",
            LoginState::StaleLogin => "stale_login",
            LoginState::Unknown => "unknown",
        };
        (format!("login source={}_{} state={state}", account.provider.name(), match account.provider {
            Provider::Claude => "auth_status",
            Provider::Codex => "login_status",
        }), "observed_at", account.login_observed_at)
    };
    let Some(at) = at else { return format!(" [{label} unobserved]") };
    format!(" [{label} {key}={} age={}]", at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true), age(at, now))
}

/// A reading's age in one unit: `45s`, `12m`, `3h`, `2d`.
pub fn age(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = now.signed_duration_since(at).num_seconds();
    match seconds {
        ..0 => "future".to_string(),
        0..120 => format!("{seconds}s"),
        120..7200 => format!("{}m", seconds / 60),
        7200..172800 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

/// Pure selection: no clock reads, probes, environment or configuration I/O.
/// The 24-hour group is anchored at the earliest eligible reset, so ordering
/// remains deterministic even when A/B and B/C are close but A/C are not.
pub fn recommend<'a>(
    accounts: &'a [Account],
    provider: Provider,
    now: DateTime<Utc>,
    config: &AccountsConfig,
) -> Selection<'a> {
    recommend_with_gateway(accounts, provider, now, config, false)
}

/// Same policy as [`recommend`], with explicit Home Gateway unified mode.
/// When `gateway_enabled` is true, local OAuth login flags (`stale_login`,
/// `never_logged_in`, `logged_out`, `unknown`) never exclude accounts because
/// upstream authentication is held by the Home Gateway.
pub fn recommend_with_gateway<'a>(
    accounts: &'a [Account],
    provider: Provider,
    now: DateTime<Utc>,
    config: &AccountsConfig,
    gateway_enabled: bool,
) -> Selection<'a> {
    let threshold = if (1..=100).contains(&config.threshold) {
        config.threshold
    } else {
        90
    };
    let mut result = Selection { gateway_enabled, ..Selection::default() };
    let mut candidates = Vec::new();
    for account in accounts.iter().filter(|a| a.provider == provider) {
        if let Some(folder) = &account.flags.duplicate_of {
            let alias = accounts
                .iter()
                .find(|a| a.provider == provider && &a.folder == folder)
                .map(|a| a.name.as_str())
                .or_else(|| {
                    folder
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.strip_prefix(provider.prefix()).unwrap_or("main"))
                })
                .unwrap_or("main");
            result
                .excluded
                .push((account, format!("duplicate of {alias}")));
            continue;
        }
        match capacity(account, now, threshold, gateway_enabled) {
            Ok(capacity) => candidates.push((account, capacity.reset, capacity.weekly, capacity.five, capacity.five_reset, capacity.assumed)),
            Err(CapacityExclusion::Unavailable(reason)) => result.excluded.push((account, reason)),
            Err(CapacityExclusion::Exhausted(reason)) => {
                result.exhausted.push(account);
                result.excluded.push((account, reason));
            }
        }
    }
    // cas-c58f: an expired window's 0% is only assumed. Under either policy,
    // observed accounts are chosen first; assumed ones are a fallback.
    if candidates.iter().any(|c: &Candidate<'_>| !c.5) {
        let (observed, assumed): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|c| !c.5);
        candidates = observed;
        for (account, ..) in assumed {
            result.excluded.push((account, "usage assumed from stale or expired windows; observed accounts first".into()));
        }
    }
    let earliest = candidates
        .iter()
        .filter_map(|(_, reset, ..)| *reset)
        .min();
    let mut later = Vec::new();
    if config.selection == AccountSelection::SoonestReset
        && let Some(earliest) = earliest
    {
        candidates.retain(|candidate| {
            if candidate
                .1
                .is_some_and(|reset| reset > earliest + chrono::Duration::hours(24))
            {
                later.push(candidate.0);
                false
            } else {
                true
            }
        });
    }
    // The binding window is whichever of weekly and 5h is fuller (cas-2820).
    let binding = |c: &Candidate<'_>| c.2.max(c.3);
    // Ties break on that window's own reset (cas-c58f).
    let binding_reset = |c: &Candidate<'_>| if c.3 > c.2 { c.4 } else { c.1 };
    candidates.sort_by(|a, b| match config.selection {
        // Most headroom on the binding window; ties by its earliest reset,
        // unknown resets last.
        AccountSelection::MostHeadroom => binding(a)
            .total_cmp(&binding(b))
            .then(binding_reset(a).is_none().cmp(&binding_reset(b).is_none()))
            .then(binding_reset(a).cmp(&binding_reset(b)))
            .then(a.0.folder.cmp(&b.0.folder)),
        // An unknown weekly reset is eligible, after every known reset.
        AccountSelection::SoonestReset => a.1.is_none()
            .cmp(&b.1.is_none())
            .then(a.2.total_cmp(&b.2))
            .then(a.3.total_cmp(&b.3))
            .then(a.1.cmp(&b.1))
            .then(a.0.folder.cmp(&b.0.folder)),
    });
    let Some(&first) = candidates.first() else {
        return result;
    };
    let (account, reset, headroom) = (first.0, first.1, 100.0 - binding(&first));
    for skipped in later {
        result
            .excluded
            .push((skipped, format!("resets later than {}; {}", account.name, format_reset(skipped.windows.iter().find(|w| w.name == "weekly").and_then(|w| w.resets_at), now))));
    }
    if reset.is_some() && config.selection == AccountSelection::SoonestReset {
        for &(skipped, candidate_reset, ..) in candidates.iter().skip(1) {
            if candidate_reset.is_none() {
                result
                    .excluded
                    .push((skipped, "weekly reset unknown; known resets first".into()));
            }
        }
    }
    let reset_reason = match reset {
        Some(reset) => format_reset(Some(reset), now),
        None => "weekly reset unknown".to_string(),
    };
    result.recommended = Some(Recommendation {
        account,
        reason: format!("{reset_reason}, {headroom:.0}% left"),
    });
    result
}

/// The account an automatic launch uses: the recommendation, else a Codex
/// home whose usage is merely unknown. Missing usage is not a failed login;
/// the policy has already excluded disabled, stale, logged-out and duplicate
/// homes (cas-2ece). Last, a Codex home whose login probe timed out
/// (cas-9ab7): concurrent spawns' probes contend, and an inconclusive probe
/// is not a logout. The spawn's own auth preflight still checks the chosen
/// home. Shared by spawn_workers and the premerge verifier.
pub fn launch_choice<'a>(
    accounts: &'a [Account],
    provider: Provider,
    now: DateTime<Utc>,
    config: &AccountsConfig,
) -> Selection<'a> {
    launch_choice_with_gateway(accounts, provider, now, config, false)
}

/// Same as [`launch_choice`], skipping local OAuth login rejections when
/// `gateway_enabled` is true.
pub fn launch_choice_with_gateway<'a>(
    accounts: &'a [Account],
    provider: Provider,
    now: DateTime<Utc>,
    config: &AccountsConfig,
    gateway_enabled: bool,
) -> Selection<'a> {
    let mut selection = recommend_with_gateway(accounts, provider, now, config, gateway_enabled);
    if selection.recommended.is_none() && (gateway_enabled || provider == Provider::Codex) {
        let inconclusive = |account: &Account, reason: &str| {
            // recommend() already gave disabled, stale and duplicate homes
            // their own exclusion reasons.
            reason == LOGIN_UNAVAILABLE_REASON
                && account.login_state == LoginState::Unknown
                && !account.flags.never_logged_in
        };
        selection.recommended = selection
            .excluded
            .iter()
            .find(|(account, reason)| {
                reason == "usage unknown"
                    && (!gateway_enabled || !matches!(account.usage_source, UsageSource::HubUnreachable { .. }))
            })
            .or_else(|| (!gateway_enabled).then(|| selection.excluded.iter().find(|(account, reason)| inconclusive(account, reason))).flatten())
            .map(|(account, reason)| Recommendation { account, reason: reason.clone() });
    }
    selection
}

/// A candidate: account, weekly reset, weekly and 5h used %, 5h reset, and
/// whether an expired window's usage is only assumed empty.
type Candidate<'a> = (&'a Account, Option<DateTime<Utc>>, f64, f64, Option<DateTime<Utc>>, bool);

struct Capacity {
    reset: Option<DateTime<Utc>>,
    weekly: f64,
    five: f64,
    five_reset: Option<DateTime<Utc>>,
    /// A window's reset has passed, so its 0% is assumed, not observed.
    assumed: bool,
}

enum CapacityExclusion {
    Unavailable(String),
    Exhausted(String),
}

fn capacity(
    account: &Account,
    now: DateTime<Utc>,
    threshold: u8,
    gateway_enabled: bool,
) -> Result<Capacity, CapacityExclusion> {
    use CapacityExclusion::{Exhausted, Unavailable};
    if account.flags.disabled {
        return Err(Unavailable("disabled".into()));
    }
    if let Some(until) = account.flags.exhausted_until.filter(|until| *until > now) {
        return Err(Exhausted(format!("provider reported exhausted credits or usage; {}", format_reset(Some(until), now))));
    }
    if !gateway_enabled {
        if account.flags.stale_login || account.login_state == LoginState::StaleLogin {
            return Err(Unavailable("stale login".into()));
        }
        if account.login_state != LoginState::LoggedIn {
            return Err(Unavailable(LOGIN_UNAVAILABLE_REASON.into()));
        }
    }
    // A successful usage response can omit an unopened window. No usage data
    // at all is different: never interpret a failed probe as spare capacity.
    if !account.windows.iter().any(|w| {
        matches!(w.name.as_str(), "5h" | "weekly")
            && (w.used_percent.is_some() || w.resets_at.is_some())
    }) {
        return Err(Unavailable("usage unknown".into()));
    }
    let assumed = std::cell::Cell::new(false);
    let stale_observation = account.usage_observed_at.is_some_and(|at|
        at > now || now.signed_duration_since(at).num_seconds() > CLAUDE_SNAPSHOT_MAX_AGE);
    let window = |name: &str| -> Result<(Option<DateTime<Utc>>, f64), CapacityExclusion> {
        let Some(w) = account.windows.iter().find(|w| w.name == name) else {
            // An omitted window is unopened, not a cleared stale observation.
            // Its absence does not invalidate another window's observed usage.
            return Ok((None, 0.0));
        };
        // A past timestamp proves rollover even if the registry cleared its
        // old percentage. Missing reset metadata alone does not prove rollover.
        if w.resets_at.is_some_and(|reset| reset <= now) {
            assumed.set(true);
            return Ok((None, 0.0));
        }
        let used = match (w.used_percent, w.resets_at) {
            (None, None) => {
                // Limits clears age-invalidated observations with unknown
                // resets. Only a fresh unopened window is observed empty.
                assumed.set(assumed.get() || stale_observation);
                0.0
            },
            (Some(used), _) if used.is_finite() && (0.0..=100.0).contains(&used) => used,
            _ => return Err(Unavailable(format!("{name} usage unknown"))),
        };
        if used >= f64::from(threshold) {
            return Err(Exhausted(format!("{name} at {used:.0}% (threshold {threshold}%); {}", format_reset(w.resets_at, now))));
        }
        Ok((w.resets_at, used))
    };
    let (five_hour, weekly_window) = (window("5h"), window("weekly"));
    if let (Err(Exhausted(reason)), _) | (_, Err(Exhausted(reason))) = (&five_hour, &weekly_window) {
        return Err(Exhausted(reason.clone()));
    }
    let (five_reset, five) = five_hour?;
    let (reset, weekly) = weekly_window?;
    Ok(Capacity { reset, weekly, five, five_reset, assumed: assumed.get() })
}

/// Project selection/threshold override the global policy. Disabled folders
/// remain the global lifecycle registry, independent of project overrides.
pub fn load_policy(cas_root: Option<&std::path::Path>) -> AccountsConfig {
    let global = crate::config::load_global_config()
        .accounts
        .unwrap_or_default();
    // Deserialize optional overrides separately: serde defaults in AccountsConfig
    // cannot distinguish an omitted field from an explicit default value.
    #[derive(Default, serde::Deserialize)]
    struct Overrides {
        selection: Option<AccountSelection>,
        threshold: Option<u8>,
    }
    #[derive(Default, serde::Deserialize)]
    struct Project {
        accounts: Option<Overrides>,
    }
    let project = cas_root
        .and_then(|root| {
            crate::config::Config::load(root).ok()?;
            if let Ok(raw) = std::fs::read_to_string(root.join("config.toml")) {
                toml::from_str::<Project>(&raw).ok()
            } else {
                std::fs::read_to_string(root.join("config.yaml"))
                    .ok()
                    .and_then(|raw| serde_yaml::from_str::<Project>(&raw).ok())
            }
        })
        .and_then(|p| p.accounts)
        .unwrap_or_default();
    let mut policy = global;
    if let Some(selection) = project.selection {
        policy.selection = selection;
    }
    if let Some(threshold) = project.threshold {
        policy.threshold = threshold;
    }
    policy
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    use crate::account_registry::{AccountFlags, UsageWindow};

    pub fn row(
        provider: Provider,
        name: &str,
        hours: i64,
        weekly: f64,
        five: f64,
    ) -> Account {
        let now: DateTime<Utc> = "2026-10-27T12:00:00Z".parse().unwrap();
        Account {
            provider,
            name: name.into(),
            display_name: name.into(),
            folder: format!("/fixture/{}{name}", provider.prefix()).into(),
            email: None,
            identity: None,
            plan: None,
            usage_observed_at: None,
            usage_source: Default::default(),
            login_observed_at: None,
            login_state: LoginState::LoggedIn,
            flags: AccountFlags::default(),
            windows: vec![
                UsageWindow {
                    name: "5h".into(),
                    used_percent: Some(five),
                    resets_at: Some(now + chrono::Duration::hours(3)),
                },
                UsageWindow {
                    name: "weekly".into(),
                    used_percent: Some(weekly),
                    resets_at: Some(now + chrono::Duration::hours(hours)),
                },
            ],
        }
    }

    #[test]
    fn project_policy_merges_only_present_fields() {
        let temp = tempfile::tempdir().unwrap();
        let config_home = temp.path().join("config");
        let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
            "XDG_CONFIG_HOME",
            config_home.to_str().unwrap(),
        )]);
        let mut global = crate::config::Config::default();
        global.accounts = Some(AccountsConfig {
            selection: AccountSelection::MostHeadroom,
            threshold: 75,
            disabled: vec!["/disabled".into()],
        });
        crate::config::save_global_config(&global).unwrap();
        let project = temp.path().join(".cas");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("config.toml"), "[accounts]\nthreshold = 80\n").unwrap();
        let policy = load_policy(Some(&project));
        assert_eq!(policy.selection, AccountSelection::MostHeadroom);
        assert_eq!(policy.threshold, 80);
        assert_eq!(policy.disabled, ["/disabled"]);
    }

    #[test]
    fn selection_table() {
        let now: DateTime<Utc> = "2026-10-27T12:00:00Z".parse().unwrap();
        let mut config = crate::config::Config::default();
        assert_eq!(config.get("accounts.threshold").as_deref(), Some("90"));
        for (key, value) in [
            ("accounts.selection", "most-headroom"),
            ("accounts.threshold", "80"),
        ] {
            config.set(key, value).unwrap();
            assert_eq!(config.get(key).as_deref(), Some(value));
            assert!(crate::config::registry().get(key).is_some());
        }
        assert!(config.set("accounts.threshold", "101").is_err());
        assert!(config.set("accounts.selection", "random").is_err());
        config
            .set("accounts.disabled", "/fixture/.claude-disabled")
            .unwrap();
        let serialized = toml::to_string(&config).unwrap();
        let restored: crate::config::Config = toml::from_str(&serialized).unwrap();
        let restored = restored.accounts.unwrap();
        assert_eq!(restored.selection, AccountSelection::MostHeadroom);
        assert_eq!(restored.disabled, ["/fixture/.claude-disabled"]);
        for provider in Provider::ALL {
            let a = row(provider, "a", 6, 59.0, 20.0);
            let b = row(provider, "b", 48, 10.0, 10.0);
            let mut five_full = a.clone();
            five_full.windows[0].used_percent = Some(90.0);
            let mut weekly_full = a.clone();
            weekly_full.windows[1].used_percent = Some(90.0);
            let mut disabled = a.clone();
            disabled.flags.disabled = true;
            let mut logged_out = a.clone();
            logged_out.login_state = LoginState::LoggedOut;
            let mut stale = a.clone();
            stale.login_state = LoginState::StaleLogin;
            let mut unknown = a.clone();
            unknown.windows[0].used_percent = None;
            let mut idle = row(provider, "idle", 6, 10.0, 0.0);
            idle.windows.remove(0);
            let busy = row(provider, "busy", 6, 70.0, 20.0);
            let mut null_reset = idle.clone();
            null_reset.windows.insert(
                0,
                UsageWindow {
                    name: "5h".into(),
                    used_percent: Some(0.0),
                    resets_at: None,
                },
            );
            let mut unopened_without_percent = null_reset.clone();
            unopened_without_percent.windows[0].used_percent = None;
            let mut expired_five = null_reset.clone();
            expired_five.windows[0].used_percent = Some(100.0);
            expired_five.windows[0].resets_at = Some(now);
            let mut cleared_expired = expired_five.clone();
            cleared_expired.windows[0].used_percent = None;
            let mut unknown_weekly_reset = a.clone();
            unknown_weekly_reset.windows[1].resets_at = None;
            let mut unknown_weekly_full = unknown_weekly_reset.clone();
            unknown_weekly_full.windows[1].used_percent = Some(95.0);
            let mut unknown_five_full = a.clone();
            unknown_five_full.windows[0].resets_at = None;
            unknown_five_full.windows[0].used_percent = Some(95.0);
            let mut unopened_weekly = unknown_weekly_reset.clone();
            unopened_weekly.windows[1].used_percent = None;
            let mut zero_weekly = unknown_weekly_reset.clone();
            zero_weekly.windows[1].used_percent = Some(0.0);
            let mut expired_weekly = a.clone();
            expired_weekly.windows[1].resets_at = Some(now);
            expired_weekly.windows[1].used_percent = None;
            let mut no_data = a.clone();
            no_data.windows.clear();
            let mut duplicate = row(provider, "duplicate", 6, 0.0, 0.0);
            duplicate.flags.duplicate_of = Some(a.folder.clone());
            let mut invalid = a.clone();
            invalid.windows[0].used_percent = Some(f64::NAN);
            let mut other_provider = a.clone();
            other_provider.provider = if provider == Provider::Claude {
                Provider::Codex
            } else {
                Provider::Claude
            };
            // cas-c58f: both bind at 50% on 5h; "soon" resets its 5h window first.
            let mut five_later = row(provider, "later", 20, 10.0, 50.0);
            five_later.windows[0].resets_at = Some(now + chrono::Duration::hours(4));
            let mut five_soon = row(provider, "soon", 100, 10.0, 50.0);
            five_soon.windows[0].resets_at = Some(now + chrono::Duration::hours(1));
            // cas-c58f: an expired 95% 5h snapshot is only assumed empty.
            let mut assumed_empty = row(provider, "assumed", 6, 30.0, 95.0);
            assumed_empty.windows[0].resets_at = Some(now - chrono::Duration::hours(1));
            let mut stale_cleared = row(provider, "stale-cleared", 6, 10.0, 0.0);
            stale_cleared.usage_observed_at = Some(now - chrono::Duration::minutes(10));
            stale_cleared.windows[0].used_percent = None;
            stale_cleared.windows[0].resets_at = None;
            for (case, rows, selection, threshold, expected) in [
                (
                    "stale cleared window is not observed empty",
                    vec![stale_cleared, row(provider, "observed", 6, 40.0, 20.0)],
                    AccountSelection::MostHeadroom,
                    90,
                    Some("observed"),
                ),
                (
                    "soonest reset",
                    vec![b.clone(), a.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("a"),
                ),
                (
                    "5h threshold",
                    vec![five_full.clone(), b.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "weekly threshold",
                    vec![weekly_full, b.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "weekly headroom within 24h",
                    vec![a.clone(), row(provider, "b", 30, 20.0, 80.0)],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "5h headroom tie",
                    vec![a.clone(), row(provider, "b", 12, 59.0, 10.0)],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "24h group anchored at earliest",
                    vec![
                        a.clone(),
                        row(provider, "b", 25, 20.0, 10.0),
                        row(provider, "c", 44, 0.0, 0.0),
                    ],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "most headroom",
                    vec![a.clone(), b.clone()],
                    AccountSelection::MostHeadroom,
                    90,
                    Some("b"),
                ),
                (
                    "binding 5h tie on the 5h reset",
                    vec![five_later, five_soon],
                    AccountSelection::MostHeadroom,
                    90,
                    Some("soon"),
                ),
                (
                    "observed usage before assumed-empty",
                    vec![assumed_empty, row(provider, "observed", 6, 40.0, 20.0)],
                    AccountSelection::MostHeadroom,
                    90,
                    Some("observed"),
                ),
                (
                    "configured threshold",
                    vec![a.clone(), b.clone()],
                    AccountSelection::SoonestReset,
                    50,
                    Some("b"),
                ),
                (
                    "idle without 5h window beats busy",
                    vec![busy.clone(), idle],
                    AccountSelection::SoonestReset,
                    90,
                    Some("idle"),
                ),
                (
                    "idle Claude null 5h reset",
                    vec![busy.clone(), null_reset],
                    AccountSelection::SoonestReset,
                    90,
                    Some("idle"),
                ),
                (
                    "unopened 5h without percentage",
                    vec![busy.clone(), unopened_without_percent],
                    AccountSelection::SoonestReset,
                    90,
                    Some("idle"),
                ),
                // cas-c58f: an expired window's 0% is assumed; the observed
                // account wins under either policy.
                (
                    "expired Codex 5h snapshot",
                    vec![busy.clone(), expired_five.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("busy"),
                ),
                (
                    "expired Codex 5h snapshot, most headroom",
                    vec![busy.clone(), expired_five],
                    AccountSelection::MostHeadroom,
                    90,
                    Some("busy"),
                ),
                (
                    "expired Codex cleared percentage",
                    vec![busy.clone(), cleared_expired.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("busy"),
                ),
                (
                    "expired Codex cleared percentage, most headroom",
                    vec![busy, cleared_expired],
                    AccountSelection::MostHeadroom,
                    90,
                    Some("busy"),
                ),
                (
                    "unknown weekly reset eligible",
                    vec![unknown_weekly_reset.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("a"),
                ),
                (
                    "unknown reset weekly threshold",
                    vec![unknown_weekly_full, b.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "unknown reset five-hour threshold",
                    vec![unknown_five_full, b.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "unopened weekly missing percentage",
                    vec![unopened_weekly],
                    AccountSelection::SoonestReset,
                    90,
                    Some("a"),
                ),
                (
                    "unopened weekly zero percentage",
                    vec![zero_weekly],
                    AccountSelection::SoonestReset,
                    90,
                    Some("a"),
                ),
                (
                    "known weekly reset before unknown",
                    vec![unknown_weekly_reset, b.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("b"),
                ),
                (
                    "expired weekly window eligible",
                    vec![expired_weekly],
                    AccountSelection::SoonestReset,
                    90,
                    Some("a"),
                ),
                (
                    "duplicate routes to canonical",
                    vec![duplicate, a.clone()],
                    AccountSelection::SoonestReset,
                    90,
                    Some("a"),
                ),
                (
                    "no eligible account",
                    vec![
                        five_full,
                        disabled,
                        logged_out,
                        stale,
                        unknown,
                        no_data,
                        invalid,
                        other_provider,
                    ],
                    AccountSelection::SoonestReset,
                    90,
                    None,
                ),
            ] {
                let config = AccountsConfig {
                    selection,
                    threshold,
                    ..Default::default()
                };
                let result = recommend(&rows, provider, now, &config);
                assert_eq!(
                    result.recommended.as_ref().map(|r| r.account.name.as_str()),
                    expected,
                    "{provider:?}: {case}"
                );
                if result.recommended.is_some() {
                    if case == "known weekly reset before unknown" {
                        assert!(result.excluded.iter().any(|(account, _)| account.name == "a"));
                    }
                    if case == "unknown reset weekly threshold"
                        || case == "unknown reset five-hour threshold"
                    {
                        assert!(!result.excluded.is_empty());
                    }
                    if case == "soonest reset" {
                        assert!(result.excluded.iter().any(|(account, _)| account.name == "b"));
                    }
                    if case == "duplicate routes to canonical" {
                        assert!(result.excluded.iter().any(|(account, _)| account.name == "duplicate"));
                    }
                } else {
                    assert_eq!(
                        result.excluded.len(),
                        rows.len() - 1,
                        "{case}: other provider must not appear"
                    );
                    assert!(result.excluded.iter().all(|(_, why)| !why.is_empty()));
                }
            }
        }
    }

    /// cas-2940: when gateway mode is on, local stale_login / never_logged_in
    /// never exclude accounts backed by the Home Gateway; direct mode keeps
    /// rejecting them.
    #[test]
    fn gateway_mode_ignores_local_stale_and_never_logged_in_while_direct_rejects_them() {
        let now: DateTime<Utc> = "2026-10-27T12:00:00Z".parse().unwrap();
        let config = AccountsConfig::default();
        for provider in Provider::ALL {
            let mut stale = row(provider, "hello@gabber.studio", 24, 83.0, 20.0);
            stale.login_state = LoginState::StaleLogin;
            stale.flags.stale_login = true;
            stale.usage_source = UsageSource::Hub;
            stale.usage_observed_at = Some(now - chrono::Duration::minutes(2));

            let mut never = row(provider, "fresh@gabber.studio", 48, 20.0, 10.0);
            never.login_state = LoginState::NeverLoggedIn;
            never.flags.never_logged_in = true;
            never.usage_source = UsageSource::Hub;
            never.usage_observed_at = Some(now - chrono::Duration::minutes(1));

            let mut disabled = row(provider, "disabled@gabber.studio", 12, 0.0, 0.0);
            disabled.flags.disabled = true;
            disabled.usage_source = UsageSource::Hub;

            let mut full = row(provider, "full@gabber.studio", 12, 95.0, 0.0);
            full.login_state = LoginState::StaleLogin;
            full.flags.stale_login = true;
            full.usage_source = UsageSource::Hub;

            // Gateway mode picks the hub-active account with most headroom even
            // when local OAuth is never_logged_in or stale_login, while still
            // respecting disabled and threshold exhaustion.
            let rows = vec![disabled.clone(), full.clone(), stale.clone(), never.clone()];
            let gw = recommend_with_gateway(&rows, provider, now, &config, true);
            let chosen = gw.recommended.as_ref().expect("gateway mode must select hub-active account");
            assert_eq!(chosen.account.name, "fresh@gabber.studio", "{provider:?}");
            assert!(evidence_for(chosen.account, now, true).contains("usage source=gateway"));

            // With only the 83% stale_login account under threshold, gateway selects it.
            let stale_rows = [stale.clone(), full.clone()];
            let gw_stale = launch_choice_with_gateway(&stale_rows, provider, now, &config, true);
            assert_eq!(gw_stale.recommended.as_ref().map(|r| r.account.name.as_str()), Some("hello@gabber.studio"));
            assert!(evidence_for(&stale, now, true).contains("usage source=gateway"));

            // Negative control: direct mode still rejects stale_login and never_logged_in.
            let direct = recommend(&rows, provider, now, &config);
            assert!(direct.recommended.is_none(), "{provider:?}: direct mode must reject stale/never_logged_in");
            assert!(direct.excluded.iter().any(|(a, why)| a.name == "hello@gabber.studio" && why == "stale login"));
            assert!(direct.excluded.iter().any(|(a, why)| a.name == "fresh@gabber.studio" && why == LOGIN_UNAVAILABLE_REASON));
        }
    }
}
