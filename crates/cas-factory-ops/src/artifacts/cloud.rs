//! Cloud client for the three-step artifact upload (petra-stella-cloud#84).
//!
//! `begin` → streaming `PUT` to the returned upload URL → `complete`, and
//! `GET /api/artifacts/{id}/url` for a short-lived signed view URL once the
//! artifact is committed (cassy#910).
//!
//! Two properties this module exists to hold:
//!
//! * **The bearer never leaves Cassy's own origin.** The URL `begin` returns
//!   points at an object store, is itself a credential, and must be treated as
//!   one: no `Authorization` header is attached to the `PUT`, the URL is never
//!   logged, stored, or included in a failure report, and it is checked to be
//!   `https` (or loopback, so tests can run) before a single byte is sent.
//! * **A failure names its step.** A partial upload is ambiguous unless the
//!   report says which of the three calls failed and what the server actually
//!   said, so [`UploadFailure`] carries both.
//!
//! The wire contract below is this client's half of #84. Until that endpoint
//! ships, `begin` answering 404 or 501 is not an error: it is the documented
//! "storage is not live yet" boundary, and the caller keeps the artifact local.

use crate::cloud::auth::CloudRequestExt;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read;
use std::time::{Duration, Instant};

/// A task read from a project the bearer is allowed to see. Keep the scope
/// beside its notes so a proof cannot be detached from its owner.
pub struct ScopedTaskNotes {
    pub team_id: Option<String>,
    pub project_id: String,
    pub notes: String,
}

const MAX_PROOF_SCOPES: usize = 32;
const MAX_PROOF_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const PROOF_LOOKUP_DEADLINE: Duration = Duration::from_secs(15);

fn validate_proof_task_id(task_id: &str) -> Result<(), String> {
    if task_id.is_empty()
        || !task_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err("invalid task id".into());
    }
    Ok(())
}

/// Matches the other cloud clients in this module tree.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// The upload itself is a file transfer, not an API round trip.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Content types the Cassy artifact flow currently sends to Cloud's object
/// store. Keep this client-side preflight aligned with the server policy; the
/// service currently delegates the final decision to the storage provider
/// (petra-stella-cloud#156 tracks an authoritative server-side policy).
const ARTIFACT_UPLOAD_MIME_ALLOWLIST: &[&str] = &[
    "application/octet-stream",
    "application/pdf",
    "application/json",
    "application/x-ndjson",
    "application/zip",
    "application/gzip",
    "application/yaml",
    "text/html",
    "text/markdown",
    "text/plain",
    "text/csv",
    "image/svg+xml",
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    // cas-6adaa: QA screencasts play inline in Commander. Cloud's contract
    // accepts both at the same 25 MiB cap; audio stays out.
    "video/webm",
    "video/mp4",
];

pub(super) fn validate_upload_mime(mime: &str) -> Result<String, UploadFailure> {
    let canonical = mime.trim().to_ascii_lowercase();
    if ARTIFACT_UPLOAD_MIME_ALLOWLIST.contains(&canonical.as_str()) {
        Ok(canonical)
    } else {
        Err(UploadFailure::UnsupportedContentType { mime: canonical })
    }
}

/// Which of the three calls a failure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadStep {
    Begin,
    Upload,
    Complete,
}

impl fmt::Display for UploadStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            UploadStep::Begin => "begin",
            UploadStep::Upload => "upload",
            UploadStep::Complete => "complete",
        })
    }
}

/// What the server was told about the bytes, and what it says it stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ArtifactDigest {
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

impl fmt::Display for ArtifactDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.sha256, self.size_bytes) {
            (Some(sha), Some(size)) => write!(f, "{sha} ({size} bytes)"),
            (Some(sha), None) => write!(f, "{sha} (size not stated)"),
            (None, Some(size)) => write!(f, "digest not stated ({size} bytes)"),
            (None, None) => f.write_str("not stated"),
        }
    }
}

/// Why an upload did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadFailure {
    /// The MIME type is outside the artifact upload allowlist. This local
    /// refusal happens before begin or the object-store PUT.
    UnsupportedContentType { mime: String },
    /// `begin` answered 404/501: this deployment has no artifact storage.
    /// A boundary to report, not an error to alarm about.
    NotLive { reason: String },
    TaskNotFound { interaction: String },
    /// `complete` answered 409: what the server stored is not what we declared.
    Mismatch {
        declared: ArtifactDigest,
        stored: ArtifactDigest,
        interaction: String,
    },
    /// Anything else, attributed to its step.
    Failed {
        step: UploadStep,
        http_status: Option<u16>,
        reason: String,
        /// The exact request/response, for a bug report against the cloud
        /// server — which lives in a different repository.
        interaction: String,
    },
}

impl UploadFailure {
    /// True when the local record should simply stay `local` and the command
    /// should still succeed.
    pub fn is_boundary(&self) -> bool {
        matches!(self, UploadFailure::NotLive { .. })
    }

    fn failed(step: UploadStep, reason: impl Into<String>, interaction: impl Into<String>) -> Self {
        UploadFailure::Failed {
            step,
            http_status: None,
            reason: reason.into(),
            interaction: interaction.into(),
        }
    }

    fn http_failed(step: UploadStep, status: u16, interaction: String) -> Self {
        Self::Failed {
            step,
            http_status: Some(status),
            reason: format!("the server answered {status}"),
            interaction,
        }
    }
}

impl fmt::Display for UploadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UploadFailure::UnsupportedContentType { mime } => write!(
                f,
                "unsupported_content_type: Cloud artifact uploads do not allow {mime}; publish a QA screencast as .webm or .mp4, or package other files as a .zip archive (application/zip)"
            ),
            UploadFailure::NotLive { reason } => write!(f, "{reason}"),
            UploadFailure::TaskNotFound { interaction } => write!(
                f, "artifact begin failed: the server answered 422\n  Failing interaction: {interaction}"
            ),
            UploadFailure::Mismatch {
                declared,
                stored,
                interaction,
            } => write!(
                f,
                "the server refused the completion: it stored {stored}, we declared {declared}. \
                 The artifact stays local and is not referenced as uploaded.\n  \
                 Failing interaction: {interaction}"
            ),
            UploadFailure::Failed {
                step,
                reason,
                interaction,
                ..
            } => write!(
                f,
                "artifact {step} failed: {reason}\n  Failing interaction: {interaction}"
            ),
        }
    }
}

