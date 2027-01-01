//! Who a queued message is from, how old it is, and how its reader answers it.

pub use cas_workflow::mail_text::{SUPERVISOR_STARTUP_SOURCE, operator_clock_at, parse_peer_copy, peer_copy_text};
use cas_observe::orphan_recovery::LIFECYCLE_WAKE_SOURCE_PREFIX;


/// Fixed sender namespace the Commander daemon path writes (cas-7f81). The
/// label after it is what the client sent; identity comes from the stamp.
pub const COMMANDER_SOURCE_PREFIX: &str = "commander:";

/// How a Commander-originated row classifies (cas-7f81, EPIC cas-fbc8).
///
/// `Verified` requires BOTH the `commander:` source namespace and a
/// hub-stamped [`cas_store::QueueOrigin::PairedDevice`] origin. The label is
/// never enough on its own: it is client-typed and a spoofed one must render
/// as `unverified:<label>`, not as the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperatorClass {
    Verified { operator: String, device: String },
    Unverified { label: String },
}

pub fn operator_class(message: &cas_store::QueuedPrompt) -> Option<OperatorClass> {
    let label = message.source.strip_prefix(COMMANDER_SOURCE_PREFIX)?;
    let verified = message
        .origin
        .as_ref()
        .and_then(cas_store::QueueOrigin::verified_device_id)
        .is_some();
    if !verified {
        return Some(OperatorClass::Unverified {
            label: label.to_owned(),
        });
    }
    // cas-e8df: a stamped row names the operator and device from the
    // credential record; the label is only the fallback for rows written
    // before the operator columns existed.
    if let Some(stamp) = message.operator.as_ref().filter(|stamp| stamp.verified) {
        let device = if stamp.device_label.is_empty() {
            stamp.device_id.clone()
        } else {
            stamp.device_label.clone()
        };
        return Some(OperatorClass::Verified {
            operator: stamp.operator.clone(),
            device,
        });
    }
    let (operator, device) = label
        .rsplit_once('@')
        .map(|(operator, device)| (operator.to_owned(), device.to_owned()))
        .unwrap_or_else(|| (label.to_owned(), "unknown-device".to_owned()));
    Some(OperatorClass::Verified { operator, device })
}

pub const COMMANDER_REPLY_CONTRACT_POINTER: &str =
    "Reply contract, with the diagram, callout, table and colored-code forms Commander renders: see `cas-supervisor/references/operator-reply.md`.";

