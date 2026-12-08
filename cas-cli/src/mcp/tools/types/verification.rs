use rmcp::schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct VerificationAddRequest {
    /// Task ID that was verified
    #[schemars(description = "ID of the task that was verified")]
    pub task_id: String,

    /// Verification status
    #[schemars(
        description = "Status: 'approved', 'rejected', 'supervisor_call' (question in summary; supervisor answers with add on the same dispatch), 'error', 'skipped'"
    )]
    pub status: String,

    /// Summary of the verification decision
    #[schemars(description = "Summary explaining the verification decision")]
    pub summary: String,

    /// Confidence score (0.0-1.0)
    #[schemars(description = "Confidence score from 0.0 to 1.0")]
    #[serde(default)]
    pub confidence: Option<f32>,

    /// Issues found during verification (JSON array of issue objects)
    #[schemars(
        description = "JSON-encoded array (maximum 512 KiB) of issue objects. Required string fields: `category` and `problem`. Optional `file`: omit it (or send null) for a finding about the whole delivery. Each finding also carries `triage`: {severity: money|data_loss|broken|awkward|cosmetic, reach: main|secondary|theoretical, journey: id, repro: observed command/outcome}; omitted triage defaults to theoretical. Optional `impact`: `correctness` or `safety` (blocking, the only impacts that can reject), or `signal`, `user_experience` and `improvement` (warnings that approve; improvements consolidate into one follow-up per task). Omitted impact is non-blocking: only `correctness` or `safety` can reject. Optional fields: `line` (non-negative 32-bit integer), `severity` (`blocking` or `warning`, default `blocking`; `high` aliases `blocking`), `code` (string, default empty), and `suggestion` (string or null). `description` and `message` alias `problem`; `fix` aliases `suggestion`. Example: [{\"file\": \"src/main.rs\", \"line\": 42, \"severity\": \"blocking\", \"category\": \"todo_comment\", \"code\": \"// TODO\", \"problem\": \"Found TODO\", \"suggestion\": \"Implement it\"}]"
    )]
    #[serde(default)]
    pub issues: Option<String>,

    /// Files that were reviewed
    #[schemars(description = "Comma-separated list of files that were reviewed")]
    #[serde(default)]
    pub files_reviewed: Option<String>,

    /// Explicit review duration; omitted values use durable timing boundaries.
    #[schemars(
        description = "Optional duration override in milliseconds. Omitted: child bound-to-consumed time, or dispatch-to-verdict fallback including review wait for direct verdicts."
    )]
    #[serde(default)]
    pub duration_ms: Option<u64>,

    /// Verification type: 'task' (default) or 'epic'
    #[schemars(description = "Verification type: 'task' (default) or 'epic'")]
    #[serde(default)]
    pub verification_type: Option<String>,

    /// Legacy explicit bearer compatibility. New task-verifier children use
    /// a sealed server-side handoff and omit this field.
    #[schemars(
        description = "Legacy explicit task-verifier bearer; new registered verifier children omit it and use their server-bound handoff"
    )]
    #[serde(default)]
    pub verifier_capability: Option<String>,

    /// Exact dispatch to resolve; a supervisor may omit it for one live active cycle.
    #[schemars(
        description = "Exact durable verification dispatch ID; supervisor add may infer the unique unexpired active dispatch; expired recovery requires an explicit ID"
    )]
    #[serde(default)]
    pub dispatch_id: Option<String>,
}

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
