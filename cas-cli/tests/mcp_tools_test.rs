#![cfg_attr(test, allow(clippy::disallowed_methods))]
#[path = "../../crates/cas-runtime/src/test_env_guard.rs"]
mod test_env_guard;

#[path = "support/cloud_contract_replay.rs"]
mod cloud_contract_replay;
#[path = "mcp_tools_test/support.rs"]
pub(crate) mod support;

#[path = "mcp_tools_test/edge_cases.rs"]
mod edge_cases;
#[path = "mcp_tools_test/entity_handler_tests/mod.rs"]
mod entity_handler_tests;
#[path = "mcp_tools_test/field_coverage_tests.rs"]
mod field_coverage_tests;
#[path = "mcp_tools_test/knowledge_tools.rs"]
mod knowledge_tools;
#[path = "mcp_tools_test/memory_tools.rs"]
mod memory_tools;
#[path = "mcp_tools_test/memory_remember_contract.rs"]
mod memory_remember_contract;
#[path = "mcp_tools_test/memory_recent_contract.rs"]
mod memory_recent_contract;
#[path = "mcp_tools_test/memory_autofix.rs"]
mod memory_autofix;
#[path = "mcp_tools_test/quality_ledger.rs"]
mod quality_ledger;
#[path = "mcp_tools_test/rule_tools.rs"]
mod rule_tools;
#[path = "mcp_tools_test/search_tools.rs"]
mod search_tools;
#[path = "mcp_tools_test/server_protocol/mod.rs"]
mod server_protocol;
#[path = "mcp_tools_test/skill_tools.rs"]
mod skill_tools;
#[path = "mcp_tools_test/artifact_tools.rs"]
mod artifact_tools;
#[path = "mcp_tools_test/spec_tools.rs"]
mod spec_tools;
#[path = "mcp_tools_test/system_tools.rs"]
mod system_tools;
#[path = "mcp_tools_test/task_tools/mod.rs"]
mod task_tools;
