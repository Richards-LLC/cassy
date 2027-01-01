#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! CAS Terminal Multiplexer
//!
//! Foundation (layer 1). Workspace dependencies are limited to `cas-factory-protocol`,
//! `cas-pty`, `cas-recording`, `cas-types` and `ghostty_vt`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-mux --lib -E 'test(=mux::tests::test_mux_add_pane)'`.
//!
//! A terminal multiplexer built on ghostty_vt + ratatui for CAS factory mode.
//! Routes input and renders PTY output for supervisor and worker panes.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────┐
//! │                      Multiplexer                         │
//! │  ┌─────────┐ ┌─────────┐ ┌─────────┐ ┌───────────────┐ │
//! │  │  Pane   │ │  Pane   │ │  Pane   │ │     Pane      │ │
//! │  │ worker1 │ │ worker2 │ │  super  │ │   director    │ │
//! │  │  (PTY)  │ │  (PTY)  │ │  (PTY)  │ │   (native)    │ │
//! │  └─────────┘ └─────────┘ └─────────┘ └───────────────┘ │
//! └─────────────────────────────────────────────────────────┘
//! ```
//!
//! Each pane with a PTY has:
//! - A ghostty_vt Terminal for parsing and state management
//! - A direct write handle for prompt injection
//! - An associated agent name for targeting
//!
//! # Components
//!
//! - **ghostty_vt**: Handles terminal emulation (escape sequences, cursor, colors)
//! - **portable-pty**: Manages PTY processes
//! - **ratatui**: Renders the TUI output

mod backend;
mod error;
pub mod gateway;
pub mod port_slots;
mod harness;
mod input_stream;
mod mux;
mod opencode;
mod pane;
mod pty;
pub mod readiness;
mod spec;
pub mod submit_gate;
pub mod transport;
pub mod worker_resources;
pub mod worker_sandbox;

pub use backend::{
    Backend, SupervisorLaunchConfig, WORKER_GITHUB_READ_TOKEN_ENV, WorkerLaunchConfig,
};
pub use error::{Error, Result};
pub use harness::{CapabilityState, HarnessCapabilities, SupervisorCli};
pub use input_stream::{BracketedPasteTracker, StreamByteClass, key_stream_marks_submit};
pub use mux::{
    InjectCompletion, InjectOutcome, InjectStart, InjectTicket, InjectWriteStall, Mux, MuxConfig,
    MuxEvent, SupervisorLaunch, WorkerTeardown,
};
pub use opencode::{
    OPENCODE_PLUGIN_DIRECTORY, OPENCODE_STATE_DIRECTORY, OPENCODE_STATE_SCHEMA_VERSION,
    OpenCodeLiveness, OpenCodeLivenessVerdict, OpenCodeModelAnswer, OpenCodeModelRequest, OpenCodeProjectionSpec, OpenCodeRole,
    OpenCodeSessionState, OpenCodeToolAttribution, load_opencode_session_state,
    merge_opencode_projection, opencode_plugin_path, opencode_session_state_path, opencode_session_transcript_path,
    opencode_supervisor_role_prompt, persist_opencode_plugin, persist_opencode_session_state,
    opencode_model_answer, opencode_model_answer_path, opencode_model_request_path, render_opencode_config, request_opencode_model, request_opencode_reload,
};
pub use pane::TerminalSnapshot;
pub use pane::{LONE_ESC_WAIT, Pane, PaneBackend, PaneId, PaneKind, PayloadWrite, UserInputKind};
pub use pty::{
    ContractRole, agy_supervisor_contract, agy_worker_contract, claude_supervisor_contract,
    claude_worker_contract, rendered_contract_surface,
};
pub use pty::{
    OPENCODE_WORKER_STARTUP_PROMPT, Pty, PtyConfig, PtyEvent, TeamsSpawnConfig,
    OpenCodeAt, hosted_route,
};
pub use spec::{Effort, WorkerSpec};

#[cfg(test)]
#[path = "../../cas-runtime/src/test_env_guard.rs"]
mod test_env_guard;

#[cfg(unix)]
pub use pane::{PaneHandoff, PtyHandoff};

#[cfg(unix)]
pub use mux::MuxHandoff;
