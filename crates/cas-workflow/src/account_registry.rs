//! Shared read model for Claude and Codex accounts. Identity comes only from
//! non-credential metadata; login and capacity come from official binary output.
//! Unknown provider fields remain absent. Legacy folder aliases remain launch keys;
//! display names are presentation only. Consumers should require `LoggedIn`,
//! known usage, and their own flag policy before automatically choosing an account.

mod login;
mod resolve;
pub mod usage;
pub use resolve::resolve_worker_accounts;
pub use resolve::{resolve_config_dir, resolve_existing};

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::accounts::{self, Provider};
use crate::gateway_settings;

/// Application bindings shared by the account workflows.
pub use crate::host::Application as RootAccountHost;

pub trait AccountWorkflowHooks {
    fn validate_new_profile_name(&self, name: &str, main_name: &str) -> Result<(), String>;
    fn take_typeahead_line(&self) -> Option<String>;
    fn read_answer(&self, input: &mut dyn std::io::BufRead, terminal: bool) -> std::io::Result<Option<String>>;
    fn quota_on(&self, home: &Path) -> bool;
    fn gateway_enabled(&self, home: &Path) -> bool;
    fn shared_quota(&self, home: &Path) -> Box<dyn QuotaReading + Send>;
    fn provider_quota(
        &self,
        home: &Path,
        cas_root: Option<&Path>,
        threshold: u8,
        use_cache: bool,
    ) -> crate::provider_quota::ProviderQuotaSnapshot;
    fn probe_login_state(&self, account: &Account) -> LoginState;
    fn session_for_pid(&self, root: &Path, cc_pid: u32) -> std::io::Result<DaemonSession>;
}

/// One read of the home gateway's quota, applied to account rows afterwards.
pub trait QuotaReading {
    /// Set each account's usage and usage source from this read.
    fn apply(&self, accounts: &mut [Account]);
}

/// The daemon's answer to a session lookup for one harness PID.
#[derive(Debug)]
pub enum DaemonSession {
    Session { session_id: String },
    NoSession,
    /// Any other daemon answer, as its debug text.
    Other(String),
}

/// One deadline for the entire account list, including login and usage probes.
pub const USAGE_DEADLINE: Duration = Duration::from_secs(4);

/// A failed probe is unknown, never evidence of rejection or missing credentials.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    LoggedIn,
    /// Provider probe reports logged out; normalized to NeverLoggedIn or
    /// StaleLogin when credential evidence permits that distinction.
    LoggedOut,
    NeverLoggedIn,
    StaleLogin,
    Unknown,
}

/// Independently extensible findings; consumers must not infer login from flags.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[non_exhaustive]
pub struct AccountFlags {
    /// Excluded from automatic selection; manual choices remain available.
    pub disabled: bool,
    /// Canonical account folder with the same provider identity, if any.
    pub duplicate_of: Option<PathBuf>,
    /// Neither a stored credential nor evidence of a previous login was found.
    pub never_logged_in: bool,
    /// Stored credentials were explicitly rejected (timeouts do not count).
    pub stale_login: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exhausted_until: Option<DateTime<Utc>>,
}

/// Capacity data, without localized display strings. Missing values are unknown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct UsageWindow {
    /// Provider window label, including `5h` and `weekly`.
    pub name: String,
    pub used_percent: Option<f64>,
    /// Absolute reset instant; serialized as RFC3339 in UTC.
    pub resets_at: Option<DateTime<Utc>>,
}

/// Where an account's capacity came from. With the home gateway's dashboard
/// configured, every reader gets the gateway's number or none (cas-571f).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UsageSource {
    /// Gateway off: this machine's own statusline or session read.
    #[default]
    Local,
    /// The gateway's quota for this login.
    Hub,
    /// The gateway holds no quota for this login: no number.
    NotOnHub,
    /// The gateway didn't answer: no number, only when it last did.
    HubUnreachable { reason: String, last_read: Option<DateTime<Utc>> },
}

impl UsageSource {
    /// Commander's name for the source; `None` when the gateway is off.
    pub fn wire(&self) -> Option<&'static str> {
        match self {
            UsageSource::Local => None,
            UsageSource::Hub => Some("hub"),
            UsageSource::NotOnHub => Some("not_on_hub"),
            UsageSource::HubUnreachable { .. } => Some("hub_unreachable"),
        }
    }

    pub fn last_read(&self) -> Option<DateTime<Utc>> {
        match self {
            UsageSource::HubUnreachable { last_read, .. } => *last_read,
            _ => None,
        }
    }
}

