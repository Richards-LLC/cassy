use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use super::{HubState, authorize, launch_error, unauthorized, unauthorized_for, valid_session_name, with_cors};
use crate::hub::{AuthContext, AuthStore, HubAction, Scope, SessionReadModel};
use crate::hub::factory_hooks::factory_host;

use crate::hub::launch_env::{self, LaunchEnvironment, LaunchError};
use cas_delivery::opencode_preflight::{opencode_launch_models, public_opencode_selector};

pub(super) fn opencode_at(
    environment: &LaunchEnvironment,
    folder: std::path::PathBuf,
    profile: cas_pty::OpenCodeProfile,
) -> cas_pty::OpenCodeAt {
    let path = environment.set.iter().find(|(key, _)| key == "PATH");
    cas_pty::OpenCodeAt { folder, path: path.map(|(_, path)| path.to_string_lossy().into_owned()), profile: Some(profile) }
}

pub(super) fn with_opencode<T>(
    project: Option<std::path::PathBuf>,
    read: impl FnOnce(&LaunchEnvironment, std::path::PathBuf) -> Result<T, String>,
) -> Option<Result<T, String>> {
    let environment = match launch_env::resolve_gateway_verifier(cas_mux::SupervisorCli::OpenCode) {
        Ok(environment) => environment,
        Err(LaunchError::MissingBinary { .. }) => return None,
        Err(_) => return Some(Err("Check the OpenCode installation.".into())),
    };
    Some(read(&environment, project.or_else(dirs::home_dir)?))
}

async fn opencode_catalog(project: Option<std::path::PathBuf>, selected: Option<String>) -> Result<serde_json::Value, ()> {
    // Give each selection its own budget inside Commander's 10s request deadline.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(7);
    let discover = tokio::task::spawn_blocking(move || with_opencode(project, |environment, folder| {
        let profiles = launch_env::opencode_profiles().map_err(|error| error.to_string())?;
        let rows: Vec<_> = profiles.iter().map(|profile| serde_json::json!({
            "name": profile.name, "is_default": profile.root.is_none(), "logged_in": false,
        })).collect();
        let name = selected.as_deref().unwrap_or(cas_pty::MAIN_PROFILE);
        let probe = profiles.into_iter().enumerate().find(|(_, p)| p.name == name)
            .map(|(index, profile)| (index, opencode_at(environment, folder, profile)));
        Ok((rows, probe))
    }));
    let failed = || serde_json::json!({"installed": true, "profiles": [], "error": "cli_probe_failed"});
    let (mut rows, probe) = match tokio::time::timeout_at(deadline, discover).await {
        Ok(Ok(Some(Ok(found)))) => found,
        Ok(Ok(None)) => return Ok(serde_json::json!({"installed": false, "profiles": []})),
        _ => return Ok(failed()),
    };
    let (index, at) = probe.ok_or(())?;
    let probe = tokio::task::spawn_blocking(move || opencode_launch_models(&at));
    match tokio::time::timeout_at(deadline, probe).await {
        Ok(Ok(Ok(models))) => rows[index]["models"] = serde_json::json!(models),
        _ => rows[index]["error"] = "cli_probe_failed".into(),
    }
    if rows.len() == 1 {
        return Ok(match rows[0].get("models") {
            Some(models) => serde_json::json!({"installed": true, "profiles": [], "models": models}),
            None => failed(),
        });
    }
    Ok(serde_json::json!({"installed": true, "profiles": rows}))
}

#[derive(Deserialize)]
pub(super) struct LaunchProfilesQuery {
    /// The same opaque target as POST /v1/sessions, encoded as JSON.
    target: Option<String>,
    opencode_profile: Option<String>,
}

