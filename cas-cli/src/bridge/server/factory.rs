use anyhow::{Context, Result};

use super::{BridgeServerHooks, BridgeServerHost};
use crate::bridge::server::http::{error_response, json_response};
use crate::bridge::server::types::{StartFactoryRequest, StartFactoryResponse};

pub(crate) fn handle_factory_start(
    start: StartFactoryRequest,
    cors_allow_origin: Option<&str>,
) -> Result<tiny_http::Response<std::io::Cursor<Vec<u8>>>> {
    use cas_runtime::bounded_process::Command;
    use std::process::Stdio;

    let project_dir = std::path::PathBuf::from(start.project_dir.clone());
    if !project_dir.exists() || !project_dir.is_dir() {
        return Ok(error_response(
            tiny_http::StatusCode(400),
            "invalid_project_dir",
            "project_dir must be an existing directory",
            cors_allow_origin,
        ));
    }

    // Default behavior: reuse an existing attachable session for this project if present.
    if start.reuse_existing {
        if let Ok(Some(existing)) =
            BridgeServerHost::find_session_for_project(&project_dir.to_string_lossy())
        {
            if existing.can_attach() {
                let sj = crate::bridge::server::types::session_json(&existing);
                return Ok(json_response(
                    tiny_http::StatusCode(200),
                    &StartFactoryResponse {
                        schema_version: 1,
                        started: false,
                        reused_existing: true,
                        session: sj,
                    },
                    cors_allow_origin,
                ));
            }
        }
    }

    // Ensure Cassy is initialized in the project (create ./project/.cas if missing).
    if !project_dir.join(".cas").exists() {
        let exe = std::env::current_exe()?;
        let status = Command::new(&exe)
            .arg("--json")
            .arg("init")
            .arg("--yes")
            .current_dir(&project_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| "Failed to run cas init")?;
        if !status.success() {
            return Ok(error_response(
                tiny_http::StatusCode(500),
                "init_failed",
                "cas init failed for project_dir",
                cors_allow_origin,
            ));
        }
    }

    let workers = start.workers.unwrap_or(0).min(6);
    let session_name = start
        .name
        .clone()
        .unwrap_or_else(|| BridgeServerHost::generate_session_name(&project_dir.to_string_lossy()));

    // Spawn the internal daemon command as a detached child process.
    // We use .spawn() (not .status()) because the daemon is long-running.
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(&exe);
    cmd.args(build_factory_daemon_args(
        &start,
        &session_name,
        &project_dir,
        workers,
    ))
    .current_dir(&project_dir)
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    let _child = cmd
        .spawn()
        .with_context(|| "Failed to spawn factory daemon")?;

    // Wait briefly for session metadata + socket to appear.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut found = None;
    while std::time::Instant::now() < deadline {
        if let Ok(Some(s)) = BridgeServerHost::find_session(&session_name) {
            if s.socket_exists && s.is_running {
                found = Some(s);
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let Some(s) = found else {
        return Ok(error_response(
            tiny_http::StatusCode(504),
            "factory_start_timeout",
            "Timed out waiting for factory session to start",
            cors_allow_origin,
        ));
    };

    Ok(json_response(
        tiny_http::StatusCode(200),
        &StartFactoryResponse {
            schema_version: 1,
            started: true,
            reused_existing: false,
            session: crate::bridge::server::types::session_json(&s),
        },
        cors_allow_origin,
    ))
}

fn build_factory_daemon_args(
    start: &StartFactoryRequest,
    session_name: &str,
    project_dir: &std::path::Path,
    workers: u8,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "factory".into(),
        "daemon".into(),
        "--session".into(),
        session_name.into(),
        "--cwd".into(),
        project_dir.as_os_str().to_os_string(),
        "--workers".into(),
        workers.to_string().into(),
    ];
    // cas-ef1d: omit --supervisor-cli when unspecified so `cas factory daemon`
    // inherits user/project [llm.supervisor] and [factory.supervisor] config
    // instead of treating a synthetic default as an explicit Claude override.
    if let Some(supervisor_cli) = start
        .supervisor_cli
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--supervisor-cli".into());
        args.push(supervisor_cli.into());
    }
    if let Some(cli) = start.worker_cli.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--worker-cli".into());
        args.push(cli.into());
    }
    if start.no_worktrees {
        args.push("--no-worktrees".into());
    }
    if let Some(root) = start.worktree_root.as_ref().filter(|s| !s.is_empty()) {
        args.push("--worktree-root".into());
        args.push(root.into());
    }
    if start.notify {
        args.push("--notify".into());
    }
    if start.tabbed {
        args.push("--tabbed".into());
    }
    if start.record {
        args.push("--record".into());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(supervisor_cli: Option<&str>) -> StartFactoryRequest {
        StartFactoryRequest {
            project_dir: "/tmp/project".to_string(),
            workers: Some(0),
            name: Some("test-session".to_string()),
            supervisor_cli: supervisor_cli.map(str::to_string),
            worker_cli: None,
            no_worktrees: false,
            worktree_root: None,
            notify: false,
            tabbed: false,
            record: false,
            reuse_existing: false,
        }
    }

    #[test]
    fn factory_start_omits_supervisor_cli_when_unspecified_cas_ef1d() {
        for omitted in [None, Some(""), Some("   ")] {
            let args = build_factory_daemon_args(
                &req(omitted),
                "test-session",
                std::path::Path::new("/tmp/project"),
                0,
            );
            assert!(
                !args.iter().any(|arg| arg == "--supervisor-cli"),
                "omitted supervisor_cli ({omitted:?}) must not emit --supervisor-cli: {args:?}"
            );
        }

        for explicit in ["claude", "codex"] {
            let args = build_factory_daemon_args(
                &req(Some(explicit)),
                "test-session",
                std::path::Path::new("/tmp/project"),
                0,
            );
            assert!(!args.iter().any(|arg| arg == "--worker-cli"));
            let idx = args
                .iter()
                .position(|arg| arg == "--supervisor-cli")
                .expect("explicit supervisor_cli must emit --supervisor-cli");
            assert_eq!(args.get(idx + 1).and_then(|s| s.to_str()), Some(explicit));
        }
    }
}
