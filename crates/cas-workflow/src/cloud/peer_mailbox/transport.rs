//! The Cloud peer mailbox protocol and its HTTP client.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cloud::{auth::CloudRequestExt, rate_limit};

/// Per-request cap for mailbox calls.
pub const MAILBOX_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const CLAIM_WAIT: Duration = Duration::from_secs(25);
const CLAIM_SCOPE_MAX: usize = 50;
/// Most messages claimed per tick.
pub const CLAIM_MAX: u32 = 50;
/// Lease on a claimed message before the cloud redelivers it.
pub const LEASE_SECS: u32 = 120;

/// Who may be addressed (cas-2a5a, petra-stella-cloud#162). One mailbox,
/// one scope dimension: `Project` is the same-repo peer mailbox as it has
/// always been; `User` reaches any supervisor of the caller's own Cassy
/// Cloud user, in any project, and never another user's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerScope {
    #[default]
    Project,
    User,
}

impl PeerScope {
    pub fn is_project(&self) -> bool {
        *self == Self::Project
    }
}

/// One outbound peer message (`POST /api/peer-messages`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSend {
    /// The sender's project identity, for either scope.
    pub project_id: String,
    pub sender_agent_id: String,
    pub recipient_agent_id: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The cloud id of the peer message this answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    pub dedupe_key: String,
    /// Omitted for the project scope, so older servers see today's request.
    #[serde(default, skip_serializing_if = "PeerScope::is_project")]
    pub scope: PeerScope,
    /// The recipient's project identity when `scope` is `user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_project_id: Option<String>,
}

/// The cloud's answer to a send.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SendReceipt {
    pub id: String,
    /// `queued` or `duplicate`.
    pub status: String,
}

/// A message leased to this consumer by `POST /api/peer-messages/claim`.
/// Sender identity is stamped by the cloud from its agent registry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ClaimedPeerMessage {
    pub id: String,
    pub project_id: String,
    pub recipient_agent_id: String,
    pub sender_agent_id: String,
    pub sender_name: String,
    #[serde(default)]
    pub sender_machine_id: Option<String>,
    #[serde(default)]
    pub sender_session: Option<String>,
    pub body: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub attempts: u32,
    /// The sender's machine label, resolved from its registry row
    /// (`metadata.hostname`) when the message is claimed (cas-c7c7). Shown
    /// and addressed in place of `sender_machine_id`, the stable identity,
    /// which stays the fallback for a sender the registry does not list.
    #[serde(default)]
    pub sender_label: Option<String>,
    /// `user` for a message from another project of the same user
    /// (cas-2a5a); `project_id` is then the sender's project.
    #[serde(default)]
    pub scope: PeerScope,
    /// The sending account (its email) and whether it is the claimer's own,
    /// both stamped by the cloud. Absent from an older cloud, which reads as
    /// today's own-account peer.
    #[serde(default)]
    pub sender_user: Option<String>,
    #[serde(default)]
    pub sender_own: Option<bool>,
}

impl ClaimedPeerMessage {
    /// The sending account when it is another member of the team, never the
    /// claimer's own: that supervisor speaks for someone else.
    pub fn other_user(&self) -> Option<String> {
        (self.sender_own == Some(false)).then(|| {
            self.sender_user
                .clone()
                .filter(|user| !user.trim().is_empty())
                .unwrap_or_else(|| "another account".to_string())
        })
    }

    /// The sender's machine as people see and type it.
    pub fn sender_machine(&self) -> String {
        self.sender_label.as_deref()
            .filter(|label| !label.trim().is_empty())
            .or(self.sender_machine_id.as_deref())
            .filter(|machine| !machine.trim().is_empty())
            .unwrap_or("unknown")
            .to_string()
    }
}

/// Outcome acked for a claimed message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerAckOutcome {
    /// Admitted into the local prompt queue (or already there).
    Delivered,
    /// Not for this repo; never delivered.
    Rejected,
}

/// Delivery receipt (`GET /api/peer-messages/{id}`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PeerMessageStatus {
    pub id: String,
    /// `queued`, `leased`, `delivered`, `rejected` or `expired`.
    pub status: String,
    #[serde(default)]
    pub delivered_at: Option<String>,
    #[serde(default)]
    pub attempts: u32,
}

