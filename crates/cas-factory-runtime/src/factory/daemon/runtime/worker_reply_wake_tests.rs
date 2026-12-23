//! cas-2961: a worker's direct reply reaches an idle supervisor.
//!
//! Modelled on gabber message 2868195: the worker's task was parked at a tip
//! that had already landed, and its `status: ready` named a new tip (PR #4200).
//! CAS bound the reply to the parked anchor, filed it as a supervisor digest,
//! and nothing woke the supervisor for 8 h.
use super::test_mcp_hooks::test_hooks;
use rmcp::handler::server::wrapper::Parameters;

use crate::factory::daemon::FactoryDaemon;
