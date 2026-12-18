//! Bounded one-shot work routed through the factory light lane.

use std::fs::OpenOptions;
use std::io;
use std::io::Read;
use std::path::Path;
use crate::bounded_process::Command;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use cas_mux::SupervisorCli;
use fs2::FileExt;

pub const DETACHED_WORKER_ARG: &str = "--internal-light-lane-worker";
const LOCK_WAIT: Duration = Duration::from_secs(900);
const JOB_TIMEOUT: Duration = Duration::from_secs(300);
const KILL_GRACE: Duration = Duration::from_secs(10);

pub fn default_model() -> String {
    cas_factory::resolve_lane("light", &cas_factory::CapabilitySnapshot::default())
        .ok()
        .and_then(|route| route.spec.model)
        .unwrap_or_else(|| "gpt-6-luna".to_string())
}

/// MCP tool prefix of the harness the light lane runs on, so a job body can
/// name tools the way that harness sees them (audit D12).
pub fn tool_prefix() -> io::Result<&'static str> {
    let route = cas_factory::resolve_lane("light", &cas_factory::CapabilitySnapshot::default())
        .map_err(|error| io::Error::other(format!("light lane unavailable: {error}")))?;
    Ok(route.spec.cli.backend().capabilities().tool_prefix)
}

fn project_cas_root(cwd: &Path) -> Option<std::path::PathBuf> {
    let resolved = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir().ok().map(|base| base.join(cwd)).unwrap_or_else(|| cwd.to_path_buf())
    };
    resolved
        .ancestors()
        .map(|ancestor| ancestor.join(".cas"))
        .find(|candidate| candidate.is_dir())
        .or_else(|| std::env::var_os("CAS_ROOT").map(std::path::PathBuf::from))
}

fn command(prompt: &str, cwd: &Path) -> io::Result<Command> {
    let route = cas_factory::resolve_lane("light", &cas_factory::CapabilitySnapshot::default())
        .map_err(|error| io::Error::other(format!("light lane unavailable: {error}")))?;
    let model = route
        .spec
        .model
        .ok_or_else(|| io::Error::other("light lane has no model"))?;
    let effort = route
        .spec
        .effort
        .ok_or_else(|| io::Error::other("light lane has no effort"))?;
    let cas_root = project_cas_root(cwd);
    let gateway = cas_mux::gateway::resolve_for_oneshot(cas_root.as_deref(), route.spec.cli.backend().name())
        .map_err(|reason| io::Error::other(format!("light lane refused: {reason}")))?;
    build_command_with(route.spec.cli, &model, effort.as_str(), prompt, cwd, gateway.as_ref())
}

