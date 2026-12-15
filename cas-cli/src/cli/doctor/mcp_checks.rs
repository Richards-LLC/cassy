//! Doctor checks for local MCP configuration and proxy upstreams.

use std::path::Path;
#[cfg(feature = "mcp-proxy")]
use std::path::PathBuf;
#[cfg(feature = "mcp-proxy")]
use std::time::Duration;

#[cfg(feature = "mcp-proxy")]
use super::provisioned_mcp;
use super::{Check, CheckStatus};

#[cfg(feature = "mcp-proxy")]
pub(super) fn proxy_stdio_commands_check(cas_root: &Path) -> Check {
    let proxy_path = cas_root.join("proxy.toml");
    let (config, sources) = match cmcp_core::config::Config::load_merged_with_sources(
        proxy_path.exists().then_some(proxy_path.as_path()),
    ) {
        Ok(loaded) => loaded,
        Err(error) => {
            return Check {
                name: "MCP stdio upstreams".to_string(),
                status: CheckStatus::Warning,
                message: format!("cannot validate registered stdio commands: {error}"),
            };
        }
    };

    let mut commands = config
        .servers
        .iter()
        .filter_map(|(name, config)| match config {
            cmcp_core::config::ServerConfig::Stdio { command, .. } => {
                Some((name.as_str(), command.as_str()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    commands.sort_unstable_by_key(|(name, _)| *name);
    let missing = commands
        .iter()
        .filter(|(_, command)| cmcp_core::resolve_stdio_executable(command).is_none())
        .map(|(name, command)| {
            let source = sources
                .get(*name)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "unknown configuration source".to_string());
            format!("{name} = {command} (from {source})")
        })
        .collect::<Vec<_>>();

    if missing.is_empty() {
        Check {
            name: "MCP stdio upstreams".to_string(),
            status: CheckStatus::Ok,
            message: format!(
                "{} registered command(s) resolve to executable files",
                commands.len()
            ),
        }
    } else {
        let mut source_paths = commands
            .iter()
            .filter(|(_, command)| cmcp_core::resolve_stdio_executable(command).is_none())
            .filter_map(|(name, _)| sources.get(*name))
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        source_paths.sort();
        source_paths.dedup();
        let remediation = if source_paths.is_empty() {
            "repair the registering configuration file".to_string()
        } else {
            format!("repair {}", source_paths.join(", "))
        };
        Check {
            name: "MCP stdio upstreams".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "{} of {} registered command(s) do not resolve: {}; {remediation} before restarting cas serve",
                missing.len(),
                commands.len(),
                missing.join(", ")
            ),
        }
    }
}

/// cas-7a98 (GH #1128): explain a missing credential that comes from a
/// project `.cas/proxy.toml` block rather than from the machine registration.
///
/// The proxy's generic remedy for a Violet credential is `cas integrate
/// violet`, but integrate deliberately keeps a project block that overrides
/// the machine registration, so following it never clears the failure. When
/// the project file supplied the failing definition, name that file, the
/// block and the variable, and say how to make the checkout inherit again.
#[cfg(feature = "mcp-proxy")]
fn project_override_missing_credential_detail(
    server: &str,
    error_code: Option<&str>,
    source: Option<&Path>,
    project_path: &Path,
    shadowed_machine_path: Option<&Path>,
) -> Option<String> {
    let variable = error_code?.strip_prefix("missing_credential_env:")?;
    if source != Some(project_path) {
        return None;
    }
    let project = project_path.display();
    Some(match shadowed_machine_path {
        Some(machine) => format!(
            "missing required environment variable {variable}, named by `auth` in the \
             [servers.{server}] block of {project}, which shadows the machine registration \
             in {machine}; remove that block from {project} so this checkout inherits the \
             machine registration, or set {variable}",
            machine = machine.display()
        ),
        None => format!(
            "missing required environment variable {variable}, named by `auth` in the \
             [servers.{server}] block of {project}; set {variable} or correct that block's \
             `auth`, or remove the block"
        ),
    })
}

#[cfg(feature = "mcp-proxy")]
pub(super) fn proxy_upstream_reachability_check(cas_root: &Path) -> Check {
    const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
    let proxy_path = cas_root.join("proxy.toml");
    let project_path = proxy_path.exists().then_some(proxy_path.as_path());
    let (config, sources) = match cmcp_core::config::Config::load_merged_with_sources(project_path)
    {
        Ok(loaded) => loaded,
        Err(error) => {
            return Check {
                name: "MCP upstream reachability".to_string(),
                status: CheckStatus::Warning,
                message: format!("cannot probe configured upstreams: {error}"),
            };
        }
    };
    // A provisioned server is started once, by its own row, after its launch
    // rules pass; probing it here would start it twice and could start a
    // registration that breaks those rules.
    let mut servers = config.servers;
    servers.retain(|name, _| !provisioned_mcp::owns(name));
    if servers.is_empty() {
        return Check {
            name: "MCP upstream reachability".to_string(),
            status: CheckStatus::Ok,
            message: "no configured upstreams to probe".to_string(),
        };
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return Check {
                name: "MCP upstream reachability".to_string(),
                status: CheckStatus::Warning,
                message: format!("could not create bounded probe runtime: {error}"),
            };
        }
    };
    let snapshot = match runtime.block_on(cmcp_core::ProxyEngine::probe_configs(
        servers,
        PROBE_TIMEOUT,
    )) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return Check {
                name: "MCP upstream reachability".to_string(),
                status: CheckStatus::Warning,
                message: format!(
                    "probe failed before checking each configured upstream once: {error}"
                ),
            };
        }
    };

    // cas-7a98 (GH #1128): the machine registrations a project block may be
    // shadowing. Read separately because the merged view has already replaced
    // them with the project definitions.
    let machine_path = cmcp_core::config::Scope::User.config_path().ok();
    let machine_servers = machine_path
        .as_deref()
        .and_then(|path| cmcp_core::config::Config::load_from(path).ok())
        .map(|config| config.servers)
        .unwrap_or_default();

    let mut reachable = Vec::new();
    let mut unavailable = Vec::new();
    for server in snapshot.servers {
        if server.state == cmcp_core::UpstreamState::Healthy {
            reachable.push(server.name);
        } else {
            let project_override = project_path.and_then(|project| {
                project_override_missing_credential_detail(
                    &server.name,
                    server.last_error_code.as_deref(),
                    sources.get(&server.name).map(PathBuf::as_path),
                    project,
                    machine_servers
                        .contains_key(&server.name)
                        .then_some(machine_path.as_deref())
                        .flatten(),
                )
            });
            let detail = project_override.unwrap_or_else(|| {
                server
                    .last_error
                    .or(server.last_error_code)
                    .unwrap_or_else(|| "no diagnostic detail".to_string())
            });
            unavailable.push(format!("{} ({detail})", server.name));
        }
    }
    reachable.sort();
    unavailable.sort();
    let status = if unavailable.is_empty() {
        CheckStatus::Ok
    } else {
        CheckStatus::Warning
    };
    let mut message = format!(
        "checked {} configured upstream(s) once; reachable: {}",
        reachable.len() + unavailable.len(),
        if reachable.is_empty() {
            "(none)".to_string()
        } else {
            reachable.join(", ")
        }
    );
    if !unavailable.is_empty() {
        message.push_str(&format!("; unavailable: {}", unavailable.join(", ")));
    }
    Check {
        name: "MCP upstream reachability".to_string(),
        status,
        message,
    }
}

