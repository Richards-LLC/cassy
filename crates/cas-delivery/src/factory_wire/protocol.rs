//! Socket protocol for factory daemon communication
//!
//! Defines the message types exchanged between the factory daemon (which owns PTYs)
//! and the TUI client (which renders and sends input).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use cas_types::ArtifactRef;
use super::supervisor_commands::{ModelPick, ShellInput, SupervisorCommand, SupervisorCommandEntry, SupervisorCommandKey, SupervisorCommandReceipt};

/// Original daemon protocol version used before explicit negotiation existed.
pub const LEGACY_PROTOCOL_VERSION: u32 = 1;
/// Current additive daemon protocol version.
pub const PROTOCOL_VERSION: u32 = 3;
/// Maximum recent PTY output replayed per active pane on client attach.
pub const COMMANDER_REPLAY_BYTES_PER_PANE: usize = 64 * 1024;
/// Default bounded page of durable Commander conversation turns.
pub const COMMANDER_HISTORY_PAGE_SIZE: u16 = 50;
/// How many of other sessions' newest Commander turns ride with a session's
/// newest history page, for its collapsed earlier-session section (cas-55a4).
pub const COMMANDER_EARLIER_SESSIONS_LIMIT: usize = 30;

/// Independently negotiable daemon protocol features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProtocolCapability {
    /// Local framed Unix GUI control only; never advertised by WS/relay.
    BindingIntakeControlV1,
    /// Launch a stored verifier dispatch from the local daemon context.
    VerifierLaunch,
    TargetedInterrupt,
    SupervisorCommands,
    AttributedSendMessage,
    /// A pane can be initialized from terminal state instead of a raw-byte tail.
    AuthoritativePaneKeyframes,
    /// Historical rows can be requested independently from the live viewport.
    PagedScrollback,
    /// Durable operator/supervisor conversation turns can be replayed.
    ConversationHistory,
    /// A `SendMessage` repeated with the same `client_ref` is answered with its
    /// first `MessageQueued` receipt and queued once (cas-bea6), so a client
    /// may resend a send whose receipt it never saw.
    MessageClientRefDedupe,
    /// Paged work events (thinking, tool calls, task and worker events) and
    /// their on-demand detail (cas-8f88). A client sends `WorkEventsRequest`
    /// only to a daemon that advertises this.
    WorkEvents,
    /// The daemon pushes `WorkEventsAppended` to a client that has read a
    /// work-events page whenever the stream gains events (cas-ff22), and
    /// answers `WorkEventsRequest.agent` with one agent's own timeline.
    WorkEventsLive,
}

pub fn daemon_capabilities() -> Vec<ProtocolCapability> {
    vec![
        ProtocolCapability::TargetedInterrupt,
        ProtocolCapability::AttributedSendMessage,
        ProtocolCapability::AuthoritativePaneKeyframes,
        ProtocolCapability::PagedScrollback,
        ProtocolCapability::ConversationHistory,
        ProtocolCapability::MessageClientRefDedupe,
        ProtocolCapability::WorkEvents,
        ProtocolCapability::WorkEventsLive,
        ProtocolCapability::SupervisorCommands,
    ]
}

/// Advertise local mutation controls only on the framed Unix GUI socket.
pub fn local_gui_capabilities() -> Vec<ProtocolCapability> {
    let mut capabilities = daemon_capabilities();
    capabilities.push(ProtocolCapability::BindingIntakeControlV1);
    capabilities.push(ProtocolCapability::VerifierLaunch);
    capabilities
}

fn legacy_protocol_version() -> u32 {
    LEGACY_PROTOCOL_VERSION
}

/// Decode an advertised capability list, keeping the capabilities this build
/// knows and skipping the rest (cas-da6b).
///
/// The list is additive: a newer daemon names features an older hub or TUI
/// has never heard of, for example across an update window. Decoding into the
/// closed enum alone failed the whole `Welcome` on the first unfamiliar entry.
/// The enum stays closed, so an unknown entry is never represented and never
/// re-emitted; it is only dropped here.
fn deserialize_known_capabilities<'de, D>(
    deserializer: D,
) -> Result<Vec<ProtocolCapability>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Advertised {
        Known(ProtocolCapability),
        Unknown(serde::de::IgnoredAny),
    }
    let advertised = Vec::<Advertised>::deserialize(deserializer)?;
    Ok(advertised
        .into_iter()
        .filter_map(|entry| match entry {
            Advertised::Known(capability) => Some(capability),
            Advertised::Unknown(_) => None,
        })
        .collect())
}

/// Attribution supplied by the authenticated hub boundary for semantic messages.
///
/// H3 transports and persists these values but does not authenticate them; H2 owns
/// that boundary. Every field is required on the wire. `null` means explicitly
/// unavailable and is never interpreted as supervisor or MCP identity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageAttribution {
    pub device_id: Option<String>,
    pub credential_id: Option<String>,
    pub device_label: Option<String>,
    pub operator_label: Option<String>,
    pub controller_origin: Option<String>,
    pub request_id: Option<String>,
    /// Scopes the authenticated device session held (cas-e8df). Absent on the
    /// wire means none were established.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// True only when the hub authenticated the device session and rewrote
    /// every field above from the credential record (cas-e8df). A client can
    /// send `true`, but the hub overwrites the whole struct, and a daemon
    /// reached without the hub has no session to verify against.
    #[serde(default)]
    pub operator_verified: bool,
}

/// The kind of a supervisor turn delivered to Commander.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorTurnKind {
    Answer,
    Status,
    Receipt,
    Ask,
    Blocker,
    /// A request for a credential. The row names it (`summary`) and says what
    /// it is for (`message`); the value is answered over the hub's secrets
    /// route and never travels in any turn (cas-1996).
    Secret,
    /// A note the supervisor wrote mid-turn, between tool calls. It answers
    /// nothing and stays on this machine and its paired devices.
    Progress,
}

impl Default for OperatorTurnKind {
    fn default() -> Self {
        Self::Answer
    }
}

impl OperatorTurnKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Status => "status",
            Self::Receipt => "receipt",
            Self::Ask => "ask",
            Self::Blocker => "blocker",
            Self::Secret => "secret",
            Self::Progress => "progress",
        }
    }
}

/// A secret request's name, which is also its file name in the destination
/// folder: 1-64 of `[A-Za-z0-9_.-]`, not starting with a dot (cas-1996).
pub fn valid_secret_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Durable supervisor-to-Commander reply payload. The device id is included
/// in the daemon frame so the hub can enforce recipient routing even when one
/// machine has multiple paired browsers attached. Missing `kind` and
/// `attachments` decode as the v1 answer shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorReplyPayload {
    pub schema_version: u32,
    #[serde(default)]
    pub reply_to: Option<i64>,
    /// Other verified inputs settled by this answer, in ascending queue order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered_ids: Vec<i64>,
    pub message: String,
    pub summary: String,
    pub device_id: String,
    #[serde(default)]
    pub operator_label: Option<String>,
    #[serde(default)]
    pub kind: OperatorTurnKind,
    #[serde(default)]
    pub attachments: Vec<ArtifactRef>,
    /// Quick-reply labels for an ask; absent on older peers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// The session of the turn `reply_to` answers, when it is not the
    /// session this reply belongs to (cas-e829). The reply stays in its own
    /// thread and only quotes the earlier one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_session: Option<String>,
    /// Optional task linkage; the enclosing notification ID identifies the operator request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// A durable operator message replayed into the Commander conversation.
