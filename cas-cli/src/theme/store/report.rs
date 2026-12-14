//! Reports the current palette to the Cloud account associated with the hub.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::SecondsFormat;
use serde_json::{Value, json};
use url::Url;

use super::{AppliedTheme, ThemeChoice};
use crate::cloud::{CloudConfig, mutation_request};
use crate::hub::{HubRuntimePaths, MachineIdentityStore};

pub(super) fn config_path(hub_root: &Path) -> Option<PathBuf> {
    // The machine hub and its user-level Cloud configuration live together.
    // Explicit hub roots use their own credentials, including disposable hubs.
    if HubRuntimePaths::default_for_user().is_ok_and(|paths| paths.root() == hub_root) {
        CloudConfig::user_config_path()
    } else {
        hub_root.parent().map(|root| root.join("cloud.json"))
    }
}

pub(super) fn dispatch(hub_root: &Path, current: &AppliedTheme) {
    let Some(config_path) = config_path(hub_root).filter(|path| path.is_file()) else {
        return;
    };

    let mut body = match &current.choice {
        ThemeChoice::Colourway(key) => json!({"kind": "colourway", "colourway": key}),
        ThemeChoice::Custom(theme) => {
            // Older local themes can have a name consisting only of spaces.
            let name = if theme.name.trim().is_empty() {
                "Custom"
            } else {
                &theme.name
            };
            json!({"kind": "custom", "name": name, "light": theme.light, "dark": theme.dark})
        }
    };
    body["set_at"] = json!(current.set_at.to_rfc3339_opts(SecondsFormat::AutoSi, true));
    let identity = MachineIdentityStore::new(hub_root);
    let send = move |timeout| {
        if let Err(error) = send_report(&config_path, &identity, body, timeout) {
            tracing::debug!(%error, "could not report current Commander theme");
        }
    };

    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn_blocking(move || send(Duration::from_secs(5)));
    } else {
        // `cas theme revert` is a short-lived command. Let the request finish
        // before exit, with a smaller timeout than the hub and MCP use.
        send(Duration::from_millis(750));
    }
}

fn send_report(
    config_path: &Path,
    identity: &MachineIdentityStore,
    mut body: Value,
    timeout: Duration,
) -> anyhow::Result<()> {
    let config = CloudConfig::load_from(config_path)?;
    let Some(token) = config.token.filter(|token| !token.trim().is_empty()) else {
        return Ok(());
    };
    let mut url = Url::parse(&config.endpoint)?;
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid Cloud endpoint"))?
        .pop_if_empty()
        .extend(["api", "me", "commander-theme"]);
    body["machine_id"] = json!(identity.load_or_create()?.id);

    let authorization = format!("Bearer {token}");
    let request = mutation_request("PUT", url.as_str())
        .timeout(timeout)
        .set("Authorization", &authorization);
    let result = match request.clone().send_json(&body) {
        // Cloud compares set_at atomically. Replaying the same body is safe
        // even if the first attempt stored it before losing the response.
        Err(ureq::Error::Transport(_) | ureq::Error::Status(500..=599, _)) => {
            request.send_json(&body)
        }
        result => result,
    };
    match result {
        // applied:false means a newer or equal report already won.
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(status, _)) => anyhow::bail!("Cloud returned HTTP {status}"),
        Err(ureq::Error::Transport(error)) => {
            anyhow::bail!("Cloud transport error: {:?}", error.kind())
        }
    }
}