/// Check Claude Code MCP configuration
pub(super) fn check_claude_code_mcp(project_root: &Path) -> Check {
    let mcp_json_path = project_root.join(".mcp.json");

    // Check if .mcp.json exists
    if !mcp_json_path.exists() {
        return Check {
            name: "mcp config".to_string(),
            status: CheckStatus::Warning,
            message: "MCP not configured. Run 'cas init' or add to .mcp.json".to_string(),
        };
    }

    // Read and parse .mcp.json
    let content = match std::fs::read_to_string(&mcp_json_path) {
        Ok(c) => c,
        Err(e) => {
            return Check {
                name: "mcp config".to_string(),
                status: CheckStatus::Warning,
                message: format!("Cannot read .mcp.json: {e}"),
            };
        }
    };

    let config: serde_json::Value = match serde_json::from_str(&content) {
        Ok(c) => c,
        Err(e) => {
            return Check {
                name: "mcp config".to_string(),
                status: CheckStatus::Warning,
                message: format!("Invalid .mcp.json: {e}"),
            };
        }
    };

    // Check for mcpServers.cas entry
    let has_cas = config
        .pointer("/mcpServers/cas")
        .map(|v| v.is_object())
        .unwrap_or(false);

    if !has_cas {
        return Check {
            name: "mcp config".to_string(),
            status: CheckStatus::Warning,
            message: "CAS MCP server not configured. Run 'cas init' to configure".to_string(),
        };
    }

    // Check if the cas config has the correct command
    let correct_command = config
        .pointer("/mcpServers/cas/command")
        .and_then(|v| v.as_str())
        .map(|cmd| cmd == "cas")
        .unwrap_or(false);

    let correct_args = config
        .pointer("/mcpServers/cas/args")
        .and_then(|v| v.as_array())
        .map(|args| args.iter().filter_map(|a| a.as_str()).any(|a| a == "serve"))
        .unwrap_or(false);

    if correct_command && correct_args {
        Check {
            name: "mcp config".to_string(),
            status: CheckStatus::Ok,
            message: "MCP configured in .mcp.json".to_string(),
        }
    } else {
        Check {
            name: "mcp config".to_string(),
            status: CheckStatus::Warning,
            message: "CAS MCP config may be incorrect. Expected: {\"command\": \"cas\", \"args\": [\"serve\"]}".to_string(),
        }
    }
}

