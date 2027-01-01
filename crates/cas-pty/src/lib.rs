#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! PTY management for CAS factory mode
//!
//! Foundation (layer 1). Workspace dependencies are limited to `cas-types`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-pty --lib -E 'test(=pty::tests::test_pty_config_default)'`.
//!
//! Provides cross-platform PTY management using portable-pty with:
//! - Async read/write operations
//! - Raw byte output (terminal parsing done by ghostty_vt)
//! - Resize support
//! - Configurations for Claude and Codex CLI agents
//!
//! # Example
//!
//! ```rust,no_run
//! use cas_pty::{Pty, PtyConfig, PtyEvent};
//! use std::path::PathBuf;
//!
//! #[tokio::main]
//! async fn main() -> cas_pty::Result<()> {
//!     // Create a PTY running bash
//!     let config = PtyConfig::default();
//!     let mut pty = Pty::spawn("my-pty", config)?;
//!
//!     // Send a command
//!     pty.send_line("echo hello").await?;
//!
//!     // Read output
//!     while let Some(event) = pty.recv().await {
//!         match event {
//!             PtyEvent::Output(data) => {
//!                 print!("{}", String::from_utf8_lossy(&data));
//!             }
//!             PtyEvent::Exited(code) => {
//!                 println!("Process exited with code: {:?}", code);
//!                 break;
//!             }
//!             PtyEvent::Error(e) => {
//!                 eprintln!("Error: {}", e);
//!                 break;
//!             }
//!         }
//!     }
//!
//!     Ok(())
//! }
//! ```

cas_types::mark_unit_test_process!();

#[cfg(unix)]
mod adopt;
mod agy_config;
pub use agy_config::{
    AGY_AGENTS_DIRECTORY, PRE_TOOL_SEAL_ENV, agy_config_dir, agy_state_dir, agy_transcript_in, ensure_agy_cas_config_in,
    ensure_agy_workspace_ready_in, record_agy_conversation_in, seal_pre_tool_reply,
};
mod claude_binary;
pub use claude_binary::{ClaudeBinaryError, MIN_CLAUDE_VERSION, resolve_claude_binary};
pub mod claude_trust;
mod codex_hook_warning;
pub mod codex_trust;
pub mod conformance;
mod display;
mod error;
pub mod gateway_key;
#[cfg(unix)]
pub mod gh_shim;
pub mod input_queue;
mod native_session;
pub use native_session::{codex_thread_in, record_codex_thread_in};
pub mod opencode;
mod opencode_local;
mod opencode_profile;
pub mod parity;
mod process;
mod pty;
pub mod store_isolation;
pub mod violet_env;

pub use claude_trust::{
    CLAUDE_TRUST_FIELD, ClaudeTrustOutcome, claude_global_config_path,
    ensure_claude_project_trusted_in,
};
pub use codex_hook_warning::{CapabilityState, CodexCapabilityEvidence, detect_codex_capabilities};
pub use codex_trust::{
    CODEX_HOOK_REVIEW_FAILURE, CODEX_HOOK_REVIEW_MARKER, CODEX_PRE_TOOL_TIMEOUT_SECS,
    CODEX_TRUST_TIMEOUT_HINT, CodexHookHashing, CodexHookIdentity, CodexHookReadiness,
    CodexHookTrust, CodexLaunchReadiness, CodexTrustOutcome, codex_home, codex_launch_readiness,
    ensure_cas_hooks_trusted, ensure_cas_hooks_trusted_in, ensure_project_trusted,
    ensure_project_trusted_in, prepare_cas_tool_hooks_in, prepare_cas_user_hooks_in, prepare_codex_project_hooks_in,
    update_codex_config_locked,
};

pub use conformance::{
    ConformanceCheck, ConformanceEvidence, ConformanceStatus, Harness, HarnessConformanceReceipt,
    ServingIdentity, ServingRoute, agy_1526_conformance_receipt, codex_0149_conformance_receipt,
    codex_0156_conformance_receipt,
    compare_version_to_pin, grok_01106_conformance_receipt, grok_0140_conformance_receipt,
    grok_02114_conformance_receipt, harness_conformance_receipts,
};
pub use claude_binary::CLAUDE_AUTOCOMPACT_WINDOW;
pub use opencode::{DEEPSEEK_ENDPOINT, DEEPSEEK_MODEL, OpenCodeAt, settle_opencode_launch};
pub use opencode_profile::{MAIN_PROFILE, OpenCodeProfile, PROFILE_OVERRIDES, is_profile_name, opencode_profiles, resolve_opencode_profile};
pub use opencode_local::{LocalModel, LocalSelection, LocalTarget, ServedModel, check_local_server, hosted_route};
pub use display::is_unsafe_terminal_character;
pub use error::{Error, Result};
pub use input_queue::{PTY_INPUT_BUFFER_CAP, PtyInput};
pub use process::register_spawn_observer;
pub use pty::{
    agy_model_effort, claude_supports_chrome_flag, claude_supports_flag, expand_claude_selector,
    expand_codex_home,
};
pub use pty::{
    ContractRole, PROTECTED_OPERATOR_ENV, agy_supervisor_contract, agy_worker_contract,
    claude_supervisor_contract, claude_worker_contract, rendered_contract_surface,
};
pub use pty::{
    CODEX_WORKER_STARTUP_PREFIX, OPENCODE_WORKER_STARTUP_PROMPT, Pty, PtyConfig, PtyEvent, TOOL_CACHE_ENV, TOOL_OUTPUT_TOKENS_ENV,
    TeamsSpawnConfig, WORKER_CREDENTIAL_WARNING_ENV, WORKER_ROLE_SKILLS,
    WORKER_STARTUP_BRIEF_PREFIX, codex_worker_startup_names_session, tool_output_tokens,
};

#[cfg(test)]
#[path = "../../cas-runtime/src/test_env_guard.rs"]
mod test_env_guard;
