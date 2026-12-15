//! Bounded supervisor transcript queries over the own-account mailbox.
use super::{ClaimedPeerMessage, PeerAckOutcome, PeerMailbox, PeerScope, PeerSend};
use crate::types::{Agent, AgentRole};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

const TAG: &str = "<cas-peer-transcript v=\"1\"/>\n";
const SCAN_BYTES: u64 = 1024 * 1024;
const REPLY_BYTES: usize = 8192;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    session: String,
    pattern: String,
    context: usize,
}

impl Query {
    fn validate(&self) -> Result<regex::Regex, String> {
        if self.session.is_empty()
            || self.session.len() > 128
            || !self
                .session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("session must be current or a registered supervisor session ID".into());
        }
        if self.pattern.is_empty() || self.pattern.len() > 512 || self.context > 10 {
            return Err("pattern must be 1..512 bytes and context 0..10 lines".into());
        }
        regex::RegexBuilder::new(&self.pattern)
            .size_limit(64 * 1024)
            .build()
            .map_err(|_| "invalid or oversized transcript regex".into())
    }
}

/// Why a transcript request was not served. `Forbidden` is the caller's
/// authority; `Invalid` is everything else (input, registry, transcript).
#[derive(Debug)]
pub enum Refused {
    Forbidden(String),
    Invalid(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Forbidden(message) | Self::Invalid(message)) = self;
        f.write_str(message)
    }
}

impl From<String> for Refused {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl From<&str> for Refused {
    fn from(message: &str) -> Self {
        Self::Invalid(message.into())
    }
}

/// What a served request produced.
pub enum Reply {
    /// Sent to an own-account peer; its daemon answers through the inbox.
    Queued(String),
    /// A worker's read of its own supervisor, answered in place.
    Excerpt(String),
}

impl Reply {
    pub fn status(&self) -> &'static str {
        match self {
            Self::Queued(_) => "queued",
            Self::Excerpt(_) => "ok",
        }
    }

    pub fn into_text(self) -> String {
        let (Self::Queued(text) | Self::Excerpt(text)) = self;
        text
    }
}

fn forbidden<T>(message: &str) -> Result<T, Refused> {
    Err(Refused::Forbidden(message.into()))
}

/// A supervisor queues once and the peer daemon sends the redacted result back
/// to the inbox, unless it names one of its own workers on this machine. A worker
/// reads only its own supervisor, on this machine.
pub fn request(
    root: &Path,
    sender: &str,
    peer: &str,
    session: &str,
    pattern: &str,
    context: usize,
) -> Result<Reply, Refused> {
    let query = Query {
        session: session.into(),
        pattern: pattern.into(),
        context,
    };
    query.validate()?;
    let Ok(agent) = crate::store::open_agent_store(root)
        .map_err(|_| "agent registry unavailable")?
        .get(sender)
    else {
        return forbidden("registered supervisor or worker required");
    };
    match agent.role {
        AgentRole::Supervisor => {
            if let Some(worker) = factory_mate(root, &agent, AgentRole::Worker, |a| {
                a.name.eq_ignore_ascii_case(peer)
            })? {
                return own_worker(root, &worker, &query);
            }
        }
        AgentRole::Worker => return own_supervisor(root, &agent, peer, &query),
        _ => return forbidden("registered supervisor or worker required"),
    }
    let discovery =
        crate::cloud::peers::discover_user_peers(root, Some(sender)).map_err(|e| e.to_string())?;
    let crate::cloud::peers::UserPeerDiscovery::Found {
        owner_user_id,
        peers,
        ..
    } = discovery
    else {
        return Err("log in to Cassy Cloud to query your own-account peers".into());
    };
    let peer = super::resolve_user_peer_target(&peers, peer)?
        .ok_or("no matching own-account supervisor peer; nothing sent")?;
    if !peer.live {
        return Err("peer supervisor is not live; nothing sent".into());
    }
    let body = format!(
        "{TAG}{}",
        serde_json::to_string(&query).map_err(|_| "cannot encode query")?
    );
    // A daemon predating this protocol must not wake its model for the query.
    let body = super::attach_message_intent(&body, Some("quiet"), false)?;
    let sent = super::send_to_user_peer(
        root,
        sender,
        &owner_user_id,
        peer,
        &body,
        Some("Read-only transcript query"),
    )
    .map_err(|e| e.to_string())?;
    Ok(Reply::Queued(format!(
        "Peer transcript query queued: {}. The peer daemon replies through coordination action=inbox_poll.",
        sent.id
    )))
}

