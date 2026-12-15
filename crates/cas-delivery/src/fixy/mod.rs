//! Fixy (a client's task-assignment system) in any Cassy project (cas-bab2).
//! The API key is the saved secret `FIXY_API_KEY`: the project's own copy,
//! else the one copy saved for another project, so one paste serves every
//! project. `[fixy]` config maps the project; unset, it is inferred by name.
//! Linked tasks (cas-4c88) write their status, close note and SOW report back.
//! The rest of the integration API (items, notes, attachments, assets and
//! stored chats) is in `resource` (cas-413f).
mod client;
mod resource;
mod sync;
mod writeback;

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::{Map, Value, json};

pub use cas_runtime::config::meta::values::fixy_base_url as base_url;
pub use client::{DEFAULT_BASE_URL, Download, FixyClient, FixyError, Item, Me, Project, Workspace, WorkspaceStatus};
pub use resource::{Child, Created, ItemRef, create_item, edit_item, mime_of, move_item, record_id, replace, resolve, show_item, upload};
pub use sync::{Mapping, SyncReport, resolve_mapping, sync};
pub use writeback::{PushReport, after_task_change, push, queue_report};

use crate::host::Application;
use crate::theme::ops::ThemeFixyHost;
use cas_runtime::config::Config;

pub const KEY_NAME: &str = "FIXY_API_KEY";

/// The project folder: the one holding `.cas`. Its name is `<project>` in
/// `secrets.destination` and the name matched against Fixy projects.
fn project_dir(cas_dir: &Path) -> &Path {
    cas_dir.parent().unwrap_or(cas_dir)
}

pub fn item_workspace(client: &FixyClient, config: &Config, cas_dir: &Path) -> anyhow::Result<String> {
    match config.fixy.as_ref().and_then(|fixy| fixy.workspace.clone()) {
        Some(workspace) => Ok(workspace),
        None => Ok(resolve_mapping(client, config, project_dir(cas_dir))?.workspace),
    }
}

pub fn create_item_workspace(
    client: &FixyClient,
    config: &Config,
    cas_dir: &Path,
    workspace: Option<String>,
    fields: &mut Map<String, Value>,
) -> anyhow::Result<String> {
    match (workspace, fields.contains_key("projectId")) {
        (Some(workspace), _) => Ok(workspace),
        (None, true) => item_workspace(client, config, cas_dir),
        (None, false) => {
            let mapping = resolve_mapping(client, config, project_dir(cas_dir))?;
            fields.insert("projectId".to_owned(), json!(mapping.project));
            Ok(mapping.workspace)
        }
    }
}

fn read_key(path: &Path) -> anyhow::Result<String> {
    let key = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let key = key.trim().to_owned();
    anyhow::ensure!(!key.is_empty(), "{} is empty", path.display());
    Ok(key)
}

/// A client using the saved key.
pub fn client(cas_dir: &Path, config: &Config) -> anyhow::Result<FixyClient> {
    let path = Application.find_saved_secret(cas_dir, project_dir(cas_dir), KEY_NAME)?
        .context("no Fixy key is saved; run `cas fixy connect`")?;
    FixyClient::new(&base_url(config), &read_key(&path)?)
}

#[derive(Debug)]
pub struct Connection {
    pub me: Me,
    pub key_path: PathBuf,
    /// Whether this call saved the key, rather than finding one saved.
    pub saved: bool,
}

/// Check the saved key with `GET /me`. With none saved, check the key
/// `enter` returns and save it where Commander saves this project's
/// secrets; a key Fixy refuses is never saved.
pub fn connect(cas_dir: &Path, config: &Config, enter: impl FnOnce() -> anyhow::Result<String>) -> anyhow::Result<Connection> {
    if let Some(key_path) = Application.find_saved_secret(cas_dir, project_dir(cas_dir), KEY_NAME)? {
        let me = FixyClient::new(&base_url(config), &read_key(&key_path)?)?
            .me()
            .with_context(|| format!("checking the key saved in {}", key_path.display()))?;
        return Ok(Connection { me, key_path, saved: false });
    }
    let key = enter()?;
    let key = key.trim();
    anyhow::ensure!(!key.is_empty(), "no key entered");
    let me = FixyClient::new(&base_url(config), key)?.me().context("checking the key; nothing saved")?;
    let key_path = Application.save_secret(cas_dir, project_dir(cas_dir), KEY_NAME, key)?;
    Ok(Connection { me, key_path, saved: true })
}

/// Write-back internals for `cas`'s Fixy tests, which run through the
/// application's MCP and command paths.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    pub use super::writeback::{FAILED_MARKER, push_at};
}