impl std::error::Error for UploadFailure {}

/// What `begin` is told about the file.
#[derive(Debug, Clone, Serialize)]
pub struct BeginRequest {
    pub task_id: String,
    pub name: String,
    pub mime: String,
    pub size_bytes: u64,
    pub sha256: String,
    /// The team the task belongs to. With `project_id` it also lets a task
    /// that has not been pushed to Cloud yet name its scope; without them
    /// `begin` answers 422 for an unsynced task. Filled from the client's
    /// scope when the caller leaves it unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    /// The task's canonical project id, sent together with `team_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// What `begin` answers.
#[derive(Clone, Deserialize)]
pub struct BeginResponse {
    /// The server's id for this artifact; the local row records it.
    pub artifact_id: String,
    /// Pre-signed, short-lived, credential-bearing. Never persisted or logged.
    pub upload_url: String,
    /// Headers the object store requires on the PUT (e.g. `x-amz-acl`).
    #[serde(default)]
    pub required_headers: std::collections::BTreeMap<String, String>,
}

/// What `complete` answers.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CompleteResponse {
    /// Durable location, safe to persist. Absent while the server keeps the
    /// object private.
    #[serde(default)]
    pub url: Option<String>,
}

/// A positive acknowledgement includes deletion, not merely receipt of the request.
#[derive(Debug, Clone, Deserialize)]
pub struct RevokeResponse {
    pub artifact_id: String,
    pub revoked: bool,
    pub revoked_at: String,
}

/// What `GET /api/artifacts/{id}/url` answers: a short-lived signed URL on
/// the blob store's own origin, for viewing a committed artifact.
#[derive(Clone, Serialize, Deserialize)]
pub struct ViewUrlResponse {
    pub artifact_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// Signed and short-lived: hand it to the viewer, never persist or log it.
    pub url: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// Team-owned files have no project or task. Names are fixed so uploads
/// cannot disclose a local path.
#[derive(Clone, Copy)]
pub enum ThemeArtifact {
    Image,
    Asset,
}

pub enum ThemeUpload {
    Reused(String),
    Pending(BeginResponse),
}

impl ThemeArtifact {
    pub fn purpose(self) -> &'static str {
        match self {
            Self::Image => "theme_image",
            Self::Asset => "theme_asset",
        }
    }
}

// The signed URL is a capability; keep it out of any Debug output.
impl fmt::Debug for ViewUrlResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewUrlResponse")
            .field("artifact_id", &self.artifact_id)
            .field("url", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("name", &self.name)
            .field("mime", &self.mime)
            .field("size_bytes", &self.size_bytes)
            .finish()
    }
}

/// Why a signed view URL could not be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewFailure {
    /// The endpoint answered 404/501: no artifact storage here.
    NotLive { reason: String },
    /// 404 for the artifact: unknown, or in a team this account is not in.
    NotFound { interaction: String },
    /// 409 with the stable artifact_revoked code; no URL may be issued.
    Revoked,
    /// 409: the artifact exists but is not committed (pending or rejected).
    NotCommitted {
        status: Option<String>,
        interaction: String,
    },
    /// Anything else.
    Failed { reason: String, interaction: String },
}

impl fmt::Display for ViewFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ViewFailure::Revoked => write!(f, "artifact_revoked: Cloud has revoked this artifact"),
            ViewFailure::NotLive { reason } => write!(f, "{reason}"),
            ViewFailure::NotFound { interaction } => write!(
                f,
                "Cloud has no artifact by that id for this account.\n  Failing interaction: {interaction}"
            ),
            ViewFailure::NotCommitted {
                status,
                interaction,
            } => write!(
                f,
                "the artifact is not committed in Cloud yet ({}), so it has no view URL.\n  \
                 Failing interaction: {interaction}",
                status.as_deref().unwrap_or("status not stated")
            ),
            ViewFailure::Failed {
                reason,
                interaction,
            } => write!(
                f,
                "could not get a view URL: {reason}\n  Failing interaction: {interaction}"
            ),
        }
    }
}

impl std::error::Error for ViewFailure {}

/// Blocking client for the artifact endpoints, matching the rest of `cloud/`.
#[derive(Clone)]
pub struct ArtifactUploadClient {
    endpoint: String,
    token: String,
    timeout: Duration,
    upload_timeout: Duration,
    deadline: Option<Instant>,
    team_id: Option<String>,
    project_id: Option<String>,
}

