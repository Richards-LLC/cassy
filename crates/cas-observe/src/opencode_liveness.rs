//! One worker's OpenCode session, from the plugin's CAS-side projection.

use cas_mux::{
    OpenCodeLivenessVerdict, OpenCodeSessionState, load_opencode_session_state,
    opencode_plugin_path, opencode_session_state_path, opencode_session_transcript_path,
};
use std::path::{Path, PathBuf};

/// Plugin signals are authoritative only for this bounded interval. After
/// expiry, a live process is reported as process evidence rather than as a
/// stale session claim.
pub const OPENCODE_SIGNAL_TTL_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeObservation {
    pub state: OpenCodeSessionState,
    pub verdict: OpenCodeLivenessVerdict,
}

/// Read one worker's CAS↔OpenCode projection. A missing or invalid mapping is
/// deliberately distinguishable from a Claude/Codex transcript miss.
pub fn observe(
    cas_root: &Path,
    cas_session_id: &str,
    now_ms: u64,
    process_alive: bool,
) -> Option<OpenCodeObservation> {
    if !valid_cas_session_key(cas_session_id) {
        return None;
    }
    let path = opencode_session_state_path(cas_root, cas_session_id);
    let state = load_opencode_session_state(&path).ok()?;
    if state.schema_version != cas_mux::OPENCODE_STATE_SCHEMA_VERSION
        || state.cas_session_id != cas_session_id
    {
        return None;
    }
    let verdict = state.liveness_verdict(now_ms, OPENCODE_SIGNAL_TTL_MS, process_alive);
    Some(OpenCodeObservation { state, verdict })
}

/// The transcript the plugin keeps for one session, once it exists.
pub fn transcript_path(cas_root: &Path, cas_session_id: &str) -> Option<PathBuf> {
    valid_cas_session_key(cas_session_id)
        .then(|| opencode_session_transcript_path(cas_root, cas_session_id))
        .filter(|path| path.is_file())
}

pub fn active_tool(observation: &OpenCodeObservation) -> bool {
    observation.state.active_tool.is_some()
}

/// How much of OpenCode's shared, append-only log is searched for a refusal.
const LOG_WINDOW: u64 = 4 * 1024 * 1024;

/// Why a worker has no plugin projection, in OpenCode's own words. The plugin
/// writes its state as it loads, so a live worker without one has no plugin:
/// nothing records its activity and the Slack rule is not enforced.
pub fn plugin_not_loaded_reason(
    cas_root: &Path,
    cas_session_id: &str,
    account_dir: Option<&str>,
) -> String {
    let log = opencode_log_path(account_dir);
    let refusal = log
        .as_deref()
        .and_then(|log| crate::worker_liveness::read_jsonl_tail(log, LOG_WINDOW))
        .and_then(|(_, text)| last_plugin_refusal(&text, cas_root, cas_session_id));
    let why = refusal.unwrap_or_else(|| match log {
        Some(log) => format!("no plugin error found in {}", log.display()),
        None => "OpenCode's log folder is unknown".to_string(),
    });
    format!("OpenCode plugin not loaded, so activity is not recorded and the Slack rule is off: {why}")
}

fn opencode_log_path(account_dir: Option<&str>) -> Option<PathBuf> {
    let selected = std::env::var(cas_pty::opencode::ACCOUNT_ROOT_ENV).ok().filter(|root| !root.is_empty());
    let data = match account_dir.or(selected.as_deref()) {
        Some(account) => cas_pty::opencode::account_root_env(account, None, None)
            .ok()?
            .into_iter()
            .find_map(|(key, value)| (key == "XDG_DATA_HOME").then(|| PathBuf::from(value)))?,
        None => std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".local/share")))?,
    };
    Some(data.join("opencode/log/opencode.log"))
}

/// OpenCode names the plugin folder when it cannot load the module, and only
/// the plugin's own message, which carries the Cassy session, when setup throws.
/// The folder is shared, so a refusal of an earlier plugin version is skipped.
fn last_plugin_refusal(log: &str, cas_root: &Path, cas_session_id: &str) -> Option<String> {
    let folder = opencode_plugin_path(cas_root).display().to_string();
    let session = format!("Cassy session {cas_session_id}:");
    let installed = std::fs::metadata(opencode_plugin_path(cas_root).join("index.mjs"))
        .and_then(|metadata| metadata.modified())
        .ok()
        .map(chrono::DateTime::<chrono::Utc>::from);
    log.lines().rev().find_map(|line| {
        let (head, detail) = line.split_once(" message=")?;
        let at = head.strip_prefix("timestamp=")?.split(' ').next()?;
        let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
        let ours = detail.contains(&session)
            || (detail.contains(&folder) && installed.is_none_or(|installed| at >= installed));
        let warned = head.contains("level=WARN") || head.contains("level=ERROR");
        (ours && warned).then(|| {
            let detail = detail.split(" http.span=").next().unwrap_or(detail);
            detail.chars().take(600).collect()
        })
    })
}

fn valid_cas_session_key(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines OpenCode 2.6.7 wrote for a 1.x-shaped plugin and for a launch
    /// without the session id, with the scratch paths replaced.
    #[test]
    fn an_unloaded_plugin_is_reported_with_opencodes_own_reason() {
        let account = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let plugin = opencode_plugin_path(root.path());
        let log = account.path().join("data/opencode/log/opencode.log");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        let module = format!(
            r#""failed to load plugin" target={} ref=err_9e145d9d cause="Cause([Fail(PluginModule.LoadError: Plugin must export a default definition with an id and an effect or setup function.)])""#,
            plugin.display()
        );
        let setup = r#""failed to load plugin" plugin.id=cassy cause="Cause([Die(Error: Cassy session opencode-noenv: CAS_SESSION_ID and CAS_OPENCODE_SESSION_ID must both be set)])""#;
        std::fs::write(&log, format!(
            "timestamp=2026-12-23T00:35:51.643Z level=WARN run=16530f8e message={module} http.span=67 role=server\n\
             timestamp=2026-12-23T00:35:59.875Z level=WARN run=97a5acc0 message={setup} http.span=306 role=server\n"
        )).unwrap();
        let reason = |session| plugin_not_loaded_reason(root.path(), session, account.path().to_str());

        assert!(reason("opencode-noenv").ends_with(setup));
        assert!(reason("opencode-other").ends_with(&module));

        // The plugin installed after those lines is not the one they refused.
        cas_mux::persist_opencode_plugin(&plugin).unwrap();
        filetime::set_file_mtime(plugin.join("index.mjs"), filetime::FileTime::from_unix_time(1_800_000_000, 0)).unwrap();
        assert!(!reason("opencode-other").ends_with(&module));
    }
}