pub(super) async fn launch_profiles<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    Query(query): Query<LaunchProfilesQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = authorize(
        &state,
        HubAction::MachineRead,
        Scope::MachineRead,
        &headers,
        "GET",
        "/v1/launch/profiles",
    ) {
        return with_cors(unauthorized_for(&error), &headers);
    }
    let project_cas_root = if let Some(target) = query.target {
        let target = match serde_json::from_str::<crate::hub::projects::LaunchTarget>(&target) {
            Ok(target) => target,
            Err(error) => return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_target", &error.to_string()), &headers),
        };
        // Resolve both known-project and browse targets through the launch
        // allowlist; a caller never supplies a config path directly.
        match tokio::task::spawn_blocking(move || crate::hub::projects::resolve_launch_target(&target)).await {
            Ok(Ok(root)) => Some(root.path.join(".cas")),
            Ok(Err(error)) => return with_cors(launch_error(StatusCode::BAD_REQUEST, "invalid_target", &error.to_string()), &headers),
            Err(_) => return with_cors(launch_error(StatusCode::INTERNAL_SERVER_ERROR, "launch_failed", "could not resolve the selected project"), &headers),
        }
    } else {
        None
    };
    let project = project_cas_root.as_deref().and_then(std::path::Path::parent).map(std::path::Path::to_path_buf);
    if let Some(profile) = query.opencode_profile {
        let response = match opencode_catalog(project, Some(profile)).await {
            Ok(catalog) => Json(serde_json::json!({"opencode": catalog})).into_response(),
            Err(()) => launch_error(StatusCode::BAD_REQUEST, "invalid_profile", "Choose an available OpenCode profile."),
        };
        return with_cors(response, &headers);
    }
    // A configured supervisor harness or model wins over the quota pick below.
    let configured_cli = cas_factory::configured_supervisor_cli(cas_factory::ConfigSources {
        user_config: Some(crate::store::known_repos::host_cas_dir().join("config.toml")),
        project_config: project_cas_root.as_ref().map(|root| root.join("config.toml")),
        ..Default::default()
    })
    .ok()
    .flatten()
    .map(|cli| cli.backend().name());
    let opencode = tokio::spawn(opencode_catalog(project, None));
    let hooks = state.hooks;
    let gateway_root = project_cas_root.clone();
    let gateway = tokio::task::spawn_blocking(move || match gateway_root {
        Some(root) => Some(gateway_route_option(&root)),
        None => machine_gateway_route_option(),
    })
    .await
    .ok()
    .flatten();
    let gateway_enforced = gateway.as_ref().is_some_and(|option| option.preselected == "gateway");
    let (claude, codex, grok, agy, inventory) = if gateway_enforced {
        let (claude, codex, grok, agy, inventory) = tokio::join!(
            tokio::task::spawn_blocking(|| {
                crate::hub::launch_env::resolve_gateway_verifier(cas_mux::SupervisorCli::Claude).map(|_| Vec::new())
            }),
            tokio::task::spawn_blocking(|| {
                crate::hub::launch_env::resolve_gateway_verifier(cas_mux::SupervisorCli::Codex).map(|_| Vec::new())
            }),
            tokio::task::spawn_blocking(|| {
                crate::hub::launch_env::resolve_gateway_verifier(cas_mux::SupervisorCli::Grok).map(|_| Vec::new())
            }),
            tokio::task::spawn_blocking(|| {
                crate::hub::launch_env::resolve_gateway_verifier(cas_mux::SupervisorCli::Agy).map(|_| Vec::new())
            }),
            tokio::task::spawn_blocking(move || super::gateway_accounts::inventory_with_hooks(&hooks)),
        );
        (claude, codex, grok, agy, inventory.ok())
    } else {
        let claude_root = project_cas_root.clone();
        let (claude, codex, grok, agy) = tokio::join!(
            tokio::task::spawn_blocking(move || crate::hub::launch_env::profiles_with_hooks(cas_mux::SupervisorCli::Claude, claude_root.as_deref(), &hooks)),
            tokio::task::spawn_blocking(move || crate::hub::launch_env::profiles_with_hooks(cas_mux::SupervisorCli::Codex, project_cas_root.as_deref(), &hooks)),
            tokio::task::spawn_blocking(|| {
                crate::hub::launch_env::resolve(cas_mux::SupervisorCli::Grok, None).map(|_| Vec::new())
            }),
            tokio::task::spawn_blocking(|| {
                crate::hub::launch_env::resolve(cas_mux::SupervisorCli::Agy, None).map(|_| Vec::new())
            }),
        );
        (claude, codex, grok, agy, None)
    };
    let claude = profile_envelope(claude);
    let codex = profile_envelope(codex);
    let grok = profile_envelope(grok);
    let agy = profile_envelope(agy);
    let opencode = match opencode.await {
        Ok(Ok(catalog)) => catalog,
        _ => serde_json::json!({"installed": true, "profiles": [], "error": "cli_probe_failed"}),
    };
    let recommended_cli = configured_cli.or_else(|| gateway
        .as_ref()
        .filter(|option| option.preselected == "gateway")
        .and_then(|option| {
            let installed = [
                ("claude", claude.installed && claude.error.is_none()),
                ("codex", codex.installed && codex.error.is_none()),
                ("agy", agy.installed && agy.error.is_none()),
                ("grok", grok.installed && grok.error.is_none()),
            ];
            select_frontier_supervisor_cli(
                &installed,
                &option.supervisor_clients,
                inventory.as_ref(),
                chrono::Utc::now(),
            )
        }));
    let mut payload = serde_json::json!({
        "claude": claude,
        "codex": codex,
        "grok": grok,
        "agy": agy,
        "opencode": opencode,
        "gateway": gateway,
    });
    if let Some(cli) = recommended_cli {
        payload["recommended_cli"] = serde_json::json!(cli);
    }
    with_cors(Json(payload).into_response(), &headers)
}

fn sanitize_gateway_option(
    mut option: cas_mux::gateway::SessionRouteOption,
) -> cas_mux::gateway::SessionRouteOption {
    if let (Some(reason), Some(home)) = (option.reason.as_mut(), dirs::home_dir()) {
        *reason = reason.replace(&home.display().to_string(), "~");
    }
    option
}

/// The gateway choice New Session offers, with any readiness reason made
/// home-relative so no absolute path crosses the wire.
fn gateway_route_option(project_cas_root: &std::path::Path) -> cas_mux::gateway::SessionRouteOption {
    sanitize_gateway_option(cas_mux::gateway::session_route_option(project_cas_root))
}

fn machine_gateway_route_option() -> Option<cas_mux::gateway::SessionRouteOption> {
    cas_mux::gateway::session_route_option_for_machine().map(sanitize_gateway_option)
}

