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

#[derive(Deserialize)]
pub(super) struct LaunchProfilesQuery {
    /// The same opaque target as POST /v1/sessions, encoded as JSON.
    target: Option<String>,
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
    let hooks = state.hooks;
    let claude_root = project_cas_root.clone();
    let gateway_root = project_cas_root.clone();
    let (claude, codex, grok, agy, gateway) = tokio::join!(
        tokio::task::spawn_blocking(move || crate::hub::launch_env::profiles_with_hooks(cas_mux::SupervisorCli::Claude, claude_root.as_deref(), &hooks)),
        tokio::task::spawn_blocking(move || crate::hub::launch_env::profiles_with_hooks(cas_mux::SupervisorCli::Codex, project_cas_root.as_deref(), &hooks)),
        tokio::task::spawn_blocking(|| {
            crate::hub::launch_env::resolve(cas_mux::SupervisorCli::Grok, None).map(|_| Vec::new())
        }),
        tokio::task::spawn_blocking(|| {
            crate::hub::launch_env::resolve(cas_mux::SupervisorCli::Agy, None).map(|_| Vec::new())
        }),
        // New Session's worker route for this project; absent without a target.
        tokio::task::spawn_blocking(move || gateway_root.map(|root| gateway_route_option(&root))),
    );
    with_cors(
        Json(serde_json::json!({
            "claude": profile_envelope(claude),
            "codex": profile_envelope(codex),
            "grok": profile_envelope(grok),
            "agy": profile_envelope(agy),
            "gateway": gateway.ok().flatten(),
        }))
        .into_response(),
        &headers,
    )
}

/// The gateway choice New Session offers, with any readiness reason made
/// home-relative so no absolute path crosses the wire.
fn gateway_route_option(project_cas_root: &std::path::Path) -> cas_mux::gateway::SessionRouteOption {
    let mut option = cas_mux::gateway::session_route_option(project_cas_root);
    if let (Some(reason), Some(home)) = (option.reason.as_mut(), dirs::home_dir()) {
        *reason = reason.replace(&home.display().to_string(), "~");
    }
    option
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
}

fn launch_session_blocking(
    request: LaunchSessionRequest,
    auth: &AuthStore,
    context: &AuthContext,
    launches: &Mutex<HashMap<std::path::PathBuf, (String, Instant, String)>>,
    hooks: &crate::hub::HubRuntimeHooks,
) -> Response {
    let mut trace = crate::timings::Trace::new(crate::timings::Kind::Launch);
    trace.mark("accepted");
    let supervisor_cli = match request.supervisor_cli.parse::<cas_mux::SupervisorCli>() {
        Ok(
            cli @ (cas_mux::SupervisorCli::Claude
            | cas_mux::SupervisorCli::Codex
            | cas_mux::SupervisorCli::Grok
            | cas_mux::SupervisorCli::Agy),
        ) => cli,
        _ => {
            return launch_error(
                StatusCode::BAD_REQUEST,
                "invalid_supervisor_cli",
                "use claude, codex, grok, or agy",
            );
        }
    };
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
    // A supervisor the ready gateway carries needs no direct sign-in.
    let mut supervisor_routed = false;
    match request.routing.as_deref() {
        None | Some("direct") => {}
        Some("gateway") => {
            let option = gateway_route_option(&project_cas_root);
            if !option.available {
                return launch_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "gateway_unavailable",
                    option.reason.as_deref().unwrap_or("the home gateway is not ready"),
                );
            }
            supervisor_routed = option.supervisor_clients.iter().any(|cli| cli == supervisor_cli.backend().name());
        }
        Some(_) => {
            return launch_error(StatusCode::BAD_REQUEST, "invalid_routing", "routing must be direct or gateway");
        }
    }
    let chosen_profile = if let Some(profile) = request.profile.as_deref() {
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
        match selected_profile(profile, &profiles, supervisor_routed) {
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
    let sessions = match factory_host().list_sessions() {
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
        pending.remove(&root);
        return (
            StatusCode::OK,
            Json(serde_json::json!({"session":existing.name, "attached":true})),
        )
            .into_response();
    }
    if let Some((name, started, profile)) = pending.get(&root) {
        // A start that already ended (a refused supervisor leaves a receipt) no longer holds the project.
        let ended = !sessions.iter().any(|session| &session.name == name && session.is_running)
            && factory_host().recorded_birth(name).is_some();
        if started.elapsed() < Duration::from_secs(90) && !ended {
            return (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({"session":name, "attached":false, "profile":profile})),
            )
                .into_response();
        }
    }
    pending.remove(&root);

    let mut environment = match crate::hub::launch_env::resolve_for_launch(supervisor_cli, Some(&chosen_profile), Some(&project_cas_root), supervisor_routed) {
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
    trace.mark("probe_environment");
    // The daemon and every worker it spawns read this pin, never a later config edit.
    if let Some(routing) = request.routing.as_deref() {
        environment.set.push((cas_mux::gateway::ROUTE_ENV.into(), routing.into()));
    }
    let name = request
        .name
        .unwrap_or_else(|| factory_host().generate_session_name());
    if sessions.iter().any(|session| session.name == name)
        || factory_host().metadata_exists(&name)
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
    let log_path = factory_host().daemon_log_path(&name);
    if let Some(parent) = log_path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return launch_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "launch_failed",
                &error.to_string(),
            );
        }
    }
    // cas-05cee: the supervisor starts with its account's shared links.
    let account_links = crate::hub::launch_env::ensure_account_links(supervisor_cli, &environment);
    for notice in &account_links {
        tracing::info!(session = %name, %notice, "account links before launch");
    }
    let placement = match spawn_factory_daemon(
        &executable,
        &root,
        &name,
        workers,
        supervisor_cli,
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
    pending.insert(root, (name.clone(), Instant::now(), chosen_profile.clone()));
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

pub(super) fn factory_daemon_args(
    root: &std::path::Path,
    name: &str,
    workers: u8,
    cli: cas_mux::SupervisorCli,
) -> Vec<std::ffi::OsString> {
    use std::ffi::OsString;
    vec![
        "factory".into(), "daemon".into(), "--session".into(), name.into(),
        "--cwd".into(), root.as_os_str().to_owned(), "--workers".into(),
        workers.to_string().into(), "--supervisor-cli".into(),
        OsString::from(cli.backend().name()), "--worker-cli".into(),
        OsString::from(cli.backend().name()), "--foreground".into(),
    ]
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
    cli: cas_mux::SupervisorCli,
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
            cli.backend().name(),
        ]);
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
    cli: cas_mux::SupervisorCli,
    environment: &crate::hub::launch_env::LaunchEnvironment,
    log_path: &std::path::Path,
) -> anyhow::Result<String> {
    use crate::bounded_process::Command;
    use std::process::Stdio;
    let args = factory_daemon_args(root, name, workers, cli);
    #[cfg(target_os = "linux")]
    {
        let output = systemd_unit_command(executable, root, name, workers, cli, environment, log_path).output();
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
            factory_host().remove_scope(&scope);
            anyhow::bail!("factory launch barrier did not stop before exec");
        }
        if let Err(error) = factory_host().add_pid(&scope, pid) {
            let _ = child.kill(); let _ = child.wait();
            factory_host().remove_scope(&scope);
            return Err(error.into());
        }
        if unsafe { libc::kill(pid as i32, libc::SIGCONT) } != 0 {
            let error = std::io::Error::last_os_error();
            let _ = child.kill(); let _ = child.wait();
            factory_host().remove_scope(&scope);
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
