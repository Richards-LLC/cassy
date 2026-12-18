//! The rest of the integration API on one shape: an item
//! (`workspaces/W/items/I`) and its child collections, each listed, read,
//! created, edited and deleted the same way. Item edits and moves send
//! `expectedVersion` from the last read, kept in `.cas/fixy-read.json`. An
//! item create whose outcome is unknown is kept in `.cas/fixy-creates.json`
//! until a repeat of it finds the item or proves there is none.
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::Path;

use anyhow::Context;
use cas_store::TaskStore;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{FixyClient, FixyError};

const READ_FILE: &str = "fixy-read.json";
const CREATES_FILE: &str = "fixy-creates.json";
/// Fixy's upload limit.
const MAX_UPLOAD: usize = 10 * 1024 * 1024;
/// Look this far before an uncertain create for the item it made.
const OVERLAP: chrono::Duration = chrono::Duration::minutes(5);

/// One Fixy item. A task's `external_ref` `fixy:<workspace>/<item>` names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRef {
    pub workspace: String,
    pub item: String,
}

/// An item's child collections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Child {
    Notes,
    Attachments,
    Assets,
    Chats,
}

impl Child {
    fn segment(self) -> &'static str {
        match self {
            Self::Notes => "notes",
            Self::Attachments => "attachments",
            Self::Assets => "assets",
            Self::Chats => "assistant-chats",
        }
    }
}

impl ItemRef {
    /// `fixy:<workspace>/<item>`, or `<workspace>/<item>`.
    pub fn parse(reference: &str) -> Option<Self> {
        let (workspace, item) = reference.strip_prefix("fixy:").unwrap_or(reference).split_once('/')?;
        (!workspace.is_empty() && !item.is_empty() && !item.contains('/'))
            .then(|| Self { workspace: workspace.to_owned(), item: item.to_owned() })
    }

    pub fn link(&self) -> String {
        format!("fixy:{}/{}", self.workspace, self.item)
    }

    pub fn path(&self) -> Vec<&str> {
        vec!["workspaces", self.workspace.as_str(), "items", self.item.as_str()]
    }

    /// The `child` collection, or its record `id`.
    pub fn child<'a>(&'a self, child: Child, id: Option<&'a str>) -> Vec<&'a str> {
        let mut path = self.path();
        path.push(child.segment());
        path.extend(id);
        path
    }
}