///
/// This is intentionally a send-shaped projection rather than a `QueuedPrompt`:
/// the browser must never receive pane/transcript fields, and the durable
/// notification id and original client_ref correlate accepted sends after a reconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationHistoryMessage {
    pub notification_id: i64,
    /// Original send identity, including when the live MessageQueued ACK was lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ref: Option<String>,
    pub target: String,
    pub text: String,
    /// acknowledged: durably queued; delivered: actual recipient transport proof.
    /// Older daemons used sending for accepted-but-unconsumed rows.
    pub state: String,
    /// cas-062b: why an acknowledged turn is held on the machine; today only
    /// behind the operator's own unsent pane draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_hold: Option<String>,
    pub stamped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<i64>,
    pub device_id: String,
    /// Display source for the operator turn (paired device label or Terminal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_label: Option<String>,
    /// Factory session that produced this turn.
    #[serde(default)]
    pub session: String,
    pub at: String,
}

/// A daemon-raised notice about a session's own plumbing (cas-e829), such as
/// a relay-watchdog alert that the supervisor never saw an update. It is not
/// something the supervisor said: Commander shows it as an attention item,
/// deduplicated by `subject`, and retires it once `resolved`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorNotice {
    /// The queue source that raised it, e.g. `relay-watchdog`.
    pub source: String,
    /// The queue row the notice is about, when it is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<i64>,
    /// The problem it reports is over.
    #[serde(default)]
    pub resolved: bool,
}

/// A supervisor turn replayed with the same fields as the live OperatorReply
/// frame, plus its durable timestamp for chronological hydration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationHistoryReply {
    pub notification_id: i64,
    #[serde(default)]
    pub reply_to: Option<i64>,
    /// Other verified inputs settled by this answer, in ascending queue order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered_ids: Vec<i64>,
    pub message: String,
    pub summary: String,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_label: Option<String>,
    #[serde(default)]
    pub kind: OperatorTurnKind,
    #[serde(default)]
    pub attachments: Vec<ArtifactRef>,
    /// Quick-reply labels for an ask; absent on older peers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Factory session that produced this turn.
    #[serde(default)]
    pub session: String,
    pub at: String,
    /// Set when the row is a system notice, not a supervisor turn (cas-e829).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<OperatorNotice>,
    /// The session of the turn `reply_to` answers, when it is not the
    /// session this reply belongs to (cas-e829). The reply stays in its own
    /// thread and only quotes the earlier one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_session: Option<String>,
    /// Optional task linkage; the enclosing notification ID identifies the operator request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// Version of the [`WorkEvent`] schema; documented in
/// `docs/guides/commander-work-events.md` (cas-8f88).
pub const WORK_EVENT_SCHEMA_VERSION: u32 = 2;
/// Default and largest page of work events.
pub const WORK_EVENT_PAGE_SIZE: u16 = 100;

/// What a work event shows. Kinds a client does not know decode as `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkEventKind {
    /// A thinking block or reasoning summary as the transcript recorded it.
    Thinking,
    /// One tool call; its input and result are the detail.
    Tool,
    /// A todo or plan update.
    Todo,
    /// A task transition: started, blocked, parked, merged, closed.
    Task,
    /// A worker lifecycle or hook event: died, idle, committed.
    Worker,
    /// Another factory notice addressed to the session's supervisor.
    Notice,
    #[serde(other)]
    Other,
}

/// Additive v2 tool facts. Strings intentionally allow future operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkTool {
    pub name: String,
    pub operation: String,
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<WorkToolCounts>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkToolCounts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<u64>,
}

/// The latest observed state of an operation, never inferred from elapsed time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkLifecycle {
    pub id: String,
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkReasoning {
    pub summary: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkLineCounts {
    pub added: u64,
    pub removed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkChangedFile {
    pub path: String,
    pub operation: String,
    pub source_event_id: String,
    /// The source event's edit counts, never cumulative or a net Git diff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_counts: Option<WorkLineCounts>,
}

/// A cumulative per-turn snapshot of successful explicit edit calls, not Git state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkChangedFiles {
    pub files: Vec<WorkChangedFile>,
    pub provenance: String,
    pub complete: bool,
}

/// One item of a session's work stream (cas-8f88). Read from transcripts,
/// hook events and the task DB already on disk; producing it spends no model
/// tokens. `label` is short, single-line and redacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkEvent {
    /// Stable identity, also the key for `WorkEventDetailRequest`.
    pub id: String,
    pub kind: WorkEventKind,
    /// Factory session the event belongs to.
    pub session: String,
    /// Agent name that produced it, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The transcript turn it happened in (Claude prompt id, Codex turn id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// RFC 3339 time.
    pub at: String,
    pub label: String,
    /// True when `WorkEventDetailRequest` has more to show.
    #[serde(default)]
    pub has_detail: bool,
    /// The tool call failed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<WorkTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<WorkLifecycle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<WorkReasoning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<WorkChangedFiles>,
}

impl MessageAttribution {
    /// Durable prompt-queue sender label. The fixed `commander:` namespace
    /// prevents a remote label from impersonating `supervisor` or `mcp`.
    pub fn queue_source(&self) -> String {
        fn component(value: Option<&str>, fallback: &str) -> String {
            let cleaned: String = value
                .unwrap_or(fallback)
                .trim()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(80)
                .collect();
            if cleaned.is_empty() {
                fallback.to_string()
            } else {
                cleaned
            }
        }

        let operator = component(self.operator_label.as_deref(), "unknown-operator");
        let device = component(
            self.device_label.as_deref().or(self.device_id.as_deref()),
            "unknown-device",
        );
        format!("commander:{operator}@{device}")
    }
}