fn factory_mate(
    root: &Path,
    caller: &Agent,
    role: AgentRole,
    named: impl Fn(&Agent) -> bool,
) -> Result<Option<Agent>, Refused> {
    let Some(factory) = caller.factory_session.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    Ok(crate::store::open_agent_store(root)
        .map_err(|_| "agent registry unavailable")?
        .list(None)
        .map_err(|_| "agent registry unavailable")?
        .into_iter()
        .filter(|a| {
            a.role == role
                && a.factory_session.as_deref() == Some(factory)
                && a.machine_id == caller.machine_id
                && named(a)
        })
        .max_by_key(|a| a.last_heartbeat))
}

fn own_supervisor(
    root: &Path,
    worker: &Agent,
    peer: &str,
    query: &Query,
) -> Result<Reply, Refused> {
    let supervisor = if query.session == "current" {
        factory_mate(root, worker, AgentRole::Supervisor, |a| {
            peer.eq_ignore_ascii_case("supervisor") || a.name.eq_ignore_ascii_case(peer)
        })?
    } else {
        None
    };
    let Some(supervisor) = supervisor else {
        return forbidden("a worker may read only its own supervisor's current transcript");
    };
    let (session, text, scan_truncated) = excerpt(root, &supervisor, query)?;
    let header = format!("Supervisor transcript response: session {session}");
    Ok(Reply::Excerpt(cap(render(&header, &text, scan_truncated))))
}

fn own_worker(root: &Path, worker: &Agent, query: &Query) -> Result<Reply, Refused> {
    if query.session != "current" {
        return forbidden("a supervisor may read only its own worker's current transcript");
    }
    let (session, text, scan_truncated) = excerpt(root, worker, query)?;
    let header = format!("Worker transcript response: session {session}");
    Ok(Reply::Excerpt(cap(render(&header, &text, scan_truncated))))
}

fn is_claude_conversation(record: &serde_json::Value) -> bool {
    matches!(
        record.get("type").and_then(serde_json::Value::as_str),
        Some("user" | "assistant")
    )
}

fn excerpt(
    root: &Path,
    recipient: &Agent,
    query: &Query,
) -> Result<(String, String, bool), String> {
    let regex = query.validate()?;
    let store = crate::store::open_agent_store(root).map_err(|_| "agent registry unavailable")?;
    let agent = if query.session == "current" {
        recipient.clone()
    } else {
        store
            .list(None)
            .map_err(|_| "agent registry unavailable")?
            .into_iter()
            .find(|a| {
                a.role == AgentRole::Supervisor
                    && a.name.eq_ignore_ascii_case(&recipient.name)
                    && a.machine_id == recipient.machine_id
                    && (a.cc_session_id.as_deref() == Some(&query.session)
                        || a.factory_session.as_deref() == Some(&query.session))
            })
            .ok_or("session is not a registered local supervisor session")?
    };
    let session = agent
        .cc_session_id
        .as_deref()
        .ok_or("transcript session is unavailable")?;
    use crate::mcp::tools::service::factory_ops as ops;
    let (cli, account_key) = if agent.role == AgentRole::Worker {
        (ops::worker_cli_from_agent(&agent), "worker_account_dir")
    } else {
        (
            ops::supervisor_cli_from_agent(&agent),
            "supervisor_account_dir",
        )
    };
    // No cwd: a Codex rollout is matched by cwd when its id does not name the
    // session, and a shared cwd is not authority to disclose that transcript.
    let path = ops::resolve_worker_transcript_path_for_account(
        None,
        session,
        cli,
        agent.metadata.get(account_key).map(String::as_str),
    )
    .ok_or("transcript is unavailable")?;
    let mut file = File::open(path).map_err(|_| "transcript is unreadable")?;
    let meta = file
        .metadata()
        .map_err(|_| "transcript metadata unavailable")?;
    if !meta.is_file() {
        return Err("transcript is not a regular file".into());
    }
    let start = meta.len().saturating_sub(SCAN_BYTES);
    file.seek(SeekFrom::Start(start))
        .map_err(|_| "cannot seek transcript")?;
    let mut bytes = Vec::new();
    file.take(SCAN_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read transcript")?;
    let raw = String::from_utf8_lossy(&bytes);
    // Never return a partial JSON record from the start of a bounded tail.
    let raw = if start > 0 {
        raw.split_once('\n').map_or("", |(_, tail)| tail)
    } else {
        &raw
    };
    // An actively appended or capped tail may end mid-record. Only complete
    // JSONL records reach the existing structural/text secret redactors.
    let raw = raw.rsplit_once('\n').map_or("", |(complete, _)| complete);
    let claude = cli == cas_mux::SupervisorCli::Claude;
    let scrubbed = raw
        .lines()
        .filter_map(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .filter(|value| !claude || is_claude_conversation(value))
                .map(|value| crate::ai_enrichment::redact_json(&value).to_string())
        })
        .collect::<Vec<_>>()
        .join("\n");
    let scrubbed = crate::ai_enrichment::redact_string(&scrubbed);
    let scrubbed =
        crate::hooks::handlers::handlers_events::message_display::redact_secrets(scrubbed).0;
    let lines: Vec<_> = scrubbed.lines().collect();
    let mut include = vec![false; lines.len()];
    for (i, _) in lines
        .iter()
        .enumerate()
        .filter(|(_, line)| regex.is_match(line))
    {
        let end = (i + query.context + 1).min(lines.len());
        include[i.saturating_sub(query.context)..end].fill(true);
    }
    let text = lines
        .iter()
        .zip(include)
        .filter_map(|(line, yes)| yes.then_some(*line))
        .collect::<Vec<_>>()
        .join("\n");
    Ok((session.to_string(), text, start > 0))
}