fn build_command_with(
    cli: SupervisorCli,
    model: &str,
    effort: &str,
    prompt: &str,
    cwd: &Path,
    gateway: Option<&cas_mux::gateway::VerifierTransport>,
) -> io::Result<Command> {
    let mut command = match cli {
        SupervisorCli::Codex => {
            let mut command = Command::new("codex");
            // Maintenance jobs need unattended MCP writes. Codex's regular
            // `approval_policy=never` rejects those calls even in workspace-write.
            command.args([
                "exec",
                "--dangerously-bypass-approvals-and-sandbox",
                "--skip-git-repo-check",
            ]);
            command.arg("--model").arg(model);
            command
                .arg("-c")
                .arg(format!("model_reasoning_effort=\"{effort}\""));
            // Job bodies carry their own instructions; repository AGENTS.md
            // can otherwise turn a one-shot extraction into a factory worker.
            command.arg("-c").arg("project_doc_max_bytes=0");
            if let Some(transport) = gateway {
                command.args(transport.codex_provider_args());
                command
                    .env_remove("OPENAI_API_KEY")
                    .env_remove("CODEX_API_KEY")
                    .env_remove("CODEX_ACCESS_TOKEN");
                command.env(cas_pty::gateway_key::CODEX_GATEWAY_KEY_ENV, transport.key());
                command.env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "cassy/light-lane");
            }
            command.arg("-C").arg(cwd).arg("--").arg(prompt);
            command
        }
        SupervisorCli::Claude => {
            let mut command = Command::new("claude");
            command.args(["-p", "--model"]).arg(model);
            command.args([
                "--effort",
                effort,
                "--dangerously-skip-permissions",
            ]);
            if let Some(transport) = gateway {
                for key in [
                    "ANTHROPIC_API_KEY",
                    "CLAUDE_CODE_OAUTH_TOKEN",
                    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
                    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
                ] {
                    command.env_remove(key);
                }
                command.env("ANTHROPIC_BASE_URL", transport.endpoint());
                command.env("ANTHROPIC_AUTH_TOKEN", transport.key());
                command.env("CLAUDE_AGENT_SDK_CLIENT_APP", "cassy/light-lane");
            }
            command.arg("--").arg(prompt);
            command.current_dir(cwd);
            command
        }
        other => {
            return Err(io::Error::other(format!(
                "unsupported light lane harness: {other:?}"
            )));
        }
    };
    command.stdin(Stdio::null());
    for key in [
        "CAS_AGENT_ROLE",
        "CAS_AGENT_NAME",
        "CAS_AGENT_ID",
        "CAS_SESSION_ID",
        "CAS_FACTORY_MODE",
        "CAS_FACTORY_SESSION",
        "CAS_FACTORY_NICE_WORKER",
        "CAS_FACTORY_WORKER_MODEL",
        "CAS_FACTORY_WORKER_EFFORT",
        "CAS_FACTORY_SUPERVISOR_CLI",
        "CAS_SUPERVISOR_NAME",
        "CAS_CLONE_PATH",
    ] {
        command.env_remove(key);
    }
    command.env("CAS_MAINTENANCE_JOB", "1");
    Ok(command)
}

