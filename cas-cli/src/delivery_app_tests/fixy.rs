//! Fixy behaviour against a local fake Fixy server; no live calls. The key
//! is saved through the application's secret store, so these run in `cas`.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cas_runtime::config::Config;
use cas_store::TaskStore;
use cas_types::{Task, TaskStatus};
use chrono::Utc;
use serde_json::{Value, json};

use crate::fixy::test_support as writeback;
use crate::fixy::*;

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    /// The request carried the good key.
    authorized: bool,
    host: String,
    content_type: String,
    body: Vec<u8>,
}

impl Request {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// A fake Fixy API on 127.0.0.1. `respond` answers each request; every
/// request is logged as `METHOD path`. Paths under `/storage/` stand for the
/// signed upload storage and need no key. String answers are sent verbatim.
struct Fake {
    url: String,
    log: Arc<Mutex<Vec<String>>>,
    server: Arc<tiny_http::Server>,
}

impl Fake {
    fn start(respond: impl Fn(&Request) -> (u16, Value) + Send + 'static) -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}/api/v1/integration", server.server_addr());
        let log = Arc::new(Mutex::new(Vec::new()));
        let (incoming, seen) = (server.clone(), log.clone());
        std::thread::spawn(move || {
            for mut raw in incoming.incoming_requests() {
                let mut body = Vec::new();
                raw.as_reader().read_to_end(&mut body).unwrap();
                let parsed = url::Url::parse(&format!("http://fake{}", raw.url())).unwrap();
                let header = |name: &str| raw.headers().iter().find(|h| h.field.to_string().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_owned()).unwrap_or_default();
                let request = Request {
                    method: raw.method().to_string(),
                    path: parsed.path().trim_start_matches("/api/v1/integration").to_owned(),
                    query: parsed.query_pairs().into_owned().collect(),
                    authorized: header("Authorization") == "Bearer good-key",
                    host: header("Host"),
                    content_type: header("Content-Type"),
                    body,
                };
                seen.lock().unwrap().push(format!("{} {}", request.method, request.path));
                let open = request.path.starts_with("/storage/");
                let (status, value) = if request.authorized || open { respond(&request) } else { (401, json!({"error": "invalid key"})) };
                let (body, headers) = match value {
                    Value::Null => (String::new(), vec![]),
                    Value::String(file) if request.path.ends_with("/download") => (file, vec!["Content-Type: application/octet-stream", "Content-Disposition: attachment; filename=\"file\""]),
                    Value::String(text) => (text, vec!["Content-Type: application/json"]),
                    value => (value.to_string(), vec!["Content-Type: application/json"]),
                };
                let mut response = tiny_http::Response::from_string(body)
                    .with_status_code(status)
                    .with_header("Retry-After: 0".parse::<tiny_http::Header>().unwrap());
                for header in headers {
                    response.add_header(header.parse::<tiny_http::Header>().unwrap());
                }
                let _ = raw.respond(response);
            }
        });
        Self { url, log, server }
    }

    fn requests(&self, line: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|seen| *seen == line).count()
    }

    fn total(&self) -> usize {
        self.log.lock().unwrap().len()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

/// `<root>/<name>/.cas` with secrets kept in `<root>/creds/<project>`.
fn project(root: &Path, name: &str, fake: &Fake) -> PathBuf {
    let cas_dir = root.join(name).join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[secrets]\ndestination = \"{}/creds/<project>\"\n\n[fixy]\nbase_url = \"{}\"\n", root.display(), fake.url),
    )
    .unwrap();
    cas_dir
}

fn me() -> Value {
    json!({"uid": "u1", "displayName": "Daniel", "keyName": "daniel-cassy"})
}

#[test]
fn connect_saves_only_a_key_fixy_accepts_and_every_project_reuses_it() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fake = Fake::start(|_| (200, me()));
    let root = tempfile::tempdir().unwrap();
    let alpha = project(root.path(), "alpha", &fake);
    let config = Config::load(&alpha).unwrap();
    let saved = root.path().join("creds/alpha").join(KEY_NAME);

    let refused = connect(&alpha, &config, || Ok("bad-key".into())).unwrap_err();
    assert!(matches!(refused.downcast_ref::<FixyError>(), Some(FixyError::Unauthorized)), "{refused:#}");
    assert!(!saved.exists());

    let connection = connect(&alpha, &config, || Ok("good-key\n".into())).unwrap();
    assert!(connection.saved);
    assert_eq!(connection.key_path, saved);
    assert_eq!(connection.me.display_name, "Daniel");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "good-key");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777, 0o600);

    let beta = project(root.path(), "beta", &fake);
    let connection = connect(&beta, &Config::load(&beta).unwrap(), || panic!("the saved key serves every project")).unwrap();
    assert!(!connection.saved);
    assert_eq!(connection.key_path, saved);
    assert_eq!(fake.requests("GET /me"), 3);
}

#[test]
fn discovery_maps_by_project_name_and_refuses_to_guess() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fake = Fake::start(|_| {
        (200, json!([{"uid": "w1", "name": "Agency", "projects": [
            {"uid": "p1", "name": "Pulsecard", "slug": "pulsecard"},
            {"uid": "p2", "name": "Abundant Mines", "slug": "am"},
            {"uid": "p3", "name": "Twin", "slug": "twin-a"},
            {"uid": "p4", "name": "Twin!", "slug": "twin-b"}
        ]}]))
    });
    let client = FixyClient::new(&fake.url, "good-key").unwrap();
    let map = |folder: &str| resolve_mapping(&client, &Config::default(), &Path::new("/work").join(folder));

    assert_eq!(map("pulse-card").unwrap(), Mapping { workspace: "w1".into(), project: "p1".into() });
    assert_eq!(map("abundant-mines").unwrap().project, "p2");
    assert!(map("twin").is_err(), "two projects match");
    assert!(map("unrelated").is_err(), "no project matches");
    assert_eq!(client.workspaces().unwrap()[0].projects.len(), 4);
}