/// Non-secret identity within an Account's provider namespace. Provider IDs
/// take precedence; `email` is populated only for the fallback identity.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq, Serialize)]
pub struct AccountIdentity {
    /// Provider subscription/account ID, absent for an email fallback.
    pub account_id: Option<String>,
    /// Codex workspace or Claude organization, when published by the provider.
    pub workspace_id: Option<String>,
    /// Normalized login email, used only when no provider account ID is known.
    pub email: Option<String>,
}

/// A provider subscription at a particular folder. Several folders may share
/// one identity, while one email may own several different subscriptions.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Account {
    /// Provider namespace; identities and duplicate flags never cross it.
    pub provider: Provider,
    /// Existing launch alias: `main`, `alt`, or the suffix of the folder name.
    pub name: String,
    /// Full account directory, also the stable key for mutations and usage.
    pub folder: PathBuf,
    /// Login email read from provider metadata; never inferred from a folder.
    pub email: Option<String>,
    /// Login email when known, otherwise the folder alias; never a launch key.
    pub display_name: String,
    /// Typed provider account/workspace identity, or an explicit email fallback.
    pub identity: Option<AccountIdentity>,
    /// Subscription tier from provider metadata or native usage output, if known.
    pub plan: Option<String>,
    /// Current probe result, with explicit rejection and missing-login states.
    pub login_state: LoginState,
    /// When the provider answered the login probe; a recent answer may be shared
    /// by requests seconds apart. Absent means no probe was accepted.
    pub login_observed_at: Option<DateTime<Utc>>,
    /// Empty means usage unknown, not zero usage.
    pub windows: Vec<UsageWindow>,
    /// When native capacity was observed; absent means no accepted observation.
    pub usage_observed_at: Option<DateTime<Utc>>,
    pub usage_source: UsageSource,
    /// Independent findings; selection policies decide which to exclude.
    pub flags: AccountFlags,
}

fn json_file(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn string_at(value: &serde_json::Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn metadata(
    provider: Provider,
    home: &Path,
    folder: &Path,
) -> (Option<AccountIdentity>, Option<String>) {
    match provider {
        Provider::Claude => {
            let value = if folder == home.join(".claude") {
                json_file(&home.join(".claude.json"))
                    .or_else(|| json_file(&folder.join(".claude.json")))
            } else {
                json_file(&folder.join(".claude.json"))
            };
            let identity = value.as_ref().and_then(|value| {
                let account = string_at(value, "/oauthAccount/accountUuid")?;
                let org = string_at(value, "/oauthAccount/organizationUuid");
                Some(AccountIdentity {
                    account_id: Some(account),
                    workspace_id: org,
                    email: None,
                })
            });
            (identity, None) // Never load Claude secret-bearing credential JSON.
        }
        // Codex writes the ChatGPT account it ran as into each rollout's
        // `session_meta` line; the newest rollout names the current login.
        // Never read from auth.json. No rollout means no identity.
        Provider::Codex => (codex_rollout_account(folder).map(|account| AccountIdentity { account_id: Some(account), ..Default::default() }), None),
    }
}

/// `payload.creator_account_id` from the newest rollout's `session_meta`
/// line: non-secret, written by the Codex CLI itself. A re-login as another
/// account follows the latest session.
fn codex_rollout_account(folder: &Path) -> Option<String> {
    use std::io::BufRead;
    let newest = walkdir::WalkDir::new(folder.join("sessions"))
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.into_path())))
        .max_by_key(|(modified, _)| *modified)?
        .1;
    let mut first = String::new();
    std::io::BufReader::new(std::fs::File::open(newest).ok()?).read_line(&mut first).ok()?;
    let meta: serde_json::Value = serde_json::from_str(&first).ok()?;
    (meta["type"] == "session_meta").then_some(())?;
    string_at(&meta, "/payload/creator_account_id")
}

