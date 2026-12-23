//! Shared factory protocol and session data. Runtime operations belong to HubFactoryHooks.
pub use cas_delivery::factory_wire::model_catalog::{ModelList, ModelOption};
pub use cas_delivery::factory_wire::protocol::{
    COMMANDER_REPLAY_BYTES_PER_PANE, ClientMessage, DaemonMessage, MessageAttribution, OperatorTurnKind,
    PaneKind, ProtocolCapability, SessionMetadata, valid_secret_name,
};
pub use cas_delivery::factory_wire::session::{EndedSession, SessionEndOutcome, SessionInfo, daemon_identity_is_live};
pub use cas_delivery::factory_wire::supervisor_commands::{
    Birth, SavedRecord, SupervisorCommandPhase, SupervisorCommandReceipt,
};

#[cfg(test)]
pub use cas_delivery::factory_wire::protocol::{DaemonWelcome, SupervisorCommandReceiptFrame};
#[cfg(any(test, feature = "test-support"))]
pub use cas_delivery::factory_wire::protocol::{
    ConversationHistoryMessage, PaneBootstrap, PaneInfo, SessionState,
};
#[cfg(any(test, feature = "test-support"))]
pub use cas_delivery::factory_wire::protocol::{
    OperatorReplyPayload, PROTOCOL_VERSION, WORK_EVENT_SCHEMA_VERSION, WorkEvent,
};
#[cfg(any(test, feature = "test-support"))]
pub use cas_delivery::factory_wire::supervisor_commands::SupervisorCommand;