/// The cloud peer mailbox, abstracted so tests can drive delivery with an
/// in-memory fake.
pub trait PeerMailbox: Send + Sync {
    fn send(&self, message: &PeerSend) -> Result<SendReceipt, String>;
    fn claim(
        &self,
        project_ids: &[String],
        recipient_agent_ids: &[String],
        consumer_id: &str,
    ) -> Result<Vec<ClaimedPeerMessage>, String>;
    /// Claim warnings must remain visible even if some projects succeeded.
    fn claim_report(
        &self,
        project_ids: &[String],
        recipient_agent_ids: &[String],
        consumer_id: &str,
    ) -> Result<PeerClaim, String> {
        self.claim(project_ids, recipient_agent_ids, consumer_id)
            .map(|messages| PeerClaim {
                messages,
                denied: Vec::new(),
                errors: Vec::new(),
                wait_supported: false,
            })
    }
    fn ack(&self, consumer_id: &str, acks: &[(String, PeerAckOutcome)]) -> Result<(), String>;
    fn status(&self, id: &str) -> Result<PeerMessageStatus, String>;
    /// The machine labels (`metadata.hostname`) of `sender_ids`, from the
    /// agent registry of `project_id` (cas-c7c7). Senders it cannot find are
    /// left out, so their messages fall back to `sender_machine_id`.
    fn sender_labels(
        &self,
        _project_id: &str,
        _sender_ids: &[String],
    ) -> std::collections::HashMap<String, String> {
        std::collections::HashMap::new()
    }
}

/// `PeerMailbox` over Cassy Cloud HTTP.
#[derive(Clone)]
pub struct HttpPeerMailbox {
    endpoint: String,
    token: String,
    project_name: Option<String>,
    retry_at: std::sync::Arc<std::sync::Mutex<Option<chrono::DateTime<chrono::Utc>>>>,
}

/// Never prints the bearer token (cas-144c).
impl std::fmt::Debug for HttpPeerMailbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpPeerMailbox")
            .field("endpoint", &self.endpoint)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl HttpPeerMailbox {
    pub fn new(endpoint: &str, token: &str) -> Self {
        Self {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            token: token.to_string(),
            project_name: None,
            retry_at: Default::default(),
        }
    }

    /// Name the sending project on every message this client sends, so no send
    /// path has to remember to.
    pub fn for_project(mut self, cas_root: &std::path::Path) -> Self {
        self.project_name = crate::cloud::peers::configured_display_name(cas_root);
        self
    }
}

impl HttpPeerMailbox {
    fn url(&self, suffix: &str) -> String {
        format!("{}/api/peer-messages{suffix}", self.endpoint)
    }

    fn read<T: serde::de::DeserializeOwned>(
        what: &str,
        response: Result<ureq::Response, ureq::Error>,
    ) -> Result<T, String> {
        match response {
            Ok(response) => response
                .into_json()
                .map_err(|error| format!("{what}: unreadable response: {error}")),
            Err(error) => Err(rate_limit::Failure::from_http(what, error).cause),
        }
    }

    fn post(&self, suffix: &str, body: serde_json::Value) -> Result<ureq::Response, ureq::Error> {
        self.post_with_timeout(&self.request(suffix), body, MAILBOX_TIMEOUT)
    }

    fn request(&self, suffix: &str) -> ureq::Request {
        crate::cloud::mutation_request("POST", &self.url(suffix))
            .set("Authorization", &format!("Bearer {}", self.token))
    }

    /// Later chunks and ACKs share the server cooldown. A local refusal
    /// retains earlier claimed bodies and gives retries the remaining delay.
    fn cooldown(&self) -> Option<ureq::Error> {
        let delay = self.retry_after()?;
        let seconds = delay
            .as_secs()
            .saturating_add(u64::from(delay.subsec_nanos() != 0));
        let response = format!(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {seconds}\r\nContent-Length: 0\r\n\r\n"
        )
        .parse::<ureq::Response>()
        .expect("static rate-limit response with integer header");
        Some(ureq::Error::Status(429, response))
    }

