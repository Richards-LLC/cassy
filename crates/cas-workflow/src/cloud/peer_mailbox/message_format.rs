//! Tagged message headers and outbox references carried in mailbox strings.

use super::transport::PeerScope;

/// Tag of the envelope line.
const ENVELOPE_TAG: &str = "<cas-peer-message ";

/// The CAS-written first line of a delivered peer message. Only a
/// Daemon-stamped row carrying it is a peer message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerEnvelope {
    /// Cloud peer message id.
    pub id: String,
    pub sender_name: String,
    pub sender_agent_id: String,
    pub machine: String,
    pub session: Option<String>,
    /// The sender's canonical project id, which replies are addressed by.
    pub repo: String,
    /// The sender's project display name, when it sent one. Display only.
    pub project_name: Option<String>,
    pub in_reply_to: Option<String>,
    pub kind: Option<PeerMessageKind>,
    /// `User` when the sender is a supervisor of another project of the same
    /// user (cas-2a5a); `repo` is then the sender's project.
    pub scope: PeerScope,
    /// The sending account, present only when it is another member of the
    /// team (cas-bb45); an own-account peer carries none.
    pub user: Option<String>,
}

/// A sender-selected action, independent of Cloud's authenticated identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerMessageKind {
    Status,
    Ask,
    Answer,
    Ready,
    Secret,
    Blocker,
    Receipt,
    Quiet,
    EpicSplitDecided,
}

impl PeerMessageKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Ask => "ask",
            Self::Answer => "answer",
            Self::Ready => "ready",
            Self::Secret => "secret",
            Self::Receipt => "receipt",
            Self::Quiet => "quiet",
            Self::Blocker => "blocker",
            Self::EpicSplitDecided => "epic_split_decided",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "status" => Some(Self::Status),
            "ask" => Some(Self::Ask),
            "answer" => Some(Self::Answer),
            "ready" => Some(Self::Ready),
            "secret" => Some(Self::Secret),
            "receipt" => Some(Self::Receipt),
            "quiet" => Some(Self::Quiet),
            "blocker" => Some(Self::Blocker),
            "epic_split_decided" => Some(Self::EpicSplitDecided),
            _ => None,
        }
    }
}

impl PeerEnvelope {
    pub fn wakes_idle(&self) -> bool {
        // Peers predating intent metadata sent substantive directed mail
        // without a kind. Preserve those wakes; explicit FYIs opt out.
        !matches!(
            self.kind,
            Some(PeerMessageKind::Receipt | PeerMessageKind::Quiet)
        )
    }
}

/// Carry action intent through the existing Cloud body contract. This is
/// routing intent, never authority: only an admitted, daemon-stamped peer
/// envelope may use it to wake a supervisor.
pub fn attach_message_intent(
    body: &str,
    kind: Option<&str>,
    blocker: bool,
) -> Result<String, String> {
    let kind = kind.map(|kind| PeerMessageKind::parse(kind).ok_or_else(|| {
        format!("unknown peer message kind '{kind}'; expected answer, status, ready, secret, ask, blocker, receipt, quiet, or epic_split_decided")
    })).transpose()?;
    let kind = if blocker {
        PeerMessageKind::Blocker
    } else {
        // Untyped mail still wakes the peer, but only an explicit ask may
        // hold a merge (cas-5ec1). Preserve the absence of an intent marker.
        match kind {
            Some(kind) => kind,
            None => return Ok(body.to_string()),
        }
    };
    Ok(format!(
        "<cas-peer-intent kind=\"{}\"/>\n{body}",
        kind.as_str()
    ))
}

pub fn split_message_intent(body: &str) -> (Option<PeerMessageKind>, &str) {
    let Some((line, rest)) = body.split_once('\n') else {
        return (None, body);
    };
    let kind = line
        .strip_prefix("<cas-peer-intent kind=\"")
        .and_then(|line| line.strip_suffix("\"/>"))
        .and_then(PeerMessageKind::parse);
    if kind.is_some() {
        (kind, rest)
    } else {
        (None, body)
    }
}

/// Render the envelope line.
pub fn render_envelope(envelope: &PeerEnvelope) -> String {
    render_envelope_with_ref(envelope, None)
}

pub(super) fn render_envelope_with_ref(envelope: &PeerEnvelope, send_ref: Option<&str>) -> String {
    let mut line = format!("{ENVELOPE_TAG}v=\"1\"");
    let mut attribute = |key: &str, value: &str| {
        line.push_str(&format!(" {key}=\"{}\"", escape(value)));
    };
    attribute("id", &envelope.id);
    attribute("from", &envelope.sender_name);
    attribute("from_agent", &envelope.sender_agent_id);
    attribute("machine", &envelope.machine);
    if let Some(session) = &envelope.session {
        attribute("session", session);
    }
    attribute("repo", &envelope.repo);
    if let Some(name) = &envelope.project_name {
        attribute("project", name);
    }
    if let Some(reply) = &envelope.in_reply_to {
        attribute("in_reply_to", reply);
    }
    if let Some(reference) = send_ref {
        attribute("outbox_ref", reference);
    }
    if let Some(kind) = envelope.kind {
        attribute("kind", kind.as_str());
    }
    if envelope.scope == PeerScope::User {
        attribute("scope", "user");
    }
    if let Some(user) = &envelope.user {
        attribute("user", user);
    }
    line.push_str("/>");
    line
}