fn account_headroom(
    account: &super::gateway_accounts::HubAccount,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<f64> {
    if account.windows.is_empty() {
        return None;
    }
    let peak_used = account
        .windows
        .iter()
        .filter(|window| window.resets_at.is_none_or(|at| at > now))
        .filter_map(|window| window.used_percent)
        .fold(None, |peak: Option<f64>, used| {
            Some(peak.map_or(used, |current| current.max(used)))
        });
    match peak_used {
        Some(used) => Some((100.0 - used).clamp(0.0, 100.0)),
        None if account.windows.iter().any(|window| window.resets_at.is_some_and(|at| at <= now)) => {
            Some(100.0)
        }
        None => None,
    }
}

fn cli_matches_hub_provider(cli: &str, provider: &str) -> bool {
    match cli {
        "claude" => provider.eq_ignore_ascii_case("claude"),
        "codex" => provider.eq_ignore_ascii_case("codex"),
        "agy" => provider.eq_ignore_ascii_case("antigravity") || provider.eq_ignore_ascii_case("agy"),
        "grok" => provider.eq_ignore_ascii_case("xai") || provider.eq_ignore_ascii_case("grok"),
        _ => false,
    }
}

/// Pick the frontier supervisor CLI with the most live hub quota headroom among
/// installed, gateway-routed harnesses (`claude`, `codex`, `agy`, falling back
/// to `grok` only when none of those three are available).
pub(crate) fn select_frontier_supervisor_cli(
    installed: &[(&'static str, bool)],
    supervisor_clients: &[String],
    inventory: Option<&super::gateway_accounts::GatewayInventory>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<&'static str> {
    let eligible = |candidates: &[&'static str]| -> Vec<&'static str> {
        candidates
            .iter()
            .copied()
            .filter(|cli| {
                installed.iter().any(|(name, ok)| name == cli && *ok)
                    && supervisor_clients.iter().any(|routed| routed == cli)
            })
            .collect()
    };
    let mut candidates = eligible(&["claude", "codex", "agy"]);
    if candidates.is_empty() {
        candidates = eligible(&["grok"]);
    }
    let fallback = *candidates.first()?;
    let Some(inventory) = inventory.filter(|inv| inv.inventory == "ok" && !inv.accounts.is_empty()) else {
        return Some(fallback);
    };
    let mut best: Option<(&'static str, u8, f64, usize)> = None;
    for (rank, cli) in candidates.into_iter().enumerate() {
        let mut has_listed = false;
        let mut active_count = 0usize;
        let mut best_headroom: Option<f64> = None;
        for account in &inventory.accounts {
            if !cli_matches_hub_provider(cli, &account.provider) {
                continue;
            }
            has_listed = true;
            if account.state != "active" {
                continue;
            }
            active_count += 1;
            if let Some(headroom) = account_headroom(account, now) {
                best_headroom = Some(best_headroom.map_or(headroom, |cur| cur.max(headroom)));
            }
        }
        let (tier, score) = match (active_count > 0, best_headroom) {
            (true, Some(headroom)) if headroom > 0.0 => (3u8, headroom),
            (true, None) => (2u8, 0.0),
            (true, Some(headroom)) => (1u8, headroom),
            (false, _) if !has_listed => (1u8, -1.0),
            (false, _) => (0u8, -2.0),
        };
        let better = match best {
            None => true,
            Some((_, best_tier, best_score, best_rank)) => {
                tier > best_tier
                    || (tier == best_tier && score > best_score)
                    || (tier == best_tier && score == best_score && rank < best_rank)
            }
        };
        if better {
            best = Some((cli, tier, score, rank));
        }
    }
    best.map(|(cli, _, _, _)| cli).or(Some(fallback))
}

#[derive(Serialize)]
struct ProfileEnvelope {
    installed: bool,
    profiles: Vec<crate::hub::launch_env::LaunchProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

fn profile_envelope(
    result: Result<
        Result<Vec<crate::hub::launch_env::LaunchProfile>, crate::hub::launch_env::LaunchError>,
        tokio::task::JoinError,
    >,
) -> ProfileEnvelope {
    match result {
        Ok(Ok(profiles)) => ProfileEnvelope {
            installed: true,
            profiles,
            error: None,
        },
        Ok(Err(crate::hub::launch_env::LaunchError::MissingBinary { .. })) => ProfileEnvelope {
            installed: false,
            profiles: Vec::new(),
            error: None,
        },
        Ok(Err(error)) => ProfileEnvelope {
            installed: true,
            profiles: Vec::new(),
            error: Some(match error {
                crate::hub::launch_env::LaunchError::ProfileMissing { .. } => "profile_missing",
                crate::hub::launch_env::LaunchError::NotLoggedIn { .. } => "not_logged_in",
                crate::hub::launch_env::LaunchError::ProbeFailed { .. }
                | crate::hub::launch_env::LaunchError::IncompatibleBinary { .. }
                | crate::hub::launch_env::LaunchError::UnprobeableBinary { .. } => "cli_probe_failed",
                crate::hub::launch_env::LaunchError::MissingBinary { .. } => unreachable!(),
            }),
        },
        Err(_) => ProfileEnvelope {
            installed: true,
            profiles: Vec::new(),
            error: Some("cli_probe_failed"),
        },
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LaunchSessionRequest {
    target: crate::hub::projects::LaunchTarget,
    supervisor_cli: String,
    workers: Option<u8>,
    name: Option<String>,
    profile: Option<String>,
    /// Worker route pinned for this session: `direct` or `gateway`. Absent
    /// keeps the project's own setting.
    routing: Option<String>,
    /// OpenCode's `provider/model`; the other supervisors use their own setting.
    model: Option<String>,
}

pub(super) async fn launch_session<R: SessionReadModel>(
    State(state): State<HubState<R>>,
    headers: HeaderMap,
    Json(request): Json<LaunchSessionRequest>,
) -> Response {
    let context = match authorize(
        &state,
        HubAction::Mutation,
        Scope::SessionLaunch,
        &headers,
        "POST",
        "/v1/sessions",
    ) {
        Ok(Some(context)) => context,
        Ok(None) => return with_cors(unauthorized(), &headers),
        Err(error) if error.to_string() == "scope denied" => {
            return with_cors((StatusCode::FORBIDDEN, Json(serde_json::json!({"error":"scope_denied", "required_scope":"session:launch"}))).into_response(), &headers);
        }
        Err(error) => return with_cors(unauthorized_for(&error), &headers),
    };
    let Some(auth) = state.auth.clone() else {
        return with_cors(unauthorized(), &headers);
    };
    let launches = state.launches.clone();
    let response = match tokio::task::spawn_blocking(move || {
        launch_session_blocking(request, &auth, &context, &launches, &state.hooks)
    })
    .await
    {
        Ok(response) => response,
        Err(error) => launch_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "launch_failed",
            &error.to_string(),
        ),
    };
    with_cors(response, &headers)
}


/// A listed profile; signed in unless the gateway carries the supervisor.
fn selected_profile<'a>(
    name: &str,
    profiles: &'a [crate::hub::launch_env::LaunchProfile],
    gateway: bool,
) -> Result<&'a str, (StatusCode, &'static str)> {
    match profiles.iter().find(|row| row.name == name) {
        Some(row) if row.logged_in || gateway => Ok(&row.name),
        Some(_) => Err((StatusCode::UNPROCESSABLE_ENTITY, "not_logged_in")),
        None => Err((StatusCode::BAD_REQUEST, "invalid_profile")),
    }
}

#[cfg(test)]
mod launch_profile_tests {
    use super::{LaunchSessionRequest, StatusCode, profile_envelope, selected_profile};

    #[test]
    fn opencode_reattachment_requires_the_same_profile_and_model() {
        let pending = super::PendingLaunch {
            name: "demo".into(), started: super::Instant::now(), profile: "work".into(), model: Some("local/a".into()),
        };
        let mut running = crate::hub::SupervisorAccount {
            cli: cas_mux::SupervisorCli::OpenCode, key: Some("opencode:work".into()), model: pending.model.clone(),
            selector: None, gateway: false, opencode: None,
        };
        for (profile, model, matches) in [
            ("work", Some("local/a"), true), ("main", Some("local/a"), false),
            ("work", Some("local/b"), false), ("work", None, false),
        ] {
            assert_eq!(pending.matches(profile, model), matches);
            assert_eq!(super::can_attach(Some(&running), profile, model), matches);
        }
        running.key = None;
        assert!(!super::can_attach(Some(&running), "main", Some("local/a")));
        assert!(!super::can_attach(None, "work", Some("local/a")));
        assert!(super::can_attach(None, "main", None));
    }

    #[test]
    fn only_listed_logged_in_profiles_are_selectable() {
        let rows = vec![
            crate::hub::launch_env::LaunchProfile {
                name: "ready".into(),
                logged_in: true,
                is_default: false,
                recommendation: None,
                usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None,
                exclusion: None,
            },
            crate::hub::launch_env::LaunchProfile {
                name: "signed-out".into(),
                logged_in: false,
                is_default: true,
                recommendation: None,
                usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None,
                exclusion: None,
            },
        ];
        assert_eq!(selected_profile("ready", &rows, false), Ok("ready"));
        assert_eq!(
            selected_profile("signed-out", &rows, false),
            Err((StatusCode::UNPROCESSABLE_ENTITY, "not_logged_in"))
        );
        assert_eq!(
            selected_profile("unknown", &rows, false),
            Err((StatusCode::BAD_REQUEST, "invalid_profile"))
        );
        // The gateway carries the supervisor: any listed profile, never an unknown one.
        assert_eq!(selected_profile("signed-out", &rows, true), Ok("signed-out"));
        assert_eq!(
            selected_profile("unknown", &rows, true),
            Err((StatusCode::BAD_REQUEST, "invalid_profile"))
        );
    }

    #[test]
    fn launch_request_accepts_profile_and_rejects_extra_fields() {
        let body = r#"{"target":{"kind":"project","id":"known"},"supervisor_cli":"claude","profile":"support@petrastella.io"}"#;
        let request: LaunchSessionRequest = serde_json::from_str(body).unwrap();
        assert_eq!(request.profile.as_deref(), Some("support@petrastella.io"));
        let extra = r#"{"target":{"kind":"project","id":"known"},"supervisor_cli":"claude","profile":"main","args":[]}"#;
        assert!(serde_json::from_str::<LaunchSessionRequest>(extra).is_err());
    }

    #[test]
    fn missing_cli_keeps_the_other_profiles_available() {
        let missing = profile_envelope(Ok(Err(
            crate::hub::launch_env::LaunchError::MissingBinary { cli: "codex" },
        )));
        let available = profile_envelope(Ok(Ok(vec![crate::hub::launch_env::LaunchProfile {
            name: "support@petrastella.io".into(),
            logged_in: true,
            is_default: true,
            recommendation: None,
            usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None,
            exclusion: None,
        }])));
        let body = serde_json::json!({"claude": available, "codex": missing});
        assert_eq!(
            body["claude"]["profiles"][0]["name"],
            "support@petrastella.io"
        );
        assert_eq!(
            body["codex"],
            serde_json::json!({"installed":false,"profiles":[]})
        );
        let absent_claude = profile_envelope(Ok(Err(
            crate::hub::launch_env::LaunchError::MissingBinary { cli: "claude" },
        )));
        assert_eq!(serde_json::to_value(absent_claude).unwrap(), body["codex"]);
        for error in [
            crate::hub::launch_env::LaunchError::ProbeFailed {
                cli: "codex",
                detail: "status probe timed out".into(),
            },
            crate::hub::launch_env::LaunchError::IncompatibleBinary {
                minimum_version: "2.1.280", detail: "Claude Code is 2.1.279".into(),
            },
            crate::hub::launch_env::LaunchError::UnprobeableBinary {
                detail: "Claude Code --version timed out".into(),
            },
        ] {
            let failed = profile_envelope(Ok(Err(error)));
            assert_eq!(
                serde_json::to_value(failed).unwrap(),
                serde_json::json!({
                    "installed":true,"profiles":[],"error":"cli_probe_failed"
                })
            );
        }
    }

    #[test]
    fn frontier_supervisor_selection_balances_by_live_hub_headroom_cas_1d28() {
        let now = chrono::Utc::now();
        let account = |provider: &str, state: &'static str, used: Option<f64>| {
            super::super::gateway_accounts::HubAccount {
                provider: provider.into(),
                label: format!("{provider}@example.com"),
                raw_label: format!("{provider}@example.com"),
                state,
                recent_requests: 0,
                recent_failed: 0,
                recent_minutes: None,
                plan: None,
                windows: used
                    .map(|pct| vec![crate::account_registry::UsageWindow {
                        name: "weekly".into(),
                        used_percent: Some(pct),
                        resets_at: Some(now + chrono::Duration::hours(24)),
                    }])
                    .unwrap_or_default(),
                usage_observed_at: Some(now),
                usage_source: Some("hub"),
                reason: None,
            }
        };
        let installed = [("claude", true), ("codex", true), ("agy", true), ("grok", true)];
        let routed = vec!["claude".into(), "codex".into(), "agy".into(), "grok".into()];
        let inv = |accounts| super::super::gateway_accounts::GatewayInventory {
            status: "ready",
            enabled: true,
            inventory: "ok",
            accounts,
            ..Default::default()
        };

        let agy_wins = inv(vec![
            account("claude", "active", Some(88.0)),
            account("codex", "active", Some(62.0)),
            account("antigravity", "active", Some(20.0)),
        ]);
        assert_eq!(
            super::select_frontier_supervisor_cli(&installed, &routed, Some(&agy_wins), now),
            Some("agy")
        );

        let codex_wins = inv(vec![
            account("claude", "active", Some(90.0)),
            account("codex", "active", Some(15.0)),
            account("antigravity", "disabled", Some(5.0)),
        ]);
        assert_eq!(
            super::select_frontier_supervisor_cli(&installed, &routed, Some(&codex_wins), now),
            Some("codex")
        );

        assert_eq!(
            super::select_frontier_supervisor_cli(&installed, &routed, None, now),
            Some("claude")
        );
    }
}

pub(super) struct PendingLaunch {
    name: String,
    started: Instant,
    profile: String,
    // Only OpenCode requests specify a model.
    model: Option<String>,
}

impl PendingLaunch {
    fn matches(&self, profile: &str, model: Option<&str>) -> bool {
        self.model.as_deref() == model && (model.is_none() || self.profile == profile)
    }
}

fn can_attach(account: Option<&crate::hub::SupervisorAccount>, profile: &str, model: Option<&str>) -> bool {
    match account {
        Some(account) if account.cli == cas_mux::SupervisorCli::OpenCode => {
            model.is_some() && account.model.as_deref() == model
                && account.key.as_deref().and_then(|key| key.strip_prefix("opencode:")) == Some(profile)
        }
        _ => model.is_none(),
    }
}

fn launch_conflict() -> Response {
    launch_error(StatusCode::CONFLICT, "session_conflict",
        "Open the current session or stop it before choosing another OpenCode profile or model.")
}

fn launch_session_blocking(
    request: LaunchSessionRequest,
    auth: &AuthStore,
    context: &AuthContext,
    launches: &Mutex<HashMap<std::path::PathBuf, PendingLaunch>>,
    hooks: &crate::hub::HubRuntimeHooks,
) -> Response {
    let mut trace = crate::timings::Trace::new(crate::timings::Kind::Launch);
    trace.mark("accepted");
    let supervisor_cli = match request.supervisor_cli.parse::<cas_mux::SupervisorCli>() {
        Ok(
            cli @ (cas_mux::SupervisorCli::Claude
            | cas_mux::SupervisorCli::Codex
            | cas_mux::SupervisorCli::Grok
            | cas_mux::SupervisorCli::Agy
            | cas_mux::SupervisorCli::OpenCode),
        ) => cli,
        _ => {
            return launch_error(
                StatusCode::BAD_REQUEST,
                "invalid_supervisor_cli",
                "use claude, codex, grok, agy, or opencode",
            );
        }
    };
    let model = request.model.as_deref();
    if model.is_some() != (supervisor_cli == cas_mux::SupervisorCli::OpenCode) {
        return launch_error(StatusCode::BAD_REQUEST, "invalid_model", "name a model for opencode, and only for opencode");
    }
    if model.is_some_and(|id| !public_opencode_selector(id)) {
        return launch_error(StatusCode::BAD_REQUEST, "invalid_model", "Choose an OpenCode model from this profile’s list.");
    }
    let workers = request.workers.unwrap_or(0);
    if workers > 16 {
        return launch_error(
            StatusCode::BAD_REQUEST,
            "invalid_workers",
            "workers must be between 0 and 16",
        );
    }
    if request
        .name
        .as_deref()
        .is_some_and(|name| !valid_session_name(name))
    {
        return launch_error(
            StatusCode::BAD_REQUEST,
            "invalid_name",
            "name must be non-empty, not . or .., and contain no path separators",
        );
    }

    let root = match crate::hub::projects::resolve_launch_target(&request.target) {
        Ok(root) => root.path,
        Err(error) => {
            return launch_error(
                StatusCode::BAD_REQUEST,
                "invalid_target",
                &error.to_string(),
            );
        }
    };
    trace.mark("resolve_target");
    let project_cas_root = root.join(".cas");
    let gateway_option = gateway_route_option(&project_cas_root);
    let gateway_enforced = gateway_option.preselected == "gateway";
    let (effective_routing, supervisor_routed) = match request.routing.as_deref() {
        Some("direct") if gateway_enforced => {
            return launch_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "gateway_unavailable",
                "home gateway is enabled; direct launches are disabled",
            );
        }
        Some("gateway") | None if gateway_enforced => {
            if !gateway_option.available {
                return launch_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "gateway_unavailable",
                    gateway_option.reason.as_deref().unwrap_or("the home gateway is not ready"),
                );
            }
            // The gateway carries no OpenCode traffic; its workers still go through.
            let own_route = supervisor_cli == cas_mux::SupervisorCli::OpenCode;
            if !own_route && !gateway_option
                .supervisor_clients
                .iter()
                .any(|cli| cli == supervisor_cli.backend().name())
            {
                return launch_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "gateway_unavailable",
                    &format!(
                        "factory.gateway.clients does not route {}",
                        supervisor_cli.backend().name()
                    ),
                );
            }
            (Some("gateway"), !own_route)
        }
        Some("gateway") => {
            if !gateway_option.available {
                return launch_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "gateway_unavailable",
                    gateway_option.reason.as_deref().unwrap_or("the home gateway is not ready"),
                );
            }
            let routed = gateway_option
                .supervisor_clients
                .iter()
                .any(|cli| cli == supervisor_cli.backend().name());
            (Some("gateway"), routed)
        }
        None => (None, false),
        Some("direct") => (Some("direct"), false),
        Some(_) => {
            return launch_error(StatusCode::BAD_REQUEST, "invalid_routing", "routing must be direct or gateway");
        }
    };
    let opencode = if supervisor_cli == cas_mux::SupervisorCli::OpenCode {
        match launch_env::opencode_profile(request.profile.as_deref()) {
            Ok(profile) => Some(profile),
            Err(_) => return launch_error(StatusCode::BAD_REQUEST, "invalid_profile", "Refresh and choose an available OpenCode profile and model."),
        }
    } else {
        None
    };
    let chosen_profile = if let Some(profile) = &opencode {
        profile.name.clone()
    } else if supervisor_routed {
        request.profile.clone().unwrap_or_else(|| "gateway".to_string())
    } else if let Some(profile) = request.profile.as_deref() {
        let profiles = match crate::hub::launch_env::profiles_with_hooks(supervisor_cli, Some(&project_cas_root), hooks) {
            Ok(profiles) => profiles,
            Err(error) => {
                return launch_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "cli_probe_failed",
                    &error.to_string(),
                );
            }
        };
        match selected_profile(profile, &profiles, false) {
            Ok(name) => name.to_owned(),
            Err((status, code)) => {
                return launch_error(status, code, "selected profile is unavailable for this CLI");
            }
        }
    } else {
        match crate::hub::launch_env::default_profile_name_for_project(supervisor_cli, Some(&project_cas_root)) {
            Ok(profile) => profile,
            Err(error) => {
                return launch_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "cli_probe_failed",
                    &error.to_string(),
                );
            }
        }
    };

    trace.mark("probe_profiles");
    let mut pending = match launches.lock() {
        Ok(lock) => lock,
        Err(_) => {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "launch_failed",
                "launch lock poisoned",
            );
        }
    };
    // The lock covers both the live-session check and process spawn. A pending
    // name bridges the period before the daemon writes its metadata.
    let sessions = match cas_sessions::session::SessionManager::new().list_sessions() {
        Ok(sessions) => sessions,
        Err(error) => {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session_registry_unavailable",
                &error.to_string(),
            );
        }
    };
    if let Some(existing) = sessions.iter().find(|session| {
        session.is_running
            && session
                .metadata
                .project_dir
                .as_deref()
                .and_then(|path| std::fs::canonicalize(path).ok())
                .as_deref()
                == Some(root.as_path())
    }) {
        let account = crate::hub::supervisor_account(existing);
        if !can_attach(account.as_ref(), &chosen_profile, model) {
            return launch_conflict();
        }
        pending.remove(&root);
        return (
            StatusCode::OK,
            Json(serde_json::json!({"session":existing.name, "attached":true})),
        )
            .into_response();
    }
    if let Some(launch) = pending.get(&root) {
        let PendingLaunch { name, started, profile, .. } = launch;
        // A start that already ended (a refused supervisor leaves a receipt) no longer holds the project.
        let ended = !sessions.iter().any(|session| &session.name == name && session.is_running)
            && cas_sessions::session::SessionManager::new().recorded_birth(name).is_some();
        if started.elapsed() < Duration::from_secs(90) && !ended {
            if !launch.matches(&chosen_profile, model) {
                return launch_conflict();
            }
            return (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({"session":name, "attached":false, "profile":profile})),
            )
                .into_response();
        }
    }
    pending.remove(&root);

    let launch_profile = if supervisor_routed {
        request.profile.as_deref()
    } else {
        Some(chosen_profile.as_str())
    };
    let mut environment = match crate::hub::launch_env::resolve_for_launch(
        supervisor_cli,
        launch_profile,
        Some(&project_cas_root),
        supervisor_routed,
    ) {
        Ok(environment) => environment,
        Err(error) => {
            let code = match error {
                crate::hub::launch_env::LaunchError::MissingBinary { .. } => "cli_missing",
                crate::hub::launch_env::LaunchError::ProfileMissing { .. } => "profile_missing",
                crate::hub::launch_env::LaunchError::NotLoggedIn { .. } => "not_logged_in",
                crate::hub::launch_env::LaunchError::ProbeFailed { .. }
                | crate::hub::launch_env::LaunchError::IncompatibleBinary { .. }
                | crate::hub::launch_env::LaunchError::UnprobeableBinary { .. } => "cli_probe_failed",
            };
            return launch_error(StatusCode::UNPROCESSABLE_ENTITY, code, &error.to_string());
        }
    };
    if let (Some(model), Some(profile)) = (model, opencode)
        && cas_delivery::opencode_preflight::preflight_opencode_model(
            model,
            &opencode_at(&environment, root.clone(), profile),
        ).is_err()
    {
        return launch_error(StatusCode::UNPROCESSABLE_ENTITY, "model_unavailable", "Check the model server or provider settings for this OpenCode profile, then refresh.");
    }
    trace.mark("probe_environment");
    if let Some(routing) = effective_routing
        && !environment.set.iter().any(|(key, _)| key == cas_mux::gateway::ROUTE_ENV)
    {
        environment.set.push((cas_mux::gateway::ROUTE_ENV.into(), routing.into()));
    }
    let name = request
        .name
        .unwrap_or_else(|| cas_sessions::session::generate_session_name(None));
    if sessions.iter().any(|session| session.name == name)
        || cas_sessions::session::metadata_path(&name).exists()
    {
        return launch_error(
            StatusCode::CONFLICT,
            "name_in_use",
            "session name already exists",
        );
    }
    trace.bind(&name);
    let now = chrono::Utc::now();
    if auth.ensure_active_context(context, now).is_err() {
        return launch_error(
            StatusCode::UNAUTHORIZED,
            "revoked",
            "device credential is no longer active",
        );
    }
    let project = root.to_string_lossy();
    if let Err(error) = auth.audit_launch(
        context,
        "requested",
        &project,
        supervisor_cli.backend().name(),
        Some(&chosen_profile),
        Some(&name),
        now,
        None,
    ) {
        return launch_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "audit_unavailable",
            &error.to_string(),
        );
    }
    let executable = match std::env::current_exe()
        .map_err(anyhow::Error::from)
        .and_then(launch_executable)
    {
        Ok(executable) => executable,
        Err(error) => {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "launch_failed",
                &error.to_string(),
            );
        }
    };
    let log_path = cas_sessions::session::daemon_log_path(&name);
    if let Some(parent) = log_path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "launch_failed",
                &error.to_string(),
            );
        }
    }
    let account_links = if supervisor_routed {
        Vec::new()
    } else {
        crate::hub::launch_env::ensure_account_links(supervisor_cli, &environment)
    };
    for notice in &account_links {
        tracing::info!(session = %name, %notice, "account links before launch");
    }
    let placement = match spawn_factory_daemon(
        &executable,
        &root,
        &name,
        workers,
        DaemonSupervisor { cli: supervisor_cli, model },
        &environment,
        &log_path,
    ) {
        Ok(placement) => placement,
        Err(error) => {
            return launch_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "containment_unavailable",
                &error.to_string(),
            );
        }
    };
    trace.mark("spawn");
    crate::timings::expect_listed(&name);
    if let Err(error) = auth.audit_launch(
        context,
        "allowed",
        &project,
        supervisor_cli.backend().name(),
        Some(&chosen_profile),
        Some(&name),
        now,
        Some(&placement),
    ) {
        tracing::warn!(session = %name, %error, "launched factory but could not write placement audit");
    }
    pending.insert(root, PendingLaunch {
        name: name.clone(), started: Instant::now(), profile: chosen_profile.clone(), model: model.map(str::to_owned),
    });
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"session":name, "attached":false, "placement":placement, "profile":chosen_profile, "account_links":account_links})),
    )
        .into_response()
}