pub fn account(provider: Provider, home: &Path, folder: PathBuf) -> Account {
    let label = folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let name = label
        .strip_prefix(provider.prefix())
        .unwrap_or("main")
        .to_string();
    let email = provider.login_email(home, &folder);
    let (identity, plan) = metadata(provider, home, &folder);
    let identity = identity.or_else(|| {
        email.as_ref().map(|email| AccountIdentity {
            email: Some(email.clone()),
            ..Default::default()
        })
    });
    let never =
        !folder.join(provider.credentials()).exists() && email.is_none() && identity.is_none();
    let disabled = crate::account_lifecycle::disabled(home, &folder);
    let exhausted_until = crate::account_selection::exhausted_until(&folder);
    Account {
        provider,
        display_name: email.clone().unwrap_or_else(|| name.clone()),
        name,
        folder,
        email,
        identity,
        plan,
        windows: Vec::new(),
        usage_observed_at: None,
        usage_source: UsageSource::Local,
        login_observed_at: None,
        login_state: if never {
            LoginState::NeverLoggedIn
        } else {
            LoginState::Unknown
        },
        flags: AccountFlags {
            never_logged_in: never,
            disabled,
            exhausted_until,
            ..Default::default()
        },
    }
}

fn set_login(account: &mut Account, state: LoginState) {
    let stored = account.folder.join(account.provider.credentials()).exists();
    account.login_state = match state {
        LoginState::LoggedOut if stored => LoginState::StaleLogin,
        LoginState::LoggedOut if account.flags.never_logged_in => LoginState::NeverLoggedIn,
        state => state,
    };
    // A successful CLI probe also covers credentials held in macOS Keychain.
    if account.login_state == LoginState::LoggedIn {
        account.flags.never_logged_in = false;
    }
    account.flags.stale_login = account.login_state == LoginState::StaleLogin;
}

fn mark_duplicates_and_order(accounts: &mut [Account]) {
    // Prefer a physical directory over a symlink alias, then email/name order.
    // The canonical choice is stable across probe completion order.
    let mut order: Vec<usize> = (0..accounts.len()).collect();
    order.sort_by_key(|&i| {
        let a = &accounts[i];
        (
            a.folder.is_symlink(),
            a.email.as_deref() != Some(a.name.as_str()),
            a.folder.clone(),
        )
    });
    let mut seen: std::collections::HashMap<(&str, AccountIdentity), PathBuf> =
        std::collections::HashMap::new();
    for i in order {
        let a = &mut accounts[i];
        a.flags.duplicate_of = None;
        if let Some(identity) = &a.identity {
            let key = (a.provider.name(), identity.clone());
            if let Some(folder) = seen.get(&key) {
                a.flags.duplicate_of = Some(folder.clone());
            } else {
                seen.insert(key, a.folder.clone());
            }
        }
    }
    accounts.sort_by_key(|a| {
        (
            a.provider.name(),
            a.flags
                .duplicate_of
                .clone()
                .unwrap_or_else(|| a.folder.clone()),
            a.flags.duplicate_of.is_some(),
            a.folder.clone(),
        )
    });
}

/// Discover one provider with an injectable login probe. Preserves non-account
/// suffix filtering through `accounts::discover_aliases`; performs no usage requests.
/// Pickers include a virtual `main` row for first login via `include_main`.
pub fn discover_with(
    provider: Provider,
    home: &Path,
    include_main: bool,
    mut probe: impl FnMut(&str, &Path) -> LoginState,
) -> std::io::Result<Vec<Account>> {
    let mut accounts: Vec<_> = accounts::discover_aliases(provider, home)?
        .into_iter()
        .map(|dir| account(provider, home, dir.path))
        .collect();
    let main = home.join(format!(".{}", provider.name()));
    if include_main && !accounts.iter().any(|a| a.folder == main) {
        accounts.insert(0, account(provider, home, main));
    }
    for a in &mut accounts {
        set_login(a, probe(&a.name, &a.folder));
    }
    mark_duplicates_and_order(&mut accounts);
    Ok(accounts)
}

/// Clear local OAuth login failure flags when Home Gateway is authoritative.
pub fn project_gateway_authority(accounts: &mut [Account]) {
    for account in accounts.iter_mut() {
        account.flags.stale_login = false;
        account.flags.never_logged_in = false;
        if matches!(
            account.login_state,
            LoginState::StaleLogin | LoginState::NeverLoggedIn | LoginState::LoggedOut
        ) {
            account.login_state = LoginState::Unknown;
        }
        account.login_observed_at = None;
    }
}

/// List every real Claude and Codex folder. All provider work runs concurrently
/// behind a single four-second deadline; slow or unavailable accounts remain
/// visible with unknown data. No environment or account directory is modified.
pub fn collect(home: &Path) -> std::io::Result<Vec<Account>> {
    let project_root = gateway_settings::current_project_cas_root(home);
    let settings = gateway_settings::effective_gateway_settings(home, project_root.as_deref());
    collect_with_authority(home, settings.enabled)
}