// The derived Debug would print the bearer token; every other cloud client in
// this tree has that defect and this one does not.
impl fmt::Debug for ArtifactUploadClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArtifactUploadClient")
            .field("endpoint", &self.endpoint)
            .field("token", &"[REDACTED]")
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl ArtifactUploadClient {
    /// Revoke without opening the object or exposing upstream bodies/credentials.
    pub fn revoke(&self, artifact_id: &str, reason: &str, actor_id: &str) -> Result<RevokeResponse, String> {
        if artifact_id.is_empty() || !artifact_id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
            return Err("invalid Cloud artifact id".into());
        }
        let url = format!("{}/api/artifacts/{artifact_id}/revoke", self.endpoint);
        let response = crate::cloud::mutation_request("POST", &url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .timeout(self.timeout)
            .cloud_send_json(serde_json::json!({"reason": reason, "actor_id": actor_id}));
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(status, _)) => return Err(format!("Cloud revoke endpoint returned HTTP {status}")),
            Err(_) => return Err("Cloud revoke request could not be confirmed".into()),
        };
        let receipt: RevokeResponse = serde_json::from_reader(response.into_reader().take(16 * 1024))
            .map_err(|_| "Cloud returned an unsupported revocation receipt".to_string())?;
        if receipt.artifact_id != artifact_id || !receipt.revoked
            || chrono::DateTime::parse_from_rfc3339(&receipt.revoked_at).is_err()
        {
            return Err("Cloud did not acknowledge revocation of this artifact".into());
        }
        Ok(receipt)
    }

    /// The current project's authenticated scope does not need account-wide
    /// discovery. A cold peer can resolve its own task even on a large account.
    pub fn configured_task_notes(
        &self,
        task_id: &str,
        deadline: Instant,
    ) -> Result<Option<ScopedTaskNotes>, String> {
        validate_proof_task_id(task_id)?;
        let Some(project_id) = self.project_id.as_deref() else {
            return Ok(None);
        };
        self.task_notes_in_scope(task_id, self.team_id.as_deref(), project_id, deadline)
    }

    /// Read one named task in every visible project, with a fixed read budget.
    /// A failed scope makes the result incomplete; callers must not interpret
    /// it as proof that the artifact is absent.
    pub fn visible_task_notes(&self, task_id: &str, deadline: Instant) -> Result<Vec<ScopedTaskNotes>, String> {
        validate_proof_task_id(task_id)?;
        let mut projects_url =
            url::Url::parse(&self.endpoint).map_err(|_| "invalid Cloud endpoint".to_string())?;
        projects_url.set_path("/api/account/projects");
        let listing = self
            .proof_get_json(&projects_url, deadline)?
            .ok_or_else(|| "visible project list is unavailable".to_string())?;
        let projects = listing
            .get("projects")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "visible project list is malformed".to_string())?;
        if projects.len() > MAX_PROOF_SCOPES {
            return Err("visible project list exceeds the bounded lookup scope".into());
        }
        let mut scopes = std::collections::BTreeSet::new();
        for project in projects {
            let project_id = project
                .get("canonical_id")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "visible project has no canonical id".to_string())?;
            let team_id = match project.get("team_id") {
                Some(serde_json::Value::String(value)) if !value.is_empty() => Some(value.clone()),
                None | Some(serde_json::Value::Null) => None,
                _ => return Err("visible project has invalid team id".into()),
            };
            let expected_scope = if team_id.is_some() {
                "team"
            } else {
                "personal"
            };
            if project.get("scope").and_then(serde_json::Value::as_str) != Some(expected_scope) {
                return Err("visible project has inconsistent scope".into());
            }
            scopes.insert((team_id, project_id.to_string()));
        }
        let mut matches = Vec::new();
        for (team_id, project_id) in scopes {
            if let Some(row) = self.task_notes_in_scope(task_id, team_id.as_deref(), &project_id, deadline)? {
                matches.push(row);
            }
        }
        Ok(matches)
    }

    fn task_notes_in_scope(
        &self,
        task_id: &str,
        team_id: Option<&str>,
        project_id: &str,
        deadline: Instant,
    ) -> Result<Option<ScopedTaskNotes>, String> {
        let mut url = url::Url::parse(&self.endpoint)
            .map_err(|_| "invalid Cloud endpoint".to_string())?;
        {
            let mut path = url.path_segments_mut()
                .map_err(|_| "invalid Cloud endpoint".to_string())?;
            path.clear().push("api");
            if let Some(team_id) = team_id {
                path.push("teams").push(team_id);
            }
            // The entity endpoint takes the singular type, not a collection.
            path.push("sync").push("task").push(task_id);
        }
        url.query_pairs_mut().append_pair("project_id", project_id);
        let Some(row) = self.proof_get_json(&url, deadline)? else {
            return Ok(None);
        };
        if row.get("id").and_then(serde_json::Value::as_str) != Some(task_id) {
            return Err("scoped task response has a different id".into());
        }
        if row.get("origin_project").and_then(serde_json::Value::as_str)
            .is_some_and(|origin| origin != project_id)
        {
            return Err("scoped task response has a different project".into());
        }
        let notes = row.get("notes").and_then(serde_json::Value::as_str)
            .ok_or_else(|| "scoped task response has no notes".to_string())?;
        Ok(Some(ScopedTaskNotes {
            team_id: team_id.map(str::to_string),
            project_id: project_id.to_string(),
            notes: notes.to_string(),
        }))
    }

    fn proof_get_json(
        &self,
        url: &url::Url,
        deadline: Instant,
    ) -> Result<Option<serde_json::Value>, String> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| "artifact metadata lookup deadline exceeded".to_string())?;
        // Metadata reads carry the bearer. A redirect must never send it to
        // a location supplied by a response, even when Cloud is misconfigured.
        let agent = ureq::AgentBuilder::new().redirects(0).build();
        let response = agent
            .get(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .timeout(remaining.min(self.timeout))
            .cloud_call();
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(404, _)) => return Ok(None),
            Err(_) => return Err("scoped artifact metadata read was denied or incomplete".into()),
        };
        let mut body = Vec::new();
        response
            .into_reader()
            .take(MAX_PROOF_RESPONSE_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|_| "scoped artifact metadata response could not be read".to_string())?;
        if body.len() as u64 > MAX_PROOF_RESPONSE_BYTES {
            return Err("scoped artifact metadata response exceeds size limit".into());
        }
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|_| "scoped artifact metadata response is malformed".into())
    }

    /// Endpoint and token are parameters so tests can point the client at a
    /// mock server without touching process environment.
    pub fn new(endpoint: &str, token: &str) -> Self {
        Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            token: token.to_string(),
            timeout: DEFAULT_TIMEOUT,
            upload_timeout: UPLOAD_TIMEOUT,
            deadline: None,
            team_id: None,
            project_id: None,
        }
    }

    /// Retain the project for scoped reads in personal and team accounts.
    /// Upload defaults send it only alongside a team, as Cloud requires.
    pub fn with_scope(mut self, team_id: Option<String>, project_id: Option<String>) -> Self {
        let team_id = team_id.filter(|id| !id.trim().is_empty());
        self.project_id = project_id.filter(|id| !id.trim().is_empty());
        self.team_id = team_id;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self.upload_timeout = timeout;
        self
    }

    /// Share one publication budget across begin, PUT, complete and retries.
    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    fn remaining_timeout(&self, timeout: Duration, step: UploadStep) -> Result<Duration, UploadFailure> {
        match self.deadline {
            Some(deadline) => deadline.checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
                .map(|remaining| timeout.min(remaining))
                .ok_or_else(|| UploadFailure::failed(step, "publication deadline expired", "artifact publication")),
            None => Ok(timeout),
        }
    }

    /// Reserve an artifact id and get a place to put the bytes.
    pub fn begin(&self, request: &BeginRequest) -> Result<BeginResponse, UploadFailure> {
        let mime = validate_upload_mime(&request.mime)?;
        let mut body = request.clone();
        body.mime = mime;
        if body.team_id.is_none() {
            body.team_id = self.team_id.clone();
            if body.team_id.is_some() {
                body.project_id = body.project_id.or_else(|| self.project_id.clone());
            }
        }
        let (_, reply) = self.begin_request(&body)?;
        Self::upload_slot(&reply)
    }

    pub fn begin_theme_artifact(
        &self,
        team_id: &str,
        kind: ThemeArtifact,
        mime: &str,
        size_bytes: u64,
        sha256: &str,
    ) -> Result<ThemeUpload, UploadFailure> {
        let name = match kind {
            ThemeArtifact::Image => "Commander background",
            ThemeArtifact::Asset => "Commander scene",
        };
        let mut request = serde_json::json!({
            "purpose": kind.purpose(),
            "team_id": team_id,
            "name": name,
            "mime": mime,
            "size_bytes": size_bytes,
            "sha256": sha256,
        });
        if matches!(kind, ThemeArtifact::Image) {
            request["reuse"] = true.into();
        }
        let (status, body) = self.begin_request(&request)?;
        if status == 200 {
            let reply = serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default();
            if reply["reused"] == true && reply.get("upload_url").is_none()
                && let Some(id) = reply["artifact_id"].as_str()
                && ["team_id", "purpose", "mime", "size_bytes", "sha256"]
                    .iter().all(|&key| reply[key] == request[key])
            {
                return Ok(ThemeUpload::Reused(id.to_owned()));
            }
            return Err(UploadFailure::failed(
                UploadStep::Begin, "invalid reused theme artifact", "POST /api/artifacts/begin",
            ));
        }
        if status != 201 {
            return Err(UploadFailure::failed(
                UploadStep::Begin, "unexpected theme upload status", format!("POST /api/artifacts/begin -> {status}"),
            ));
        }
        Self::upload_slot(&body).map(ThemeUpload::Pending)
    }

    fn begin_request(&self, body: &impl Serialize) -> Result<(u16, String), UploadFailure> {
        let url = format!("{}/api/artifacts/begin", self.endpoint);
        let response = crate::cloud::mutation_request("POST", &url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json")
            .timeout(self.remaining_timeout(self.timeout, UploadStep::Begin)?)
            .cloud_send_json(body);

        let (status, body) = match classify(response) {
            Ok(ok) => ok,
            Err(transport) => {
                return Err(UploadFailure::failed(
                    UploadStep::Begin,
                    transport,
                    format!("POST {url}"),
                ));
            }
        };

        if status == 404 || status == 501 {
            return Err(UploadFailure::NotLive {
                reason: format!(
                    "Cloud artifact storage is not live on this endpoint yet (POST /api/artifacts/begin answered {status})"
                ),
            });
        }
        if !(200..300).contains(&status) {
            let interaction = format!("POST {url} -> {status}: {}", body_excerpt(&body));
            if status == 422 && serde_json::from_str::<serde_json::Value>(&body)
                .is_ok_and(|reply| reply["error"] == "task_not_found")
            {
                return Err(UploadFailure::TaskNotFound { interaction });
            }
            return Err(UploadFailure::http_failed(UploadStep::Begin, status, interaction));
        }

        Ok((status, body))
    }

    fn upload_slot(body: &str) -> Result<BeginResponse, UploadFailure> {
        let begun: BeginResponse = serde_json::from_str(body).map_err(|error| {
            UploadFailure::failed(
                UploadStep::Begin,
                format!("could not read the server's response: {error}"),
                "POST /api/artifacts/begin",
            )
        })?;
        if begun.artifact_id.trim().is_empty() {
            return Err(UploadFailure::failed(
                UploadStep::Begin,
                "the server returned no artifact id",
                "POST /api/artifacts/begin",
            ));
        }
        check_upload_url(&begun.upload_url)?;
        Ok(begun)
    }

    /// Stream `body` to the pre-signed URL. No Cassy credential is attached:
    /// the URL carries its own authority and belongs to a different origin.
    pub fn upload(
        &self,
        begun: &BeginResponse,
        mime: &str,
        size_bytes: u64,
        body: impl Read,
    ) -> Result<(), UploadFailure> {
        check_upload_url(&begun.upload_url)?;
        let mut request = ureq::put(&begun.upload_url)
            // ureq streams chunked unless the length is declared; object
            // stores reject a chunked pre-signed PUT.
            .set("Content-Length", &size_bytes.to_string())
            .timeout(self.remaining_timeout(self.upload_timeout, UploadStep::Upload)?);
        // ureq replaces headers case-sensitively. Do not first add an
        // inferred Content-Type alongside Cloud's differently-cased signed
        // header; the object store must receive exactly the signed value.
        if !begun
            .required_headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("content-type"))
        {
            request = request.set("Content-Type", &validate_upload_mime(mime)?);
        }
        for (name, value) in &begun.required_headers {
            request = request.set(name, value);
        }

        // The URL is a credential: the interaction line names the step and the
        // artifact, never the location.
        let redacted = format!("PUT <upload url for artifact {}>", begun.artifact_id);
        let (status, response_body) = match classify(request.send(body)) {
            Ok(ok) => ok,
            Err(transport) => {
                return Err(UploadFailure::failed(
                    UploadStep::Upload,
                    transport,
                    redacted,
                ));
            }
        };
        if !(200..300).contains(&status) {
            let hint = if status == 403 {
                " (the upload URL may have expired; publish again to get a fresh one)"
            } else {
                ""
            };
            return Err(UploadFailure::failed(
                UploadStep::Upload,
                format!("the object store answered {status}{hint}"),
                format!("{redacted} -> {status}: {}", body_excerpt(&response_body)),
            ));
        }
        Ok(())
    }

    /// Ask the server to verify and adopt the object.
    pub fn complete(
        &self,
        artifact_id: &str,
        declared: &ArtifactDigest,
    ) -> Result<CompleteResponse, UploadFailure> {
        let url = format!("{}/api/artifacts/{artifact_id}/complete", self.endpoint);
        let response = crate::cloud::mutation_request("POST", &url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json")
            .timeout(self.remaining_timeout(self.timeout, UploadStep::Complete)?)
            .cloud_send_json(declared);

        let (status, body) = match classify(response) {
            Ok(ok) => ok,
            Err(transport) => {
                return Err(UploadFailure::failed(
                    UploadStep::Complete,
                    transport,
                    format!("POST {url}"),
                ));
            }
        };

        if status == 409 {
            return Err(UploadFailure::Mismatch {
                declared: declared.clone(),
                stored: stored_digest(&body),
                interaction: format!("POST {url} -> 409: {}", body_excerpt(&body)),
            });
        }
        if !(200..300).contains(&status) {
            return Err(UploadFailure::http_failed(
                UploadStep::Complete,
                status,
                format!("POST {url} -> {status}: {}", body_excerpt(&body)),
            ));
        }

        // A completion with an unreadable body still committed the object;
        // treat the missing URL as "private", not as a failure.
        Ok(serde_json::from_str(&body).unwrap_or_default())
    }

    /// A short-lived signed URL for viewing a committed artifact
    /// (`GET /api/artifacts/{id}/url`). `artifact_id` is Cloud's id, the one
    /// `begin` returned.
    pub fn view_url(&self, artifact_id: &str) -> Result<ViewUrlResponse, ViewFailure> {
        let id = artifact_id.trim();
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ViewFailure::Failed {
                reason: "the Cloud artifact id is not a plain id".to_string(),
                interaction: format!("artifact id {id:?}"),
            });
        }
        let url = format!("{}/api/artifacts/{id}/url", self.endpoint);
        let response = ureq::get(&url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .timeout(self.timeout)
            .cloud_call();
        let (status, body) = match classify(response) {
            Ok(ok) => ok,
            Err(transport) => {
                return Err(ViewFailure::Failed {
                    reason: transport,
                    interaction: format!("GET {url}"),
                });
            }
        };
        let interaction = format!("GET {url} -> {status}: {}", body_excerpt(&body));
        match status {
            501 => {
                return Err(ViewFailure::NotLive {
                    reason: format!(
                        "Cloud artifact storage is not live on this endpoint yet (GET /api/artifacts/{{id}}/url answered {status})"
                    ),
                });
            }
            404 => return Err(ViewFailure::NotFound { interaction }),
            409 => {
                let value = serde_json::from_str::<serde_json::Value>(&body).ok();
                if value.as_ref().and_then(|value| value.get("error")).and_then(serde_json::Value::as_str)
                    == Some("artifact_revoked")
                {
                    return Err(ViewFailure::Revoked);
                }
                let status = value.and_then(|value| {
                        value
                            .get("status")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string)
                    });
                return Err(ViewFailure::NotCommitted {
                    status,
                    interaction,
                });
            }
            status if !(200..300).contains(&status) => {
                return Err(ViewFailure::Failed {
                    reason: format!("the server answered {status}"),
                    interaction,
                });
            }
            _ => {}
        }
        let view: ViewUrlResponse =
            serde_json::from_str(&body).map_err(|error| ViewFailure::Failed {
                reason: format!("could not read the server's response: {error}"),
                interaction: format!("GET {url} -> {status}"),
            })?;
        if !is_https_or_loopback(&view.url) {
            return Err(ViewFailure::Failed {
                reason: "the server returned a view location that is not https".to_string(),
                // Deliberately not the URL: it carries a signature.
                interaction: format!("GET {url} -> {status}"),
            });
        }
        Ok(view)
    }
}