#[test]
fn sync_pages_links_items_once_and_reports_unassigned_or_deleted_items() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let item = |id: &str, title: &str| {
        json!({"id": id, "projectId": "p1", "title": title, "description": format!("{title} details"),
               "status": "todo", "assignee": "u1", "dueDate": "2026-12-10T17:00:00.000Z",
               "updatedAt": "2026-12-01T00:00:00.000Z"})
    };
    let mut draft = item("a4", "Plan billing");
    // The API's casing of a custom status ID need not match the workspace's.
    draft["status"] = json!("S-DRAFT");
    let mut done = item("a5", "Shipped already");
    done["status"] = json!("S-DONE");
    let items = Arc::new(Mutex::new(vec![item("a1", "Fix login"), item("a2", "Add export"), item("a3", "Tidy footer"), draft, done]));
    items.lock().unwrap()[1]["description"] = json!("![view](data:image/webp;base64,UklGRg==) end");
    let fake = Fake::start({
        let items = items.clone();
        move |request| {
            let items = items.lock().unwrap();
            match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/me") => (200, me()),
                ("GET", "/workspaces") => (200, json!([{"uid": "w1", "name": "Agency", "projects": [], "workspaceStatuses": [
                    {"id": "s-draft", "name": "Draft"}, {"id": "s-todo", "name": "To Do"}, {"id": "s-done", "name": "Done"}]}])),
                ("GET", "/workspaces/w1/items") => {
                    let after = request.query.get("updatedAfter").cloned().unwrap_or_default();
                    let matching: Vec<_> = items
                        .iter()
                        .filter(|item| item["assignee"] == request.query["assignee"] && item["projectId"] == request.query["projectId"])
                        .filter(|item| item["updatedAt"].as_str().unwrap() >= after.as_str())
                        .collect();
                    // Two per page whatever the limit, to exercise paging.
                    let offset: usize = request.query.get("offset").map_or(0, |offset| offset.parse().unwrap());
                    let next = (offset + 2 < matching.len()).then_some(offset + 2);
                    (200, json!({"data": matching.iter().skip(offset).take(2).collect::<Vec<_>>(),
                                 "total": matching.len(), "limit": 2, "offset": offset, "nextOffset": next}))
                }
                ("GET", path) => match items.iter().find(|item| path == format!("/workspaces/w1/items/{}", item["id"].as_str().unwrap())) {
                    Some(item) => (200, item.clone()),
                    None => (404, json!({"error": "not found"})),
                },
                _ => (400, Value::Null),
            }
        }
    });
    let root = tempfile::tempdir().unwrap();
    let artifacts = root.path().join("artifacts");
    std::fs::write(root.path().join("config.toml"),
        format!("[factory]\nartifacts_root={artifacts:?}\n[fixy]\nworkspace='w1'\nproject='p1'\n")).unwrap();
    let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
    store.init().unwrap();
    let client = FixyClient::new(&fake.url, "good-key").unwrap();
    let mapping = Mapping { workspace: "w1".into(), project: "p1".into() };
    let linked = |item: &str| {
        store.list(None).unwrap().into_iter().find(|task| task.external_ref.as_deref() == Some(format!("fixy:w1/{item}").as_str())).unwrap()
    };

    let ready = || store.list_ready().unwrap().into_iter().map(|task| task.id).collect::<Vec<_>>();

    let first = sync(&client, &store, root.path(), &mapping).unwrap();
    assert_eq!(first.created.len(), 4, "every assigned item but the Done one");
    assert_eq!(fake.requests("GET /workspaces/w1/items"), 3, "five items at two per page");
    assert!(ready().contains(&linked("a1").id) && !ready().contains(&linked("a4").id), "a Draft is held out of ready");
    // An open `blocks` edge makes a Blocked task ready elsewhere; the Draft hold still wins.
    store.add_dependency(&cas_types::Dependency::new(linked("a4").id, linked("a1").id, cas_types::DependencyType::Blocks)).unwrap();
    assert!(!ready().contains(&linked("a4").id), "a Draft with an open blocker is still held out of ready");
    let task = linked("a1");
    assert_eq!((task.title.as_str(), task.description.as_str()), ("Fix login", "Fix login details"));
    assert_eq!(task.labels, ["fixy", "fixy-status:todo", "fixy-due:2026-12-10"]);

    let image = linked("a2");
    let path = Path::new(image.description.strip_prefix("![view](").unwrap().strip_suffix(") end").unwrap());
    let scoped = cas_runtime::config::project_factory_artifacts_root(root.path(), &artifacts).join(&image.id);
    assert_eq!(path.parent(), Some(scoped.as_path()));
    assert_eq!(std::fs::read(path).unwrap(), b"RIFF");
    let config = Config::load(root.path()).unwrap();
    let rows = crate::cli::fixy_cmd::list_items(&client, &config, root.path(), None, &["assignee=u1".into()], true).unwrap();
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|row| row.get("description").is_none() && row["projectId"] == "p1"));

    let again = sync(&client, &store, root.path(), &mapping).unwrap();
    assert!(again.created.is_empty() && again.updated.is_empty() && again.unassigned.is_empty() && again.deleted.is_empty());
    assert_eq!(store.list(None).unwrap().len(), 4);

    {
        let now = chrono::Utc::now().to_rfc3339();
        let mut items = items.lock().unwrap();
        items[0]["title"] = json!("Fix login on Safari");
        items[0]["status"] = json!("in_progress");
        items[0]["updatedAt"] = json!(now);
        items[1]["assignee"] = json!("u2");
        items[1]["updatedAt"] = json!(now);
        items[3]["status"] = json!("s-todo");
        items[3]["updatedAt"] = json!(now);
        items.remove(2);
    }
    let changed = sync(&client, &store, root.path(), &mapping).unwrap();
    assert_eq!(changed.updated, [linked("a1").id, linked("a4").id]);
    assert_eq!(changed.unassigned, [linked("a2").id]);
    assert_eq!(changed.deleted, [linked("a3").id]);
    assert_eq!(store.list(None).unwrap().len(), 4, "Fixy changes never delete tasks");
    assert!(ready().contains(&linked("a4").id), "To Do lifts the Draft hold");
    assert_eq!(linked("a1").title, "Fix login on Safari");
    assert!(linked("a1").labels.contains(&"fixy-status:in_progress".to_owned()));

    let other = Task { status: TaskStatus::Blocked, ..linked("a1") };
    store.update(&other).unwrap();
    {
        let mut items = items.lock().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        items[0]["updatedAt"] = json!(now);
        items[2]["status"] = json!("s-draft");
        items[2]["updatedAt"] = json!(now);
    }
    sync(&client, &store, root.path(), &mapping).unwrap();
    assert!(!ready().contains(&linked("a4").id), "back to Draft: held again");
    assert_eq!(store.list(None).unwrap().len(), 4);
    assert_eq!(linked("a1").status, TaskStatus::Blocked, "a block sync did not set is never lifted");
}

