//! Fixtures shared by `mcp_tests::server_handler` and `cas-cli/src/mcp_app_tests/server_handler.rs`.

pub fn result_text(result: &rmcp::model::CallToolResult) -> String {
    serde_json::to_string(result).unwrap()
}