/// Percent-escape the characters that could end an attribute or the line.
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '"' => out.push_str("%22"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            other => out.push(other),
        }
    }
    out
}

pub fn unescape(value: &str) -> String {
    value
        .replace("%22", "\"")
        .replace("%3C", "<")
        .replace("%3E", ">")
        .replace("%0A", "\n")
        .replace("%0D", "\r")
        .replace("%25", "%")
}

/// Parse the envelope from the first line of `prompt`, and only there.
pub fn parse_envelope(prompt: &str) -> Option<PeerEnvelope> {
    parse_envelope_with_ref(prompt).map(|(envelope, _)| envelope)
}

pub(super) fn parse_envelope_with_ref(prompt: &str) -> Option<(PeerEnvelope, Option<String>)> {
    let line = prompt.lines().next()?;
    let mut rest = line.strip_prefix(ENVELOPE_TAG)?.strip_suffix("/>")?;
    let mut attributes = std::collections::HashMap::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let (key, after) = rest.split_once("=\"")?;
        let (value, after) = after.split_once('"')?;
        attributes.insert(key.to_string(), unescape(value));
        rest = after;
    }
    (attributes.get("v")?.as_str() == "1").then_some(())?;
    let mut take = |key: &str| attributes.remove(key).filter(|value| !value.is_empty());
    let send_ref = take("outbox_ref").filter(|reference| valid_ref(reference));
    Some((
        PeerEnvelope {
            id: take("id")?,
            sender_name: take("from")?,
            sender_agent_id: take("from_agent")?,
            machine: take("machine")?,
            session: take("session"),
            repo: take("repo")?,
            project_name: take("project"),
            in_reply_to: take("in_reply_to"),
            kind: match take("kind") {
                Some(kind) => Some(PeerMessageKind::parse(&kind)?),
                None => None,
            },
            scope: match take("scope").as_deref() {
                Some("user") => PeerScope::User,
                _ => PeerScope::Project,
            },
            user: take("user"),
        },
        send_ref,
    ))
}

/// A pointer a peer message carries (cas-2a5a): a published artifact, or a
/// file at a commit in the sender's checkout. The recipient reads a file
/// pointer directly when it is on the same machine; across machines only an
/// artifact is readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerAttachment {
    Artifact {
        id: String,
        /// Owning task for bounded fetch; absent on older v1 pointers.
        task_id: Option<String>,
        name: Option<String>,
        sha256: Option<String>,
        /// The durable cloud location, readable from any machine.
        url: Option<String>,
    },
    File {
        /// Absolute path on the sender's machine.
        path: String,
        /// Repo-relative path, for reading at `commit` in a clone.
        relative: String,
        commit: Option<String>,
        machine: String,
    },
}

const ATTACHMENT_TAG: &str = "<cas-peer-attachment ";

impl PeerAttachment {
    fn render(&self) -> String {
        let mut line = format!("{ATTACHMENT_TAG}v=\"1\"");
        let mut attribute = |key: &str, value: &str| {
            line.push_str(&format!(" {key}=\"{}\"", escape(value)));
        };
        match self {
            Self::Artifact {
                id,
                task_id,
                name,
                sha256,
                url,
            } => {
                attribute("kind", "artifact");
                attribute("id", id);
                if let Some(task_id) = task_id {
                    attribute("task_id", task_id);
                }
                if let Some(name) = name {
                    attribute("name", name);
                }
                if let Some(sha256) = sha256 {
                    attribute("sha256", sha256);
                }
                if let Some(url) = url {
                    attribute("url", url);
                }
            }
            Self::File {
                path,
                relative,
                commit,
                machine,
            } => {
                attribute("kind", "file");
                attribute("path", path);
                attribute("relative", relative);
                if let Some(commit) = commit {
                    attribute("commit", commit);
                }
                attribute("machine", machine);
            }
        }
        line.push_str("/>");
        line
    }

    fn parse(line: &str) -> Option<Self> {
        let mut rest = line.strip_prefix(ATTACHMENT_TAG)?.strip_suffix("/>")?;
        let mut attributes = std::collections::HashMap::new();
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            let (key, after) = rest.split_once("=\"")?;
            let (value, after) = after.split_once('"')?;
            attributes.insert(key.to_string(), unescape(value));
            rest = after;
        }
        (attributes.get("v")?.as_str() == "1").then_some(())?;
        let mut take = |key: &str| attributes.remove(key).filter(|value| !value.is_empty());
        match take("kind")?.as_str() {
            "artifact" => Some(Self::Artifact {
                id: take("id")?,
                task_id: take("task_id"),
                name: take("name"),
                sha256: take("sha256"),
                url: take("url"),
            }),
            "file" => Some(Self::File {
                path: take("path")?,
                relative: take("relative")?,
                commit: take("commit"),
                machine: take("machine")?,
            }),
            _ => None,
        }
    }
}