/// List every real Claude and Codex folder with explicit gateway-authority mode.
/// When `gateway_authoritative` is true, local OAuth login probes are skipped
/// and unused local folders do not raise stale/never-logged-in flags.
pub fn collect_with_authority(
    home: &Path,
    gateway_authoritative: bool,
) -> std::io::Result<Vec<Account>> {
    let mut accounts = Vec::new();
    for provider in Provider::ALL {
        accounts.extend(discover_with(provider, home, false, |_, _| {
            LoginState::Unknown
        })?);
    }
    if gateway_authoritative {
        project_gateway_authority(&mut accounts);
        if gateway_settings::quota_on(home) {
            RootAccountHost.shared_quota(home).apply(&mut accounts);
        }
    } else {
        refresh(home, &mut accounts);
    }
    Ok(accounts)
}

/// Collect only the requested provider for a launch decision, with one deadline.
pub fn collect_for(
    provider: Provider,
    home: &Path,
    include_main: bool,
) -> std::io::Result<Vec<Account>> {
    let mut accounts = discover_with(provider, home, include_main, |_, _| LoginState::Unknown)?;
    refresh(home, &mut accounts);
    Ok(accounts)
}

/// The one usage reader for accounts built outside `collect`: the gateway's
/// numbers (or none) when it's on; untouched when it's off.
pub fn apply_usage_source(home: &Path, accounts: &mut [Account]) {
    RootAccountHost.shared_quota(home).apply(accounts);
}

/// One account through the same reader; `None` when the gateway is off and
/// the caller reads this machine's own sources.
pub fn gateway_reading(home: &Path, provider: Provider, folder: &Path) -> Option<Account> {
    let mut accounts = [account(provider, home, folder.to_path_buf())];
    apply_usage_source(home, &mut accounts);
    let [account] = accounts;
    (account.usage_source != UsageSource::Local).then_some(account)
}

fn refresh(home: &Path, accounts: &mut [Account]) {
    let gateway = gateway_settings::quota_on(home);
    std::thread::scope(|scope| {
        let quota = gateway.then(|| scope.spawn(|| RootAccountHost.shared_quota(home)));
        probe(accounts, !gateway);
        if let Some(Ok(quota)) = quota.map(|quota| quota.join()) {
            quota.apply(accounts);
        }
    });
}

fn probe(accounts: &mut [Account], read_usage: bool) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let until = Instant::now() + USAGE_DEADLINE;
    for (i, a) in accounts.iter().enumerate() {
        let sender = sender.clone();
        let a = a.clone();
        if read_usage {
            let usage_sender = sender.clone();
            let usage_account = a.clone();
            std::thread::spawn(move || {
                let usage = usage::account_usage(usage_account.provider, &usage_account.folder);
                let _ = usage_sender.send((i, None, Some(usage)));
            });
        }
        std::thread::spawn(move || {
            let observation = login::observe(a.provider, &a.folder, || RootAccountHost.probe_login_state(&a));
            let _ = sender.send((i, Some(observation), None));
        });
    }
    drop(sender);
    receive_updates(accounts, receiver, until);
    mark_duplicates_and_order(accounts);
}

type ProbeUpdate = (
    usize,
    Option<login::LoginObservation>,
    Option<usage::AccountUsage>,
);