/// Messages sent from TUI client to daemon
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Local control: resolve all task, owner and harness data in the daemon.
    LaunchVerifier { dispatch_id: String },
    /// Local daemon control; never accepted from a remote WebSocket client.
    Reexec { binary: std::path::PathBuf, version: String, nonce: String },
    /// Attach to the session (sent on connect)
    Attach {
        /// Request full scrollback buffer
        request_scrollback: bool,
    },

    /// Request a fresh, authoritative terminal-state keyframe for one pane.
    RequestPaneKeyframe { pane_id: String },

    /// Request a bounded page from the pane's historical screen rows.
    ScrollbackRequest {
        pane_id: String,
        generation: u64,
        start_row: u32,
        count: u16,
    },

    /// Detach from the session (graceful disconnect)
    Detach,

    /// Send keyboard input to a specific pane
    Input {
        /// Target pane ID
        pane_id: String,
        /// Raw bytes to send
        data: Vec<u8>,
    },

    /// Send keyboard input to the focused pane
    InputFocused {
        /// Raw bytes to send
        data: Vec<u8>,
    },

    /// Change focus to a specific pane
    Focus {
        /// Target pane ID
        pane_id: String,
    },

    /// Focus next pane
    FocusNext,

    /// Focus previous pane
    FocusPrev,

    /// Request terminal resize (global, used by TUI clients)
    Resize {
        /// New column count
        cols: u16,
        /// New row count
        rows: u16,
    },

    /// Resize a specific pane (used by GUI clients where each pane has its own terminal)
    ResizePane {
        /// Target pane ID
        pane_id: String,
        /// New column count
        cols: u16,
        /// New row count
        rows: u16,
    },

    /// Spawn new workers
    SpawnWorkers {
        /// Number of workers to spawn
        count: usize,
        /// Optional specific names
        names: Vec<String>,
        /// Per-worker spec overrides, parallel to `names`.
        /// Empty or shorter than `names` means use session defaults for the unspecified slots.
        /// `None` at index i means use the session default for that worker.
        /// Old clients that omit this field get an empty vec (backwards-compatible).
        #[serde(default)]
        specs: Vec<Option<cas_mux::WorkerSpec>>,
    },

    /// Shutdown workers
    ShutdownWorkers {
        /// Number to shutdown (0 = all)
        count: usize,
        /// Optional specific names (overrides count)
        names: Vec<String>,
    },

    /// Inject a prompt into a pane
    Inject {
        /// Target pane ID
        pane_id: String,
        /// Prompt text to inject
        prompt: String,
        /// Urgent (interrupt-and-redirect) delivery (cas-c931): when true,
        /// break the target's in-flight turn (Esc) and inject via the PTY,
        /// bypassing the Claude Code inbox even in agent-teams mode. Defaults
        /// to false (normal inbox/queue delivery) for older clients that omit
        /// the field.
        #[serde(default)]
        urgent: bool,
    },

    /// Break one pane's current harness turn by name. This is additive and
    /// deliberately distinct from legacy focused-pane Ctrl+C `Interrupt`.
    InterruptPane { pane_id: String },

    /// Closed allowlist. The actual supervisor pane and mapping belong to the daemon.
    SupervisorCommand {
        command: SupervisorCommand,
        client_ref: String,
        #[serde(default)]
        confirmed: bool,
        /// Only `Shell` carries text: the operator's `!` line (cas-4039).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<ShellInput>,
        /// Only `Model` carries a pick: the model, effort or speed a tap chose.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelPick>,
        #[serde(default)]
        attribution: MessageAttribution,
    },
    /// Read the original command receipt; this never sends a second command.
    SupervisorCommandStatus {
        client_ref: String,
        #[serde(default)]
        attribution: MessageAttribution,
    },
    /// Cancel the caller's queued command or chooser tracking without PTY input.
    SupervisorCommandCancel {
        client_ref: String,
        #[serde(default)]
        attribution: MessageAttribution,
    },
    /// Navigate only the original caller's currently open native chooser.
    SupervisorCommandStep {
        client_ref: String,
        key: SupervisorCommandKey,
        #[serde(default)]
        attribution: MessageAttribution,
    },

    /// Enqueue an attributed semantic message through the durable coordination
    /// delivery path (inbox + wake / urgent interrupt-and-redirect machinery).
    SendMessage {
        target: String,
        text: String,
        summary: Option<String>,
        #[serde(default)]
        urgent: bool,
        /// Client-generated nonce used to correlate durable enqueue receipt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_ref: Option<String>,
        /// The supervisor Commander turn (its `notification_id`) this message
        /// answers — an ask's quick reply or a composer reply to the pinned
        /// ask (cas-a8ea8). The daemon binds the queued row to that turn and
        /// confirms it, the same semantics as a worker reply's `in_reply_to`.
        /// Older clients omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        in_reply_to: Option<i64>,
        attribution: MessageAttribution,
    },

    /// Confirm that the hub handed an operator reply to its authenticated
    /// paired device. This is a hub-to-daemon receipt, not an operator command.
    OperatorReplyDelivered {
        notification_id: i64,
        device_id: String,
    },

    /// Browser application receipt, sent only after its IndexedDB commit.
    /// The authenticated hub overwrites device_id. This never marks read.
    OperatorReplyPersisted {
        notification_id: i64,
        #[serde(default)]
        device_id: String,
    },

    /// Attention persistence is separate from conversation replies. The hub
    /// authenticates device_id; the daemon verifies notice provenance.
    OperatorNoticePersisted {
        notification_id: i64,
        #[serde(default)]
        device_id: String,
    },

    /// Request a bounded page of durable operator/supervisor conversation
    /// turns. The hub overwrites `device_id` from its authenticated session.
    ConversationHistoryRequest {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<i64>,
        #[serde(default)]
        limit: u16,
        #[serde(default)]
        device_id: String,
    },

    /// Request a bounded page of work events, newest first from `before`
    /// (cas-8f88). `before` is the opaque `next_before` of the previous page.
    WorkEventsRequest {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default)]
        limit: u16,
        /// One agent's own timeline (cas-ff22): that agent's transcript,
        /// task-DB rows and hook events. `None` is the session stream.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },

    /// Request the redacted detail of one work event (cas-8f88): a tool's
    /// input and result, or a thinking block's full text.
    WorkEventDetailRequest {
        request_id: String,
        event_id: String,
    },

    /// Request current state snapshot
    GetState,

    /// Ping to check connection
    Ping,

    /// Interrupt the focused pane (Ctrl+C)
    Interrupt,

    /// Spawn a new shell pane
    SpawnShell {
        /// Pane name
        name: String,
        /// Shell command (uses $SHELL if not specified)
        shell: Option<String>,
    },

    /// Durable local-only admission pause. WS/relay must refuse this control.
    BindingIntakePause {
        request: super::violet_intake::PauseRequest,
    },
    /// Read the durable local gate; this is not a drain acknowledgement.
    BindingIntakeStatus { nonce: uuid::Uuid },

    /// Kill a shell pane
    KillShell {
        /// Pane name to kill
        name: String,
    },
}

/// Who owns the PTY geometry of a pane (cas-37f8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneSizeAuthority {
    /// The operator's local dashboard is attached and owns the size; viewers
    /// render it and must not try to drive the PTY.
    LocalDashboard,
    /// No local dashboard is attached, so the smallest attached viewer owns
    /// the size.
    Viewer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReexecReceipt {
    pub session: String,
    pub nonce: String,
    pub pid: u32,
    pub old_version: String,
    pub version: String,
    pub build: String,
    pub panes_adopted: usize,
    pub fallback: bool,
    pub error: Option<String>,
    /// cas-c7bf: worktree cleanups this reexec marked failed past their
    /// deadline instead of letting them block. Older daemons omit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleared_stale_jobs: Vec<String>,
    pub at: chrono::DateTime<chrono::Utc>,
}