pub(super) fn launch_executable(current: std::path::PathBuf) -> anyhow::Result<std::path::PathBuf> {
    #[cfg(unix)]
    let live = {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        match current.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
            Some(path) => std::path::PathBuf::from(std::ffi::OsString::from_vec(path.to_vec())),
            None => current,
        }
    };
    #[cfg(not(unix))]
    let live = current;
    anyhow::ensure!(
        live.is_file(),
        "hub executable {} no longer exists; reinstall cas or run `cas hub restart`",
        live.display()
    );
    Ok(live)
}

#[cfg(target_os = "linux")]
pub(super) fn systemd_user_manager_unavailable(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line.starts_with("Failed to connect to bus:")
            || line.starts_with("Failed to connect to user scope bus")
            || line.starts_with("Failed to create bus connection:")
    })
}

#[cfg(target_os = "linux")]
pub(super) fn systemd_unit_placement(
    name: &str,
    output: std::io::Result<std::process::Output>,
) -> anyhow::Result<Option<String>> {
    let output = output.map_err(|error| anyhow::anyhow!("failed to spawn systemd-run: {error}"))?;
    if output.status.success() {
        return Ok(Some(format!("systemd:cas-factory-{name}.service")));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    anyhow::ensure!(
        systemd_user_manager_unavailable(&stderr),
        "systemd-run refused factory unit: {}",
        stderr.trim()
    );
    tracing::warn!(session = %name, %stderr, "systemd user manager unavailable; attempting separate Cassy scope");
    Ok(None)
}

/// The supervisor a daemon starts with, and its model when the operator picked one.
#[derive(Clone, Copy)]
pub struct DaemonSupervisor<'a> {
    pub cli: cas_mux::SupervisorCli,
    pub model: Option<&'a str>,
}

