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

use crate::account_registry::{UsageSource, UsageWindow};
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

type Readings = Mutex<
    HashMap<
        (SupervisorCli, PathBuf, Option<PathBuf>, bool, bool),
        (Instant, Option<SessionUsage>),
    >,
>;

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
    gateway_routed: bool,
    hooks: &HubRuntimeHooks,
) -> Option<SessionUsage> {
    static READINGS: OnceLock<Readings> = OnceLock::new();
    let readings = READINGS.get_or_init(Default::default);
    let quota = provider(cli).and_then(|_| gateway_quota(home));
    let slot = (
        cli,
        home.to_path_buf(),
        dir.map(Path::to_path_buf),
        quota.is_some(),
        gateway_routed,
    );
    if let Some((at, reading)) = readings.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&slot)
        && at.elapsed() < READING_TTL
    {
        return reading.clone();
    }
    let reading = match provider(cli) {
        Some(provider) => match (&quota, dir) {
            (Some(quota), Some(dir)) => {
                Some(gateway(quota, home, provider, Some(dir), gateway_routed, hooks))
            }
            (Some(quota), None) if gateway_routed => {
                Some(gateway(quota, home, provider, None, true, hooks))
            }
            (Some(_), None) => None,
            (None, dir) if gateway_routed && is_neutral_dir(provider, home, dir) => {
                Some(SessionUsage {
                    source: "Home gateway".into(),
                    read_at: None,
                    windows: Vec::new(),
                    reason: Some(
                        "Home gateway dashboard is not configured: no usage reading.".into(),
                    ),
                })
            }
            (None, Some(dir)) => Some(native(provider, (hooks.account_usage)(provider, dir))),
            (None, None) => None,
        },
        None => match cli {
            SupervisorCli::Grok => Some(read("Grok's usage panel", (hooks.grok_usage)(home))),
            SupervisorCli::Agy => Some(read("agy usage", (hooks.antigravity_usage)())),
            _ => None,
        },
    };
    readings.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(slot, (Instant::now(), reading.clone()));
    reading
}

/// True when a supervisor has no local OAuth account folder: either `None` or
/// the shared neutral base directory (`~/.cas/claude-base`, `~/.cas/codex-base`).
fn is_neutral_dir(provider: Provider, home: &Path, dir: Option<&Path>) -> bool {
    let Some(dir) = dir else {
        return true;
    };
    let base = provider.base_dir(home);
    dir == base
        || (dir.exists()
            && base.exists()
            && std::fs::canonicalize(dir).ok() == std::fs::canonicalize(&base).ok())
}