    fn observe(
        &self,
        result: Result<ureq::Response, ureq::Error>,
    ) -> Result<ureq::Response, ureq::Error> {
        if let Err(ureq::Error::Status(429, ref response)) = result
            && let Some(delay) = rate_limit::retry_after(response)
        {
            let until = chrono::Duration::from_std(delay)
                .ok()
                .and_then(|delay| chrono::Utc::now().checked_add_signed(delay))
                .unwrap_or_else(|| {
                    chrono::Utc::now()
                        + chrono::Duration::seconds(rate_limit::MAX_RETRY_AFTER.as_secs() as i64)
                });
            let mut current = self.retry_at.lock().expect("mailbox retry clock");
            *current = Some(current.map_or(until, |previous| previous.max(until)));
        }
        result
    }

    fn post_with_timeout(
        &self,
        request: &ureq::Request,
        body: serde_json::Value,
        timeout: Duration,
    ) -> Result<ureq::Response, ureq::Error> {
        if let Some(error) = self.cooldown() {
            return Err(error);
        }
        self.observe(request.clone().timeout(timeout).cloud_send_json(body))
    }

    pub(super) fn claim_waiting(
        &self,
        project_ids: &[String],
        recipient_ids: &[String],
        consumer_id: &str,
    ) -> PeerClaim {
        self.claim_batches(project_ids, recipient_ids, consumer_id, true)
    }

    fn claim_batches(
        &self,
        project_ids: &[String],
        recipient_ids: &[String],
        consumer_id: &str,
        wait: bool,
    ) -> PeerClaim {
        // Waiting on chunked scopes would either delay ready mail in later
        // chunks or keep already leased messages from reaching admission.
        let wait = wait && project_ids.len() <= CLAIM_SCOPE_MAX
            && recipient_ids.len() <= CLAIM_SCOPE_MAX;
        let timeout = if wait { MAILBOX_TIMEOUT + CLAIM_WAIT } else { MAILBOX_TIMEOUT };
        let mut combined = PeerClaim {
            messages: Vec::new(),
            denied: Vec::new(),
            errors: Vec::new(),
            wait_supported: false,
        };
        for projects in project_ids.chunks(CLAIM_SCOPE_MAX) {
            for recipients in recipient_ids.chunks(CLAIM_SCOPE_MAX) {
                let mut body = serde_json::json!({
                    "project_ids": projects,
                    "recipient_agent_ids": recipients,
                    "consumer_id": consumer_id,
                    // Older servers also ignore the user-scope extension.
                    "scopes": ["project", "user"],
                    "max": CLAIM_MAX,
                    "lease_secs": LEASE_SECS,
                });
                if wait {
                    body["wait_ms"] = serde_json::json!(CLAIM_WAIT.as_millis() as u64);
                }
                let request = self.request("/claim");
                match Self::read::<PeerClaim>("peer message claim", self.post_with_timeout(&request, body, timeout)) {
                    Ok(batch) => {
                        combined.messages.extend(batch.messages);
                        combined.denied.extend(batch.denied);
                        combined.wait_supported = wait && batch.wait_supported;
                    }
                    Err(error) => combined.errors.push(error),
                }
            }
        }
        combined.denied.sort();
        combined.denied.dedup();
        combined
    }

    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_at
            .lock()
            .expect("mailbox retry clock")
            .and_then(|until| (until - chrono::Utc::now()).to_std().ok())
    }
}

/// `POST /api/peer-messages/claim` response.
#[derive(Deserialize)]
pub struct PeerClaim {
    pub messages: Vec<ClaimedPeerMessage>,
    #[serde(default)]
    pub denied: Vec<String>,
    #[serde(default)]
    pub wait_supported: bool,
    /// Local transport failures from individual claim batches. Successful
    /// batches remain available for admission and ACK even when another fails.
    #[serde(skip)]
    pub errors: Vec<String>,
}

#[derive(Deserialize)]
struct AckResponse {
    results: Vec<AckResult>,
}
#[derive(Deserialize)]
struct AckResult {
    id: String,
    status: u16,
}