#[test]
fn reads_retry_throttling_writes_are_never_resent_and_conflicts_are_named() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let throttled = Arc::new(Mutex::new(false));
    let fake = Fake::start(move |request| match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/me") => {
            let mut throttled = throttled.lock().unwrap();
            *throttled = !*throttled;
            if *throttled { (429, json!({"error": "slow down"})) } else { (200, me()) }
        }
        ("POST", "/workspaces/w1/items") => (500, json!({"error": "storage"})),
        ("PATCH", "/workspaces/w1/items/a1") => (409, json!({"error": "stale expectedVersion"})),
        _ => (400, Value::Null),
    });
    let client = FixyClient::new(&fake.url, "good-key").unwrap();

    assert_eq!(client.me().unwrap().uid, "u1");
    assert_eq!(fake.requests("GET /me"), 2, "a throttled read is retried");

    let create = client.write("POST", &["workspaces", "w1", "items"], &json!({"projectId": "p1", "title": "t", "description": "d"}));
    assert!(matches!(create, Err(FixyError::Uncertain { .. })), "{create:?}");
    assert_eq!(fake.requests("POST /workspaces/w1/items"), 1, "an uncertain write is never resent");

    let update = client.write("PATCH", &["workspaces", "w1", "items", "a1"], &json!({"title": "t", "expectedVersion": 1}));
    assert!(matches!(update, Err(FixyError::Conflict)), "{update:?}");
}

/// Workspace `w1` with one item `a1`. It enforces `expectedVersion`, keeps
/// notes and attachments, and hands out storage URLs that take bytes only
/// without the Fixy key.
#[derive(Default)]
struct Board {
    /// Active custom statuses; none means the built-in ones.
    statuses: Vec<Value>,
    status: String,
    version: u64,
    /// Fields other than status written to the item.
    fields: serde_json::Map<String, Value>,
    deleted: bool,
    /// Items created beside `a1`.
    made: Vec<Value>,
    create_response: Option<(u16, Value)>,
    notes: Vec<Value>,
    assets: Vec<Value>,
    chats: Vec<Value>,
    /// A note POST is stored but answered 500.
    notes_land_with_500: bool,
    /// The next item PATCH finds that someone else changed the item first.
    rival_edits_next: bool,
    attachments: Vec<Value>,
    /// Stored bytes and MIME type by file path.
    stored: HashMap<String, (Vec<u8>, String)>,
    /// File path by storage path.
    grants: HashMap<String, String>,
    expired: HashSet<String>,
    /// The first upload URL handed out has already expired.
    first_url_expired: bool,
    /// The next attachment registration is answered 500 without being stored.
    register_fails: bool,
    key_leaked_to_storage: bool,
    /// Compute-time bodies received, and the total of those whose key was new.
    compute_posts: Vec<Value>,
    compute_seconds: u64,
    /// The next compute-time POST is applied but answered 500.
    compute_answer_lost: bool,
}

impl Board {
    fn item(&self) -> Value {
        let mut item = json!({"id": "a1", "projectId": "p1", "title": "Fix login", "description": "", "status": self.status,
               "assignee": "u1", "version": self.version, "attachments": self.attachments});
        item.as_object_mut().unwrap().extend(self.fields.clone());
        item
    }

    /// Whether a registration's file was stored with its size and type.
    fn stored_as(&self, body: &Value) -> bool {
        let stored = self.stored.get(body["fileUrl"].as_str().unwrap_or_default());
        stored.is_some_and(|(bytes, mime)| json!(bytes.len()) == body["fileSize"] && body["mimeType"] == json!(mime))
    }
}

/// The content types Fixy takes for an item attachment (its integration guide).
const ATTACHMENT_TYPES: [&str; 12] = [
    "application/pdf",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/msword",
    "image/jpeg",
    "image/png",
    "image/webp",
    "image/x-icon",
    "text/plain",
    "application/json",
    "text/csv",
    "application/xml",
    "text/xml",
];

