//! Factory operations supplied by the application. Keep the wire kind opaque
//! between validation and encoding so only the adapter needs the protocol.

use crate::mcp::tools::HostValue;

pub(crate) struct MessageDelivery {
    pub session_targets: fn(&str) -> std::io::Result<Vec<String>>,
    pub write_recovery: fn(&str, &cas_types::Agent, &cas_store::QueuedPrompt) -> anyhow::Result<()>,
    pub operator_kind: fn(&str) -> Option<HostValue>,
    pub valid_secret_name: fn(&str) -> bool,
    pub encode_reply: fn(OperatorReply) -> serde_json::Result<String>,
}

pub(crate) struct OperatorReply {
    pub reply_to: Option<i64>,
    pub message: String,
    pub summary: String,
    pub device_id: String,
    pub operator_label: Option<String>,
    pub kind: HostValue,
    pub attachments: Vec<cas_types::ArtifactRef>,
    pub options: Vec<String>,
    pub reply_to_session: Option<String>,
    pub task_id: Option<String>,
}

/// The standalone receipt formatters share the daemon's deadlines and marker.
pub(crate) struct ReceiptPolicy {
    pub stalled_threshold: fn(u64) -> i64,
    pub urgent_hold: std::time::Duration,
    pub urgent_detail: &'static str,
}