/// `https`, or loopback `http` so a mock server can stand in.
fn is_https_or_loopback(url: &str) -> bool {
    let lowered = url.trim().to_ascii_lowercase();
    lowered.starts_with("https://")
        || lowered.starts_with("http://127.0.0.1")
        || lowered.starts_with("http://localhost")
        || lowered.starts_with("http://0.0.0.0")
}

/// Normalise ureq's split of non-2xx between `Ok` and `Err(Status)` into one
/// `(status, body)` pair. `Err` here means the request never got a response.
fn classify(response: Result<ureq::Response, ureq::Error>) -> Result<(u16, String), String> {
    match response {
        Ok(resp) => {
            let status = resp.status();
            Ok((status, resp.into_string().unwrap_or_default()))
        }
        Err(ureq::Error::Status(status, resp)) => {
            Ok((status, resp.into_string().unwrap_or_default()))
        }
        Err(ureq::Error::Transport(error)) => Err(format!("network error: {error}")),
    }
}

/// Server bodies can be full HTML error pages; keep the excerpt readable.
fn body_excerpt(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "<empty body>".to_string();
    }
    if trimmed.chars().count() <= 300 {
        return trimmed.replace('\n', " ");
    }
    let head: String = trimmed.chars().take(300).collect();
    format!("{}…", head.replace('\n', " "))
}

