//! Application bindings for the MCP coordination message service.

use super::factory::daemon::runtime::{queue_and_events, teams::TeamsManager};
use super::factory::{OperatorReplyPayload, OperatorTurnKind, SessionManager, valid_secret_name};
use crate::mcp::tools::service::agent_search_system::message::delivery::{
    MessageDelivery, ReceiptPolicy,
};
use crate::mcp::tools::service::{Application, ServiceUiHooks};

impl ServiceUiHooks for Application {
    type OperatorKind = OperatorTurnKind;

    const MESSAGES: &'static FactoryMessages = &FACTORY_MESSAGES;
    const RECEIPT_POLICY: ReceiptPolicy = self::RECEIPT_POLICY;

    fn record_supervisor_mcp_call() {
        super::factory::record_supervisor_mcp_call();
    }
}

pub(crate) type FactoryMessages = MessageDelivery<OperatorTurnKind>;

pub(crate) const RECEIPT_POLICY: ReceiptPolicy = ReceiptPolicy {
    stalled_threshold: queue_and_events::delivery_stalled_threshold_before_abandonment,
    urgent_hold: queue_and_events::URGENT_TOOL_CALL_HOLD,
    urgent_detail: queue_and_events::URGENT_TOOL_CALL_DETAIL,
};

pub(crate) static FACTORY_MESSAGES: FactoryMessages = MessageDelivery {
    session_targets: |supervisor| {
        let sessions = SessionManager::new().list_sessions()?;
        let Some(session) = sessions
            .into_iter()
            .find(|s| s.metadata.supervisor.name == supervisor)
        else {
            return Ok(Vec::new());
        };
        let mut targets = vec![supervisor.to_owned(), "all_workers".to_owned()];
        targets.extend(session.metadata.workers.iter().map(|w| w.name.clone()));
        targets.sort();
        targets.dedup();
        Ok(targets)
    },
    write_recovery: |session, worker, row| {
        let teams = TeamsManager::new(session);
        let config_dir = worker
            .metadata
            .get("worker_account_dir")
            .map(String::as_str);
        let view = teams.view_for_config_dir(config_dir);
        let body = queue_and_events::teams_body_fallback_text(row);
        view.as_ref().unwrap_or(&teams).write_to_inbox(
            &worker.name,
            &row.source,
            &body,
            row.summary.as_deref(),
            None,
        )
    },
    operator_kind: |kind| match kind {
        "answer" => Some(OperatorTurnKind::Answer),
        "status" => Some(OperatorTurnKind::Status),
        "receipt" => Some(OperatorTurnKind::Receipt),
        "ask" => Some(OperatorTurnKind::Ask),
        "blocker" => Some(OperatorTurnKind::Blocker),
        "secret" => Some(OperatorTurnKind::Secret),
        _ => None,
    },
    valid_secret_name,
    encode_reply: |reply| {
        serde_json::to_string(&OperatorReplyPayload {
            schema_version: 2,
            reply_to: reply.reply_to,
            message: reply.message,
            summary: reply.summary,
            device_id: reply.device_id,
            operator_label: reply.operator_label,
            kind: reply.kind,
            attachments: reply.attachments,
            options: reply.options,
            reply_to_session: reply.reply_to_session,
            task_id: reply.task_id,
        })
    },
};