pub fn spawn(prompt: &str, cwd: &Path, log: &Path) -> io::Result<Child> {
    let _ = command(prompt, cwd)?;
    let output = std::fs::File::create(log)?;
    let errors = output.try_clone()?;
    let lock = log
        .parent()
        .ok_or_else(|| io::Error::other("maintenance log has no directory"))?
        .join("lane.lock");
    let mut bounded = Command::new(std::env::current_exe()?);
    bounded
        .arg(DETACHED_WORKER_ARG)
        .arg(lock)
        .arg(cwd)
        .arg(prompt);
    bounded.current_dir(cwd);
    for key in [
        "CAS_AGENT_ROLE",
        "CAS_AGENT_NAME",
        "CAS_AGENT_ID",
        "CAS_SESSION_ID",
        "CAS_FACTORY_MODE",
        "CAS_FACTORY_SESSION",
        "CAS_FACTORY_NICE_WORKER",
        "CAS_FACTORY_WORKER_MODEL",
        "CAS_FACTORY_WORKER_EFFORT",
        "CAS_FACTORY_SUPERVISOR_CLI",
        "CAS_SUPERVISOR_NAME",
        "CAS_CLONE_PATH",
    ] {
        bounded.env_remove(key);
    }
    bounded.env("CAS_MAINTENANCE_JOB", "1");
    #[cfg(unix)]
    {
        // The Stop hook exits immediately; detach the bounded job from the
        // hook process group so harness cleanup cannot cancel it.
        unsafe {
            bounded.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    bounded
        .stdin(Stdio::null())
        .stdout(Stdio::from(output))
        .stderr(Stdio::from(errors))
        .spawn()
}

/// Run the detached maintenance process without relying on GNU `flock` or
/// `timeout`, neither of which ships with macOS. The lock belongs to this
/// process and remains held until the harness exits or its deadline expires.
pub fn run_detached_worker(lock: &Path, cwd: &Path, prompt: &str) -> io::Result<()> {
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock)?;
    let lock_deadline = Instant::now() + LOCK_WAIT;
    loop {
        match lock_file.try_lock_exclusive() {
            Ok(()) => break,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= lock_deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "light-lane lock timed out",
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error),
        }
    }

    let mut harness = command(prompt, cwd)?;
    #[cfg(unix)]
    {
        unsafe {
            harness.pre_exec(|| {
                if libc::setpgid(0, 0) < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    let mut child = harness.spawn()?;
    let deadline = Instant::now() + JOB_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "light-lane harness exited with {status}"
                )))
            };
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            unsafe {
                libc::killpg(child.id() as i32, libc::SIGTERM);
            }
            #[cfg(not(unix))]
            let _ = child.kill();
            let grace_deadline = Instant::now() + KILL_GRACE;
            while Instant::now() < grace_deadline {
                if child.try_wait()?.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            #[cfg(unix)]
            unsafe {
                libc::killpg(child.id() as i32, libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "light-lane harness timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn run(prompt: &str, cwd: &Path, timeout: Duration) -> io::Result<String> {
    let mut child = command(prompt, cwd)?
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + timeout;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "light lane run timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let status = child.wait()?;
    let stdout = stdout_reader
        .join()
        .map_err(|_| io::Error::other("light lane stdout reader panicked"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| io::Error::other("light lane stderr reader panicked"))??;
    if !status.success() {
        return Err(io::Error::other(format!(
            "light lane exited {}: {}",
            status,
            String::from_utf8_lossy(&stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn light_lane_codex_exec_routes_through_gateway_fails_closed_and_keeps_direct_mode() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.remove(cas_mux::gateway::ROUTE_ENV);
        env.remove("CAS_ROOT");

        let project = tempfile::tempdir().unwrap();
        let cas_root = project.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        let key = env.home().join("light.key");
        std::fs::write(&key, "light-lane-gw-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let body = r#"{"data":[{"id":"gpt-6.2-sol"}]}"#;
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let ok = String::from_utf8_lossy(&buf[..n]).contains("Bearer light-lane-gw-key");
                let status = if ok { "200 OK" } else { "401 Unauthorized" };
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
                );
            }
        });

        let write_gw = |enabled: bool, url: &str| {
            std::fs::write(
                cas_root.join("config.toml"),
                format!("[factory.gateway]\nenabled = {enabled}\nendpoint = \"{url}\"\nkey_file = \"{}\"\n", key.display()),
            )
            .unwrap();
        };

        // Gateway enabled + ready: routes through cas_gateway.
        write_gw(true, &endpoint);
        let routed = command("summarize", project.path()).unwrap();
        let args: Vec<String> = routed.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[0], "exec");
        assert!(args.iter().any(|a| a == r#"model_provider="cas_gateway""#), "{args:?}");
        assert!(args.iter().any(|a| a.starts_with("model_providers.cas_gateway=") && a.contains(&format!("{endpoint}/v1"))), "{args:?}");
        let envs: Vec<_> = routed.get_envs().collect();
        assert!(envs.contains(&(OsStr::new(cas_pty::gateway_key::CODEX_GATEWAY_KEY_ENV), Some(OsStr::new("light-lane-gw-key")))));
        assert!(envs.contains(&(OsStr::new("OPENAI_API_KEY"), None)));

        // Gateway enabled + unreachable: fails closed.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        write_gw(true, &format!("http://{closed}"));
        assert!(command("summarize", project.path()).is_err());

        // Negative control: gateway disabled keeps direct codex exec.
        write_gw(false, &endpoint);
        let direct = command("summarize", project.path()).unwrap();
        let direct_args: Vec<String> = direct.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(direct_args[0], "exec");
        assert!(!direct_args.iter().any(|a| a.contains("cas_gateway")), "{direct_args:?}");
        assert!(!direct.get_envs().any(|(k, _)| k == OsStr::new(cas_pty::gateway_key::CODEX_GATEWAY_KEY_ENV)));
    }
}
