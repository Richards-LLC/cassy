use rmcp::schemars::JsonSchema;
use serde::Deserialize;

pub use cas_mcp::types::VerificationAddRequest;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct VerificationListRequest {
    /// Task ID to list verifications for
    #[schemars(description = "Task ID to list verifications for")]
    pub task_id: String,

    /// Maximum items to return
    #[schemars(description = "Maximum verifications to return (default: 10)")]
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct VerificationShowRequest {
    /// Verification ID
    #[schemars(description = "ID of the verification to show")]
    pub id: String,
}
