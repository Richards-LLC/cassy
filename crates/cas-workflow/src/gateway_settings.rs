//! The machine's effective home gateway settings.
use cas_types::factory_gateway::FactoryGatewayConfig;
use std::path::{Path, PathBuf};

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

/// Whether the user-level dashboard is configured, so the hub is the only usage source.
pub fn quota_on(home: &Path) -> bool {
    dashboard(&cas_mux::gateway::user_settings(home)).is_some()
}

pub fn dashboard(settings: &cas_types::factory_gateway::FactoryGatewayConfig) -> Option<&str> {
    settings.dashboard.as_deref().filter(|url| !url.trim().is_empty())
}

pub fn current_project_cas_root(home: &Path) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let root = crate::store::find_cas_root_ignoring_env(&cwd).ok()?;
    let user_cas = home.join(".cas");
    let is_user = root == user_cas
        || root
            .canonicalize()
            .ok()
            .zip(user_cas.canonicalize().ok())
            .is_some_and(|(a, b)| a == b);
    (!is_user).then_some(root)
}