/// On the turn itself: a first reply is written before the guide above is read.
/// Names the resolved directory, because "the artifacts directory" was read as
/// the checkout's private `.cas/artifacts/`, which Commander refuses.
fn commander_image_forms(root: Option<&std::path::Path>) -> String {
    let artifacts = root
        .and_then(|root| {
            let config = crate::config::Config::load(root).ok()?;
            let paths = crate::config::resolved_factory_artifact_paths(root, config.factory().artifacts_root.as_deref());
            Some(paths.project_root.display().to_string())
        })
        .unwrap_or_else(|| "[factory] artifacts_root/<project-key>".to_owned());
    format!("\
Asked for a picture or a before/after? Put the image files in the reply, not a page, link or clipboard copy unless one is requested. One image:
![What it shows](/absolute/image.png)
Two consecutive lines with no text between them become one swipe comparison:
![Before](/absolute/before.png)
![After](/absolute/after.png)
Use real files inside the project; copy others into `{artifacts}/`. Never use `<repo>/.cas/artifacts/`: it is private and Commander refuses it.")
}

/// A verified question needs one answer. The daemon owns attachment evidence,
/// including account selection and the ownership check for unbound Codex.
pub fn commander_reply_framing(root: Option<&std::path::Path>, message: &cas_store::QueuedPrompt) -> Option<String> {
    if !matches!(operator_class(message), Some(OperatorClass::Verified { .. })) {
        return None;
    }
    let attached = root.zip(message.factory_session.as_deref()).is_some_and(|(root, session)| {
        crate::factory_daemon_health::CommanderMirror::attached(root, session, &message.target)
            && crate::config::Config::load(root).is_ok_and(|c| c.factory().commander_mirror_enabled)
            && crate::config::commander_mirror_resume_floor(root).is_ok()
    });
    let directive = if attached {
        "Reply once in this pane. Completed supervisor answers mirror to Commander.".to_owned()
    } else {
        format!("Reply once via `coordination action=message target=operator in_reply_to={} summary=<summary> message=<answer>`. \
            Do not repeat the answer in this pane.", message.id)
    };
    Some(format!("{directive}\n{COMMANDER_REPLY_CONTRACT_POINTER}\n{}\n", commander_image_forms(root)))
}

/// Non-waking counterpart of [`LIFECYCLE_WAKE_SOURCE_PREFIX`].
pub const LIFECYCLE_SOURCE_PREFIX: &str = "lifecycle:";

/// Whether a queued prompt's `source` marks it as a supervisor wake signal.
pub fn is_lifecycle_wake_source(source: &str) -> bool {
    source.starts_with(LIFECYCLE_WAKE_SOURCE_PREFIX)
}

fn message_provenance_at(
    message: &cas_store::QueuedPrompt,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> String {
    let delivery = if message.processed_at.is_some() {
        "replay"
    } else {
        "first"
    };
    let age_secs = (observed_at - message.created_at).num_seconds().max(0);
    match operator_class(message) {
        Some(OperatorClass::Verified { operator, device }) => {
            return format!(
                "[cas #{} operator {operator}@{device} verified {age_secs}s {delivery}]",
                message.id
            );
        }
        Some(OperatorClass::Unverified { label }) => {
            return format!(
                "[cas #{} unverified:{label} {age_secs}s {delivery}]",
                message.id
            );
        }
        None => {}
    }
    let origin = if message.source.eq_ignore_ascii_case("supervisor") {
        "supervisor-authored"
    } else if message.source.eq_ignore_ascii_case("director")
        && message
            .summary
            .as_deref()
            .is_some_and(|summary| summary.starts_with("Assigned task:"))
    {
        "spawn-boilerplate"
    } else if message.source.eq_ignore_ascii_case("director") {
        "director-generated"
    } else if message.source.starts_with("lifecycle-wake:")
        || message.source.starts_with("lifecycle:")
    {
        // cas-8cbe: the non-waking progress relays (started/ready/closed) are
        // CAS-written too; labelling them agent-authored misread them as a
        // worker talking.
        "lifecycle-relay"
    } else if message.origin == Some(cas_store::QueueOrigin::Daemon)
        && let Some(peer) = crate::cloud::peer_mailbox::parse_envelope(&message.prompt)
    {
        // cas-f9c7: never operator authority; named for what it is.
        // cas-2a5a: a supervisor of another project of the same account
        // names its project.
        let project = (peer.scope == crate::cloud::peer_mailbox::PeerScope::User)
            .then(|| peer.project_name.clone().or_else(|| crate::cloud::peers::project_name(&peer.repo)))
            .flatten()
            .map(|project| format!(" project={project}"))
            .unwrap_or_default();
        return format!(
            "[cas #{} peer-supervisor {}@{}{project} via-cloud {age_secs}s {delivery}]",
            message.id, peer.sender_name, peer.machine
        );
    } else {
        "agent-authored"
    };
    format!(
        "[cas #{} {} {}s {}]",
        message.id,
        origin,
        age_secs,
        delivery,
    )
}

pub fn queued_message_provenance_at(
    message: &cas_store::QueuedPrompt,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> String {
    format!(
        "{} [{}]",
        message_provenance_at(message, observed_at),
        operator_clock_at(observed_at)
    )
}

pub fn queued_message_provenance(message: &cas_store::QueuedPrompt) -> String {
    queued_message_provenance_at(message, chrono::Utc::now())
}

/// A successful shared delivery claim is the first handoff for this recipient.
/// Queue processing timestamps describe transport work, not earlier model delivery.
pub fn first_message_provenance(message: &cas_store::QueuedPrompt) -> String {
    let mut claimed = message.clone();
    claimed.processed_at = None;
    queued_message_provenance(&claimed)
}

/// cas-bf890: the lane a surfaced row renders in. Peer-supervisor and
/// operator traffic leads the block with its own label and is never folded;
/// everything else keeps its delivery order behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InboxLane {
    Operator,
    PeerSupervisor,
    Ordinary,
}

impl InboxLane {
    pub fn label(self) -> &'static str {
        match self {
            Self::Operator => "[operator] ",
            Self::PeerSupervisor => "[peer supervisor] ",
            Self::Ordinary => "",
        }
    }
}

/// cas-bf890: classify `row` by its server-stamped origin, never by its
/// caller-settable `source`: a paired Commander device is the operator; a
/// Cloud peer-mailbox envelope CAS itself wrote, or a registered agent whose
/// registry role is supervisor (another one: `own_names` excludes an echo),
/// is a peer supervisor. The same stamps the daemon's wake gate reads
/// (`FactoryDaemon::supervisor_wake_class`), so the label cannot be forged by
/// spelling a name.
pub fn inbox_lane(
    row: &cas_store::QueuedPrompt,
    supervisor_ids: &std::collections::HashMap<String, String>,
    own_names: &[String],
) -> InboxLane {
    match row.origin.as_ref() {
        Some(cas_store::QueueOrigin::PairedDevice { .. }) => InboxLane::Operator,
        Some(cas_store::QueueOrigin::Daemon)
            if cas_workflow::cloud::peer_mailbox::parse_envelope(&row.prompt).is_some() =>
        {
            InboxLane::PeerSupervisor
        }
        Some(cas_store::QueueOrigin::RegisteredAgent { agent_id }) => supervisor_ids
            .get(agent_id)
            .filter(|name| !own_names.iter().any(|own| own.eq_ignore_ascii_case(name)))
            .map_or(InboxLane::Ordinary, |_| InboxLane::PeerSupervisor),
        _ => InboxLane::Ordinary,
    }
}

#[cfg(test)]
mod tests;