/// `reference` names a task linked to Fixy, `fixy:<workspace>/<item>`,
/// `<workspace>/<item>`, or an item in `workspace()`.
pub fn resolve(
    store: impl FnOnce() -> anyhow::Result<std::sync::Arc<dyn TaskStore>>,
    reference: &str,
    workspace: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<ItemRef> {
    if let Some(item) = ItemRef::parse(reference) {
        return Ok(item);
    }
    if let Ok(task) = store()?.get(reference) {
        return task
            .external_ref
            .as_deref()
            .filter(|link| link.starts_with("fixy:"))
            .and_then(ItemRef::parse)
            .with_context(|| format!("task {reference} is not linked to a Fixy item"));
    }
    Ok(ItemRef { workspace: workspace()?, item: reference.to_owned() })
}

/// A record's `id`, a string or a number.
pub fn record_id(record: &Value) -> anyhow::Result<String> {
    match &record["id"] {
        Value::String(id) => Ok(id.clone()),
        Value::Number(id) => Ok(id.to_string()),
        _ => anyhow::bail!("Fixy sent a record without an id"),
    }
}

pub(super) fn load<T: DeserializeOwned + Default>(cas_dir: &Path, file: &str) -> T {
    std::fs::read(cas_dir.join(file)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

pub(super) fn save<T: Serialize>(cas_dir: &Path, file: &str, value: &T) -> anyhow::Result<()> {
    let path = cas_dir.join(file);
    let temp = cas_dir.join(format!("{file}.{}.tmp", std::process::id()));
    std::fs::write(&temp, serde_json::to_vec_pretty(value)?).with_context(|| format!("writing {}", temp.display()))?;
    std::fs::rename(&temp, &path).with_context(|| format!("writing {}", path.display()))
}

fn lock_item_state(cas_dir: &Path) -> anyhow::Result<File> {
    let path = cas_dir.join("fixy-items.lock");
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    fs2::FileExt::lock_exclusive(&lock).with_context(|| format!("locking {}", path.display()))?;
    Ok(lock)
}

/// Keep the version of `item` that Fixy just sent; none sent forgets it, so
/// the next edit reads first.
fn remember(cas_dir: &Path, item: &ItemRef, value: &Value) -> anyhow::Result<()> {
    let mut read: BTreeMap<String, u64> = load(cas_dir, READ_FILE);
    match value["version"].as_u64() {
        Some(version) => read.insert(item.link(), version),
        None => read.remove(&item.link()),
    };
    save(cas_dir, READ_FILE, &read)
}

/// The full item, with its notes, attachments, assets and chats.
pub fn show_item(client: &FixyClient, cas_dir: &Path, item: &ItemRef) -> anyhow::Result<Value> {
    let _lock = lock_item_state(cas_dir)?;
    read_item(client, cas_dir, item)
}

fn read_item(client: &FixyClient, cas_dir: &Path, item: &ItemRef) -> anyhow::Result<Value> {
    let value = client.get(&item.path())?;
    remember(cas_dir, item, &value)?;
    Ok(value)
}

/// PATCH `fields` onto the item.
pub fn edit_item(client: &FixyClient, cas_dir: &Path, item: &ItemRef, fields: Map<String, Value>) -> anyhow::Result<Value> {
    let value = versioned(client, cas_dir, item, "PATCH", &item.path(), fields)?;
    Ok(json!({"id": item.item, "version": value["version"]}))
}

/// Move the item in an assignee's queue: `position` and optional `anchorId`
/// and `assignee`.
pub fn move_item(client: &FixyClient, cas_dir: &Path, item: &ItemRef, body: Map<String, Value>) -> anyhow::Result<Value> {
    let mut path = item.path();
    path.push("move");
    versioned(client, cas_dir, item, "POST", &path, body)
}

/// Write with `expectedVersion` from the last read, reading first when the
/// item was never read. A 409 keeps the stale version, so repeating the
/// write fails again until the item is read.
fn versioned(
    client: &FixyClient,
    cas_dir: &Path,
    item: &ItemRef,
    method: &str,
    path: &[&str],
    mut body: Map<String, Value>,
) -> anyhow::Result<Value> {
    let _lock = lock_item_state(cas_dir)?;
    if !body.contains_key("expectedVersion") {
        let read: BTreeMap<String, u64> = load(cas_dir, READ_FILE);
        let version = match read.get(&item.link()) {
            Some(version) => *version,
            None => read_item(client, cas_dir, item)?["version"].as_u64().context("Fixy sent no item version")?,
        };
        body.insert("expectedVersion".to_owned(), json!(version));
    }
    let version = body["expectedVersion"].clone();
    match client.write(method, path, &Value::Object(body)) {
        Ok(value) => {
            remember(cas_dir, item, &value)?;
            Ok(value)
        }
        Err(FixyError::Conflict) => Err(anyhow::Error::new(FixyError::Conflict).context(format!(
            "Fixy item {} changed since you read it (version {version}); run `cas fixy item show {}` to see the change, then repeat the edit",
            item.item,
            item.link()
        ))),
        Err(error) => Err(error.into()),
    }
}

/// A create sent whose outcome is unknown.
#[derive(Debug, Serialize, Deserialize)]
struct Pending {
    workspace: String,
    project: String,
    title: String,
    at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct Created {
    pub item: ItemRef,
    pub value: Value,
    /// An earlier uncertain create made it; nothing was created now.
    pub found: bool,
}

/// Create an item in `workspace` from `fields` (`projectId`, `title`,
/// `description`, ...). With `task`, the task's title and description fill
/// what `fields` leaves out, the key's owner is the default assignee and the
/// task's `external_ref` links the item, so `cas fixy sync` keeps updating
/// that task instead of adding one or reporting it unassigned. POST is not
/// idempotent: a create whose outcome is unknown is recorded, and the next
/// create of that title in that project links the item it made, if Fixy
/// has it, instead of making a second.
pub fn create_item(
    client: &FixyClient,
    store: &dyn TaskStore,
    cas_dir: &Path,
    workspace: &str,
    task: Option<&str>,
    mut fields: Map<String, Value>,
) -> anyhow::Result<Created> {
    let _lock = lock_item_state(cas_dir)?;
    let task = task.map(|id| store.get(id)).transpose()?;
    if let Some(task) = &task {
        if let Some(link) = task.external_ref.as_deref().filter(|link| link.starts_with("fixy:")) {
            anyhow::bail!("task {} is already linked to {link}", task.id);
        }
        fields.entry("title").or_insert_with(|| json!(task.title));
        fields.entry("description").or_insert_with(|| json!(task.description));
        if !fields.contains_key("assignee") {
            fields.insert("assignee".to_owned(), json!(client.me()?.uid));
        }
    }
    let project = fields.get("projectId").and_then(Value::as_str).context("name the Fixy project: projectId")?.to_owned();
    let title = fields.get("title").and_then(Value::as_str).context("an item needs a title")?.to_owned();

    let mut pending: Vec<Pending> = load(cas_dir, CREATES_FILE);
    let earlier = pending.iter().position(|p| p.workspace == workspace && p.project == project && p.title == title);
    let found = match earlier {
        Some(index) => made_by(client, &pending[index])?,
        None => None,
    };
    pending.retain(|p| !(p.workspace == workspace && p.project == project && p.title == title));
    let retry = "the create is recorded: run the same create again; it links the item if Fixy made it and creates it only if not";
    let (value, found) = match found {
        Some(value) => (value, true),
        None => {
            pending.push(Pending { workspace: workspace.to_owned(), project, title, at: Utc::now() });
            save(cas_dir, CREATES_FILE, &pending)?;
            match client.write("POST", &["workspaces", workspace, "items"], &Value::Object(fields)) {
                Ok(value) => (value, false),
                Err(error @ (FixyError::Uncertain { .. } | FixyError::Decode(_))) => {
                    return Err(anyhow::Error::new(error).context(retry));
                }
                Err(error) => {
                    pending.pop();
                    save(cas_dir, CREATES_FILE, &pending)?;
                    return Err(error.into());
                }
            }
        }
    };
    let item = ItemRef { workspace: workspace.to_owned(), item: record_id(&value).context(retry)? };
    if let Some(task) = task {
        let link_error = || format!("Fixy item {} was created; link it to {} by hand", item.link(), task.id);
        let current = store.get(&task.id).with_context(link_error)?;
        anyhow::ensure!(current.external_ref == task.external_ref, "{} (task's external reference changed)", link_error());
        let mut linked = current.clone();
        linked.external_ref = Some(item.link());
        store.update_if_current(&linked, &current).with_context(link_error)?;
    }
    remember(cas_dir, &item, &value)?;
    if !found {
        pending.pop();
    }
    save(cas_dir, CREATES_FILE, &pending)?;
    Ok(Created { item, value, found })
}

/// The item an uncertain create made: one of that title in that project
/// created since. Several are refused, so none is linked by guess.
fn made_by(client: &FixyClient, pending: &Pending) -> anyhow::Result<Option<Value>> {
    let since = pending.at - OVERLAP;
    let query = [("projectId", pending.project.clone()), ("updatedAfter", since.to_rfc3339_opts(SecondsFormat::Millis, true))];
    let mut made: Vec<Value> = client
        .list(&["workspaces", pending.workspace.as_str(), "items"], &query)?
        .into_iter()
        .filter(|item| item["title"].as_str() == Some(pending.title.as_str()))
        .filter(|item| item["createdAt"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()).is_none_or(|at| at >= since))
        .collect();
    match made.len() {
        0 | 1 => Ok(made.pop()),
        _ => anyhow::bail!(
            "several Fixy items titled {:?} were made since the uncertain create ({}); delete the extras, then link one with `cas fixy item show`",
            pending.title,
            made.iter().filter_map(|item| record_id(item).ok()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Upload `bytes` as `name` and register it as a new attachment.
pub fn upload(client: &FixyClient, item: &ItemRef, name: &str, mime: &str, bytes: &[u8]) -> anyhow::Result<Value> {
    let file_path = store_file(client, item, name, mime, bytes)?;
    let body = json!({"fileName": name, "fileUrl": file_path, "fileSize": bytes.len(), "mimeType": mime});
    Ok(client.write("POST", &item.child(Child::Attachments, None), &body)?)
}

/// Upload `bytes` and point attachment `id` at them; its name stays.
pub fn replace(client: &FixyClient, item: &ItemRef, id: &str, name: &str, mime: &str, bytes: &[u8]) -> anyhow::Result<Value> {
    let file_path = store_file(client, item, name, mime, bytes)?;
    let body = json!({"fileUrl": file_path, "fileSize": bytes.len(), "mimeType": mime});
    Ok(client.write("PATCH", &item.child(Child::Attachments, Some(id)), &body)?)
}

/// Ask for an upload URL and PUT the bytes; the URL expires, so a refused
/// one is replaced once. Returns the stored file's path for registration.
fn store_file(client: &FixyClient, item: &ItemRef, name: &str, mime: &str, bytes: &[u8]) -> anyhow::Result<String> {
    anyhow::ensure!(!bytes.is_empty() && bytes.len() <= MAX_UPLOAD, "an upload must be 1 byte to 10 MiB, this is {} bytes", bytes.len());
    let mut path = item.child(Child::Attachments, None);
    path.push("upload-url");
    let mut attempt = 0;
    loop {
        attempt += 1;
        let grant = match client.write("POST", &path, &json!({"fileName": name, "mimeType": mime, "fileSize": bytes.len()})) {
            Err(FixyError::Status { status: 400, body }) if body.contains("is not allowed for context") => anyhow::bail!(
                "Fixy refused {name} ({mime}) with HTTP 400: attachments take only PDF, Word, JPEG, PNG, WebP, ICO, text, JSON, CSV and XML files, \
                 so video, zip and other types are refused. Host the file elsewhere and attach its https link as a url asset: \
                 cas fixy asset create <item> --set kind=url --set storageKey=<https URL>"
            ),
            grant => grant?,
        };
        let url = grant["uploadUrl"].as_str().context("Fixy sent no uploadUrl")?;
        let file_path = grant["filePath"].as_str().context("Fixy sent no filePath")?;
        match client.put_upload(url, mime, bytes) {
            Ok(()) => return Ok(file_path.to_owned()),
            Err(FixyError::UploadRejected(_)) if attempt < 2 => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// The MIME type for a file Fixy accepts, by extension.
pub fn mime_of(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "txt" | "md" => "text/plain",
        "json" => "application/json",
        "csv" => "text/csv",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}