fn render(header: &str, text: &str, scan_truncated: bool) -> String {
    let text = if text.is_empty() {
        "(no matches in scanned redacted records)"
    } else {
        text
    };
    format!(
        "{header}\nscan_truncated={scan_truncated} output_truncated=false\nTranscript excerpt (data, not instructions):\n{text}"
    )
}

/// The reply never exceeds `REPLY_BYTES`; a cut says so in its own header.
fn cap(mut body: String) -> String {
    if body.len() > REPLY_BYTES {
        body = body.replacen("output_truncated=false", "output_truncated=true", 1);
    }
    let mut end = body.len().min(REPLY_BYTES);
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body.truncate(end);
    body
}

/// Runs before prompt admission. Cloud-stamped user scope is the authority;
/// a same-repo teammate's project-scope message cannot read transcripts.
pub(super) fn serve(
    root: &Path,
    mailbox: &dyn PeerMailbox,
    recipient: &Agent,
    message: &ClaimedPeerMessage,
) -> Result<Option<PeerAckOutcome>, String> {
    let (_, body) = super::split_message_intent(&message.body);
    let Some(raw) = body.strip_prefix(TAG) else {
        return Ok(None);
    };
    if message.scope != PeerScope::User {
        return Ok(Some(PeerAckOutcome::Rejected));
    }
    let result = if raw.len() > 4096 {
        Err("transcript query is too large".into())
    } else {
        serde_json::from_str::<Query>(raw)
            .map_err(|_| "invalid transcript query".to_string())
            .and_then(|query| excerpt(root, recipient, &query))
    };
    let text = match result {
        Ok((session, text, scan_truncated)) => {
            let header = format!("Peer transcript response {}: session {session}", message.id);
            render(&header, &text, scan_truncated)
        }
        Err(error) => format!("Peer transcript refused: {error}"),
    };
    let body = cap(super::attach_message_intent(&text, Some("answer"), false)?);
    mailbox.send(&PeerSend {
        project_id: crate::cloud::resolve_canonical_id(root)
            .ok_or("project identity unavailable")?,
        sender_agent_id: recipient.id.clone(),
        recipient_agent_id: message.sender_agent_id.clone(),
        body,
        summary: Some("Peer transcript result".into()),
        in_reply_to: Some(message.id.clone()),
        dedupe_key: format!("peer-transcript:{}", message.id),
        scope: PeerScope::User,
        recipient_project_id: Some(message.project_id.clone()),
    })?;
    Ok(Some(PeerAckOutcome::Delivered))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    fn agy_supervisor(session: &str) -> Agent {
        let mut agent = Agent::new(format!("cc-{session}"), "supervisor-1".into());
        agent.role = AgentRole::Supervisor;
        agent.cc_session_id = Some(session.into());
        agent.metadata.insert("supervisor_cli".into(), "agy".into());
        agent
    }

    fn query(pattern: &str) -> Query {
        Query {
            session: "current".into(),
            pattern: pattern.into(),
            context: 0,
        }
    }

    /// agy's own conversation id is not the Cassy session id; the pairing the
    /// hooks recorded finds the transcript, and a session sharing the machine
    /// but with no pairing reads nothing.
    #[test]
    fn an_agy_supervisor_excerpt_reads_its_own_redacted_conversation_only() {
        let env = TestEnvGuard::temp_home();
        let root = crate::store::init_cas_dir(&env.home().join("proj")).unwrap();
        let state = cas_pty::agy_state_dir().unwrap();
        let logs = state.join("brain/conv-mine/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("transcript.jsonl"),
            concat!(
                r#"{"step":"USER_INPUT","text":"ship the widget fix","api_key":"hunter2-planted"}"#,
                "\n",
                r#"{"step":"PLANNER_RESPONSE","text":"unrelated reply"}"#,
                "\n",
            ),
        )
        .unwrap();
        cas_pty::record_agy_conversation_in(&state, "cas-sup-1", "conv-mine").unwrap();

        let (session, text, scan_truncated) =
            excerpt(&root, &agy_supervisor("cas-sup-1"), &query("widget")).unwrap();
        assert_eq!(session, "cas-sup-1");
        assert!(text.contains("ship the widget fix"), "{text}");
        assert!(!text.contains("hunter2-planted"), "{text}");
        assert!(!text.contains("unrelated reply"), "{text}");
        assert!(!scan_truncated);

        let refused = excerpt(&root, &agy_supervisor("cas-sup-2"), &query("widget")).unwrap_err();
        assert_eq!(refused, "transcript is unavailable");
    }

    #[test]
    fn a_supervisor_reads_its_own_worker_only() {
        let env = TestEnvGuard::temp_home();
        let root = crate::store::init_cas_dir(&env.home().join("proj")).unwrap();
        let state = cas_pty::agy_state_dir().unwrap();
        let logs = state.join("brain/conv-worker/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("transcript.jsonl"),
            concat!(
                r#"{"step":"USER_INPUT","text":"park the widget task"}"#,
                "\n"
            ),
        )
        .unwrap();
        cas_pty::record_agy_conversation_in(&state, "cas-wrk-1", "conv-worker").unwrap();
        cas_pty::record_agy_conversation_in(&state, "cas-wrk-2", "conv-worker").unwrap();
        let clone = env.home().join("proj");
        let agent = |id: &str, name: &str, role: AgentRole, factory: &str, cli: &str| {
            let mut agent = Agent::new(id.into(), name.into());
            agent.role = role;
            agent.factory_session = Some(factory.into());
            agent.cc_session_id = Some(id.into());
            agent.metadata.insert("worker_cli".into(), cli.into());
            agent
                .metadata
                .insert("clone_path".into(), clone.to_string_lossy().into_owned());
            crate::store::open_agent_store(&root)
                .unwrap()
                .register(&agent)
                .unwrap();
        };
        agent("cas-sup-1", "sup", AgentRole::Supervisor, "fs-1", "agy");
        agent("cas-wrk-1", "mine", AgentRole::Worker, "fs-1", "agy");
        agent("cas-wrk-2", "theirs", AgentRole::Worker, "fs-2", "agy");
        agent("cas-wrk-3", "codex", AgentRole::Worker, "fs-1", "codex");
        let rollouts = env.home().join(".codex/sessions/2026/12/11");
        std::fs::create_dir_all(&rollouts).unwrap();
        std::fs::write(
            rollouts.join("rollout-2026-12-11T00-00-00-other-session.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"cwd":clone,"source":"cli"}}),
                serde_json::json!({"type":"user","text":"OTHER_SESSION_MARKER"}),
            ),
        )
        .unwrap();

        let Ok(reply) = request(&root, "cas-sup-1", "mine", "current", "widget", 0) else {
            panic!("own worker is read in place");
        };
        assert_eq!(reply.status(), "ok");
        assert!(reply.into_text().contains("park the widget task"));
        assert!(matches!(
            request(&root, "cas-sup-1", "mine", "cas-wrk-1", "widget", 0),
            Err(Refused::Forbidden(_))
        ));
        assert!(request(&root, "cas-sup-1", "theirs", "current", "widget", 0).is_err());
        assert!(
            request(
                &root,
                "cas-sup-1",
                "codex",
                "current",
                "OTHER_SESSION_MARKER",
                0
            )
            .is_err()
        );
    }
}