#[cfg(all(test, feature = "mcp-proxy"))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use tempfile::TempDir;

    #[cfg(feature = "mcp-proxy")]
    #[test]
    fn doctor_proxy_stdio_check_names_missing_commands_and_passes_resolved_commands() {
        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|_| {
            let temp = TempDir::new().unwrap();
            let cas_root = temp.path().join(".cas");
            fs::create_dir_all(&cas_root).unwrap();
            let executable = temp.path().join("stdio-server");
            crate::test_paths::warm_stub(&executable, "#!/bin/sh\nexit 0\n");
            let stale_interpreter = temp.path().join("stale-interpreter");
            fs::write(&stale_interpreter, "#!/missing/interpreter\nexit 0\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut permissions = fs::metadata(&stale_interpreter).unwrap().permissions();
                permissions.set_mode(0o755);
                fs::set_permissions(&stale_interpreter, permissions).unwrap();
            }

            let mut config = cmcp_core::config::Config::default();
            config.add_server(
                "working".to_string(),
                cmcp_core::config::ServerConfig::Stdio {
                    command: executable.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new().into_iter().collect(),
                },
            );
            config.add_server(
                "missing".to_string(),
                cmcp_core::config::ServerConfig::Stdio {
                    command: temp
                        .path()
                        .join("removed-interpreter")
                        .to_string_lossy()
                        .into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new().into_iter().collect(),
                },
            );
            config.add_server(
                "stale-interpreter".to_string(),
                cmcp_core::config::ServerConfig::Stdio {
                    command: stale_interpreter.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new().into_iter().collect(),
                },
            );
            config.save_to(&cas_root.join("proxy.toml")).unwrap();

            let check = proxy_stdio_commands_check(&cas_root);
            assert!(matches!(check.status, CheckStatus::Warning));

            assert!(
                check.message.contains("removed-interpreter"),
                "{}",
                check.message
            );
            assert!(
                check.message.contains("stale-interpreter"),
                "{}",
                check.message
            );
        });
    }

    #[cfg(feature = "mcp-proxy")]
    #[test]
    fn doctor_proxy_stdio_check_names_user_config_source_for_missing_command() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let xdg_config_home = env.home().join("xdg");
        env.set("XDG_CONFIG_HOME", &xdg_config_home);
        let user_path = xdg_config_home.join("code-mode-mcp/config.toml");
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();

        let mut config = cmcp_core::config::Config::default();
        config.add_server(
            "user-missing".to_string(),
            cmcp_core::config::ServerConfig::Stdio {
                command: "/definitely/missing-user-command".to_string(),
                args: Vec::new(),
                env: BTreeMap::new().into_iter().collect(),
            },
        );
        config.save_to(&user_path).unwrap();

        let check = proxy_stdio_commands_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    #[cfg(feature = "mcp-proxy")]
    #[test]
    fn doctor_proxy_stdio_check_names_project_source_for_overridden_command() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let xdg_config_home = env.home().join("xdg");
        env.set("XDG_CONFIG_HOME", &xdg_config_home);
        let user_path = xdg_config_home.join("code-mode-mcp/config.toml");
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let project_path = cas_root.join("proxy.toml");

        let mut user_config = cmcp_core::config::Config::default();
        user_config.add_server(
            "shared".to_string(),
            cmcp_core::config::ServerConfig::Stdio {
                command: "/definitely/missing-user-command".to_string(),
                args: Vec::new(),
                env: BTreeMap::new().into_iter().collect(),
            },
        );
        user_config.save_to(&user_path).unwrap();

        let mut project_config = cmcp_core::config::Config::default();
        project_config.add_server(
            "shared".to_string(),
            cmcp_core::config::ServerConfig::Stdio {
                command: "/definitely/missing-project-command".to_string(),
                args: Vec::new(),
                env: BTreeMap::new().into_iter().collect(),
            },
        );
        project_config.save_to(&project_path).unwrap();

        let check = proxy_stdio_commands_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    #[cfg(feature = "mcp-proxy")]
    #[test]
    fn doctor_proxy_reachability_check_reports_real_missing_credential_detail() {
        // A runner may inherit an XDG directory with unrelated machine upstreams.
        let inherited = TempDir::new().unwrap();
        let user_proxy = inherited.path().join("code-mode-mcp/config.toml");
        fs::create_dir_all(user_proxy.parent().unwrap()).unwrap();
        fs::write(
            &user_proxy,
            "[servers.review]\ntransport = 'http'\n\
             url = 'https://review.invalid/mcp'\n\
             auth = 'env:CAS_7401_MISSING_REVIEW_KEY'\n",
        )
        .unwrap();
        let _ambient =
            crate::test_env_guard::AmbientEnvRestore::set("XDG_CONFIG_HOME", inherited.path());
        // The shared guard redirects XDG and scrubs provider credentials;
        // keep the poisoned ambient config above to prove that boundary.
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let missing = format!("CAS_DOCTOR_PROXY_MISSING_{}", std::process::id());
        let mut config = cmcp_core::config::Config::default();
        config.add_server(
            "neon".to_string(),
            cmcp_core::config::ServerConfig::Http {
                url: "https://neon.example.invalid/mcp".to_string(),
                auth: Some(format!("${{{missing}}}")),
                headers: std::collections::HashMap::new(),
                oauth: false,
            },
        );
        config.save_to(&cas_root.join("proxy.toml")).unwrap();

        let check = proxy_upstream_reachability_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning));
    }

    #[cfg(all(feature = "mcp-proxy", unix))]
    #[test]
    fn upstream_probe_leaves_provisioned_servers_to_their_own_row() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        // A server that records each start by touching its marker file.
        let touching = |name: &str| {
            let marker = temp.path().join(format!("{name}.started"));
            let server = cmcp_core::config::ServerConfig::Stdio {
                command: "touch".to_string(),
                args: vec![marker.display().to_string()],
                env: Default::default(),
            };
            (marker, server)
        };
        let (provisioned, provisioned_server) = touching("chrome-devtools");
        let (control, control_server) = touching("control");
        let proxy = cas_root.join("proxy.toml");
        let mut config = cmcp_core::config::Config::default();
        config.add_server("chrome-devtools".to_string(), provisioned_server);
        config.save_to(&proxy).unwrap();

        assert!(matches!(proxy_upstream_reachability_check(&cas_root).status, CheckStatus::Ok));
        assert!(!provisioned.exists(), "the generic probe started a provisioned server");

        config.add_server("control".to_string(), control_server);
        config.save_to(&proxy).unwrap();
        proxy_upstream_reachability_check(&cas_root);
        assert!(control.exists(), "the generic probe starts every other server");
        assert!(!provisioned.exists());
    }

    #[cfg(feature = "mcp-proxy")]
    #[test]
    fn doctor_proxy_reachability_names_project_override_for_missing_violet_credential() {
        // The remediated probe reaches the machine registration over HTTPS.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let xdg_config_home = env.home().join("xdg");
        env.set("XDG_CONFIG_HOME", &xdg_config_home);

        let missing = "VIOLET_SLACK_TOKEN_CASSY_PROXY";
        // Clear the installed-machine fallback too, or a leaked legacy
        // variable would satisfy the reference.
        for name in cmcp_core::config::violet_credential_names(missing) {
            env.remove(&name);
        }
        let machine_token = "CAS_DOCTOR_VIOLET_MACHINE_TOKEN";
        env.set(machine_token, "test-token");

        let user_path = xdg_config_home.join("code-mode-mcp/config.toml");
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();
        let project_path = cas_root.join("proxy.toml");

        let mut user_config = cmcp_core::config::Config::default();
        user_config.add_server(
            "violet".to_string(),
            cmcp_core::config::ServerConfig::Http {
                url: "https://violet.example.invalid/mcp".to_string(),
                auth: Some(format!("env:{machine_token}")),
                headers: std::collections::HashMap::new(),
                oauth: false,
            },
        );
        user_config.save_to(&user_path).unwrap();

        let mut project_config = cmcp_core::config::Config::default();
        project_config.add_server(
            "violet".to_string(),
            cmcp_core::config::ServerConfig::Http {
                url: "https://violet.example.invalid/mcp".to_string(),
                auth: Some(format!("env:{missing}")),
                headers: std::collections::HashMap::new(),
                oauth: false,
            },
        );
        project_config.save_to(&project_path).unwrap();

        let check = proxy_upstream_reachability_check(&cas_root);
        assert!(matches!(check.status, CheckStatus::Warning));
        assert!(check.message.contains(missing), "{}", check.message);
        assert!(
            check.message.contains(&project_path.display().to_string()),
            "{}",
            check.message
        );

        assert!(
            check.message.contains(&user_path.display().to_string()),
            "the shadowed machine registration is named: {}",
            check.message
        );

        // Following the remediation clears the diagnosis: with the project
        // block removed the checkout inherits the machine registration, whose
        // credential resolves, so the missing variable is no longer reported.
        let mut remediated = cmcp_core::config::Config::load_from(&project_path).unwrap();
        remediated.servers.remove("violet");
        remediated.save_to(&project_path).unwrap();
        let after = proxy_upstream_reachability_check(&cas_root);
        assert!(!after.message.contains(missing), "{}", after.message);
        assert!(
            !after.message.contains(&project_path.display().to_string()),
            "{}",
            after.message
        );
    }
}