fn board_fake(board: &Arc<Mutex<Board>>) -> Fake {
    let board = board.clone();
    Fake::start(move |request| {
        let mut guard = board.lock().unwrap();
        let b = &mut *guard;
        let body = request.json();
        let item = "/workspaces/w1/items/a1";
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/me") => (200, me()),
            ("GET", "/workspaces") => (200, json!([{"uid": "w1", "name": "Agency", "projects": [], "workspaceStatuses": b.statuses}])),
            ("GET", "/workspaces/w1/items") => {
                let assigned = |item: &Value| request.query.get("assignee").is_none_or(|uid| item["assignee"] == uid.as_str());
                let data: Vec<Value> = std::iter::once(b.item()).chain(b.made.clone()).filter(assigned).collect();
                (200, json!({"data": data, "nextOffset": null}))
            }
            ("POST", "/workspaces/w1/items") => {
                let mut made = body.clone();
                made.as_object_mut().unwrap().extend([
                    ("id".to_owned(), json!(format!("i{}", b.made.len() + 1))),
                    ("status".to_owned(), json!("todo")),
                    ("version".to_owned(), json!(1)),
                    ("createdAt".to_owned(), json!(chrono::Utc::now().to_rfc3339())),
                ]);
                b.made.push(made.clone());
                b.create_response.take().unwrap_or((201, made))
            }
            _ if b.deleted && request.path.starts_with(item) => (404, json!({"error": "not found"})),
            ("GET", path) if path == item => (200, b.item()),
            ("PATCH", path) if path == item => {
                if std::mem::take(&mut b.rival_edits_next) {
                    b.version += 1;
                    b.status = "review".to_owned();
                    return (409, json!({"error": "stale expectedVersion"}));
                }
                if body["expectedVersion"] != json!(b.version) {
                    return (409, json!({"error": "stale expectedVersion"}));
                }
                for (field, value) in body.as_object().unwrap() {
                    match field.as_str() {
                        "expectedVersion" => {}
                        "status" => b.status = value.as_str().unwrap().to_owned(),
                        _ => {
                            b.fields.insert(field.clone(), value.clone());
                        }
                    }
                }
                b.version += 1;
                (200, b.item())
            }
            ("POST", path) if path == format!("{item}/compute-time") => {
                b.compute_posts.push(body.clone());
                let applied = !b.compute_posts[..b.compute_posts.len() - 1].iter().any(|seen| seen["key"] == body["key"]);
                if applied {
                    b.compute_seconds += body["seconds"].as_u64().unwrap();
                }
                if std::mem::take(&mut b.compute_answer_lost) {
                    return (500, json!({"error": "gateway"}));
                }
                (200, json!({"computeSeconds": b.compute_seconds, "applied": applied}))
            }
            ("DELETE", path) if path == item => {
                b.deleted = true;
                (204, Value::Null)
            }
            ("GET", path) if path == format!("{item}/attachments") => (200, json!({"data": b.attachments, "nextOffset": null})),
            ("POST", path) if path == format!("{item}/attachments/upload-url") => {
                let mime = body["mimeType"].as_str().unwrap_or_default();
                if !ATTACHMENT_TYPES.contains(&mime) {
                    // Fixy's own 400 body (fixyrs `FileValidationService`).
                    return (400, json!({"message": format!("Content type {mime} is not allowed for context item-attachment. Allowed types: {}", ATTACHMENT_TYPES.join(", ")),
                                        "error": "Bad Request", "statusCode": 400}));
                }
                let storage = format!("/storage/{}", b.grants.len() + 1);
                let file_path = format!("items/a1/{}-{}", b.grants.len() + 1, body["fileName"].as_str().unwrap());
                if b.grants.is_empty() && b.first_url_expired {
                    b.expired.insert(storage.clone());
                }
                b.grants.insert(storage.clone(), file_path.clone());
                (201, json!({"uploadUrl": format!("http://{}{storage}", request.host), "filePath": file_path}))
            }
            ("PUT", path) if path.starts_with("/storage/") => {
                if request.authorized {
                    b.key_leaked_to_storage = true;
                    return (400, json!({"error": "the key must not reach storage"}));
                }
                if b.expired.contains(path) {
                    return (403, json!({"error": "expired"}));
                }
                let file_path = b.grants[path].clone();
                b.stored.insert(file_path, (request.body.clone(), request.content_type.clone()));
                (200, Value::Null)
            }
            ("POST", path) if path == format!("{item}/attachments") => {
                if std::mem::take(&mut b.register_fails) {
                    return (500, json!({"error": "storage"}));
                }
                if !b.stored_as(&body) {
                    return (400, json!({"error": "stored size or type differs"}));
                }
                let attachment = json!({"id": format!("r{}", b.attachments.len() + 1), "fileName": body["fileName"],
                                        "fileUrl": body["fileUrl"], "fileSize": body["fileSize"], "mimeType": body["mimeType"]});
                b.attachments.push(attachment.clone());
                b.version += 1;
                (201, attachment)
            }
            (method, path) if path.starts_with(&format!("{item}/attachments/r")) => {
                let mut parts = path.trim_start_matches(&format!("{item}/attachments/")).split('/');
                let (id, download) = (parts.next().unwrap(), parts.next() == Some("download"));
                let Some(index) = b.attachments.iter().position(|attachment| attachment["id"] == id) else {
                    return (404, json!({"error": "not found"}));
                };
                match (method, download) {
                    ("GET", false) => (200, b.attachments[index].clone()),
                    ("GET", true) => {
                        let file = &b.stored[b.attachments[index]["fileUrl"].as_str().unwrap()].0;
                        (200, Value::String(String::from_utf8(file.clone()).unwrap()))
                    }
                    ("PATCH" | "PUT", false) => {
                        if body.get("fileUrl").is_some() && !b.stored_as(&body) {
                            return (400, json!({"error": "stored size or type differs"}));
                        }
                        b.attachments[index].as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
                        b.version += 1;
                        (200, b.attachments[index].clone())
                    }
                    ("DELETE", false) => {
                        b.attachments.remove(index);
                        b.version += 1;
                        (204, Value::Null)
                    }
                    _ => (400, Value::Null),
                }
            }
            (method, path) => {
                let Some(child) = path.strip_prefix(item).and_then(|suffix| suffix.strip_prefix('/')) else {
                    return (400, Value::Null);
                };
                let (collection, id) = child.split_once('/').map_or((child, None), |(collection, id)| (collection, Some(id)));
                let records = match collection {
                    "notes" => &mut b.notes,
                    "assets" => &mut b.assets,
                    "assistant-chats" => &mut b.chats,
                    _ => return (400, Value::Null),
                };
                let index = id.and_then(|id| records.iter().position(|record| record["id"] == id));
                let response = match (method, id, index) {
                    ("GET", None, _) => return (200, json!({"data": records, "nextOffset": null})),
                    ("GET", Some(_), Some(index)) => return (200, records[index].clone()),
                    ("POST", None, _) => {
                        let mut record = body;
                        record["id"] = json!(format!("r{}", b.version));
                        records.push(record.clone());
                        if collection == "notes" && b.notes_land_with_500 { (500, json!({"error": "storage"})) } else { (201, record) }
                    }
                    ("PATCH" | "PUT", Some(_), Some(index)) => {
                        records[index].as_object_mut().unwrap().extend(body.as_object().unwrap().clone());
                        (200, records[index].clone())
                    }
                    ("DELETE", Some(_), Some(index)) => {
                        records.remove(index);
                        (204, Value::Null)
                    }
                    _ => return (404, json!({"error": "not found"})),
                };
                b.version += 1;
                response
            }
        }
    })
}

struct Desk {
    root: tempfile::TempDir,
    store: cas_store::SqliteTaskStore,
    board: Arc<Mutex<Board>>,
    fake: Fake,
}

impl Desk {
    fn new(board: Board) -> Self {
        let board = Arc::new(Mutex::new(board));
        let fake = board_fake(&board);
        let root = tempfile::tempdir().unwrap();
        let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
        store.init().unwrap();
        Self { root, store, board, fake }
    }

    fn client(&self) -> anyhow::Result<FixyClient> {
        FixyClient::new(&self.fake.url, "good-key")
    }

    fn push(&self) -> PushReport {
        push(&|| self.client(), &self.store, self.root.path(), None).unwrap()
    }

    /// A task linked to item `a1`; with `linked` false, one Fixy knows nothing of.
    fn task(&self, linked: bool) -> String {
        let mut task = Task::new(self.store.generate_id().unwrap(), "Fix login".into());
        task.external_ref = linked.then(|| "fixy:w1/a1".to_owned());
        self.store.add(&task).unwrap();
        task.id
    }

    fn edit(&self, id: &str, change: impl FnOnce(&mut Task)) {
        let mut task = self.store.get(id).unwrap();
        change(&mut task);
        self.store.update(&task).unwrap();
    }

    fn close(&self, id: &str, reason: &str) {
        self.edit(id, |task| {
            task.status = TaskStatus::Closed;
            task.close_reason = Some(reason.to_owned());
            task.closed_at = Some(chrono::Utc::now());
        });
    }