impl From<cas_mux::SupervisorCli> for DaemonSupervisor<'_> {
    fn from(cli: cas_mux::SupervisorCli) -> Self {
        Self { cli, model: None }
    }
}

pub fn factory_daemon_args(
    root: &std::path::Path,
    name: &str,
    workers: u8,
    supervisor: DaemonSupervisor<'_>,
) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    let cli = supervisor.cli.backend().name();
    let mut args: Vec<OsString> = vec![
        "factory".into(), "daemon".into(), "--session".into(), name.into(),
        "--cwd".into(), root.as_os_str().to_owned(), "--workers".into(),
        workers.to_string().into(), "--supervisor-cli".into(),
        cli.into(), "--foreground".into(),
    ];
    if let Some(model) = supervisor.model {
        let spec = serde_json::json!({"cli": cli, "model": model}).to_string();
        args.extend(["--supervisor-spec-json".into(), spec.into()]);
    }
    args
}

pub(super) fn apply_launch_environment(
    command: &mut crate::bounded_process::Command,
    environment: &crate::hub::launch_env::LaunchEnvironment,
) {
    for key in &environment.remove { command.env_remove(key); }
    for (key, value) in &environment.set { command.env(key, value); }
}

#[cfg(target_os = "linux")]
pub(super) fn systemd_unit_command(
    executable: &std::path::Path,
    root: &std::path::Path,
    name: &str,
    workers: u8,
    supervisor: DaemonSupervisor<'_>,
    environment: &crate::hub::launch_env::LaunchEnvironment,
    log_path: &std::path::Path,
) -> crate::bounded_process::Command {
    use std::ffi::OsString;
    let mut command = crate::bounded_process::Command::new("systemd-run");
    command.arg("--user")
        .arg(format!("--unit=cas-factory-{name}"))
        .arg("--slice=agent.slice")
        .arg("--collect")
        .arg("--property=Type=exec")
        .arg("--property=Nice=5")
        .arg(format!("--property=StandardError=append:{}", log_path.display()))
        .arg("--property=StandardOutput=null")
        .arg(format!("--working-directory={}", root.display()));
    for (key, _) in &environment.set {
        let mut option = OsString::from("--setenv=");
        option.push(key);
        command.arg(option);
    }
    for key in &environment.remove {
        let mut option = OsString::from("--property=UnsetEnvironment=");
        option.push(key);
        command.arg(option);
    }
    command.arg("--").arg(executable)
        .args(["hub", "reap-daemon", "--session", name, "--cwd"])
        .arg(root)
        .args([
            "--workers",
            &workers.to_string(),
            "--supervisor-cli",
            supervisor.cli.backend().name(),
        ]);
    if let Some(model) = supervisor.model {
        command.args(["--supervisor-model", model]);
    }
    apply_launch_environment(&mut command, environment);
    command
}