macro_rules! daemon_message {
    ($(#[$welcome_attr:meta])* Welcome { $($fields:tt)* },
     { $($before_receipt:tt)* }, SupervisorCommandReceipt { $($receipt_fields:tt)* }, $($other:tt)*) => {
        #[doc = "Messages sent from daemon to TUI client"]
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub enum DaemonMessage {
            $(#[$welcome_attr])*
            Welcome { $($fields)* },
            $($before_receipt)*
            SupervisorCommandReceipt { $($receipt_fields)* },
            $($other)*
        }

        #[cfg(any(test, feature = "test-support"))]
        #[derive(schemars::JsonSchema)]
        #[schemars(deny_unknown_fields)]
        pub enum DaemonWelcome {
            Welcome { $($fields)* },
        }

        #[cfg(any(test, feature = "test-support"))]
        #[derive(schemars::JsonSchema)]
        #[schemars(deny_unknown_fields)]
        pub enum SupervisorCommandReceiptFrame {
            SupervisorCommandReceipt { $($receipt_fields)* },
        }
    };
}

daemon_message! {
    /// Welcome message on attach with current state
    Welcome {
        /// Session name
        session_name: String,
        /// Current state snapshot
        state: SessionState,
        /// Scrollback buffers for each pane (if requested)
        scrollback: Option<HashMap<String, Vec<Vec<u8>>>>,
        /// Additive version negotiation. Missing means the legacy protocol.
        #[serde(default = "legacy_protocol_version")]
        protocol_version: u32,
        /// Independently negotiable features. Missing means no new controls;
        /// entries this build does not know are skipped (cas-da6b).
        #[serde(default, deserialize_with = "deserialize_known_capabilities")]
        capabilities: Vec<ProtocolCapability>,
        /// Content-free attach metadata used by protocol v3 clients.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pane_bootstrap: Vec<PaneBootstrap>,
        /// What this session's supervisor harness offers Commander, each command with its reason when unavailable.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        supervisor_commands: Vec<SupervisorCommandEntry>,
    },

    {
        VerifierLaunched { dispatch_id: String },
        ReexecResult { receipt: ReexecReceipt },
        /// Local-only response. An acknowledgement exists only after both tasks drain.
        BindingIntake {
            reply: super::violet_intake::IntakeReply,
        },
    },
    SupervisorCommandReceipt { receipt: SupervisorCommandReceipt },

    /// A supervisor reply addressed to one authenticated Commander device.
    /// The queue row remains the retry/receipt authority until this frame is
    /// handed to the daemon's connected hub transport.
    OperatorReply {
        notification_id: i64,
        #[serde(default)]
        reply_to: Option<i64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answered_ids: Vec<i64>,
        message: String,
        summary: String,
        device_id: String,
        #[serde(default)]
        operator_label: Option<String>,
        #[serde(default)]
        kind: OperatorTurnKind,
        #[serde(default)]
        attachments: Vec<ArtifactRef>,
        /// Quick-reply labels for an ask; absent on older peers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
        /// Set when the row is a system notice, not a supervisor turn (cas-e829).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice: Option<OperatorNotice>,
        /// Session of the answered turn when it is another session's (cas-e829).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to_session: Option<String>,
        /// Optional task linkage; the enclosing notification ID identifies the operator request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },

    /// A system notice delivered earlier is over (cas-e829): the relay it
    /// reported reached the supervisor or was withdrawn. Commander retires
    /// its attention item.
    OperatorNoticeResolved {
        notification_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<i64>,
    },

    /// A private, request-correlated page of durable Commander turns.
    ConversationHistory {
        request_id: String,
        messages: Vec<ConversationHistoryMessage>,
        replies: Vec<ConversationHistoryReply>,
        /// Complete open decisions, independent of cursor history. `Some([])`
        /// proves no decisions remain; absent on old peers and older pages.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        open_attention: Option<Vec<ConversationHistoryReply>>,
        has_earlier: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_before: Option<i64>,
        /// Other sessions' recent Commander turns (cas-55a4), sent only with
        /// the newest page. They are not this session's thread: Commander
        /// shows them in a labelled, collapsed earlier-session section.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        earlier_messages: Vec<ConversationHistoryMessage>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        earlier_replies: Vec<ConversationHistoryReply>,
    },

    /// A newly queued operator send visible to other paired viewers.
    OperatorMessage(ConversationHistoryMessage),

    /// A request-correlated page of work events, oldest first (cas-8f88).
    /// `next_before` pages further back while `has_earlier` is true.
    WorkEvents {
        request_id: String,
        schema_version: u32,
        events: Vec<WorkEvent>,
        has_earlier: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_before: Option<String>,
    },

    /// The session's work-event stream gained events since the last notice
    /// (cas-ff22). Sent only to clients that have read a work-events page;
    /// it carries no event content, so the client asks for the newest page.
    WorkEventsAppended { schema_version: u32 },

    /// The redacted detail of one work event (cas-8f88). `detail` is `None`
    /// when the event no longer resolves (rotated transcript, pruned row).
    WorkEventDetail {
        request_id: String,
        event_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default)]
        truncated: bool,
    },

    /// Durable queue acceptance for a Commander semantic message.
    /// This does not prove recipient transport delivery or execution.
    MessageQueued {
        client_ref: Option<String>,
        notification_id: i64,
        target: String,
        stamped: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_label: Option<String>,
        /// Person recorded by the authenticated pairing; older peers omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_label: Option<String>,
    },

    /// An authoritative ANSI serialization of the pane's current terminal state.
    PaneKeyframe {
        pane_id: String,
        epoch: u64,
        seq: u64,
        cols: u16,
        rows: u16,
        ansi: Vec<u8>,
    },

    /// The authoritative PTY geometry of a pane, and who owns it.
    ///
    /// Sent to a client whose `ResizePane` was not applied verbatim — most
    /// importantly when the operator's local dashboard owns the geometry and a
    /// remote viewer asked for something smaller. The viewer must render this
    /// size (scale / letterbox / scroll) instead of retrying the resize
    /// (cas-37f8).
    PaneSize {
        pane_id: String,
        cols: u16,
        rows: u16,
        authority: PaneSizeAuthority,
    },

    /// A bounded, styled page of historical screen rows.
    ScrollbackPage {
        pane_id: String,
        generation: u64,
        start_row: u32,
        next_row: Option<u32>,
        rows: Vec<cas_factory_protocol::CacheRow>,
    },

    /// Terminal output from a pane
    Output {
        /// Source pane ID
        pane_id: String,
        /// Output data (terminal escape sequences included)
        data: Vec<u8>,
    },

    /// Best-effort, server-computed description of the current session.
    /// All observers receive the same value; terminal content is never sent.
    SessionSummary { summary: SessionCardSummary },

    /// A pane exited
    PaneExited {
        /// Pane ID that exited
        pane_id: String,
        /// Exit code if available
        exit_code: Option<i32>,
    },

    /// A pane was added
    PaneAdded {
        /// New pane info
        pane: PaneInfo,
    },

    /// A pane was removed
    PaneRemoved {
        /// Removed pane ID
        pane_id: String,
    },

    /// Focus changed
    FocusChanged {
        /// Previously focused pane (if any)
        from: Option<String>,
        /// Newly focused pane
        to: String,
    },

    /// State update (periodic or on significant change)
    StateUpdate {
        /// Updated state
        state: SessionState,
    },

    /// Error response
    Error {
        /// Error message
        message: String,
        /// Client-generated nonce for a rejected semantic message, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_ref: Option<String>,
    },

    /// Pong response to ping
    Pong,

    /// Acknowledgment of detach
    Detached,

    /// Initialization progress (sent during daemon startup)
    InitProgress {
        /// Current step name
        step: String,
        /// Step number (1-based)
        step_num: u8,
        /// Total steps
        total_steps: u8,
        /// Whether this step completed successfully
        completed: bool,
    },

    /// Agent spawn progress
    AgentProgress {
        /// Agent name
        name: String,
        /// Whether this is a supervisor (vs worker)
        is_supervisor: bool,
        /// Progress 0.0-1.0
        progress: f32,
        /// Whether spawn completed
        ready: bool,
    },

    /// Initialization complete - daemon ready for TUI
    InitComplete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCardSummary {
    pub title: String,
    pub description: String,
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_on: Option<String>,
    pub generated_at: String,
}

/// Snapshot of session state
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct SessionState {
    /// Why an automatic OpenCode reconnect is waiting at this supervisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_reload_reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued_reload_requires_restart: bool,
    /// Currently focused pane ID
    pub focused_pane: Option<String>,
    /// All panes in the session
    pub panes: Vec<PaneInfo>,
    /// Current epic ID (if any)
    pub epic_id: Option<String>,
    /// Current epic title (if any)
    pub epic_title: Option<String>,
    /// Terminal dimensions
    pub cols: u16,
    pub rows: u16,
}

/// Information about a single pane
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct PaneInfo {
    /// Pane ID (also the name)
    pub id: String,
    /// Pane kind
    pub kind: PaneKind,
    /// Whether this pane is focused
    pub focused: bool,
    /// Title for display
    pub title: String,
    /// Whether the pane process has exited
    pub exited: bool,
    /// Bytes accepted by the pane's PTY input queue, including control replies.
    #[serde(default)]
    pub input_bytes_received: u64,
    /// Bytes physically written to the PTY master (not proof of child consumption).
    #[serde(default)]
    pub input_bytes_written: u64,
}

/// Per-pane attach metadata. This deliberately contains no terminal content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct PaneBootstrap {
    pub pane_id: String,
    pub epoch: u64,
    pub cols: u16,
    pub rows: u16,
    pub scrollback_start_row: u32,
    pub scrollback_end_row: u32,
}

/// Kind of pane (matches cas_mux::PaneKind)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema))]
pub enum PaneKind {
    /// Worker agent pane
    Worker,
    /// Supervisor agent pane
    Supervisor,
    /// Director panel (no PTY)
    Director,
    /// Generic shell
    Shell,
}

impl From<cas_mux::PaneKind> for PaneKind {
    fn from(kind: cas_mux::PaneKind) -> Self {
        match kind {
            cas_mux::PaneKind::Worker => PaneKind::Worker,
            cas_mux::PaneKind::Supervisor => PaneKind::Supervisor,
            cas_mux::PaneKind::Director => PaneKind::Director,
            cas_mux::PaneKind::Shell => PaneKind::Shell,
        }
    }
}

/// Session metadata persisted to disk
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetadata {
    /// Remote train owner; this daemon hosts workers without a supervisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_host: Option<cas_workflow::factory_session_scope::WorkerHost>,
    /// Session name
    pub name: String,
    /// When the session was created
    pub created_at: String,
    /// Daemon process ID
    pub daemon_pid: u32,
    /// Build identifier embedded in the daemon when this session started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_build_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_launch: Option<cas_workflow::factory_binary_skew::BuildIdentity>,
    /// OS process-start fingerprint paired with `daemon_pid` to reject reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_pid_starttime: Option<u64>,
    /// Socket path
    pub socket_path: String,
    /// WebSocket server port (for client connections)
    #[serde(default)]
    pub ws_port: Option<u16>,
    /// Log directory for this session
    #[serde(default)]
    pub log_dir: Option<String>,
    /// Daemon stderr log path
    #[serde(default)]
    pub daemon_log_path: Option<String>,
    /// Daemon tracing log path
    #[serde(default)]
    pub daemon_trace_log_path: Option<String>,
    /// Server stderr log path
    #[serde(default)]
    pub server_log_path: Option<String>,
    /// Server tracing log path
    #[serde(default)]
    pub server_trace_log_path: Option<String>,
    /// TUI tracing log path
    #[serde(default)]
    pub tui_log_path: Option<String>,
    /// Panic log path
    #[serde(default)]
    pub panic_log_path: Option<String>,
    /// Supervisor info
    pub supervisor: AgentInfo,
    /// Worker info
    pub workers: Vec<AgentInfo>,
    /// Epic ID if active
    pub epic_id: Option<String>,
    /// Explicit supervisor-pinned epic ID for display focus
    #[serde(default)]
    pub pinned_epic_id: Option<String>,
    /// Branch delivery route selected for this factory session.
    #[serde(default)]
    pub delivery_mode: cas_types::DeliveryMode,
    /// Workers deliberately parked by the supervisor for this factory session.
    ///
    /// The director reconciles this durable set into its in-memory hold gate.
    /// Session metadata is removed on clean shutdown, so holds survive a daemon
    /// restart of the same session but never cross into a different session.
    #[serde(default)]
    pub held_workers: Vec<String>,
    /// Most recent CAS MCP call made by this factory session's supervisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_supervisor_mcp_call_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Persisted detector cadence and actionable-idle metric for this session.
    #[serde(default)]
    pub supervisor_stall: super::session::SupervisorStallTracker,
    /// Project directory this session belongs to (for multi-project isolation)
    #[serde(default)]
    pub project_dir: Option<String>,
    /// The Cassy store the daemon runs against, which differs from the
    /// project's `.cas` when the daemon was started with CAS_ROOT. `cas kill`
    /// reaps the worker groups recorded there (cas-4b42).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cas_root: Option<String>,
    /// Native Agent Teams team name (when Teams messaging is enabled)
    #[serde(default)]
    pub team_name: Option<String>,
}

impl SessionMetadata {
    /// Current per-session actionable-idle metric, including an active span.
    pub fn actionable_idle_minutes_at(&self, now: chrono::DateTime<chrono::Utc>) -> u64 {
        self.supervisor_stall.actionable_idle_minutes_at(now)
    }
}

/// Basic agent info for session metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    /// Agent name
    pub name: String,
    /// Process ID
    pub pid: Option<u32>,
    /// Worktree path (if using worktrees)
    pub worktree_path: Option<String>,
}

