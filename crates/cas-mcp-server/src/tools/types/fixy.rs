use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FixyRequest {
    #[schemars(schema_with = "cas_mcp::actions::fixy_action_schema")]
    pub action: String,

    /// For create, link this task and default to its title and description.
    #[serde(default)]
    pub task_id: Option<String>,

    /// For create, override the workspace. Supply fields.projectId with it.
    #[serde(default)]
    pub workspace: Option<String>,

    /// For edit, a linked task ID, workspace/item, or item ID in the mapped workspace.
    #[serde(default)]
    pub item: Option<String>,

    /// Fixy fields such as title, description, assignee, dueDate and status.
    /// For edit, expectedVersion can carry the version the caller read.
    #[serde(default)]
    pub fields: Map<String, Value>,
}