/// Pull the server's view of the stored object out of a 409 body, accepting
/// both a nested `stored` object and flat fields.
fn stored_digest(body: &str) -> ArtifactDigest {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return ArtifactDigest::default();
    };
    let scope = value.get("stored").unwrap_or(&value);
    ArtifactDigest {
        sha256: scope
            .get("sha256")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        size_bytes: scope.get("size_bytes").and_then(serde_json::Value::as_u64),
    }
}

/// The server hands back a URL we then send bytes to; that URL is not covered
/// by the endpoint allowlist, so it is checked here. Loopback `http` is
/// permitted so a mock server can stand in, matching `is_acceptable_endpoint`.
fn check_upload_url(url: &str) -> Result<(), UploadFailure> {
    let lowered = url.trim().to_ascii_lowercase();
    if is_https_or_loopback(url) {
        return Ok(());
    }
    Err(UploadFailure::failed(
        UploadStep::Begin,
        "the server returned an upload location that is not https",
        // Deliberately not the URL: it may carry a signature.
        format!(
            "upload URL scheme {}",
            lowered
                .split_once("://")
                .map(|(s, _)| s)
                .unwrap_or("<none>")
        ),
    ))
}

// The upload URL is a short-lived credential; the derived Debug would print it
// into any error chain or tracing field that formats this response.
impl fmt::Debug for BeginResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BeginResponse")
            .field("artifact_id", &self.artifact_id)
            .field("upload_url", &"[redacted]")
            .field("required_headers", &self.required_headers)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn begin_request() -> BeginRequest {
        BeginRequest {
            task_id: "cas-b72a".to_string(),
            name: "brief.pdf".to_string(),
            mime: "application/pdf".to_string(),
            size_bytes: 11,
            sha256: "c".repeat(64),
            team_id: None,
            project_id: None,
        }
    }

    #[tokio::test]
    async fn expired_session_reloads_login_and_retries_artifact_begin_once_cas_73d0() {
        for scenario in ["stored", "environment", "missing", "invalid_environment", "rejected_retry", "foreign_endpoint", "server_error", "route_unauthorized", "retry_unauthorized"] {
            let server = MockServer::start().await;
            let foreign = MockServer::start().await;
            let environment = matches!(scenario, "environment" | "invalid_environment" | "rejected_retry" | "foreign_endpoint" | "server_error" | "route_unauthorized" | "retry_unauthorized");
            let verify = environment && !matches!(scenario, "foreign_endpoint" | "server_error" | "route_unauthorized");
            let retry = scenario == "stored" || verify && scenario != "invalid_environment";
            let success = matches!(scenario, "stored" | "environment");
            let first_status = if scenario == "server_error" { 503 } else { 401 };
            Mock::given(method("POST")).and(path("/api/artifacts/begin"))
                .and(header("Authorization", "Bearer expired-fixture"))
                .respond_with(ResponseTemplate::new(first_status).set_body_json(serde_json::json!({
                    "error":if first_status == 503 { "upstream_unavailable" } else if scenario == "route_unauthorized" { "unauthorized" } else { "Invalid API key" }})))
                .expect(1).mount(&server).await;
            if verify {
                Mock::given(method("GET")).and(path("/api/sync/status"))
                    .and(header("Authorization", "Bearer rotated-fixture"))
                    .respond_with(ResponseTemplate::new(if scenario == "invalid_environment" { 401 } else { 200 })
                        .set_body_json(serde_json::json!({})))
                    .expect(1).mount(&server).await;
            }
            if retry {
                Mock::given(method("POST")).and(path("/api/artifacts/begin"))
                    .and(header("Authorization", "Bearer rotated-fixture"))
                    .and(body_string_contains("cas-b72a"))
                    .respond_with(ResponseTemplate::new(if success { 200 } else { 401 }).set_body_json(serde_json::json!({
                        "artifact_id":"cloud-refreshed", "upload_url":"https://storage.example/put",
                        "error":if scenario == "retry_unauthorized" { "unauthorized" } else { "Invalid API key" }})))
                    .expect(1).mount(&server).await;
            }
            let endpoint = server.uri();
            let environment_endpoint = if scenario == "foreign_endpoint" { foreign.uri() } else { endpoint.clone() };
            let result = tokio::task::spawn_blocking(move || {
                let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
                let cas_root = env.home().join("project/.cas");
                std::fs::create_dir_all(&cas_root).unwrap();
                let user_config = env.home().join(".cas/cloud.json");
                env.set("CAS_ROOT", &cas_root);
                env.set("CAS_USER_CLOUD_JSON", &user_config);
                if environment {
                    env.set("CAS_CLOUD_TOKEN", "rotated-fixture");
                    env.set("CAS_CLOUD_ENDPOINT", &environment_endpoint);
                }
                crate::cloud::CloudConfig { endpoint:endpoint.clone(),
                    token:Some(if scenario == "stored" { "rotated-fixture" } else { "expired-fixture" }.into()),
                    ..Default::default() }.save_user().unwrap();
                let result = ArtifactUploadClient::new(&endpoint, "expired-fixture").begin(&begin_request());
                if scenario == "environment" {
                    assert_eq!(crate::cloud::CloudConfig::load_user().unwrap().token.as_deref(), Some("rotated-fixture"));
                }
                result
            }).await.unwrap();
            if success { assert_eq!(result.unwrap().artifact_id, "cloud-refreshed"); }
            else {
                let error = result.err().expect("authorization or upstream failure");
                let code = if scenario == "server_error" { "upstream_unavailable" } else if matches!(scenario, "route_unauthorized" | "retry_unauthorized") { "unauthorized" } else { "cloud_session_expired" };
                assert!(error.to_string().contains(code), "{scenario}: {error}");
            }
            assert_eq!(server.received_requests().await.unwrap().len(), 1 + usize::from(verify) + usize::from(retry), "{scenario}");
            assert!(foreign.received_requests().await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn the_three_steps_succeed_and_the_bearer_never_reaches_the_object_store() {
        let server = MockServer::start().await;
        let upload_url = format!("{}/object/put?X-Amz-Signature=deadbeef", server.uri());

        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .and(header("Authorization", "Bearer test-tok"))
            .and(body_string_contains("cas-b72a"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": "cloud-42",
                "upload_url": upload_url,
                "required_headers": { "x-amz-acl": "private" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // The absence matcher is the assertion: a PUT carrying Authorization
        // does not match this mock, so the test fails on an unmatched request.
        Mock::given(method("PUT"))
            .and(path("/object/put"))
            .and(header("content-type", "application/pdf"))
            .and(header("content-length", "11"))
            .and(header("x-amz-acl", "private"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/artifacts/cloud-42/complete"))
            .and(header("Authorization", "Bearer test-tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "url": "https://cloud.example/a/cloud-42"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let outcome = tokio::task::spawn_blocking(move || {
            let client = ArtifactUploadClient::new(&endpoint, "test-tok");
            let begun = client.begin(&begin_request())?;
            client.upload(&begun, "application/pdf", 11, Cursor::new(b"hello world"))?;
            let completed = client.complete(
                &begun.artifact_id,
                &ArtifactDigest {
                    sha256: Some("c".repeat(64)),
                    size_bytes: Some(11),
                },
            )?;
            Ok::<_, UploadFailure>((begun.artifact_id, completed.url))
        })
        .await
        .unwrap()
        .expect("the happy path must succeed");

        assert_eq!(outcome.0, "cloud-42");
        assert_eq!(
            outcome.1.as_deref(),
            Some("https://cloud.example/a/cloud-42")
        );

        let uploads = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.url.path() == "/object/put")
            .collect::<Vec<_>>();
        assert_eq!(uploads.len(), 1, "exactly one PUT");
        assert!(
            uploads[0].headers.get("authorization").is_none(),
            "the Cassy bearer must never be sent to the object store"
        );
        assert_eq!(
            uploads[0].body, b"hello world",
            "the streamed body must arrive intact"
        );
    }

    #[tokio::test]
    async fn a_404_from_begin_is_a_boundary_not_a_failure() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
            .expect(1)
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let failure = tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "test-tok")
                .begin(&begin_request())
                .unwrap_err()
        })
        .await
        .unwrap();

        assert!(
            failure.is_boundary(),
            "404 means storage is not live yet: {failure}"
        );

        server.verify().await;
    }

    #[tokio::test]
    async fn a_501_from_begin_is_also_a_boundary() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .respond_with(ResponseTemplate::new(501))
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let failure = tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "t")
                .begin(&begin_request())
                .unwrap_err()
        })
        .await
        .unwrap();
        assert!(failure.is_boundary(), "{failure}");
    }

    #[tokio::test]
    async fn a_500_from_begin_is_a_failure_attributed_to_its_step() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let failure = tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "t")
                .begin(&begin_request())
                .unwrap_err()
        })
        .await
        .unwrap();

        assert!(!failure.is_boundary());
        assert!(matches!(
            failure,
            UploadFailure::Failed {
                step: UploadStep::Begin,
                ..
            }
        ));
        assert!(failure.to_string().contains("boom"), "{failure}");
    }

    #[tokio::test]
    async fn a_409_at_complete_reports_declared_against_stored() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/cloud-42/complete"))
            .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
                "error": "digest_mismatch",
                "stored": { "sha256": "d".repeat(64), "size_bytes": 9 }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let failure = tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "t")
                .complete(
                    "cloud-42",
                    &ArtifactDigest {
                        sha256: Some("c".repeat(64)),
                        size_bytes: Some(11),
                    },
                )
                .unwrap_err()
        })
        .await
        .unwrap();

        let UploadFailure::Mismatch {
            declared, stored, ..
        } = &failure
        else {
            panic!("expected a mismatch, got {failure}");
        };
        assert_eq!(declared.size_bytes, Some(11));
        assert_eq!(stored.size_bytes, Some(9));
        assert_eq!(stored.sha256.as_deref(), Some("d".repeat(64).as_str()));
        let rendered = failure.to_string();

        server.verify().await;
    }

    #[tokio::test]
    async fn an_expired_upload_url_is_reported_as_expired() {
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/object/put"))
            .respond_with(ResponseTemplate::new(403).set_body_string("<Error>Expired</Error>"))
            .expect(1)
            .mount(&server)
            .await;

        let upload_url = format!("{}/object/put?X-Amz-Signature=abc", server.uri());
        let failure = tokio::task::spawn_blocking(move || {
            let begun = BeginResponse {
                artifact_id: "cloud-42".to_string(),
                upload_url,
                required_headers: Default::default(),
            };
            ArtifactUploadClient::new("http://127.0.0.1:1", "t")
                .upload(&begun, "application/pdf", 4, Cursor::new(b"data"))
                .unwrap_err()
        })
        .await
        .unwrap();

        assert!(matches!(
            failure,
            UploadFailure::Failed {
                step: UploadStep::Upload,
                ..
            }
        ));
        let rendered = failure.to_string();
        assert!(rendered.contains("expired"), "{rendered}");
        assert!(
            !rendered.contains("X-Amz-Signature"),
            "the signed URL must never appear in a failure report: {rendered}"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn a_non_https_upload_location_is_refused_before_any_bytes_are_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": "cloud-42",
                "upload_url": "http://evil.example/put?X-Amz-Signature=abc"
            })))
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let failure = tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "t")
                .begin(&begin_request())
                .unwrap_err()
        })
        .await
        .unwrap();

        let rendered = failure.to_string();
        assert!(matches!(failure, UploadFailure::Failed { step: UploadStep::Begin, .. }), "{failure:?}");
        assert!(
            !rendered.contains("evil.example") && !rendered.contains("Signature"),
            "a rejected URL is still a credential: {rendered}"
        );
    }

    #[test]
    fn the_client_debug_form_never_prints_the_token() {
        let rendered = format!(
            "{:?}",
            ArtifactUploadClient::new("https://cloud.example", "super-secret-bearer")
        );
        assert!(
            !rendered.contains("super-secret-bearer"),
            "Debug must redact the bearer: {rendered}"
        );
        assert!(rendered.contains("[REDACTED]"), "{rendered}");
        assert!(
            rendered.contains("https://cloud.example"),
            "the endpoint is diagnostic, not secret: {rendered}"
        );
    }

    #[test]
    fn a_409_body_without_a_stored_block_still_yields_a_report() {
        let digest = stored_digest("{\"error\":\"digest_mismatch\"}");
        assert_eq!(digest, ArtifactDigest::default());
        assert_eq!(digest.to_string(), "not stated");

        let flat = stored_digest("{\"sha256\":\"ab\",\"size_bytes\":3}");
        assert_eq!(flat.sha256.as_deref(), Some("ab"));
        assert_eq!(flat.size_bytes, Some(3));

        assert_eq!(stored_digest("not json"), ArtifactDigest::default());
    }

    #[test]
    fn long_server_bodies_are_excerpted() {
        assert_eq!(body_excerpt("   "), "<empty body>");
        assert_eq!(body_excerpt("a\nb"), "a b");
        let long = "x".repeat(400);
        let excerpt = body_excerpt(&long);
        assert!(excerpt.ends_with('…') && excerpt.chars().count() == 301);
    }

    #[test]
    fn loopback_upload_locations_are_permitted_for_tests_only() {
        assert!(check_upload_url("https://store.example/o").is_ok());
        assert!(check_upload_url("http://127.0.0.1:8080/o").is_ok());
        assert!(check_upload_url("http://localhost:8080/o").is_ok());
        assert!(check_upload_url("http://store.example/o").is_err());
        assert!(check_upload_url("ftp://store.example/o").is_err());
    }
}