impl PeerMailbox for HttpPeerMailbox {
    fn sender_labels(
        &self,
        project_id: &str,
        sender_ids: &[String],
    ) -> std::collections::HashMap<String, String> {
        if self.retry_after().is_some() {
            return std::collections::HashMap::new();
        }
        let response = ureq::get(&format!("{}/api/agents", self.endpoint))
            .timeout(MAILBOX_TIMEOUT)
            .set("Authorization", &format!("Bearer {}", self.token))
            .query("project", project_id)
            .query("limit", "500")
            .cloud_call();
        let Ok(listing) = Self::read::<serde_json::Value>("agent list", response) else {
            return std::collections::HashMap::new();
        };
        listing["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|agent| {
                let id = agent["id"].as_str()?;
                let label = agent["metadata"][crate::cloud::peers::META_HOSTNAME]
                    .as_str()
                    .map(str::trim)
                    .filter(|label| !label.is_empty())?;
                sender_ids
                    .iter()
                    .any(|sender| sender == id)
                    .then(|| (id.to_string(), label.to_string()))
            })
            .collect()
    }

    fn send(&self, message: &PeerSend) -> Result<SendReceipt, String> {
        let mut message = message.clone();
        if let Some(name) = &self.project_name {
            super::message_format::attach_project_name(&mut message.summary, name);
        }
        let body = serde_json::to_value(&message).map_err(|error| error.to_string())?;
        Self::read("peer message", self.post("", body))
    }

    fn claim(
        &self,
        project_ids: &[String],
        recipient_agent_ids: &[String],
        consumer_id: &str,
    ) -> Result<Vec<ClaimedPeerMessage>, String> {
        let batch = self.claim_report(project_ids, recipient_agent_ids, consumer_id)?;
        if !batch.errors.is_empty() {
            return Err(batch.errors.join("; "));
        }
        if batch.denied.is_empty() {
            Ok(batch.messages)
        } else {
            Err(format!(
                "peer message claim denied projects: {}",
                batch.denied.join(", ")
            ))
        }
    }

    fn claim_report(
        &self,
        project_ids: &[String],
        recipient_agent_ids: &[String],
        consumer_id: &str,
    ) -> Result<PeerClaim, String> {
        Ok(self.claim_batches(project_ids, recipient_agent_ids, consumer_id, false))
    }

    fn ack(&self, consumer_id: &str, acks: &[(String, PeerAckOutcome)]) -> Result<(), String> {
        let mut errors = Vec::new();
        for batch in acks.chunks(50) {
            let items: Vec<_> = batch
                .iter()
                .map(|(id, outcome)| serde_json::json!({"id":id,"outcome":outcome}))
                .collect();
            let request = self.request("/ack");
            let response: AckResponse = Self::read(
                "peer message ack",
                rate_limit::call(MAILBOX_TIMEOUT, |left| {
                    self.post_with_timeout(
                        &request,
                        serde_json::json!({"consumer_id":consumer_id,"acks":items}),
                        left,
                    )
                }),
            )?;
            if response.results.len() != batch.len() {
                return Err("peer message ack: incomplete per-item receipt".into());
            }
            for ((id, outcome), result) in batch.iter().zip(response.results) {
                if result.id != *id {
                    errors.push(format!(
                        "peer message ack: expected {id}, received {}",
                        result.id
                    ));
                    continue;
                }
                match result.status {
                    200 => {}
                    409 => {
                        let expected = match outcome {
                            PeerAckOutcome::Delivered => "delivered",
                            PeerAckOutcome::Rejected => "rejected",
                        };
                        match self.status(id) {
                            Ok(status) if status.status==expected=>{},
                            Ok(status)=>errors.push(format!("peer message ack {id} refused (409): status is {}, expected {expected}",status.status)),
                            Err(error)=>errors.push(format!("peer message ack {id} refused (409): {error}")),
                        }
                    }
                    429 => errors.push(format!("peer message ack {id}: rate limited (429)")),
                    code => errors.push(format!("peer message ack {id} refused ({code})")),
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    fn status(&self, id: &str) -> Result<PeerMessageStatus, String> {
        if let Some(error) = self.cooldown() {
            return Err(rate_limit::Failure::from_http("peer message status", error).cause);
        }
        Self::read(
            "peer message status",
            self.observe(
                ureq::get(&self.url(&format!("/{id}")))
                    .timeout(MAILBOX_TIMEOUT)
                    .set("Authorization", &format!("Bearer {}", self.token))
                    .cloud_call(),
            ),
        )
    }
}