    fn failures_noted(&self, id: &str) -> usize {
        self.store.get(id).unwrap().notes.matches(writeback::FAILED_MARKER).count()
    }
}

#[test]
fn a_linked_task_moves_its_item_to_the_active_status_with_the_version_and_never_over_a_rival_edit() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let desk = Desk::new(Board {
        statuses: vec![json!({"id": "s-todo", "name": "To Do"}), json!({"id": "s-doing", "name": "In Progress"}), json!({"id": "s-done", "name": "Done"})],
        status: "s-todo".into(),
        version: 1,
        ..Board::default()
    });
    let task = desk.task(true);
    let unlinked = desk.task(false);
    desk.close(&unlinked, "Not from Fixy");

    assert!(desk.push().done.is_empty());
    assert_eq!(desk.fake.total(), 0, "an open task and an unlinked one have nothing to write");

    desk.edit(&task, |task| task.status = TaskStatus::InProgress);
    assert!(desk.push().failed.is_empty());
    {
        let board = desk.board.lock().unwrap();
        assert_eq!((board.status.as_str(), board.version), ("s-doing", 2));
    }
    desk.push();
    assert_eq!(desk.fake.requests("PATCH /workspaces/w1/items/a1"), 1, "a status already written is not written again");

    // Someone else edits the item as Cassy closes the task: 409, a re-read, a report, no overwrite.
    desk.board.lock().unwrap().rival_edits_next = true;
    desk.close(&task, "Shipped the export");
    let conflicted = desk.push();
    assert_eq!(conflicted.failed.len(), 1, "{conflicted:?}");
    assert_eq!(desk.board.lock().unwrap().status, "review", "the rival's status stands");
    assert_eq!(desk.fake.requests("GET /workspaces/w1/items/a1"), 3, "the item is read before the write and again after the 409");
    assert_eq!(desk.board.lock().unwrap().notes.len(), 1, "the failed status does not hold back the close note");
    assert_eq!(desk.failures_noted(&task), 1);

    let retried = desk.push();
    assert!(retried.failed.is_empty(), "{retried:?}");
    assert_eq!(desk.board.lock().unwrap().status, "s-done");
    assert_eq!(desk.board.lock().unwrap().notes.len(), 1);
    assert_eq!(desk.store.get(&task).unwrap().status, TaskStatus::Closed);
}

#[test]
fn a_workspace_with_no_status_for_in_progress_is_warned_about_once_and_written_when_it_gains_one() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    // The live incident: custom statuses, none of them for in progress.
    let desk = Desk::new(Board {
        statuses: vec![json!({"id": "s-todo", "name": "To Do"}), json!({"id": "s-done", "name": "Done"})],
        status: "s-todo".into(),
        version: 1,
        ..Board::default()
    });
    let task = desk.task(true);
    desk.edit(&task, |task| task.status = TaskStatus::InProgress);

    let first = desk.push();
    assert_eq!(first.skipped.len(), 1, "{first:?}");
    assert!(first.skipped[0].contains("w1") && first.skipped[0].contains("in_progress"), "{first:?}");
    assert!(first.failed.is_empty() && first.done.is_empty(), "{first:?}");
    assert_eq!(desk.store.get(&task).unwrap().notes.matches("Fixy write-back skipped").count(), 1);

    let again = desk.push();
    assert!(again.skipped.is_empty() && again.failed.is_empty(), "{again:?}");
    assert_eq!((desk.fake.requests("PATCH /workspaces/w1/items/a1"), desk.failures_noted(&task)), (0, 0));

    // The workspace gains a status for it: the next push writes it.
    desk.board.lock().unwrap().statuses.push(json!({"id": "s-doing", "name": "In Progress"}));
    let written = desk.push();
    assert!(written.skipped.is_empty() && written.failed.is_empty(), "{written:?}");
    assert_eq!(desk.board.lock().unwrap().status, "s-doing");
}

#[test]
fn a_linked_tasks_in_progress_time_adds_to_compute_hours_once_per_interval_under_a_key_that_never_changes() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let desk = Desk::new(Board { status: "todo".into(), version: 1, compute_answer_lost: true, ..Board::default() });
    let (task, unlinked, stray) = (desk.task(true), desk.task(false), desk.task(true));
    let ago = |seconds: i64| Utc::now() - chrono::Duration::seconds(seconds);
    let work = |id: &str, status: TaskStatus| desk.edit(id, |task| task.status = status);
    let push_at = |now| writeback::push_at(&|| desk.client(), &desk.store, desk.root.path(), None, now).unwrap();
    let posts = || desk.board.lock().unwrap().compute_posts.clone();

    // In progress for about 100 s, then closed. Fixy applies the add but the answer is lost.
    let first = ago(100);
    for id in [&task, &unlinked, &stray] {
        work(id, TaskStatus::InProgress);
    }
    work(&stray, TaskStatus::Blocked);
    push_at(first);
    desk.close(&task, "Shipped");
    desk.close(&unlinked, "Not from Fixy");
    let lost = push_at(Utc::now());
    assert!(lost.failed.iter().any(|line| line.contains("compute time")), "{lost:?}");
    let key = format!("cassy:{task}:{}", first.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let sent = posts();
    assert_eq!(sent.len(), 1, "the unlinked task and one that left in_progress before it was followed send nothing: {sent:?}");
    assert_eq!(sent[0]["key"], key);
    let seconds = sent[0]["seconds"].as_u64().unwrap();
    assert!((100..=102).contains(&seconds), "{seconds}");

    // The next push resends the same interval under the same key; Fixy counts it once.
    assert!(push_at(Utc::now()).failed.is_empty());
    assert_eq!(posts().len(), 2);
    assert_eq!(posts()[1], sent[0]);
    assert_eq!(desk.board.lock().unwrap().compute_seconds, seconds);
    push_at(Utc::now());
    assert_eq!(posts().len(), 2, "an interval Fixy answered is not sent again");

    // Reopened and worked again: a second interval, a new key, and the total adds up.
    let second = ago(30);
    work(&task, TaskStatus::Open);
    work(&task, TaskStatus::InProgress);
    push_at(second);
    work(&task, TaskStatus::AwaitingMerge);
    push_at(Utc::now());
    let sent = posts();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2]["key"], format!("cassy:{task}:{}", second.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
    let again = sent[2]["seconds"].as_u64().unwrap();
    assert!((30..=32).contains(&again), "{again}");
    assert_eq!(desk.board.lock().unwrap().compute_seconds, seconds + again);
}

