//! Shared factory protocol and session data. Runtime operations belong to HubFactoryHooks.
pub(crate) use cas_delivery::factory_wire::model_catalog::{ModelList, ModelOption};
pub(crate) use cas_delivery::factory_wire::protocol::{
    COMMANDER_REPLAY_BYTES_PER_PANE, ClientMessage, DaemonMessage, MessageAttribution, PaneKind,
    ProtocolCapability, SessionMetadata,
};
pub(crate) use cas_delivery::factory_wire::session::{EndedSession, SessionEndOutcome, SessionInfo};
pub(crate) use cas_delivery::factory_wire::supervisor_commands::{
    Birth, SavedRecord, SupervisorCommand, SupervisorCommandPhase, SupervisorCommandReceipt,
};

#[cfg(test)]
pub(crate) use cas_delivery::factory_wire::protocol::{
    ConversationHistoryMessage, DaemonWelcome, OperatorReplyPayload, OperatorTurnKind,
    PROTOCOL_VERSION, PaneBootstrap, PaneInfo, SessionState, SupervisorCommandReceiptFrame,
    WORK_EVENT_SCHEMA_VERSION, WorkEvent,
};