/// Frame header for length-prefixed messages
pub const FRAME_HEADER_SIZE: usize = 4;

/// Maximum message size (16 MB)
pub const MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;

/// Encode a message with length prefix
pub fn encode_message<T: Serialize>(msg: &T) -> Result<Vec<u8>, serde_json::Error> {
    let json = serde_json::to_vec(msg)?;
    let len = json.len() as u32;
    let mut buf = Vec::with_capacity(FRAME_HEADER_SIZE + json.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(&json);
    Ok(buf)
}

/// Decode message length from header
pub fn decode_length(header: &[u8; FRAME_HEADER_SIZE]) -> usize {
    u32::from_be_bytes(*header) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attributed_remote_operator() -> MessageAttribution {
        MessageAttribution {
            device_id: Some("device-123".to_string()),
            credential_id: Some("credential-456".to_string()),
            device_label: Some("Pippenz phone".to_string()),
            operator_label: Some("Pippenz".to_string()),
            controller_origin: Some("https://commander.example".to_string()),
            request_id: Some("request-789".to_string()),
            scopes: vec!["message:send".to_string()],
            operator_verified: true,
        }
    }

    #[test]
    fn test_encode_decode_client_message() {
        let msg = ClientMessage::Input {
            pane_id: "worker-1".to_string(),
            data: vec![0x1b, 0x5b, 0x41], // Up arrow
        };

        let encoded = encode_message(&msg).unwrap();
        assert!(encoded.len() > FRAME_HEADER_SIZE);

        let len = decode_length(encoded[..FRAME_HEADER_SIZE].try_into().unwrap());
        assert_eq!(len, encoded.len() - FRAME_HEADER_SIZE);

        let decoded: ClientMessage = serde_json::from_slice(&encoded[FRAME_HEADER_SIZE..]).unwrap();

        match decoded {
            ClientMessage::Input { pane_id, data } => {
                assert_eq!(pane_id, "worker-1");
                assert_eq!(data, vec![0x1b, 0x5b, 0x41]);
            }
            _ => panic!("Wrong message type"),
        }
    }

    #[test]
    fn test_encode_decode_daemon_message() {
        let msg = DaemonMessage::Output {
            pane_id: "supervisor".to_string(),
            data: b"Hello, world!\n".to_vec(),
        };

        let encoded = encode_message(&msg).unwrap();
        let len = decode_length(encoded[..FRAME_HEADER_SIZE].try_into().unwrap());

        let decoded: DaemonMessage =
            serde_json::from_slice(&encoded[FRAME_HEADER_SIZE..FRAME_HEADER_SIZE + len]).unwrap();

        match decoded {
            DaemonMessage::Output { pane_id, data } => {
                assert_eq!(pane_id, "supervisor");
                assert_eq!(data, b"Hello, world!\n");
            }
            _ => panic!("Wrong message type"),
        }
    }

    /// T2 (cas-4cae): SpawnWorkers must carry per-worker specs.
    /// This test fails until protocol.rs, PendingSpawn, and finish_worker_spawn are updated.
    #[test]
    fn spawn_workers_with_spec_round_trips_through_wire() {
        use cas_mux::{SupervisorCli, WorkerSpec};
        let spec = WorkerSpec {
            name: Some("alice".to_string()),
            cli: SupervisorCli::Codex,
            model: Some("gpt-5.5".to_string()),
            effort: Some(cas_mux::Effort::Medium),
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        };
        let msg = ClientMessage::SpawnWorkers {
            count: 1,
            names: vec!["alice".to_string()],
            specs: vec![Some(spec)],
        };
        let json = serde_json::to_string(&msg).unwrap();
        let decoded: ClientMessage = serde_json::from_str(&json).unwrap();
        match decoded {
            ClientMessage::SpawnWorkers {
                count,
                names,
                specs,
            } => {
                assert_eq!(count, 1);
                assert_eq!(names, vec!["alice"]);
                assert_eq!(specs.len(), 1);
                let s = specs[0].as_ref().unwrap();
                assert_eq!(
                    s.name.as_deref(),
                    Some("alice"),
                    "WorkerSpec.name must survive wire round-trip"
                );
                assert_eq!(s.cli, SupervisorCli::Codex);
                assert_eq!(s.model.as_deref(), Some("gpt-5.5"));
                assert_eq!(s.effort, Some(cas_mux::Effort::Medium));
            }
            _ => panic!("Wrong message type decoded"),
        }
    }

    /// Backwards compat: old clients sending SpawnWorkers without specs must decode cleanly.
    #[test]
    fn spawn_workers_without_specs_field_is_backwards_compatible() {
        // Simulate a legacy wire message with no "specs" field
        let json = r#"{"SpawnWorkers":{"count":2,"names":["bob","carol"]}}"#;
        let decoded: ClientMessage = serde_json::from_str(json).unwrap();
        match decoded {
            ClientMessage::SpawnWorkers {
                count,
                names,
                specs,
            } => {
                assert_eq!(count, 2);
                assert_eq!(names, vec!["bob", "carol"]);
                assert!(
                    specs.is_empty(),
                    "missing specs field should default to empty vec"
                );
            }
            _ => panic!("Wrong message type decoded"),
        }
    }

    #[test]
    fn legacy_unit_interrupt_wire_shape_is_unchanged() {
        let json = serde_json::to_string(&ClientMessage::Interrupt).unwrap();
        assert_eq!(json, r#""Interrupt""#);
        assert!(matches!(
            serde_json::from_str::<ClientMessage>(&json).unwrap(),
            ClientMessage::Interrupt
        ));
    }

    #[test]
    fn targeted_interrupt_is_a_separately_named_additive_variant() {
        let json = serde_json::to_string(&ClientMessage::InterruptPane {
            pane_id: "worker-1".to_string(),
        })
        .unwrap();
        assert_eq!(json, r#"{"InterruptPane":{"pane_id":"worker-1"}}"#);
        assert!(matches!(
            serde_json::from_str::<ClientMessage>(&json).unwrap(),
            ClientMessage::InterruptPane { pane_id } if pane_id == "worker-1"
        ));
    }

    #[test]
    fn semantic_message_wire_contract_requires_explicit_attribution() {
        let msg = ClientMessage::SendMessage {
            target: "worker-1".to_string(),
            text: "Please checkpoint now".to_string(),
            summary: Some("checkpoint request".to_string()),
            urgent: false,
            client_ref: Some("send-42".to_string()),
            in_reply_to: Some(52),
            attribution: attributed_remote_operator(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""in_reply_to":52"#), "{json}");
        let decoded: ClientMessage = serde_json::from_str(&json).unwrap();
        match decoded {
            ClientMessage::SendMessage {
                target,
                text,
                summary,
                urgent,
                client_ref,
                in_reply_to,
                attribution,
            } => {
                assert_eq!(target, "worker-1");
                assert_eq!(text, "Please checkpoint now");
                assert_eq!(summary.as_deref(), Some("checkpoint request"));
                assert!(!urgent);
                assert_eq!(client_ref.as_deref(), Some("send-42"));
                assert_eq!(in_reply_to, Some(52));
                assert_eq!(attribution.device_id.as_deref(), Some("device-123"));
                assert_eq!(attribution.operator_label.as_deref(), Some("Pippenz"));
            }
            _ => panic!("Wrong message type decoded"),
        }

        let missing_attribution =
            r#"{"SendMessage":{"target":"worker-1","text":"hello","summary":null,"urgent":false}}"#;
        assert!(
            serde_json::from_str::<ClientMessage>(missing_attribution).is_err(),
            "attribution is a required part of the wire contract"
        );

        let legacy_without_client_ref = r#"{"SendMessage":{"target":"worker-1","text":"hello","summary":null,"urgent":false,"attribution":{"device_id":null,"credential_id":null,"device_label":null,"operator_label":null,"controller_origin":null,"request_id":null}}}"#;
        let decoded = serde_json::from_str::<ClientMessage>(legacy_without_client_ref).unwrap();
        assert!(matches!(
            decoded,
            ClientMessage::SendMessage {
                client_ref: None,
                in_reply_to: None,
                ..
            }
        ));
        // A frame without a reply reference serializes without the key, so
        // older daemons see the exact wire shape they already accept.
        let plain = serde_json::to_string(&decoded).unwrap();
        assert!(!plain.contains("in_reply_to"), "{plain}");
    }

    #[test]
    fn message_queued_round_trips_its_client_ref_and_durable_id() {
        let message = DaemonMessage::MessageQueued {
            client_ref: Some("send-42".to_string()),
            notification_id: 812,
            target: "patient-pelican-9".to_string(),
            stamped: true,
            device_label: None,
            operator_label: None,
        };
        let json = serde_json::to_string(&message).unwrap();
        assert_eq!(
            json,
            r#"{"MessageQueued":{"client_ref":"send-42","notification_id":812,"target":"patient-pelican-9","stamped":true}}"#
        );
        assert!(matches!(
            serde_json::from_str::<DaemonMessage>(&json).unwrap(),
            DaemonMessage::MessageQueued {
                client_ref: Some(client_ref),
                notification_id: 812,
                target,
                stamped: true,
                device_label: None,
                operator_label: None,
            } if client_ref == "send-42" && target == "patient-pelican-9"
        ));
    }

    #[test]
    fn operator_reply_receipt_is_an_additive_daemon_control() {
        let message = ClientMessage::OperatorReplyDelivered {
            notification_id: 75,
            device_id: "phone-7".to_string(),
        };
        let json = serde_json::to_string(&message).unwrap();
        assert_eq!(
            json,
            r#"{"OperatorReplyDelivered":{"notification_id":75,"device_id":"phone-7"}}"#
        );
        let decoded = serde_json::from_str::<ClientMessage>(&json).unwrap();
        assert!(matches!(
            decoded,
            ClientMessage::OperatorReplyDelivered {
                notification_id: 75,
                device_id
            } if device_id == "phone-7"
        ));
        let _ = message;
        // Attention persistence has a separate application receipt.
        let notice = r#"{"OperatorNoticePersisted":{"notification_id":76,"device_id":"phone-7"}}"#;
        let decoded = serde_json::from_str::<ClientMessage>(notice).unwrap();
        assert_eq!(serde_json::to_string(&decoded).unwrap(), notice);
    }

    #[test]
    fn operator_reply_payload_keeps_v1_decode_and_v2_turn_metadata() {
        let legacy: OperatorReplyPayload = serde_json::from_str(
            r#"{"schema_version":1,"reply_to":41,"message":"ready","summary":"reply","device_id":"device-7"}"#,
        )
        .unwrap();
        assert_eq!(legacy.task_id, None);
        assert_eq!(legacy.reply_to, Some(41));
        assert_eq!(legacy.kind, OperatorTurnKind::Answer);
        assert!(legacy.attachments.is_empty());
        assert!(legacy.options.is_empty());
        assert!(legacy.answered_ids.is_empty());

        let current = OperatorReplyPayload {
            answered_ids: Vec::new(),
            schema_version: 2,
            reply_to: None,
            message: "Build is green".into(),
            summary: "status".into(),
            device_id: "*".into(),
            operator_label: None,
            kind: OperatorTurnKind::Status,
            options: Vec::new(),
            attachments: vec![cas_types::ArtifactRef {
                artifact_id: "art-1".into(),
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                size_bytes: 42,
                sha256: "ab".repeat(32),
            }],
            reply_to_session: None,
            task_id: None,
        };
        let encoded = serde_json::to_string(&current).unwrap();
        assert!(!encoded.contains("reply_to_session"), "{encoded}");
        assert!(!encoded.contains("answered_ids"), "{encoded}");
        assert!(
            !encoded.contains("options"),
            "empty choices stay absent: {encoded}"
        );
        let decoded: OperatorReplyPayload = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, current);
        assert_eq!(legacy.reply_to_session, None);

        // cas-e829: a cross-session answer names the session it quotes.
        let cross = OperatorReplyPayload {
            reply_to: Some(41),
            reply_to_session: Some("acct-wise-lion-31".into()),
            ..current
        };
        let decoded: OperatorReplyPayload =
            serde_json::from_str(&serde_json::to_string(&cross).unwrap()).unwrap();
        assert_eq!(
            decoded.reply_to_session.as_deref(),
            Some("acct-wise-lion-31")
        );

        // cas-7ebc: choices must survive the same payload boundary used by
        // persisted operator turns, rather than existing only in hub doubles.
        let ask: OperatorReplyPayload = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "message": "Keep testing or stop?",
            "summary": "Choose the next step",
            "device_id": "*",
            "kind": "ask",
            "task_id": "cas-operator-decision",
            "options": ["Keep testing", "Stop testing"]
        }))
        .unwrap();
        assert_eq!(ask.task_id.as_deref(), Some("cas-operator-decision"));
        assert_eq!(
            serde_json::to_value(&ask).unwrap()["options"],
            serde_json::json!(["Keep testing", "Stop testing"])
        );
    }

    #[test]
    fn unavailable_attribution_is_explicit_and_never_supervisor() {
        let attribution = MessageAttribution {
            device_id: None,
            credential_id: None,
            device_label: None,
            operator_label: None,
            controller_origin: None,
            request_id: None,
            scopes: Vec::new(),
            operator_verified: false,
        };
        let json = serde_json::to_value(&attribution).unwrap();
        for field in [
            "device_id",
            "credential_id",
            "device_label",
            "operator_label",
            "controller_origin",
            "request_id",
        ] {
            assert_eq!(json.get(field), Some(&serde_json::Value::Null));
        }
        assert_ne!(attribution.queue_source(), "supervisor");
        assert_ne!(attribution.queue_source(), "mcp");
    }

    #[test]
    fn welcome_negotiates_version_and_capabilities_additively() {
        let legacy_json = r#"{"Welcome":{"session_name":"factory-1","state":{"focused_pane":null,"panes":[],"epic_id":null,"epic_title":null,"cols":120,"rows":40},"scrollback":null}}"#;
        let decoded: DaemonMessage = serde_json::from_str(legacy_json).unwrap();
        match decoded {
            DaemonMessage::Welcome {
                protocol_version,
                capabilities,
                ..
            } => {
                assert_eq!(protocol_version, LEGACY_PROTOCOL_VERSION);
                assert!(capabilities.is_empty());
            }
            _ => panic!("Wrong message type decoded"),
        }

        let current = DaemonMessage::Welcome {
            session_name: "factory-1".to_string(),
            state: SessionState {
                queued_reload_reason: None,
                queued_reload_requires_restart: false,
                focused_pane: None,
                panes: Vec::new(),
                epic_id: None,
                epic_title: None,
                cols: 120,
                rows: 40,
            },
            scrollback: None,
            protocol_version: PROTOCOL_VERSION,
            capabilities: daemon_capabilities(),
            pane_bootstrap: Vec::new(),
            supervisor_commands: Vec::new(),
        };
        let json = serde_json::to_value(&current).unwrap();
        assert_eq!(
            json.pointer("/Welcome/protocol_version"),
            Some(&serde_json::json!(PROTOCOL_VERSION))
        );
        assert!(daemon_capabilities().contains(&ProtocolCapability::TargetedInterrupt));
        assert!(daemon_capabilities().contains(&ProtocolCapability::AttributedSendMessage));
        assert!(daemon_capabilities().contains(&ProtocolCapability::AuthoritativePaneKeyframes));
        assert!(daemon_capabilities().contains(&ProtocolCapability::PagedScrollback));
        assert!(daemon_capabilities().contains(&ProtocolCapability::ConversationHistory));
        assert!(daemon_capabilities().contains(&ProtocolCapability::MessageClientRefDedupe));
        assert_eq!(
            serde_json::to_value(ProtocolCapability::MessageClientRefDedupe).unwrap(),
            serde_json::json!("message_client_ref_dedupe")
        );
    }

    /// cas-da6b: a newer daemon may advertise capabilities this build has
    /// never heard of. The Welcome still decodes, the known capabilities are
    /// kept in order, and the unknown ones are dropped and never re-emitted.
    #[test]
    fn welcome_ignores_capabilities_this_build_does_not_know() {
        let json = r#"{"Welcome":{"session_name":"factory-1","state":{"focused_pane":null,"panes":[],"epic_id":null,"epic_title":null,"cols":120,"rows":40},"scrollback":null,"protocol_version":9,"capabilities":["targeted_interrupt","a_capability_from_the_future",{"structured":"entry"},42,"conversation_history","message_client_ref_dedupe"]}}"#;
        let decoded: DaemonMessage = serde_json::from_str(json).unwrap();
        match &decoded {
            DaemonMessage::Welcome {
                protocol_version,
                capabilities,
                ..
            } => {
                assert_eq!(*protocol_version, 9);
                assert_eq!(
                    capabilities,
                    &vec![
                        ProtocolCapability::TargetedInterrupt,
                        ProtocolCapability::ConversationHistory,
                        ProtocolCapability::MessageClientRefDedupe,
                    ]
                );
            }
            _ => panic!("Wrong message type decoded"),
        }
        let reencoded = serde_json::to_string(&decoded).unwrap();
        assert!(
            !reencoded.contains("a_capability_from_the_future"),
            "{reencoded}"
        );
        assert!(!reencoded.contains("structured"), "{reencoded}");
        // An empty list stays empty, and the enum itself stays closed: an
        // unknown name is still not a ProtocolCapability anywhere else.
        let empty = r#"{"Welcome":{"session_name":"f","state":{"focused_pane":null,"panes":[],"epic_id":null,"epic_title":null,"cols":1,"rows":1},"scrollback":null,"capabilities":[]}}"#;
        match serde_json::from_str::<DaemonMessage>(empty).unwrap() {
            DaemonMessage::Welcome { capabilities, .. } => assert!(capabilities.is_empty()),
            _ => panic!("Wrong message type decoded"),
        }
        assert!(
            serde_json::from_str::<ProtocolCapability>(r#""a_capability_from_the_future""#)
                .is_err()
        );
        // The current daemon's own advertisement round-trips unchanged.
        let current = serde_json::to_value(daemon_capabilities()).unwrap();
        let wrapped = serde_json::json!({"Welcome":{"session_name":"f","state":{"focused_pane":null,"panes":[],"epic_id":null,"epic_title":null,"cols":1,"rows":1},"scrollback":null,"capabilities":current}});
        match serde_json::from_value::<DaemonMessage>(wrapped).unwrap() {
            DaemonMessage::Welcome { capabilities, .. } => {
                assert_eq!(capabilities, daemon_capabilities())
            }
            _ => panic!("Wrong message type decoded"),
        }
    }

    #[test]
    fn conversation_history_request_and_page_keep_private_turn_shapes() {
        let request = ClientMessage::ConversationHistoryRequest {
            request_id: "history-1".into(),
            before: Some(3139),
            limit: 25,
            device_id: "phone-7".into(),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["ConversationHistoryRequest"]["before"], 3139);
        let page = DaemonMessage::ConversationHistory {
            request_id: "history-1".into(),
            messages: vec![ConversationHistoryMessage {
                notification_id: 3139,
                client_ref: None,
                target: "supervisor".into(),
                text: "status?".into(),
                state: "acknowledged".into(),
                pane_hold: None,
                stamped: true,
                reply_to: None,
                device_id: "phone-7".into(),
                operator_label: Some("Daniel".into()),
                session: "factory-1".into(),
                at: "2026-09-21T14:52:41Z".into(),
            }],
            replies: Vec::new(),
            has_earlier: false,
            next_before: None,
            earlier_messages: Vec::new(),
            earlier_replies: Vec::new(),
            open_attention: None,
        };
        let json = serde_json::to_value(&page).unwrap();
        assert_eq!(json["ConversationHistory"]["request_id"], "history-1");
        // cas-55a4: the earlier-session section is additive. An empty one is
        // not on the wire, and an older page without it still decodes.
        assert!(
            json["ConversationHistory"]
                .get("earlier_messages")
                .is_none()
        );
        assert!(json["ConversationHistory"].get("earlier_replies").is_none());
        let legacy: DaemonMessage = serde_json::from_value(serde_json::json!({
            "ConversationHistory": {"request_id": "h", "messages": [], "replies": [], "has_earlier": false}
        }))
        .unwrap();
        assert!(matches!(
            legacy,
            DaemonMessage::ConversationHistory { ref earlier_messages, ref earlier_replies, .. }
                if earlier_messages.is_empty() && earlier_replies.is_empty()
        ));
        assert!(
            json["ConversationHistory"]["messages"][0]
                .get("prompt")
                .is_none()
        );
    }

    #[test]
    fn keyframe_and_scrollback_requests_are_additive_wire_messages() {
        let keyframe = ClientMessage::RequestPaneKeyframe {
            pane_id: "supervisor".into(),
        };
        let request = ClientMessage::ScrollbackRequest {
            pane_id: "worker-1".into(),
            generation: 42,
            start_row: 100,
            count: 200,
        };

        assert_eq!(
            serde_json::to_value(keyframe).unwrap(),
            serde_json::json!({"RequestPaneKeyframe":{"pane_id":"supervisor"}})
        );
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"ScrollbackRequest":{"pane_id":"worker-1","generation":42,"start_row":100,"count":200}})
        );
    }

    /// New-daemon / old-client direction: serde's default unknown-field
    /// tolerance lets a legacy TUI decode the v2 Welcome without knowing the
    /// additive negotiation fields.
    #[test]
    fn legacy_client_decodes_current_welcome_by_ignoring_additive_fields() {
        #[derive(Debug, Deserialize)]
        enum LegacyDaemonMessage {
            Welcome {
                session_name: String,
                state: SessionState,
                scrollback: Option<HashMap<String, Vec<Vec<u8>>>>,
            },
        }

        let current = DaemonMessage::Welcome {
            session_name: "factory-1".to_string(),
            state: SessionState {
                queued_reload_reason: None,
                queued_reload_requires_restart: false,
                focused_pane: None,
                panes: Vec::new(),
                epic_id: None,
                epic_title: None,
                cols: 120,
                rows: 40,
            },
            scrollback: None,
            protocol_version: PROTOCOL_VERSION,
            capabilities: daemon_capabilities(),
            pane_bootstrap: Vec::new(),
            supervisor_commands: Vec::new(),
        };
        let json = serde_json::to_string(&current).unwrap();
        let legacy: LegacyDaemonMessage = serde_json::from_str(&json).unwrap();
        match legacy {
            LegacyDaemonMessage::Welcome {
                session_name,
                state,
                scrollback,
            } => {
                assert_eq!(session_name, "factory-1");
                assert_eq!(state.cols, 120);
                assert!(scrollback.is_none());
            }
        }
    }

    /// New-client / old-daemon direction: an old decoder rejects only the
    /// unknown additive control frame. The next legacy frame still decodes,
    /// matching both daemon transport loops' per-message error handling.
    #[test]
    fn legacy_daemon_rejects_new_control_without_poisoning_following_messages() {
        #[derive(Debug, Deserialize)]
        enum LegacyClientMessage {
            Focus { pane_id: String },
            Interrupt,
        }

        for new_control in [
            serde_json::to_string(&ClientMessage::InterruptPane {
                pane_id: "worker-1".to_string(),
            })
            .unwrap(),
            serde_json::to_string(&ClientMessage::SendMessage {
                target: "worker-1".to_string(),
                text: "hello".to_string(),
                summary: None,
                urgent: false,
                client_ref: None,
                in_reply_to: None,
                attribution: attributed_remote_operator(),
            })
            .unwrap(),
        ] {
            assert!(serde_json::from_str::<LegacyClientMessage>(&new_control).is_err());
            let next: LegacyClientMessage =
                serde_json::from_str(r#"{"Focus":{"pane_id":"worker-1"}}"#).unwrap();
            assert!(matches!(
                next,
                LegacyClientMessage::Focus { pane_id } if pane_id == "worker-1"
            ));
        }

        assert!(matches!(
            serde_json::from_str::<LegacyClientMessage>(r#""Interrupt""#).unwrap(),
            LegacyClientMessage::Interrupt
        ));
    }

    #[test]
    fn unknown_client_message_remains_a_non_destructive_decode_error() {
        let unknown = r#"{"FutureControl":{"value":1}}"#;
        assert!(serde_json::from_str::<ClientMessage>(unknown).is_err());

        let known_after_unknown = r#"{"Focus":{"pane_id":"worker-1"}}"#;
        assert!(matches!(
            serde_json::from_str::<ClientMessage>(known_after_unknown).unwrap(),
            ClientMessage::Focus { pane_id } if pane_id == "worker-1"
        ));
    }

    #[test]
    fn test_pane_kind_conversion() {
        assert_eq!(PaneKind::from(cas_mux::PaneKind::Worker), PaneKind::Worker);
        assert_eq!(
            PaneKind::from(cas_mux::PaneKind::Supervisor),
            PaneKind::Supervisor
        );
        assert_eq!(
            PaneKind::from(cas_mux::PaneKind::Director),
            PaneKind::Director
        );
    }
}
