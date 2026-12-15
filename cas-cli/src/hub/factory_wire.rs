//! Shared factory protocol and session data. Runtime operations belong to HubFactoryHooks.
pub(crate) use crate::ui::factory::daemon::runtime::supervisor_commands::{Birth, SavedRecord};
pub(crate) use crate::ui::factory::model_catalog::{ModelList, ModelOption};
pub(crate) use crate::ui::factory::supervisor_commands::{
    SupervisorCommand, SupervisorCommandPhase, SupervisorCommandReceipt,
};
pub(crate) use crate::ui::factory::{
    COMMANDER_REPLAY_BYTES_PER_PANE, ClientMessage, DaemonMessage, EndedSession,
    MessageAttribution, PaneKind, ProtocolCapability, SessionEndOutcome, SessionInfo,
    SessionMetadata,
};

#[cfg(test)]
pub(crate) use crate::ui::factory::{
    ConversationHistoryMessage, DaemonWelcome, OperatorReplyPayload, OperatorTurnKind,
    PROTOCOL_VERSION, PaneBootstrap, PaneInfo, SessionState, SupervisorCommandReceiptFrame,
    WORK_EVENT_SCHEMA_VERSION, WorkEvent,
};
