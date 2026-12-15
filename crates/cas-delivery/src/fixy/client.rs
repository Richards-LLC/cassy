//! Fixy integration API client. Reads retry on 429, 5xx and transport
//! failures with bounded backoff; writes retry only on 429, which Fixy
//! rejects before running them. A write with an unknown outcome is
//! `Uncertain` and is never resent: the caller reconciles first. Upload
//! bytes go to the signed storage URL Fixy hands out, never with the key.
use std::collections::VecDeque;
use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::meta::values::{check_fixy_base_url, is_secure_fixy_url};

pub use crate::config::meta::values::FIXY_DEFAULT_BASE_URL as DEFAULT_BASE_URL;

const ATTEMPTS: u32 = 4;
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Fixy throttles at 200 requests a minute; stay under it.
const WINDOW: Duration = Duration::from_secs(60);
const WINDOW_REQUESTS: usize = 190;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_DOWNLOAD: u64 = 100 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FixyError {
    #[error("Fixy refused the API key (401)")]
    Unauthorized,
    #[error("Fixy denied access to this workspace (403)")]
    Forbidden,
    #[error("Fixy has no such item (404)")]
    NotFound,
    #[error("the Fixy item changed since it was read (409); read it again before writing")]
    Conflict,
    #[error("Fixy is still throttling after retries (429)")]
    RateLimited,
    #[error("the upload URL was refused (HTTP {0}); it expires after an hour, so ask for a new one")]
    UploadRejected(u16),
    #[error("Fixy returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("Fixy {method} {path} outcome is unknown ({reason}); not resent, reconcile before writing again")]
    Uncertain { method: String, path: String, reason: String },
    #[error("cannot reach Fixy: {0}")]
    Transport(String),
    #[error("unexpected Fixy response: {0}")]
    Decode(String),
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Me {
    pub uid: String,
    pub display_name: String,
    pub key_name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Workspace {
    pub uid: String,
    pub name: String,
    pub projects: Vec<Project>,
    /// The active custom statuses; none means Fixy's built-in ones apply.
    pub workspace_statuses: Vec<WorkspaceStatus>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct WorkspaceStatus {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Project {
    pub uid: String,
    pub name: String,
    pub slug: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub assignee: Option<String>,
    pub due_date: Option<String>,
    /// Sent back as `expectedVersion` on updates.
    pub version: Option<u64>,
}

#[derive(Debug)]
pub enum Download {
    File(Vec<u8>),
    Link(String),
}

pub struct FixyClient {
    base: url::Url,
    key: String,
    agent: ureq::Agent,
    sent: Mutex<VecDeque<Instant>>,
}

impl FixyClient {
    /// The key travels with every request, so plain HTTP is refused except
    /// on this machine.
    pub fn check_base_url(base: &str) -> anyhow::Result<url::Url> {
        check_fixy_base_url(base)
    }

    pub fn new(base: &str, key: &str) -> anyhow::Result<Self> {
        Ok(Self {
            base: Self::check_base_url(base)?,
            key: key.trim().to_owned(),
            agent: ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build(),
            sent: Mutex::default(),
        })
    }

    pub fn me(&self) -> Result<Me, FixyError> {
        decode(self.send("GET", &["me"], &[], None)?)
    }

    pub fn workspaces(&self) -> Result<Vec<Workspace>, FixyError> {
        decode(self.send("GET", &["workspaces"], &[], None)?)
    }

    /// Every item matching `query`, following `nextOffset` until it is null.
    pub fn items(&self, workspace: &str, query: &[(&str, String)]) -> Result<Vec<Item>, FixyError> {
        let mut query = query.to_vec();
        query.push(("limit", "100".to_owned()));
        self.list(&["workspaces", workspace, "items"], &query)?
            .into_iter()
            .map(|item| serde_json::from_value(item).map_err(|error| FixyError::Decode(error.to_string())))
            .collect()
    }

    pub fn item(&self, workspace: &str, item: &str) -> Result<Item, FixyError> {
        serde_json::from_value(self.get(&["workspaces", workspace, "items", item])?).map_err(|error| FixyError::Decode(error.to_string()))
    }

    /// One record at `segments`: a full item or a child record.
    pub fn get(&self, segments: &[&str]) -> Result<Value, FixyError> {
        decode(self.send("GET", segments, &[], None)?).map(unwrap_data)
    }

    /// Every record of a collection (items, or an item's `notes`,
    /// `attachments`, ...), as a bare array or a page whose `nextOffset` is
    /// followed.
    pub fn list(&self, segments: &[&str], query: &[(&str, String)]) -> Result<Vec<Value>, FixyError> {
        let mut rows = Vec::new();
        let mut offset = 0;
        loop {
            let mut params = query.to_vec();
            if offset > 0 {
                params.push(("offset", offset.to_string()));
            }
            let (page, next) = match decode::<Value>(self.send("GET", segments, &params, None)?)? {
                Value::Array(page) => (page, None),
                Value::Object(mut page) => match page.remove("data") {
                    Some(Value::Array(data)) => (data, page.get("nextOffset").and_then(Value::as_u64)),
                    _ => return Err(FixyError::Decode("list response has no data array".to_owned())),
                },
                _ => return Err(FixyError::Decode("list response is neither an array nor a page".to_owned())),
            };
            rows.extend(page);
            match next {
                None => return Ok(rows),
                Some(next) if next > offset => offset = next,
                Some(next) => return Err(FixyError::Decode(format!("nextOffset {next} does not advance past {offset}"))),
            }
        }
    }

    /// An attachment's contents (`.../attachments/R/download`): the bytes of
    /// a file Fixy stores, or the URL of an external link, which is fetched
    /// separately and never with the Fixy key.
    pub fn download(&self, segments: &[&str]) -> Result<Download, FixyError> {
        let response = self.send("GET", segments, &[], None)?;
        let file = response.header("Content-Disposition").is_some_and(|value| value.trim_start().starts_with("attachment"));
        if !file && response.content_type() == "application/json" {
            let link: Value = decode(response)?;
            return link["url"].as_str().map(|url| Download::Link(url.to_owned())).ok_or_else(|| FixyError::Decode("download sent neither a file nor a url".to_owned()));
        }
        let mut bytes = Vec::new();
        response.into_reader().take(MAX_DOWNLOAD + 1).read_to_end(&mut bytes).map_err(|error| FixyError::Transport(error.to_string()))?;
        if bytes.len() as u64 > MAX_DOWNLOAD {
            return Err(FixyError::Decode(format!("the file is over {} MiB", MAX_DOWNLOAD >> 20)));
        }
        Ok(Download::File(bytes))
    }

    /// PUT `bytes` to the signed storage URL Fixy issued for an upload. The
    /// Fixy key is not sent there. A refused URL is `UploadRejected`: it has
    /// expired or was already used, and the caller asks for a new one.
    pub fn put_upload(&self, url: &str, mime: &str, bytes: &[u8]) -> Result<(), FixyError> {
        let url = url::Url::parse(url).map_err(|error| FixyError::Decode(format!("upload URL: {error}")))?;
        if !is_secure_fixy_url(&url) {
            return Err(FixyError::Decode("upload URL must use https".to_owned()));
        }
        match self.agent.request_url("PUT", &url).set("Content-Type", mime).timeout(UPLOAD_TIMEOUT).send_bytes(bytes) {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(status @ (400 | 401 | 403 | 404), _)) => Err(FixyError::UploadRejected(status)),
            Err(ureq::Error::Status(status, response)) => {
                Err(FixyError::Status { status, body: response.into_string().unwrap_or_default().chars().take(300).collect() })
            }
            Err(ureq::Error::Transport(error)) => Err(FixyError::Transport(error.to_string())),
        }
    }

    /// Delete the record at `segments`. Like any write, it is not resent.
    pub fn delete(&self, segments: &[&str]) -> Result<(), FixyError> {
        self.send("DELETE", segments, &[], None).map(drop)
    }

    /// One write (`POST`, `PATCH`, `PUT`, `DELETE`) to `segments` under the
    /// base URL. Send `expectedVersion` in `body` on updates; a stale one is
    /// `Conflict`. Returns the response JSON, `Null` when there is none.
    pub fn write(&self, method: &str, segments: &[&str], body: &Value) -> Result<Value, FixyError> {
        let text = self.send(method, segments, &[], Some(body))?.into_string().map_err(|error| FixyError::Decode(error.to_string()))?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map(unwrap_data).map_err(|error| FixyError::Decode(error.to_string()))
    }

    fn send(&self, method: &str, segments: &[&str], query: &[(&str, String)], body: Option<&Value>) -> Result<ureq::Response, FixyError> {
        let mut url = self.base.clone();
        url.path_segments_mut().expect("checked base URL").pop_if_empty().extend(segments);
        let read = method == "GET";
        let mut attempt = 0;
        loop {
            attempt += 1;
            let last = attempt == ATTEMPTS;
            self.throttle();
            let mut request = self.agent.request_url(method, &url).set("Authorization", &format!("Bearer {}", self.key));
            for (name, value) in query {
                request = request.query(name, value);
            }
            let result = match body {
                Some(body) => request.send_json(body),
                None => request.call(),
            };
            let wait = match result {
                Ok(response) => return Ok(response),
                Err(ureq::Error::Status(status, response)) if !last && (status == 429 || (read && status >= 500)) => {
                    crate::cloud::rate_limit::retry_after(&response).map_or(Duration::from_secs(1 << attempt), |wait| wait.min(MAX_BACKOFF))
                }
                Err(ureq::Error::Transport(_)) if read && !last => Duration::from_secs(1 << attempt),
                Err(ureq::Error::Status(status, response)) => {
                    return Err(match status {
                        401 => FixyError::Unauthorized,
                        403 => FixyError::Forbidden,
                        404 => FixyError::NotFound,
                        409 => FixyError::Conflict,
                        429 => FixyError::RateLimited,
                        500.. if !read => uncertain(method, url.path(), format!("HTTP {status}")),
                        _ => FixyError::Status { status, body: response.into_string().unwrap_or_default().chars().take(300).collect() },
                    });
                }
                Err(ureq::Error::Transport(error)) if read => return Err(FixyError::Transport(error.to_string())),
                Err(ureq::Error::Transport(error)) => return Err(uncertain(method, url.path(), error.to_string())),
            };
            std::thread::sleep(wait);
        }
    }

    /// Hold each request until fewer than `WINDOW_REQUESTS` went out in the
    /// last `WINDOW`.
    fn throttle(&self) {
        let mut sent = self.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        while sent.front().is_some_and(|at| now.duration_since(*at) >= WINDOW) {
            sent.pop_front();
        }
        if sent.len() >= WINDOW_REQUESTS {
            std::thread::sleep(WINDOW.saturating_sub(now.duration_since(sent[0])));
            sent.pop_front();
        }
        sent.push_back(Instant::now());
    }
}

fn uncertain(method: &str, path: &str, reason: String) -> FixyError {
    FixyError::Uncertain { method: method.to_owned(), path: path.to_owned(), reason }
}

/// A record, whether or not Fixy wraps it in `data`.
fn unwrap_data(value: Value) -> Value {
    match value {
        Value::Object(mut fields) if !fields.contains_key("id") && matches!(fields.get("data"), Some(Value::Object(_))) => {
            fields.remove("data").unwrap_or_default()
        }
        value => value,
    }
}

fn decode<T: DeserializeOwned>(response: ureq::Response) -> Result<T, FixyError> {
    response.into_json().map_err(|error| FixyError::Decode(error.to_string()))
}