#[test]
fn closing_posts_one_note_and_a_failed_write_back_is_noted_once_then_retried_on_the_next_push() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let desk = Desk::new(Board { status: "in_progress".into(), version: 3, notes_land_with_500: true, ..Board::default() });
    let task = desk.task(true);
    desk.close(&task, "Shipped the export");

    // No key saved: the task stays closed, one note on it says why, and a repeat adds none.
    let missing = || -> anyhow::Result<FixyClient> { Err(anyhow::anyhow!("no Fixy key is saved")) };
    assert_eq!(push(&missing, &desk.store, desk.root.path(), None).unwrap().failed.len(), 1);
    assert_eq!(push(&missing, &desk.store, desk.root.path(), None).unwrap().failed.len(), 1);
    assert_eq!((desk.failures_noted(&task), desk.fake.total()), (1, 0));
    assert_eq!(desk.store.get(&task).unwrap().status, TaskStatus::Closed);

    // The note lands but Fixy answers 500: its outcome is unknown, so it is reconciled, not resent.
    let uncertain = desk.push();
    assert_eq!(uncertain.failed.len(), 1, "{uncertain:?}");
    assert_eq!(desk.board.lock().unwrap().status, "done", "no active custom statuses: the built-in id");
    assert_eq!(desk.failures_noted(&task), 2, "a different failure is noted");
    assert!(desk.push().failed.is_empty());
    assert_eq!(desk.fake.requests("POST /workspaces/w1/items/a1/notes"), 1);
    assert_eq!(desk.board.lock().unwrap().notes.len(), 1);
    assert!(desk.board.lock().unwrap().notes[0]["message"].as_str().unwrap().contains("Shipped the export"));

    let before = desk.fake.total();
    desk.push();
    assert_eq!(desk.fake.total(), before, "nothing left to write");
}

#[test]
fn a_report_attaches_through_the_upload_flow_replaces_by_name_and_retries_a_failed_registration() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let desk = Desk::new(Board { status: "todo".into(), version: 1, first_url_expired: true, ..Board::default() });
    let task = desk.task(true);
    let reports = tempfile::tempdir().unwrap();
    let report = reports.path().join("SOW.pdf");
    std::fs::write(&report, b"%PDF first").unwrap();
    let attach = |file: &Path| queue_report(&|| desk.client(), &desk.store, desk.root.path(), &task, file);

    assert!(attach(&report).unwrap().failed.is_empty());
    {
        let board = desk.board.lock().unwrap();
        assert_eq!(board.attachments.len(), 1);
        assert_eq!(board.attachments[0]["fileName"], "SOW.pdf");
        assert_eq!(board.stored["items/a1/2-SOW.pdf"].0, b"%PDF first");
        assert!(!board.key_leaked_to_storage);
    }
    assert_eq!(desk.fake.requests("POST /workspaces/w1/items/a1/attachments/upload-url"), 2, "an expired URL is replaced once");
    assert_eq!(desk.fake.requests("PUT /storage/1") + desk.fake.requests("PUT /storage/2"), 2);

    std::fs::write(&report, b"%PDF second, longer").unwrap();
    assert!(attach(&report).unwrap().failed.is_empty());
    {
        let board = desk.board.lock().unwrap();
        assert_eq!(board.attachments.len(), 1, "the same name is replaced, not duplicated");
        assert_eq!(board.attachments[0]["fileSize"], 19);
    }
    assert_eq!(desk.fake.requests("POST /workspaces/w1/items/a1/attachments"), 1);
    assert_eq!(desk.fake.requests("PATCH /workspaces/w1/items/a1/attachments/r1"), 1);

    // A failed registration leaves the report queued for the next push.
    let other = reports.path().join("Round2.pdf");
    std::fs::write(&other, b"%PDF round two").unwrap();
    desk.board.lock().unwrap().register_fails = true;
    assert_eq!(attach(&other).unwrap().failed.len(), 1);
    assert_eq!(desk.board.lock().unwrap().attachments.len(), 1);
    assert_eq!(desk.failures_noted(&task), 1);
    assert!(desk.push().failed.is_empty());
    assert_eq!(desk.board.lock().unwrap().attachments.len(), 2);

    let text = reports.path().join("notes.txt");
    std::fs::write(&text, b"x").unwrap();
    assert!(attach(&text).is_err(), "only a PDF is attached");
}

#[test]
fn a_ticket_reopened_after_its_task_closed_is_reported_and_noted_once_and_the_task_stays_closed() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let desk = Desk::new(Board { status: "todo".into(), version: 1, ..Board::default() });
    let task = desk.task(true);
    let client = desk.client().unwrap();
    let mapping = Mapping { workspace: "w1".into(), project: "p1".into() };
    let pull = || sync(&client, &desk.store, desk.root.path(), &mapping).unwrap();
    let noted = || desk.store.get(&task).unwrap().notes.matches("marker=fixy-reopened").count();

    desk.close(&task, "Shipped the login fix");
    assert!(pull().reopened.is_empty(), "a done status not yet written is not a reopening");
    desk.push();
    assert_eq!(desk.board.lock().unwrap().status, "done");

    let move_to = |status: &str| {
        let mut board = desk.board.lock().unwrap();
        board.status = status.into();
        board.version += 1;
    };
    move_to("todo");
    assert_eq!(pull().reopened, [task.clone()]);
    assert_eq!(noted(), 1);
    assert!(pull().reopened.is_empty(), "one reopening is reported once");
    move_to("in_progress");
    assert!(pull().reopened.is_empty(), "work on the reopened ticket is not another reopening");
    assert_eq!(noted(), 1);
    assert_eq!(desk.store.get(&task).unwrap().status, TaskStatus::Closed);
    desk.push();
    assert_eq!(desk.board.lock().unwrap().status, "in_progress", "write-back never undoes the reopening");
}