fn receive_updates(
    accounts: &mut [Account],
    receiver: std::sync::mpsc::Receiver<ProbeUpdate>,
    until: Instant,
) {
    let mut states = vec![None; accounts.len()];
    let mut usage = (0..accounts.len()).map(|_| None).collect::<Vec<_>>();
    // Completed messages remain useful even at the deadline. Waiting for an
    // unfinished probe never extends it; the channel has at most 2N updates.
    while let Ok((i, state, snapshot)) =
        receiver.recv_timeout(until.saturating_duration_since(Instant::now()))
    {
        if state.is_some() {
            states[i] = state;
        }
        if snapshot.is_some() {
            usage[i] = snapshot;
        }
    }
    let mut newest = std::collections::HashMap::new();
    for (i, a) in accounts.iter().enumerate() {
        if a.provider != Provider::Codex {
            continue;
        }
        if let (Some(identity), Some(snapshot)) = (&a.identity, &usage[i]) {
            if snapshot.windows.is_empty() {
                continue;
            }
            let key = (a.provider.name(), identity.clone());
            let replace = newest.get(&key).is_none_or(|&previous: &usize| {
                usage[previous].as_ref().unwrap().observed_at < snapshot.observed_at
            });
            if replace {
                newest.insert(key, i);
            }
        }
    }
    let shared: Vec<_> = accounts
        .iter()
        .map(|a| {
            a.identity
                .as_ref()
                .and_then(|id| newest.get(&(a.provider.name(), id.clone())))
                .and_then(|&i| usage[i].clone())
        })
        .collect();
    for (i, a) in accounts.iter_mut().enumerate() {
        // Login acceptance remains folder-local; only capacity/plan are shared.
        if let Some(snapshot) = &shared[i] {
            if let Some(own) = &mut usage[i] {
                own.plan = snapshot.plan.clone();
                own.windows = snapshot.windows.clone();
                own.observed_at = snapshot.observed_at;
            } else {
                usage[i] = Some(snapshot.clone());
            }
        }
        if let Some(seen) = states[i] {
            set_login(a, seen.state);
            a.login_observed_at = Some(seen.at);
        }
        if let Some(snapshot) = usage[i].take() {
            a.plan = snapshot.plan.or_else(|| a.plan.take());
            // Live provider acceptance/rejection beats a local or unknown
            // login probe, independent of thread completion order.
            if snapshot.rejected {
                set_login(a, LoginState::StaleLogin);
                a.login_observed_at = snapshot.observed_at.or(a.login_observed_at);
            } else if snapshot.authenticated {
                set_login(a, LoginState::LoggedIn);
            }
            a.usage_observed_at = snapshot.observed_at;
            a.windows = snapshot.windows;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_plan_does_not_come_from_credentials() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".claude-fixture");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"fixture-only","subscriptionType":"max"}}"#).unwrap();
        let row = account(Provider::Claude, home.path(), folder);
        assert!(row.plan.is_none(), "credential contents must not supply plan metadata");
    }

    #[test]
    fn deadline_keeps_completed_usage_and_leaves_pending_accounts_unknown() {
        let home = tempfile::tempdir().unwrap();
        let mut accounts = vec![
            account(Provider::Codex, home.path(), home.path().join(".codex-a")),
            account(Provider::Claude, home.path(), home.path().join(".claude-b")),
        ];
        let (sender, receiver) = std::sync::mpsc::channel();
        let reset = "2026-10-28T13:00:01Z".parse().unwrap();
        sender
            .send((
                0,
                Some(login::LoginObservation { state: LoginState::Unknown, at: Utc::now() }),
                Some(usage::AccountUsage {
                    plan: Some("pro".into()),
                    observed_at: None,
                    rejected: false,
                    authenticated: false,
                    note: None,
                    windows: vec![UsageWindow {
                        name: "5h".into(),
                        used_percent: Some(42.0),
                        resets_at: Some(reset),
                    }],
                }),
            ))
            .unwrap();
        // Keep the sender alive: another provider has not answered. No sleeps
        // or live processes are needed to prove the deadline's boundary.
        receive_updates(&mut accounts, receiver, Instant::now());
        assert_eq!(accounts[0].windows[0].resets_at, Some(reset));
        assert_eq!(accounts[0].windows[0].used_percent, Some(42.0));
        assert!(accounts[1].windows.is_empty());
        assert!(!accounts[1].flags.stale_login);
        assert_eq!(USAGE_DEADLINE.as_secs(), 4);
        drop(sender);
    }

    #[test]
    fn gateway_authority_projection_clears_local_stale_and_never_logged_in_flags() {
        let home = tempfile::tempdir().unwrap();
        let stale_dir = home.path().join(".claude-stale");
        std::fs::create_dir(&stale_dir).unwrap();
        std::fs::write(stale_dir.join(Provider::Claude.credentials()), "{}").unwrap();
        let mut stale = account(Provider::Claude, home.path(), stale_dir);
        set_login(&mut stale, LoginState::LoggedOut);
        assert_eq!(stale.login_state, LoginState::StaleLogin);
        assert!(stale.flags.stale_login);

        let never_dir = home.path().join(".codex-empty");
        std::fs::create_dir(&never_dir).unwrap();
        let never = account(Provider::Codex, home.path(), never_dir);
        assert_eq!(never.login_state, LoginState::NeverLoggedIn);
        assert!(never.flags.never_logged_in);

        let mut rows = vec![stale, never];
        project_gateway_authority(&mut rows);
        for row in &rows {
            assert_eq!(row.login_state, LoginState::Unknown);
            assert!(!row.flags.stale_login);
            assert!(!row.flags.never_logged_in);
            assert!(row.login_observed_at.is_none());
        }
    }
}