#[cfg(target_os = "linux")]
pub(super) fn cassy_scope_command(
    executable: &std::path::Path,
    root: &std::path::Path,
    args: &[std::ffi::OsString],
) -> crate::bounded_process::Command {
    // Positional arguments keep project paths and names out of shell source.
    let mut command = crate::bounded_process::Command::new("/bin/sh");
    command.arg("-c").arg("kill -STOP $$; exec \"$@\"").arg("sh")
        .arg(executable).args(args).current_dir(root);
    command
}

fn spawn_factory_daemon(
    executable: &std::path::Path,
    root: &std::path::Path,
    name: &str,
    workers: u8,
    supervisor: DaemonSupervisor<'_>,
    environment: &crate::hub::launch_env::LaunchEnvironment,
    log_path: &std::path::Path,
) -> anyhow::Result<String> {
    use crate::bounded_process::Command;
    use std::process::Stdio;
    let args = factory_daemon_args(root, name, workers, supervisor);
    #[cfg(target_os = "linux")]
    {
        let output = systemd_unit_command(executable, root, name, workers, supervisor, environment, log_path).output();
        if let Some(placement) = systemd_unit_placement(name, output)? {
            return Ok(placement);
        }
        let scope = factory_host().create_daemon_scope(name)?;
        // The fixed shell command stops itself before exec.
        let mut command = cassy_scope_command(executable, root, &args);
        command.stdin(Stdio::null()).stdout(Stdio::null());
        let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        command.stderr(Stdio::from(log));
        apply_launch_environment(&mut command, environment);
        unsafe { command.pre_exec(|| {
            if libc::setsid() == -1 { return Err(std::io::Error::last_os_error()); }
            Ok(())
        }); }
        let mut child = command.spawn()?;
        let pid = child.id();
        let stopped = (0..100).any(|_| {
            let state = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
            if state.lines().any(|line| line.starts_with("State:") && line.contains('T')) { return true; }
            std::thread::sleep(Duration::from_millis(10));
            false
        });
        if !stopped {
            let _ = child.kill(); let _ = child.wait();
            cas_sessions::cgroup::remove_scope(&scope);
            anyhow::bail!("factory launch barrier did not stop before exec");
        }
        if let Err(error) = factory_host().add_pid(&scope, pid) {
            let _ = child.kill(); let _ = child.wait();
            cas_sessions::cgroup::remove_scope(&scope);
            return Err(error.into());
        }
        if unsafe { libc::kill(pid as i32, libc::SIGCONT) } != 0 {
            let error = std::io::Error::last_os_error();
            let _ = child.kill(); let _ = child.wait();
            cas_sessions::cgroup::remove_scope(&scope);
            return Err(error.into());
        }
        if let Some(store) = crate::hub::DaemonExitEvidenceStore::default_for_user() {
            let _ = crate::hub::supervise_spawned_daemon(name, child, store);
        }
        return Ok(format!("cassy-scope:{}", scope.display()));
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut command = Command::new(executable);
        command.args(&args).current_dir(root).stdin(Stdio::null()).stdout(Stdio::null());
        let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        command.stderr(Stdio::from(log));
        apply_launch_environment(&mut command, environment);
        #[cfg(unix)] {
            unsafe { command.pre_exec(|| {
                if libc::setsid() == -1 { return Err(std::io::Error::last_os_error()); }
                Ok(())
            }); }
        }
        let child = command.spawn()?;
        #[cfg(unix)] if let Some(store) = crate::hub::DaemonExitEvidenceStore::default_for_user() {
            let _ = crate::hub::supervise_spawned_daemon(name, child, store);
        }
        Ok("process-session".to_string())
    }
}