#[test]
fn an_item_created_from_a_task_links_it_so_sync_updates_it_and_an_uncertain_create_links_instead_of_repeating() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let desk = Desk::new(Board { status: "todo".into(), version: 1, ..Board::default() });
    let client = desk.client().unwrap();
    let titled = |title: &str| {
        let id = desk.task(false);
        desk.edit(&id, |task| task.title = title.into());
        id
    };
    let create = |task: &str| create_item(&client, &desk.store, desk.root.path(), "w1", Some(task), json!({"projectId": "p1"}).as_object().unwrap().clone());
    let link = |task: &str| desk.store.get(task).unwrap().external_ref;

    let export = titled("Add export");
    let created = create(&export).unwrap();
    assert_eq!((link(&export), created.found), (Some("fixy:w1/i1".to_owned()), false));
    assert_eq!(desk.board.lock().unwrap().made[0]["title"], "Add export");
    assert!(create(&export).is_err(), "a linked task is not created again");

    for (title, expected_link, response) in [
        ("Add search", "fixy:w1/i2", (500, json!({"error": "storage"}))),
        ("Add filters", "fixy:w1/i3", (201, Value::String("{".to_owned()))),
        ("Add sorting", "fixy:w1/i4", (201, json!({}))),
    ] {
        let task = titled(title);
        let status = response.0;
        let malformed = response.1.is_string();
        desk.board.lock().unwrap().create_response = Some(response);
        let error = create(&task).unwrap_err();
        assert!(matches!(
            (status, malformed, error.downcast_ref::<FixyError>()),
            (500, false, Some(FixyError::Uncertain { .. })) | (201, true, Some(FixyError::Decode(_))) | (201, false, None)
        ), "{error:#}");
        assert_eq!(link(&task), None);
        let posts = desk.fake.requests("POST /workspaces/w1/items");
        let lists = desk.fake.requests("GET /workspaces/w1/items");
        let found = create(&task).unwrap();
        assert_eq!((link(&task).as_deref(), found.found), (Some(expected_link), true));
        assert_eq!(desk.fake.requests("POST /workspaces/w1/items"), posts, "never resent");
        assert_eq!(desk.fake.requests("GET /workspaces/w1/items"), lists + 1);
    }

    let pulled = sync(&client, &desk.store, desk.root.path(), &Mapping { workspace: "w1".into(), project: "p1".into() }).unwrap();
    assert_eq!((pulled.created.len(), pulled.unassigned.len()), (1, 0), "only a1 is new, and the created items stay assigned: {pulled:?}");
    assert_eq!(desk.store.list(None).unwrap().len(), 5);
}

#[test]
fn an_edit_sends_the_version_last_read_and_a_rival_change_is_refused_until_read_again() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let desk = Desk::new(Board { status: "todo".into(), version: 1, ..Board::default() });
    let client = desk.client().unwrap();
    let item = ItemRef::parse("fixy:w1/a1").unwrap();
    let edit = |title: &str| edit_item(&client, desk.root.path(), &item, json!({"title": title}).as_object().unwrap().clone());

    show_item(&client, desk.root.path(), &item).unwrap();
    for (child, fields) in [
        (Child::Notes, json!({"message": "Reproduced on Safari"})),
        (Child::Assets, json!({"kind": "text", "storageKey": "safari-log"})),
        (Child::Chats, json!({"role": "user", "content": "Reproduced on Safari"})),
    ] {
        let record = client.write("POST", &item.child(child, None), &fields).unwrap();
        let id = record_id(&record).unwrap();
        let path = item.child(child, Some(&id));
        client.write("PATCH", &path, &fields).unwrap();
        client.delete(&path).unwrap();
    }
    let stale = edit("Fix login on Safari").unwrap_err();
    assert!(matches!(stale.downcast_ref::<FixyError>(), Some(FixyError::Conflict)), "{stale:#}");
    assert!(desk.board.lock().unwrap().fields.is_empty(), "the rival change stands");

    show_item(&client, desk.root.path(), &item).unwrap();
    edit("Fix login on Safari").unwrap();
    edit("Fix login everywhere").unwrap();
    let board = desk.board.lock().unwrap();
    assert_eq!((board.fields["title"].as_str(), board.version), (Some("Fix login everywhere"), 12));
}

