//! A demoted pre-tool guard records its refusal and lets the call proceed;
//! the kept guards still deny. Payloads are Claude's PreToolUse wire shape.
use crate::handlers::handle_pre_tool_use;
use crate::handlers::pre_tool_test_helpers::{pretool_blocked, pretool_warned};
use crate::test_env_guard::TestEnvGuard;
use cas_core::hooks::types::{HookInput, HookOutput};
use cas_store::EventStore;
use cas_types::{EventType, Task, TaskStatus};
use serde_json::{Value, json};