/// Prefix `body` with one CAS-written line per attachment. Lines follow the
/// optional intent line, so [`attach_message_intent`] wraps this result.
pub fn attach_pointers(body: &str, attachments: &[PeerAttachment]) -> String {
    let mut out = String::new();
    for attachment in attachments {
        out.push_str(&attachment.render());
        out.push('\n');
    }
    out.push_str(body);
    out
}

/// The attachment lines at the start of `body`, and the rest.
pub fn split_attachments(mut body: &str) -> (Vec<PeerAttachment>, &str) {
    let mut attachments = Vec::new();
    while let Some((line, rest)) = body.split_once('\n') {
        let Some(attachment) = PeerAttachment::parse(line) else {
            break;
        };
        attachments.push(attachment);
        body = rest;
    }
    (attachments, body)
}

const SEND_REF: &str = "<cas-peer-send-ref ";
const REPLY_REF: &str = "<cas-peer-reply-ref ";
const PROJECT_NAME: &str = "<cas-peer-project ";
const CLOUD_SUMMARY_MAX_UNITS: usize = 500;

fn valid_ref(reference: &str) -> bool {
    reference.len() == 64 && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn split_summary_ref<'a>(summary: &'a str, tag: &str) -> (&'a str, Option<&'a str>) {
    if let Some((text, line)) = summary.rsplit_once('\n')
        && let Some(reference) = line
            .strip_prefix(tag)
            .and_then(|line| line.strip_suffix("/>"))
        && valid_ref(reference)
    {
        return (text, Some(reference));
    }
    (summary, None)
}

// The Cloud returns its own id only after sending. A reply can arrive before
// that receipt, so echo the original outbox key in the existing summary field.
// Keep the visible preview and body intact, including on older servers.
pub(super) fn summary_parts(summary: &str) -> (&str, Option<&str>, Option<&str>) {
    let (summary, send_ref) = split_summary_ref(summary, SEND_REF);
    let (summary, reply_ref) = split_summary_ref(summary, REPLY_REF);
    (split_project_name(summary).0, send_ref, reply_ref)
}

fn split_project_name(summary: &str) -> (&str, Option<String>) {
    summary
        .rsplit_once('\n')
        .and_then(|(text, line)| {
            let name = line.strip_prefix(PROJECT_NAME)?.strip_suffix("/>")?;
            Some((text, crate::cloud::peers::clean_display_name(&unescape(name))))
        })
        .unwrap_or((summary, None))
}

/// The project display name a sender put in its summary, `None` from a
/// sender that predates it.
pub(super) fn summary_project_name(summary: &str) -> Option<String> {
    let (summary, _) = split_summary_ref(summary, SEND_REF);
    let (summary, _) = split_summary_ref(summary, REPLY_REF);
    split_project_name(summary).1
}

/// Carry the sender's project display name in the summary, inside any
/// reference lines so older receivers still read those. A preview too long to
/// leave room is shortened; the body always holds the whole message. A summary
/// already over the Cloud limit is left for the Cloud to refuse.
pub(super) fn attach_project_name(summary: &mut Option<String>, name: &str) {
    let full = summary.as_deref().unwrap_or_default();
    if summary_project_name(full).is_some() || full.encode_utf16().count() > CLOUD_SUMMARY_MAX_UNITS {
        return;
    }
    let (text, _) = split_summary_ref(full, SEND_REF);
    let (text, _) = split_summary_ref(text, REPLY_REF);
    let suffix = format!("\n{PROJECT_NAME}{}/>{}", escape(name), &full[text.len()..]);
    let room = CLOUD_SUMMARY_MAX_UNITS.saturating_sub(suffix.encode_utf16().count());
    *summary = Some(format!("{}{suffix}", shorten(text, room)));
}

/// `text` in at most `units` UTF-16 units, ending in `…` when cut.
fn shorten(text: &str, units: usize) -> String {
    if text.encode_utf16().count() <= units {
        return text.to_string();
    }
    let mut used = 1;
    let mut out: String = text
        .chars()
        .take_while(|ch| {
            used += ch.len_utf16();
            used <= units
        })
        .collect();
    out.push('…');
    out
}

fn attach_summary_ref(summary: &mut Option<String>, tag: &str, reference: &str) {
    let text = summary.as_deref().unwrap_or_default();
    let suffix = format!("\n{tag}{reference}/>");
    if text.encode_utf16().count() + suffix.len() <= CLOUD_SUMMARY_MAX_UNITS {
        *summary = Some(format!("{text}{suffix}"));
    }
}

pub(super) fn reply_summary(summary: Option<&str>, send_ref: Option<&str>) -> Option<String> {
    let mut summary = summary.map(str::to_owned);
    if let Some(reference) = send_ref {
        attach_summary_ref(&mut summary, REPLY_REF, reference);
    }
    summary
}

pub(super) fn attach_send_ref(summary: &mut Option<String>, reference: &str) {
    attach_summary_ref(summary, SEND_REF, reference);
}