#[tokio::test]
async fn fixy_mcp_creates_and_links_a_ticket_and_refuses_an_edit_at_a_stale_version() {
    use crate::mcp::{CasCore, CasService};
    use rmcp::{ServiceExt, model::CallToolRequestParams};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let board = Arc::new(Mutex::new(Board { status: "todo".into(), version: 1, ..Board::default() }));
    let fake = board_fake(&board);
    let root = env.home().join("work");
    let cas_dir = project(&root, "alpha", &fake);
    env.set("GIT_CEILING_DIRECTORIES", &root);
    env.set("CAS_ROOT", &cas_dir);
    let mut config = std::fs::read_to_string(cas_dir.join("config.toml")).unwrap();
    config.push_str("workspace = \"w1\"\nproject = \"p1\"\n");
    std::fs::write(cas_dir.join("config.toml"), config).unwrap();
    connect(&cas_dir, &Config::load(&cas_dir).unwrap(), || Ok("good-key".into())).unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let task = Task::new(store.generate_id().unwrap(), "Add CSV export".into());
    store.add(&task).unwrap();

    let service = CasService::new(CasCore::with_daemon(cas_dir, None, None), #[cfg(feature = "mcp-proxy")] None);
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        service.serve(server_io).await.unwrap().waiting().await.unwrap();
    });
    let client = ().serve(client_io).await.unwrap();
    let call = async |arguments: Value| {
        client.call_tool(CallToolRequestParams::new("fixy").with_arguments(arguments.as_object().unwrap().clone()))
            .await.unwrap()
    };

    let created = call(json!({"action": "create", "task_id": task.id})).await;
    assert_eq!(created.is_error, Some(false));
    let created = created.structured_content.unwrap();
    assert_eq!(created["external_ref"], "fixy:w1/i1");
    assert_eq!(store.get(&task.id).unwrap().external_ref.as_deref(), Some("fixy:w1/i1"));
    assert_eq!(fake.requests("GET /workspaces/w1/items"), 0);
    {
        let board = board.lock().unwrap();
        assert_eq!(board.made[0]["projectId"], "p1");
        assert_eq!(board.made[0]["title"], "Add CSV export");
        assert_eq!(board.made[0]["assignee"], "u1");
    }

    let fields = json!({
        "title": "Fix the login form",
        "description": "Restore keyboard submission",
        "assignee": "u2",
        "dueDate": "2026-12-08",
        "priority": 2,
        "status": "in_progress",
    });
    let edited = call(json!({"action": "edit", "item": "a1", "fields": fields})).await;
    assert_eq!(edited.is_error, Some(false));
    let edited = edited.structured_content.unwrap();
    assert_eq!(edited, json!({"external_ref":"fixy:w1/a1","item":{"id":"a1","version":2}}));
    {
        let mut board = board.lock().unwrap();
        let item = board.item();
        for (field, value) in fields.as_object().unwrap() {
            assert_eq!(item[field], *value, "{field}");
        }
        board.fields.insert("title".into(), json!("Fix the signup form too"));
        board.version += 1;
    }

    let stale = call(json!({"action": "edit", "item": "a1", "fields": {"title": "Fix login only"}})).await;
    assert_eq!(stale.is_error, Some(true));
    assert_eq!(stale.structured_content.unwrap()["code"], "fixy_conflict");
    let item = board.lock().unwrap().item();
    assert_eq!(item["title"], "Fix the signup form too");
    assert_eq!(item["version"], 3);

    client.cancel().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn closing_through_the_core_close_path_writes_the_ticket_back() {
    use crate::mcp::CasCore;
    use crate::mcp::tools::{IdRequest, TaskCloseRequest};
    use cas_types::{Agent, AgentRole};
    use rmcp::handler::server::wrapper::Parameters;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let board = Arc::new(Mutex::new(Board { status: "todo".into(), version: 1, ..Board::default() }));
    let fake = board_fake(&board);
    let root = env.home().join("work");
    let cas_dir = project(&root, "alpha", &fake);
    env.set("GIT_CEILING_DIRECTORIES", &root);
    env.set("CAS_ROOT", &cas_dir);
    connect(&cas_dir, &Config::load(&cas_dir).unwrap(), || Ok("good-key".into())).unwrap();
    crate::store::open_store(&cas_dir).unwrap().init().unwrap();
    crate::store::open_task_store(&cas_dir).unwrap().init().unwrap();
    crate::store::open_rule_store(&cas_dir).unwrap().init().unwrap();
    crate::store::open_skill_store(&cas_dir).unwrap().init().unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("fixy-test".into(), "test-agent".into(), AgentRole::Standard)).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing("fixy-test".into());

    let create = json!({"title": "Fix login", "depth": "light", "risk": "none", "external_ref": "fixy:w1/a1"});
    core.cas_task_create(Parameters(serde_json::from_value(create).unwrap())).await.unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    let id = store.list(None).unwrap().into_iter().find(|task| task.external_ref.as_deref() == Some("fixy:w1/a1")).unwrap().id;
    core.cas_task_start(Parameters(IdRequest { id: id.clone() })).await.unwrap();
    core.cas_task_close(Parameters(TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: id.clone(),
        reason: Some("Shipped the login fix".into()),
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    }))
    .await
    .unwrap();
    assert_eq!(store.get(&id).unwrap().status, TaskStatus::Closed);

    let written = || {
        let board = board.lock().unwrap();
        (board.status.clone(), board.notes.len())
    };
    for _ in 0..300 {
        if written() == ("done".to_owned(), 1) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(written(), ("done".to_owned(), 1));
    assert!(board.lock().unwrap().notes[0]["message"].as_str().unwrap().contains("Shipped the login fix"));
}

#[test]
fn a_worker_reaches_its_tickets_attachments_by_task_id_and_a_delete_asks_first() {
    #[derive(clap::Parser)]
    struct Fixy {
        #[command(subcommand)]
        command: crate::cli::fixy_cmd::FixyCommands,
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let board = Arc::new(Mutex::new(Board { status: "todo".into(), version: 1, ..Board::default() }));
    let fake = board_fake(&board);
    let root = env.home().join("work");
    let cas_dir = project(&root, "alpha", &fake);
    env.set("GIT_CEILING_DIRECTORIES", &root);
    connect(&cas_dir, &Config::load(&cas_dir).unwrap(), || Ok("good-key".into())).unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let mut task = Task::new(store.generate_id().unwrap(), "Fix login".into());
    task.external_ref = Some("fixy:w1/a1".into());
    store.add(&task).unwrap();

    let files = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| {
        let path = files.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let (brief, sheet, saved) = (file("brief.txt", "first draft"), file("sheet.csv", "a,b\n1,2\n"), file("saved.csv", "local edits"));
    let cas = |args: &[&str], confirm: &dyn Fn(&str) -> anyhow::Result<bool>| {
        let parsed = <Fixy as clap::Parser>::try_parse_from(std::iter::once("fixy").chain(args.iter().copied())).unwrap();
        crate::cli::fixy_cmd::run(&parsed.command, &cas_dir, false, false, confirm)
    };
    let unasked = |_: &str| -> anyhow::Result<bool> { panic!("--yes deletes without asking") };
    let refuse = |_: &str| -> anyhow::Result<bool> { Ok(false) };
    let id = task.id.as_str();

    cas(&["attachment", "upload", id, brief.as_str()], &unasked).unwrap();
    // Fixy refuses a video with HTTP 400; the error names the type and the url-asset route.
    let clip = file("clip.mp4", "not really a video");
    let refused = format!("{:#}", cas(&["attachment", "upload", id, clip.as_str()], &unasked).unwrap_err());
    assert!(refused.contains("clip.mp4 (application/octet-stream)") && refused.contains("--set kind=url"), "{refused}");
    assert_eq!(board.lock().unwrap().attachments.len(), 1, "a refused file attaches nothing");
    cas(&["attachment", "replace", id, "r1", sheet.as_str()], &unasked).unwrap();
    cas(&["attachment", "rename", id, "r1", "data.csv"], &unasked).unwrap();
    let download = ["attachment", "download", id, "r1", "--output", saved.as_str()];
    let refused = cas(&download, &unasked).unwrap_err();
    assert_eq!(refused.downcast_ref::<std::io::Error>().map(std::io::Error::kind), Some(std::io::ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "local edits");
    cas(&[download.as_slice(), &["--force"]].concat(), &unasked).unwrap();
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "a,b\n1,2\n");
    {
        let board = board.lock().unwrap();
        assert_eq!(board.attachments.len(), 1);
        assert_eq!(board.attachments[0]["fileName"], "data.csv");
        assert_eq!(board.attachments[0]["mimeType"], "text/csv");
        assert_eq!(board.version, 4);
        assert!(!board.key_leaked_to_storage);
    }

    cas(&["attachment", "delete", id, "r1"], &refuse).unwrap();
    assert_eq!((board.lock().unwrap().attachments.len(), fake.requests("DELETE /workspaces/w1/items/a1/attachments/r1")), (1, 0));
    cas(&["attachment", "delete", id, "r1", "--yes"], &unasked).unwrap();
    let board = board.lock().unwrap();
    assert!(board.attachments.is_empty());
    assert_eq!(board.version, 5);
}
