//! Fixtures shared by `workflow_tests::cloud_peer_mailbox_user_scope` and `cas-cli/src/workflow_app_tests/cloud/peer_mailbox_user_scope.rs`.

use crate::cloud::coordinator::AgentInfo;
use crate::cloud::peer_mailbox::*;
use crate::cloud::peers::Peer;
use crate::cloud::peers::{caller_user_id, user_peers};
use crate::store::{init_cas_dir, open_agent_store, open_prompt_queue_store};
use crate::types::{Agent, AgentRole};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const CASSY: &str = "github.com/acme/cassy";

pub const VIOLET: &str = "github.com/acme/violet";

#[derive(Clone)]
pub struct Row {
    pub id: &'static str,
    pub name: &'static str,
    pub user: &'static str,
    pub role: &'static str,
    pub project: &'static str,
    pub machine: &'static str,
    pub session: &'static str,
}

#[derive(Clone)]
pub struct Stored {
    pub send: PeerSend,
    pub status: &'static str,
    pub id: String,
}

/// The cloud, shared by every client. Each client is one user's token.
#[derive(Default)]
pub struct FakeUserScopeCloud {
    pub agents: Mutex<Vec<Row>>,
    pub messages: Mutex<Vec<Stored>>,
    pub sends: Mutex<usize>,
}

impl FakeUserScopeCloud {
    pub fn new(rows: &[Row]) -> Arc<Self> {
        Arc::new(Self {
            agents: Mutex::new(rows.to_vec()),
            ..Default::default()
        })
    }

    pub fn row(&self, id: &str) -> Option<Row> {
        self.agents.lock().unwrap().iter().find(|row| row.id == id).cloned()
    }

    /// `GET /api/agents` without `project`: the caller's own agents only.
    pub fn list_agents(&self, user: &str) -> Vec<AgentInfo> {
        self.all_agents()
            .into_iter()
            .filter(|agent| agent.user_id.as_deref() == Some(user))
            .collect()
    }

    /// A server that leaked other users' rows (a teammate on a shared team
    /// project): the client must still list none of them.
    pub fn all_agents(&self) -> Vec<AgentInfo> {
        self.agents
            .lock()
            .unwrap()
            .iter()
            .map(|row| AgentInfo {
                id: row.id.into(),
                name: row.name.into(),
                agent_type: "primary".into(),
                status: "active".into(),
                pid: None,
                session_id: None,
                machine_id: Some(format!("id-{}", row.machine)),
                last_heartbeat: chrono::Utc::now().to_rfc3339(),
                active_tasks: 0,
                metadata: HashMap::from([
                    ("role".to_string(), row.role.to_string()),
                    ("canonical_id".to_string(), row.project.to_string()),
                    ("hostname".to_string(), row.machine.to_string()),
                    ("factory_session".to_string(), row.session.to_string()),
                ]),
                user_id: Some(row.user.into()),
                team_id: Some("shared-team".into()),
                project_id: None,
            })
            .collect()
    }

    /// `POST /api/peer-messages`, as #162 specifies.
    pub fn send_as(&self, user: &str, message: &PeerSend) -> Result<SendReceipt, String> {
        *self.sends.lock().unwrap() += 1;
        let sender = self.row(&message.sender_agent_id);
        if sender.as_ref().is_none_or(|row| row.user != user) {
            return Err("403 sender_not_owned".into());
        }
        if let Some(existing) = self
            .messages
            .lock()
            .unwrap()
            .iter()
            .find(|stored| stored.send.dedupe_key == message.dedupe_key)
        {
            return Ok(SendReceipt { id: existing.id.clone(), status: "duplicate".into() });
        }
        let recipient = self.row(&message.recipient_agent_id);
        let addressable = recipient.as_ref().is_some_and(|row| match message.scope {
            // Team membership is never consulted for the user scope.
            PeerScope::User => row.user == user && row.role == "supervisor",
            PeerScope::Project => row.user == user && row.project == message.project_id,
        });
        if !addressable {
            return Err("404 recipient_not_found".into());
        }
        let mut messages = self.messages.lock().unwrap();
        let id = format!("pm-{}", messages.len() + 1);
        messages.push(Stored { send: message.clone(), status: "queued", id: id.clone() });
        Ok(SendReceipt { id, status: "queued".into() })
    }

    /// `POST /api/peer-messages/claim` with explicit `scopes`.
    pub fn claim_as(
        &self,
        user: &str,
        project_ids: &[String],
        recipients: &[String],
        scopes: &[PeerScope],
    ) -> Vec<ClaimedPeerMessage> {
        let mut claimed = Vec::new();
        for stored in self.messages.lock().unwrap().iter_mut() {
            let owned = recipients.contains(&stored.send.recipient_agent_id)
                && self.row(&stored.send.recipient_agent_id).is_some_and(|row| row.user == user);
            let in_scope = match stored.send.scope {
                PeerScope::Project => {
                    scopes.contains(&PeerScope::Project)
                        && project_ids.contains(&stored.send.project_id)
                }
                PeerScope::User => scopes.contains(&PeerScope::User),
            };
            if !owned || !in_scope || stored.status != "queued" {
                continue;
            }
            stored.status = "leased";
            let sender = self.row(&stored.send.sender_agent_id).expect("sender row");
            claimed.push(ClaimedPeerMessage {
                id: stored.id.clone(),
                project_id: stored.send.project_id.clone(),
                recipient_agent_id: stored.send.recipient_agent_id.clone(),
                sender_agent_id: sender.id.into(),
                sender_name: sender.name.into(),
                sender_machine_id: Some(format!("id-{}", sender.machine)),
                sender_session: Some(sender.session.into()),
                body: stored.send.body.clone(),
                summary: stored.send.summary.clone(),
                in_reply_to: stored.send.in_reply_to.clone(),
                created_at: "2026-10-16T13:30:00Z".into(),
                attempts: 1,
                sender_label: None, sender_user: None, sender_own: None,
                scope: stored.send.scope,
            });
        }
        claimed
    }

