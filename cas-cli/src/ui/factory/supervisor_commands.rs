pub use cas_delivery::factory_wire::supervisor_commands::{
    ModelEffort, ModelPick, ModelSpeed, ShellInput, SupervisorCommand, SupervisorCommandEntry,
    SupervisorCommandKey, SupervisorCommandPhase, SupervisorCommandReceipt,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorCommandRequest {
    Run { command: SupervisorCommand, confirmed: bool },
    /// `Run` for `Shell`, which alone carries the operator's text.
    Shell { input: ShellInput },
    /// `Run` for `Model`, which alone carries a pick from the served model list.
    Model { pick: ModelPick },
    Status,
    /// Cancel queued work or release chooser tracking without writing to the PTY.
    Cancel,
    Step { key: SupervisorCommandKey },
}