/// The gateway's number for this supervisor: exact local login match first when
/// running on a named account folder, falling back to the hub's live pool for
/// neutral-dir or gateway-routed supervisors with no local OAuth folder match.
fn gateway(
    quota: &SharedQuota,
    home: &Path,
    provider: Provider,
    dir: Option<&Path>,
    gateway_routed: bool,
    hooks: &HubRuntimeHooks,
) -> SessionUsage {
    let neutral = is_neutral_dir(provider, home, dir);
    if let Some(dir) = dir.filter(|_| !neutral) {
        let mut accounts = [crate::account_registry::account(provider, home, dir.to_path_buf())];
        quota.apply(&mut accounts);
        let [account] = accounts;
        if account.usage_source == UsageSource::Hub || !gateway_routed {
            return SessionUsage {
                source: "Home gateway".into(),
                read_at: account.usage_observed_at,
                reason: (hooks.gateway_reason)(&account.usage_source),
                windows: account.windows,
            };
        }
    }
    if gateway_routed || neutral {
        let (windows, read_at, source) = quota.provider_reading(provider, Utc::now());
        return SessionUsage {
            source: "Home gateway".into(),
            read_at,
            reason: (hooks.gateway_reason)(&source),
            windows,
        };
    }
    SessionUsage {
        source: "Home gateway".into(),
        read_at: None,
        reason: (hooks.gateway_reason)(&UsageSource::NotOnHub),
        windows: Vec::new(),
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

/// The plugin records the exact agent database, including the launch profile's subfolder.
pub(super) fn opencode_key(home: &Path, root: &Path, supervisor: &str, session: &str) -> Option<String> {
    let observation = cas_observe::opencode_liveness::observe(root, session, Utc::now().timestamp_millis() as u64, false)?;
    let database = Path::new(observation.state.database.as_deref()?);
    let folder = database.strip_prefix(root.join(cas_pty::opencode::AGENTS_DIRECTORY).join(supervisor)).ok()?;
    if folder.file_name()? != "opencode.db" { return None; }
    let name = folder.parent()?.to_str()?;
    let profile = cas_pty::OpenCodeProfile::from_agent_subfolder(home, name)?;
    Some(format!("opencode:{}", profile.name))
}

/// OpenCode has no account windows: its reading is the share of context the supervisor's last model
/// call used, as Cassy's plugin recorded it in `root`.
pub(super) fn opencode(root: &Path, session: &str) -> SessionUsage {
    let usage = cas_observe::opencode_liveness::transcript_path(root, session)
        .and_then(|path| cas_observe::context_usage::read_context_usage_from_tail_for_cli(&path, SupervisorCli::OpenCode));
    let window = usage.and_then(|usage| usage.model_context_window).filter(|window| *window > 0);
    SessionUsage {
        source: "OpenCode's session record".into(),
        read_at: usage.map(|_| Utc::now()),
        windows: usage.zip(window).into_iter().map(|(usage, window)| UsageWindow {
            name: "Context".into(),
            used_percent: Some((usage.input_tokens as f64 * 100.0 / window as f64).min(100.0)),
            resets_at: None,
        }).collect(),
        reason: match (usage, window) {
            (None, _) => Some("OpenCode has not finished a model call in this session yet.".into()),
            (Some(usage), None) => Some(format!("The context holds {} tokens. OpenCode gives no limit for this model.", usage.input_tokens)),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::server::gateway_accounts::quotas;

    fn test_hooks() -> HubRuntimeHooks {
        HubRuntimeHooks {
            worker_stale_secs: 30,
            quality_reports: |_, _| Ok(serde_json::Value::Null),
            end_session: |_| Ok(None),
            summarize_account: |_, _| None,
            check_usage: |_, _, _| axum::response::IntoResponse::into_response(()),
            gateway_reason: |source| match source {
                UsageSource::NotOnHub => Some("not_on_hub".into()),
                UsageSource::HubUnreachable { reason, .. } => {
                    Some(format!("hub_unreachable:{reason}"))
                }
                _ => None,
            },
            account_usage: |_, _| UsageReading {
                observed_at: None,
                windows: Vec::new(),
                rejected: false,
                note: None,
            },
            grok_usage: |_| UsageReading {
                observed_at: None,
                windows: Vec::new(),
                rejected: false,
                note: None,
            },
            antigravity_usage: || UsageReading {
                observed_at: None,
                windows: Vec::new(),
                rejected: false,
                note: None,
            },
        }
    }

    #[test]
    fn opencode_usage_is_the_share_of_context_the_last_model_call_used() {
        let dir = tempfile::tempdir().unwrap();
        let read = |rows: &str| {
            let path = dir.path().join("opencode/sessions/s1.jsonl");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, rows).unwrap();
            let usage = super::opencode(dir.path(), "s1");
            (usage.windows.first().and_then(|window| window.used_percent), usage.reason)
        };
        // Rows as the plugin wrote them on OpenCode 2.6.7.
        let step = |input: u64, window: &str| format!(r#"{{"type":"step_usage","id":"m","model":{{"id":"stand-in","providerID":"p"}},"tokens":{{"input":{input},"output":24,"reasoning":7,"cache":{{"read":2300,"write":700}}}}{window}}}"#);
        let limit = r#","window":100000"#;
        let ended = r#"{"type":"turn_ended","outcome":"succeeded","text":"Done."}"#;
        assert_eq!(read(&format!("{}\n{}\n{ended}\n", step(50_000, limit), step(17_000, limit))), (Some(20.0), None));
        assert!(matches!(read(&format!("{}\n", step(17_000, ""))), (None, Some(note)) if note.contains("20000 tokens")));
        assert!(matches!(read(&format!("{ended}\n")), (None, Some(note)) if note.contains("not finished a model call")));
    }

    /// cas-e8ac: neutral-dir (`~/.cas/claude-base`, `~/.cas/codex-base`, or
    /// unset) gateway supervisor sessions match live Home Gateway usage without
    /// requiring a local OAuth folder match, picking the active non-Team hub
    /// account with the most headroom; direct-mode unlinked folders still
    /// report `NotOnHub`.
    #[test]
    fn neutral_dir_gateway_supervisor_matches_live_hub_pool_without_local_oauth_cas_e8ac() {
        let home = tempfile::tempdir().unwrap();
        let claude_base = Provider::Claude.base_dir(home.path());
        let codex_base = Provider::Codex.base_dir(home.path());
        std::fs::create_dir_all(&claude_base).unwrap();
        std::fs::create_dir_all(&codex_base).unwrap();
        let unlinked_codex = home.path().join(".codex");
        std::fs::create_dir_all(&unlinked_codex).unwrap();

        let future = (Utc::now() + chrono::Duration::hours(4)).timestamp();
        let hub = SharedQuota::Read(quotas(
            &serde_json::json!({"files": [
                {"provider": "claude", "email": "disabled@example.com", "disabled": true, "quota": {
                    "observed_at": "2026-12-18T14:00:00Z",
                    "signals": {"Anthropic-Ratelimit-Unified-5h-Utilization": "0.0", "Anthropic-Ratelimit-Unified-5h-Reset": future}
                }},
                {"provider": "claude", "email": "busy@example.com", "quota": {
                    "observed_at": "2026-12-18T14:00:00Z",
                    "signals": {"Anthropic-Ratelimit-Unified-5h-Utilization": "0.85", "Anthropic-Ratelimit-Unified-5h-Reset": future}
                }},
                {"provider": "claude", "email": "headroom@example.com", "quota": {
                    "observed_at": "2026-12-18T14:05:00Z",
                    "signals": {"Anthropic-Ratelimit-Unified-5h-Utilization": "0.18", "Anthropic-Ratelimit-Unified-5h-Reset": future}
                }},
                {"provider": "codex", "email": "team@example.com", "id_token": {"plan_type": "team", "chatgpt_account_id": "acct-team"}, "quota": {
                    "observed_at": "2026-12-18T14:00:00Z",
                    "signals": {"X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "5", "X-Codex-Primary-Reset-At": future}
                }},
                {"provider": "codex", "email": "pro@example.com", "id_token": {"plan_type": "pro", "chatgpt_account_id": "acct-pro"}, "quota": {
                    "observed_at": "2026-12-18T14:06:00Z",
                    "signals": {"X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "42", "X-Codex-Primary-Reset-At": future}
                }},
            ]}),
            None,
        ));
        let hooks = test_hooks();

        // Neutral base dir AND dir=None both match the active Claude account with most headroom (18%), skipping disabled (0%) and busy (85%).
        for dir in [Some(claude_base.as_path()), None] {
            let reading = gateway(&hub, home.path(), Provider::Claude, dir, true, &hooks);
            assert_eq!(reading.source, "Home gateway");
            assert!(reading.reason.is_none(), "{reading:?}");
            assert_eq!(reading.windows.len(), 1);
            assert_eq!(reading.windows[0].used_percent.map(f64::round), Some(18.0));
        }

        // Neutral Codex base dir matches the active non-Team Codex account (42%), skipping Team (5%).
        let codex_reading = gateway(&hub, home.path(), Provider::Codex, Some(&codex_base), true, &hooks);
        assert_eq!(codex_reading.source, "Home gateway");
        assert!(codex_reading.reason.is_none(), "{codex_reading:?}");
        assert_eq!(codex_reading.windows[0].used_percent.map(f64::round), Some(42.0));

        // Unreachable hub still reports its outage reason cleanly for neutral-dir supervisors.
        let offline = SharedQuota::Unreachable {
            reason: "dashboard_down".into(),
            last_read: None,
        };
        let offline_reading = gateway(&offline, home.path(), Provider::Claude, Some(&claude_base), true, &hooks);
        assert!(offline_reading.windows.is_empty());
        assert_eq!(
            offline_reading.reason.as_deref(),
            Some("hub_unreachable:dashboard_down"),
        );

        // Negative control: a direct (non-gateway) session with an unlinked local folder stays NotOnHub.
        let direct = gateway(&hub, home.path(), Provider::Codex, Some(&unlinked_codex), false, &hooks);
        assert!(direct.windows.is_empty(), "{direct:?}");
        assert_eq!(direct.reason.as_deref(), Some("not_on_hub"));
    }
}