    /// A lapsed lease, or an ack the cloud never received: the message is
    /// claimable again.
    pub fn expire_leases(&self) {
        for stored in self.messages.lock().unwrap().iter_mut() {
            if matches!(stored.status, "leased" | "delivered") {
                stored.status = "queued";
            }
        }
    }
}

/// One user's authenticated client, as the daemon's `HttpPeerMailbox`.
pub struct Client {
    pub cloud: Arc<FakeUserScopeCloud>,
    pub user: &'static str,
}

impl PeerMailbox for Client {
    fn send(&self, message: &PeerSend) -> Result<SendReceipt, String> {
        self.cloud.send_as(self.user, message)
    }
    fn claim(
        &self,
        project_ids: &[String],
        recipient_agent_ids: &[String],
        _consumer_id: &str,
    ) -> Result<Vec<ClaimedPeerMessage>, String> {
        // HttpPeerMailbox always asks for both scopes.
        Ok(self.cloud.claim_as(
            self.user,
            project_ids,
            recipient_agent_ids,
            &[PeerScope::Project, PeerScope::User],
        ))
    }
    fn ack(&self, _consumer_id: &str, acks: &[(String, PeerAckOutcome)]) -> Result<(), String> {
        for stored in self.cloud.messages.lock().unwrap().iter_mut() {
            if let Some((_, outcome)) = acks.iter().find(|(id, _)| *id == stored.id) {
                stored.status = match outcome {
                    PeerAckOutcome::Delivered => "delivered",
                    PeerAckOutcome::Rejected => "rejected",
                };
            }
        }
        Ok(())
    }
    fn status(&self, _id: &str) -> Result<PeerMessageStatus, String> {
        unreachable!("not used")
    }
    fn sender_labels(&self, project_id: &str, sender_ids: &[String]) -> HashMap<String, String> {
        self.cloud
            .agents
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.project == project_id && sender_ids.iter().any(|id| id == row.id))
            .map(|row| (row.id.to_string(), row.machine.to_string()))
            .collect()
    }
}

pub const fn sup(
    id: &'static str,
    name: &'static str,
    user: &'static str,
    project: &'static str,
    machine: &'static str,
) -> Row {
    Row { id, name, user, role: "supervisor", project, machine, session: id }
}

/// The receiving project's clone: a live supervisor in factory `session`.
pub struct Receiver {
    pub dir: tempfile::TempDir,
    pub cas: std::path::PathBuf,
}

impl Receiver {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cas = init_cas_dir(dir.path()).unwrap();
        Self { dir, cas }
    }
    pub fn register(&self, id: &str, name: &str, role: AgentRole, session: &str) {
        let mut agent = Agent::new(id.to_string(), name.to_string());
        agent.role = role;
        agent.factory_session = Some(session.to_string());
        open_agent_store(&self.cas).unwrap().register(&agent).unwrap();
    }
    pub fn deliver(&self, mailbox: &dyn PeerMailbox, project: &str, session: &str) -> DeliveryReport {
        deliver_claimed(
            mailbox,
            open_prompt_queue_store(&self.cas).unwrap().as_ref(),
            open_agent_store(&self.cas).unwrap().as_ref(),
            project,
            &[],
            session,
            "consumer",
        )
    }
    pub fn rows(&self) -> Vec<cas_store::QueuedPrompt> {
        let mut rows = open_prompt_queue_store(&self.cas).unwrap().peek_all(100).unwrap();
        rows.sort_by_key(|row| row.id);
        rows
    }
}

/// What `send_to_user_peer` hands the outbox for `peer`.
pub fn user_send(sender: &str, peer: &Peer, body: &str, key: &str) -> PeerSend {
    PeerSend {
        project_id: CASSY.into(),
        sender_agent_id: sender.into(),
        recipient_agent_id: peer.agent_id.clone(),
        body: body.into(),
        summary: Some("how did you build X?".into()),
        in_reply_to: None,
        dedupe_key: key.into(),
        scope: PeerScope::User,
        recipient_project_id: peer.canonical_id.clone(),
    }
}

pub fn directory(cloud: &FakeUserScopeCloud, user: &str, self_id: &str, leaky: bool) -> Vec<Peer> {
    let agents = if leaky { cloud.all_agents() } else { cloud.list_agents(user) };
    let owner = caller_user_id(&agents, Some(self_id)).expect("caller's user");
    user_peers(&agents, &owner, Some(self_id), chrono::Utc::now())
}
