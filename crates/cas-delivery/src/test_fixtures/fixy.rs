//! Fixtures shared by `delivery_tests::fixy` and `cas-cli/src/delivery_app_tests/fixy.rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use chrono::Utc;
use serde_json::{Value, json};

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    /// The request carried the good key.
    pub authorized: bool,
    pub host: String,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Request {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// A fake Fixy API on 127.0.0.1. `respond` answers each request; every
/// request is logged as `METHOD path`. Paths under `/storage/` stand for the
/// signed upload storage and need no key. String answers are sent verbatim.
pub struct Fake {
    pub url: String,
    pub log: Arc<Mutex<Vec<String>>>,
    pub server: Arc<tiny_http::Server>,
}

impl Fake {
    pub fn start(respond: impl Fn(&Request) -> (u16, Value) + Send + 'static) -> Self {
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

    pub fn requests(&self, line: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|seen| *seen == line).count()
    }

    pub fn total(&self) -> usize {
        self.log.lock().unwrap().len()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

/// `<root>/<name>/.cas` with secrets kept in `<root>/creds/<project>`.
pub fn project(root: &Path, name: &str, fake: &Fake) -> PathBuf {
    let cas_dir = root.join(name).join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[secrets]\ndestination = \"{}/creds/<project>\"\n\n[fixy]\nbase_url = \"{}\"\n", root.display(), fake.url),
    )
    .unwrap();
    cas_dir
}

pub fn me() -> Value {
    json!({"uid": "u1", "displayName": "Daniel", "keyName": "daniel-cassy"})
}

/// Workspace `w1` with one item `a1`. It enforces `expectedVersion`, keeps
/// notes and attachments, and hands out storage URLs that take bytes only
/// without the Fixy key.
#[derive(Default)]
pub struct Board {
    /// Active custom statuses; none means the built-in ones.
    pub statuses: Vec<Value>,
    pub status: String,
    pub version: u64,
    /// Fields other than status written to the item.
    pub fields: serde_json::Map<String, Value>,
    pub deleted: bool,
    /// Items created beside `a1`.
    pub made: Vec<Value>,
    pub create_response: Option<(u16, Value)>,
    pub notes: Vec<Value>,
    pub assets: Vec<Value>,
    pub chats: Vec<Value>,
    /// A note POST is stored but answered 500.
    pub notes_land_with_500: bool,
    /// The next item PATCH finds that someone else changed the item first.
    pub rival_edits_next: bool,
    pub attachments: Vec<Value>,
    /// Stored bytes and MIME type by file path.
    pub stored: HashMap<String, (Vec<u8>, String)>,
    /// File path by storage path.
    pub grants: HashMap<String, String>,
    pub expired: HashSet<String>,
    /// The first upload URL handed out has already expired.
    pub first_url_expired: bool,
    /// The next attachment registration is answered 500 without being stored.
    pub register_fails: bool,
    pub key_leaked_to_storage: bool,
    /// Compute-time bodies received, and the total of those whose key was new.
    pub compute_posts: Vec<Value>,
    pub compute_seconds: u64,
    /// The next compute-time POST is applied but answered 500.
    pub compute_answer_lost: bool,
}

impl Board {
    pub fn item(&self) -> Value {
        let mut item = json!({"id": "a1", "projectId": "p1", "title": "Fix login", "description": "", "status": self.status,
               "assignee": "u1", "version": self.version, "attachments": self.attachments});
        item.as_object_mut().unwrap().extend(self.fields.clone());
        item
    }

    /// Whether a registration's file was stored with its size and type.
    pub fn stored_as(&self, body: &Value) -> bool {
        let stored = self.stored.get(body["fileUrl"].as_str().unwrap_or_default());
        stored.is_some_and(|(bytes, mime)| json!(bytes.len()) == body["fileSize"] && body["mimeType"] == json!(mime))
    }
}

/// The content types Fixy takes for an item attachment (its integration guide).
pub const ATTACHMENT_TYPES: [&str; 12] = [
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

pub fn board_fake(board: &Arc<Mutex<Board>>) -> Fake {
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
