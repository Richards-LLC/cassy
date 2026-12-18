//! `cas fixy` — Fixy tickets assigned to you as Cassy tasks (cas-bab2),
//! their status, close note and SOW report written back (cas-4c88), and the
//! rest of the integration API: items and their notes, attachments, assets
//! and stored chats (cas-413f).
use std::io::{ErrorKind, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::Subcommand;
use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::fixy::{Child, Download, FixyClient, ItemRef};

#[derive(Debug, Clone, Subcommand)]
pub enum FixyCommands {
    /// Check the saved Fixy API key; with none saved, read one from a
    /// hidden prompt or stdin, check it and save it as a secret
    Connect,
    /// List the Fixy workspaces and projects the key can reach
    Workspaces,
    /// Write linked tasks' status changes, close notes and queued reports to
    /// Fixy, then create or update a task for each Fixy item assigned to you
    /// in this project's Fixy project, except Done items; a Draft item's task
    /// is held out of ready
    Sync,
    /// Attach a SOW delivery report PDF to the Fixy item a task is linked to,
    /// replacing an attachment of the same name; a failure retries on the
    /// next sync
    Attach {
        /// The linked Cassy task
        task: String,
        /// The report PDF
        file: PathBuf,
    },
    /// Fixy items (tickets): list, show, create, edit, move or delete
    #[command(subcommand)]
    Item(ItemCommands),
    /// An item's notes, shown as comments in Fixy
    #[command(subcommand)]
    Note(RecordCommands),
    /// An item's attachments, and their files: upload, download, replace, rename
    #[command(subcommand)]
    Attachment(AttachmentCommands),
    /// An item's assets (kind text, audio, image or url)
    #[command(subcommand)]
    Asset(RecordCommands),
    /// An item's stored assistant chat messages; nothing runs the assistant
    #[command(subcommand)]
    Chat(RecordCommands),
}

// ITEM in every command below: a task linked to Fixy, fixy:<workspace>/<item>,
// <workspace>/<item>, or an item id in this project's Fixy workspace.

#[derive(Debug, Clone, Subcommand)]
pub enum ItemCommands {
    /// List items. JSON defaults to this project and omits descriptions. Use --full for complete workspace rows.
    List {
        /// Workspace uid; default: this project's
        #[arg(long)]
        workspace: Option<String>,
        /// NAME=VALUE: projectId, status, assignee, search or updatedAfter
        #[arg(long)]
        filter: Vec<String>,
    },
    /// Show an item with its notes, attachments, assets and chats
    Show {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
    },
    /// Create an item: title, description and projectId (default: this
    /// project's), or those of --task, which is then linked to it
    Create {
        /// The Cassy task the item is for; linked to it, so sync updates it
        #[arg(long)]
        task: Option<String>,
        /// Workspace uid; default: this project's
        #[arg(long)]
        workspace: Option<String>,
        /// FIELD=VALUE, or FIELD:=JSON for numbers, lists and null
        #[arg(long)]
        set: Vec<String>,
    },
    /// Edit an item's fields; refused if it changed since you last read it
    Edit {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        /// FIELD=VALUE, or FIELD:=JSON for numbers, lists and null
        #[arg(long, required = true)]
        set: Vec<String>,
    },
    /// Move an item in an assignee's queue
    Move {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        #[arg(long, value_parser = ["first", "last", "before", "after"])]
        position: String,
        /// The item to go before or after
        #[arg(long)]
        anchor: Option<String>,
        /// The queue's assignee: a user id, or none to unassign
        #[arg(long)]
        assignee: Option<String>,
    },
    /// Delete an item with its notes and attachments, permanently
    Delete {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        /// Delete without asking
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum RecordCommands {
    /// List the item's records
    List {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
    },
    /// Show one record
    Show {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        id: String,
    },
    /// Create a record
    Create {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        /// FIELD=VALUE, or FIELD:=JSON for numbers, lists and null
        #[arg(long, required = true)]
        set: Vec<String>,
    },
    /// Edit a record's fields
    Edit {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        id: String,
        /// FIELD=VALUE, or FIELD:=JSON for numbers, lists and null
        #[arg(long, required = true)]
        set: Vec<String>,
    },
    /// Delete a record
    Delete {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        id: String,
        /// Delete without asking
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum AttachmentCommands {
    #[command(flatten)]
    Record(RecordCommands),
    /// Upload a file (up to 10 MiB) and attach it
    Upload {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        file: PathBuf,
        /// The attachment's name; default: the file's
        #[arg(long)]
        name: Option<String>,
        /// MIME type; default: from the file's extension
        #[arg(long)]
        mime: Option<String>,
    },
    /// Save an attachment's file
    Download {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        id: String,
        /// Where to save it; default: its name, in this folder
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Overwrite an existing file
        #[arg(long)]
        force: bool,
    },
    /// Replace an attachment's file, keeping its name
    Replace {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        id: String,
        file: PathBuf,
        /// MIME type; default: from the file's extension
        #[arg(long)]
        mime: Option<String>,
    },
    /// Rename an attachment
    Rename {
        /// Task, fixy:<workspace>/<item>, <workspace>/<item> or item id
        item: String,
        id: String,
        name: String,
    },
}

pub fn execute(command: &FixyCommands, cas_root: &Path, json: bool, full: bool) -> anyhow::Result<()> {
    run(command, cas_root, json, full, &|question: &str| {
        anyhow::ensure!(std::io::stdin().is_terminal(), "pass --yes to delete without a prompt");
        Ok(inquire::Confirm::new(question).with_default(false).prompt()?)
    })
}

/// `confirm` asks before a delete without `--yes`.
pub(crate) fn run(command: &FixyCommands, cas_root: &Path, json: bool, full: bool, confirm: &dyn Fn(&str) -> anyhow::Result<bool>) -> anyhow::Result<()> {
    let config = Config::load(cas_root)?;
    let api = || Api::new(cas_root, &config, json);
    match command {
        FixyCommands::Connect => {
            let connection = crate::fixy::connect(cas_root, &config, || {
                if std::io::stdin().is_terminal() {
                    Ok(inquire::Password::new("Fixy API key").without_confirmation().prompt()?)
                } else {
                    let mut key = String::new();
                    std::io::stdin().read_to_string(&mut key)?;
                    Ok(key)
                }
            })?;
            let verb = if connection.saved { "saved in" } else { "already saved in" };
            println!("Connected to Fixy as {} (key {})", connection.me.display_name, connection.me.key_name);
            println!("Key {verb} {}", connection.key_path.display());
        }
        FixyCommands::Workspaces => {
            let workspaces = crate::fixy::client(cas_root, &config)?.get(&["workspaces"])?;
            if json {
                println!("{}", serde_json::to_string_pretty(&workspaces)?);
                return Ok(());
            }
            for workspace in serde_json::from_value::<Vec<crate::fixy::Workspace>>(workspaces)? {
                println!("{}  {}", workspace.name, workspace.uid);
                for project in workspace.projects {
                    println!("  {}  {}", project.name, project.uid);
                }
                let statuses: Vec<_> = workspace.workspace_statuses.into_iter().map(|status| status.id).collect();
                let statuses = if statuses.is_empty() { "todo, in_progress, done, production, planning".to_owned() } else { statuses.join(", ") };
                println!("  statuses: {statuses}");
            }
        }
        FixyCommands::Sync => {
            let client = crate::fixy::client(cas_root, &config)?;
            let store = crate::store::open_task_store(cas_root)?;
            // Write first, so the pull below sees the statuses just written.
            match crate::fixy::push(&|| crate::fixy::client(cas_root, &config), &*store, cas_root, None) {
                Ok(pushed) => print_push(&pushed),
                Err(error) => eprintln!("Fixy write-back skipped: {error:#}"),
            }
            let mapping = crate::fixy::resolve_mapping(&client, &config, cas_root.parent().unwrap_or(cas_root))?;
            let report = crate::fixy::sync(&client, &*store, cas_root, &mapping)?;
            println!("Fixy project {} in workspace {}", mapping.project, mapping.workspace);
            println!("Created {}: {}", report.created.len(), report.created.join(", "));
            println!("Updated {}: {}", report.updated.len(), report.updated.join(", "));
            println!("Unchanged {}", report.unchanged);
            if !report.unassigned.is_empty() {
                println!("No longer assigned to you in this project (tasks kept): {}", report.unassigned.join(", "));
            }
            if !report.deleted.is_empty() {
                println!("Deleted in Fixy (tasks kept): {}", report.deleted.join(", "));
            }
            if !report.reopened.is_empty() {
                println!("Reopened in Fixy after closing (tasks kept closed): {}", report.reopened.join(", "));
            }
        }
        FixyCommands::Attach { task, file } => {
            let store = crate::store::open_task_store(cas_root)?;
            let pushed = crate::fixy::queue_report(&|| crate::fixy::client(cas_root, &config), &*store, cas_root, task, file)?;
            print_push(&pushed);
            anyhow::ensure!(pushed.failed.is_empty(), "the report is queued and retries on the next `cas fixy sync`");
        }
        FixyCommands::Item(command) => item(command, &api()?, full, confirm)?,
        FixyCommands::Note(command) => record(command, Child::Notes, &api()?, confirm)?,
        FixyCommands::Asset(command) => record(command, Child::Assets, &api()?, confirm)?,
        FixyCommands::Chat(command) => record(command, Child::Chats, &api()?, confirm)?,
        FixyCommands::Attachment(command) => attachment(command, &api()?, confirm)?,
    }
    Ok(())
}

struct Api<'a> {
    cas_root: &'a Path,
    config: &'a Config,
    client: FixyClient,
    json: bool,
}

impl<'a> Api<'a> {
    fn new(cas_root: &'a Path, config: &'a Config, json: bool) -> anyhow::Result<Self> {
        Ok(Self { cas_root, config, client: crate::fixy::client(cas_root, config)?, json })
    }

    /// `fixy.workspace`, else the workspace of this project's Fixy project.
    fn workspace(&self) -> anyhow::Result<String> {
        crate::fixy::item_workspace(&self.client, self.config, self.cas_root)
    }

    fn item(&self, reference: &str) -> anyhow::Result<ItemRef> {
        crate::fixy::resolve(|| Ok(crate::store::open_task_store(self.cas_root)?), reference, || self.workspace())
    }

    /// `value` as JSON with `--json`, else as `name: value` lines, a list
    /// as one line per record.
    fn show(&self, value: &Value) -> anyhow::Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(value)?);
            return Ok(());
        }
        match value {
            Value::Array(rows) => rows.iter().for_each(|row| println!("{}", line(row))),
            Value::Object(fields) => {
                for (name, value) in fields {
                    match value {
                        Value::Array(rows) => {
                            println!("{name}: {}", rows.len());
                            rows.iter().for_each(|row| println!("  {}", line(row)));
                        }
                        Value::String(text) => println!("{name}: {text}"),
                        value => println!("{name}: {value}"),
                    }
                }
            }
            value => println!("{value}"),
        }
        Ok(())
    }

    /// `value` with `--json`, else `summary`.
    fn done(&self, value: &Value, summary: String) -> anyhow::Result<()> {
        if self.json {
            return self.show(value);
        }
        println!("{summary}");
        Ok(())
    }

    fn delete(&self, path: &[&str], yes: bool, confirm: &dyn Fn(&str) -> anyhow::Result<bool>) -> anyhow::Result<()> {
        let what = path.join("/");
        if !yes && !confirm(&format!("Permanently delete Fixy {what}?"))? {
            return self.done(&json!({"deleted": false}), "Nothing deleted".to_owned());
        }
        self.client.delete(path)?;
        self.done(&json!({"deleted": true}), format!("Deleted {what}"))
    }
}

/// `<id>  <status>  <title, file name, message, ...>`
fn line(row: &Value) -> String {
    if !row.is_object() {
        return row.as_str().map_or_else(|| row.to_string(), str::to_owned);
    }
    let label = ["title", "fileName", "message", "content", "storageKey", "name"].iter().find_map(|name| row[name].as_str()).unwrap_or_default();
    [crate::fixy::record_id(row).unwrap_or_default().as_str(), row["status"].as_str().unwrap_or_default(), label.lines().next().unwrap_or_default()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("  ")
}

/// `--set` pairs: `FIELD=VALUE` is a string, `FIELD:=JSON` any JSON value.
fn fields(pairs: &[String]) -> anyhow::Result<Map<String, Value>> {
    pairs
        .iter()
        .map(|pair| -> anyhow::Result<(String, Value)> {
            let (name, value) = pair.split_once('=').with_context(|| format!("{pair}: expected FIELD=VALUE or FIELD:=JSON"))?;
            Ok(match name.strip_suffix(':') {
                Some(name) => (name.to_owned(), serde_json::from_str::<Value>(value).with_context(|| format!("{pair}: the value is not JSON"))?),
                None => (name.to_owned(), Value::String(value.to_owned())),
            })
        })
        .collect()
}

pub(crate) fn list_items(
    client: &FixyClient, config: &Config, root: &Path, workspace: Option<&str>, filter: &[String], compact: bool,
) -> anyhow::Result<Vec<Value>> {
    let mut query = Vec::new();
    for pair in filter {
        let (name, value) = pair.split_once('=').with_context(|| format!("{pair}: expected NAME=VALUE"))?;
        query.push((name, value.to_owned()));
    }
    let workspace = match workspace {
        Some(uid) => uid.to_owned(),
        None if compact && !query.iter().any(|(name, _)| *name == "projectId") => {
            let mapping = crate::fixy::resolve_mapping(client, config, root.parent().unwrap_or(root))?;
            query.push(("projectId", mapping.project));
            mapping.workspace
        }
        None => crate::fixy::item_workspace(client, config, root)?,
    };
    query.push(("limit", "100".to_owned()));
    let mut rows = client.list(&["workspaces", &workspace, "items"], &query)?;
    if compact {
        for row in &mut rows {
            if let Some(fields) = row.as_object_mut() {
                fields.retain(|key, _| matches!(key.as_str(),
                    "id" | "projectId" | "title" | "status" | "assignee" | "priority" | "dueDate" | "version" | "updatedAt"));
            }
        }
    }
    Ok(rows)
}

fn item(command: &ItemCommands, api: &Api, full: bool, confirm: &dyn Fn(&str) -> anyhow::Result<bool>) -> anyhow::Result<()> {
    match command {
        ItemCommands::List { workspace, filter } => {
            let rows = list_items(&api.client, api.config, api.cas_root, workspace.as_deref(), filter, api.json && !full)?;
            api.show(&Value::Array(rows))
        }
        ItemCommands::Show { item } => api.show(&crate::fixy::show_item(&api.client, api.cas_root, &api.item(item)?)?),
        ItemCommands::Create { task, workspace, set } => {
            let mut fields = fields(set)?;
            let workspace = crate::fixy::create_item_workspace(&api.client, api.config, api.cas_root, workspace.clone(), &mut fields)?;
            anyhow::ensure!(fields.contains_key("projectId"), "name the Fixy project: --set projectId=<uid>");
            let store = crate::store::open_task_store(api.cas_root)?;
            let created = crate::fixy::create_item(&api.client, &*store, api.cas_root, &workspace, task.as_deref(), fields)?;
            let verb = if created.found { "Found the item an earlier uncertain create made:" } else { "Created" };
            let linked = task.as_ref().map(|task| format!(", linked to {task}")).unwrap_or_default();
            api.done(&created.value, format!("{verb} {}{linked}", created.item.link()))
        }
        ItemCommands::Edit { item, set } => {
            let item = api.item(item)?;
            let value = crate::fixy::edit_item(&api.client, api.cas_root, &item, fields(set)?)?;
            api.done(&value, format!("Updated {}, now version {}", item.link(), value["version"]))
        }
        ItemCommands::Move { item, position, anchor, assignee } => {
            let item = api.item(item)?;
            let mut body = Map::new();
            body.insert("position".to_owned(), json!(position));
            if let Some(anchor) = anchor {
                body.insert("anchorId".to_owned(), json!(anchor));
            }
            if let Some(assignee) = assignee {
                body.insert("assignee".to_owned(), if assignee == "none" { Value::Null } else { json!(assignee) });
            }
            let value = crate::fixy::move_item(&api.client, api.cas_root, &item, body)?;
            api.done(&value, format!("Moved {} {position}", item.link()))
        }
        ItemCommands::Delete { item, yes } => api.delete(&api.item(item)?.path(), *yes, confirm),
    }
}

fn record(command: &RecordCommands, child: Child, api: &Api, confirm: &dyn Fn(&str) -> anyhow::Result<bool>) -> anyhow::Result<()> {
    match command {
        RecordCommands::List { item } => api.show(&Value::Array(api.client.list(&api.item(item)?.child(child, None), &[])?)),
        RecordCommands::Show { item, id } => api.show(&api.client.get(&api.item(item)?.child(child, Some(id.as_str())))?),
        RecordCommands::Create { item, set } => {
            let item = api.item(item)?;
            let value = api.client.write("POST", &item.child(child, None), &Value::Object(fields(set)?))?;
            let id = crate::fixy::record_id(&value)?;
            api.done(&value, format!("Created {}", item.child(child, Some(id.as_str())).join("/")))
        }
        RecordCommands::Edit { item, id, set } => {
            let item = api.item(item)?;
            let path = item.child(child, Some(id.as_str()));
            let value = api.client.write("PATCH", &path, &Value::Object(fields(set)?))?;
            api.done(&value, format!("Updated {}", path.join("/")))
        }
        RecordCommands::Delete { item, id, yes } => api.delete(&api.item(item)?.child(child, Some(id.as_str())), *yes, confirm),
    }
}

// gate-audit[force]: selector Selects local download overwrite mode; does not bypass Fixy access or Cassy admission checks.
fn attachment(command: &AttachmentCommands, api: &Api, confirm: &dyn Fn(&str) -> anyhow::Result<bool>) -> anyhow::Result<()> {
    let read = |file: &Path| std::fs::read(file).with_context(|| format!("reading {}", file.display()));
    let mime = |mime: &Option<String>, file: &Path| mime.clone().unwrap_or_else(|| crate::fixy::mime_of(file).to_owned());
    let file_name = |file: &Path| file.file_name().and_then(|name| name.to_str()).map(str::to_owned).with_context(|| format!("{} has no file name", file.display()));
    match command {
        AttachmentCommands::Record(command) => record(command, Child::Attachments, api, confirm),
        AttachmentCommands::Upload { item, file, name, mime: given } => {
            let item = api.item(item)?;
            let name = name.clone().map_or_else(|| file_name(file), Ok)?;
            let value = crate::fixy::upload(&api.client, &item, &name, &mime(given, file), &read(file)?)?;
            let id = crate::fixy::record_id(&value)?;
            api.done(&value, format!("Attached {name} as {}", item.child(Child::Attachments, Some(id.as_str())).join("/")))
        }
        AttachmentCommands::Download { item, id, output, force } => {
            let item = api.item(item)?;
            let mut path = item.child(Child::Attachments, Some(id.as_str()));
            path.push("download");
            match api.client.download(&path)? {
                Download::Link(url) => api.done(&json!({"url": url}), format!("Attachment {id} links outside Fixy; fetch it without the Fixy key: {url}")),
                Download::File(bytes) => {
                    let output = match output {
                        Some(output) => output.clone(),
                        // Only the name: a stored name cannot place the file elsewhere.
                        None => PathBuf::from(file_name(Path::new(
                            api.client.get(&item.child(Child::Attachments, Some(id.as_str())))?["fileName"].as_str().context("the attachment has no fileName; pass --output")?,
                        ))?),
                    };
                    let file = if *force { std::fs::File::create(&output) } else { std::fs::File::create_new(&output) };
                    file.and_then(|mut file| file.write_all(&bytes)).map_err(|error| {
                        let message = if !*force && error.kind() == ErrorKind::AlreadyExists {
                            format!("{} already exists; pass --force to overwrite", output.display())
                        } else {
                            format!("writing {}", output.display())
                        };
                        anyhow::Error::new(error).context(message)
                    })?;
                    api.done(&json!({"path": output, "bytes": bytes.len()}), format!("Saved {} ({} bytes)", output.display(), bytes.len()))
                }
            }
        }
        AttachmentCommands::Replace { item, id, file, mime: given } => {
            let item = api.item(item)?;
            let value = crate::fixy::replace(&api.client, &item, id, &file_name(file)?, &mime(given, file), &read(file)?)?;
            api.done(&value, format!("Replaced the file of {}", item.child(Child::Attachments, Some(id.as_str())).join("/")))
        }
        AttachmentCommands::Rename { item, id, name } => {
            let item = api.item(item)?;
            let path = item.child(Child::Attachments, Some(id.as_str()));
            let value = api.client.write("PATCH", &path, &json!({"fileName": name}))?;
            api.done(&value, format!("Renamed {} to {name}", path.join("/")))
        }
    }
}

fn print_push(pushed: &crate::fixy::PushReport) {
    for line in &pushed.done {
        println!("Wrote to Fixy: {line}");
    }
    for line in &pushed.failed {
        println!("Fixy write-back failed (retries on the next sync): {line}");
    }
    for line in &pushed.skipped {
        println!("Fixy write-back skipped: {line}");
    }
}