#[cfg(test)]
mod credential_redaction_tests {
    use super::*;

    #[test]
    fn the_begin_response_debug_never_prints_the_upload_url() {
        let response = BeginResponse {
            artifact_id: "cloud-42".to_string(),
            upload_url: "https://store.example/o?X-Amz-Signature=SECRET-tok-9f3a1c".to_string(),
            required_headers: Default::default(),
        };
        let rendered = format!("{response:?}");
        assert!(!rendered.contains("SECRET-tok-9f3a1c"), "{rendered}");
        assert!(rendered.contains("[redacted]"), "{rendered}");
        assert!(
            rendered.contains("cloud-42"),
            "non-secret fields stay useful: {rendered}"
        );
    }
}

/// cassy#910: the signed view URL and the begin scope.
#[cfg(test)]
mod view_url_tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn a_committed_artifact_yields_its_signed_view_url() {
        let server = MockServer::start().await;
        let signed = format!("{}/blob/brief.pdf?token=signed-view-9", server.uri());
        Mock::given(method("GET"))
            .and(path("/api/artifacts/cloud-42/url"))
            .and(header("Authorization", "Bearer test-tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": "cloud-42",
                "url": signed,
                "expires_at": "2026-09-24T21:10:00.000Z",
                "name": "brief.pdf",
                "mime": "application/pdf",
                "size_bytes": 11
            })))
            .expect(1)
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let view = tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "test-tok").view_url("cloud-42")
        })
        .await
        .unwrap()
        .expect("a committed artifact has a view URL");
        assert_eq!(view.artifact_id, "cloud-42");
        assert!(view.url.ends_with("token=signed-view-9"));
        assert_eq!(view.mime.as_deref(), Some("application/pdf"));
        assert_eq!(view.size_bytes, Some(11));
        assert!(
            !format!("{view:?}").contains("signed-view-9"),
            "Debug never prints the signed URL"
        );
    }

    #[tokio::test]
    async fn a_pending_artifact_has_no_view_url_and_says_why() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/artifacts/cloud-43/url"))
            .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
                "error": "artifact_not_committed",
                "message": "only verified artifacts can be viewed",
                "status": "pending"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/artifacts/cloud-44/url"))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "error": "Artifact not found"
            })))
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let (pending, unknown, odd) = tokio::task::spawn_blocking(move || {
            let client = ArtifactUploadClient::new(&endpoint, "test-tok");
            (
                client.view_url("cloud-43"),
                client.view_url("cloud-44"),
                client.view_url("../begin"),
            )
        })
        .await
        .unwrap();
        match pending.expect_err("pending is not viewable") {
            ViewFailure::NotCommitted { status, .. } => {
                assert_eq!(status.as_deref(), Some("pending"))
            }
            other => panic!("expected NotCommitted, got {other:?}"),
        }
        assert!(matches!(
            unknown.expect_err("unknown"),
            ViewFailure::NotFound { .. }
        ));
        assert!(
            matches!(odd.expect_err("path-like id"), ViewFailure::Failed { .. }),
            "an id that is not a plain id never reaches the network"
        );
    }

    #[tokio::test]
    async fn begin_names_the_clients_team_and_project_scope() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .and(body_string_contains("\"team_id\":\"team-7\""))
            .and(body_string_contains(
                "\"project_id\":\"github.com/richards-llc/cassy\"",
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "artifact_id": "cloud-45",
                "upload_url": format!("{}/object/put", server.uri()),
                "required_headers": {}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let endpoint = server.uri();
        let begun = tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "test-tok")
                .with_scope(
                    Some("team-7".to_string()),
                    Some("github.com/richards-llc/cassy".to_string()),
                )
                .begin(&BeginRequest {
                    task_id: "cas-29624".to_string(),
                    name: "brief.pdf".to_string(),
                    mime: "application/pdf".to_string(),
                    size_bytes: 11,
                    sha256: "c".repeat(64),
                    team_id: None,
                    project_id: None,
                })
        })
        .await
        .unwrap()
        .expect("scoped begin");
        assert_eq!(begun.artifact_id, "cloud-45");
    }

    #[tokio::test]
    async fn a_project_is_only_sent_with_a_team() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/artifacts/begin"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "artifact_id": "cloud-personal", "upload_url": format!("{}/put", server.uri()),
            })))
            .expect(1).mount(&server).await;
        let endpoint = server.uri();
        tokio::task::spawn_blocking(move || {
            ArtifactUploadClient::new(&endpoint, "t")
                .with_scope(None, Some("github.com/richards-llc/cassy".into()))
                .begin(&BeginRequest {
                    task_id: "cas-1".into(), name: "a.txt".into(), mime: "text/plain".into(),
                    size_bytes: 1, sha256: "c".repeat(64), team_id: None, project_id: None,
                })
        }).await.unwrap().unwrap();
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert!(body.get("team_id").is_none());
        assert!(body.get("project_id").is_none());
    }
}
