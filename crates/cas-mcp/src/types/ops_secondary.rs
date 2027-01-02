use super::deser;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Unified search, context, and entity operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SearchContextRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::search_action_schema",
        description = "BM25. 'history' (search indexed git commits by text/path/time). impact_report=skill_impact."
    )]
    pub action: String,

    // Search query (for search)
    #[serde(default)]
    pub query: Option<String>,

    /// Historical recall (RFC3339).
    #[serde(default)]
    pub as_of: Option<String>,

    /// Opt into a versioned structured search response with provenance.
    /// Omit for the legacy text response. Currently only version 1 is supported.
    #[schemars(description = "1: search with feedback IDs.")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub provenance_version: Option<usize>,

    // Retrieval query identity returned by a provenance search.
    #[serde(default)]
    pub query_id: Option<String>,

    // Retrieval result identity receiving an explicit outcome.
    #[serde(default)]
    pub result_id: Option<String>,

    /// Explicit retrieval outcome. `ignored` means observed non-use;
    /// `unresolved` means no use/non-use evidence was available.
    #[schemars(description = "used|helpful|ignored (non-use)|corrected|harmful|unresolved")]
    #[serde(default)]
    pub outcome: Option<String>,

    // Actor recording explicit retrieval feedback. Stored only as a hash.
    #[serde(default)]
    pub actor_id: Option<String>,

    /// Optional opaque ID of the correcting entry/rule/task/code record.
    #[schemars(description = "ID required for corrected.")]
    #[serde(default)]
    pub correction_ref: Option<String>,

    /// Document type filter: entry, task, rule, skill, spec, artifact, code_symbol, code_file
    #[schemars(description = "entry|task|rule|skill|spec|artifact|code_symbol|code_file")]
    #[serde(default)]
    pub doc_type: Option<String>,

    // Task ID (for context with task focus)
    #[serde(default)]
    pub task_id: Option<String>,

    // Max tokens for context
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub max_tokens: Option<usize>,

    // Include related memories
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_memories: Option<bool>,

    // Observation content (for observe)
    #[serde(default)]
    pub content: Option<String>,

    /// Observation type: general, decision, bugfix, feature, refactor, discovery
    #[schemars(description = "general|decision|bugfix|feature|refactor|discovery")]
    #[serde(default)]
    pub observation_type: Option<String>,

    // Source tool (for observe)
    #[serde(default)]
    pub source_tool: Option<String>,

    // Entity ID (for entity_show)
    #[serde(default)]
    pub id: Option<String>,

    /// Entity type filter: person, project, technology, file, concept, organization, domain
    #[schemars(description = "person|project|technology|file|concept|organization|domain")]
    #[serde(default)]
    pub entity_type: Option<String>,

    /// Tags filter
    #[schemars(description = "CSV.")]
    #[serde(default)]
    pub tags: Option<String>,

    /// Scope filter
    #[schemars(description = "global|project|all")]
    #[serde(default)]
    pub scope: Option<String>,

    // Limit for list/search
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Sort field (for search)
    #[schemars(description = "Default relevance/desc. created|updated, asc.")]
    #[serde(default)]
    pub sort: Option<String>,

    // Sort order (for search)
    #[serde(default)]
    pub sort_order: Option<String>,

    // ========== Code Search Fields ==========
    /// Symbol kind filter (for code_search): function, struct, trait, enum, impl, method, const, type, module
    #[schemars(description = "function|struct|trait|enum|impl|method|const|type|module")]
    #[serde(default)]
    pub kind: Option<String>,

    /// Language filter (for code_search): rust, typescript, python, go
    #[schemars(description = "rust|typescript|python|go")]
    #[serde(default)]
    pub language: Option<String>,

    // Include source code in results (for code_search/code_show)
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_source: Option<bool>,

    // Regex pattern for grep search
    #[serde(default)]
    pub pattern: Option<String>,

    // File glob pattern for grep (e.g., "*.rs", "src/**/*.ts")
    #[serde(default)]
    pub glob: Option<String>,

    // Lines of context before match (for grep)
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub before_context: Option<usize>,

    // Lines of context after match (for grep)
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub after_context: Option<usize>,

    // Case insensitive search (for grep)
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub case_insensitive: Option<bool>,

    // ========== Blame Fields ==========
    /// File path for blame action (can include :line or :start-end)
    #[schemars(description = "blame: path[:line or :start-end].")]
    #[serde(default)]
    pub file_path: Option<String>,

    // Start line for blame range
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub line_start: Option<usize>,

    // End line for blame range
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub line_end: Option<usize>,

    // Filter to only AI-generated lines (for blame)
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub ai_only: Option<bool>,

    // Include full prompts in blame output
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_prompts: Option<bool>,

    /// Canonical agent session ID filter for retrieval_metrics; hashed before comparison.
    #[schemars(description = "retrieval_metrics: CAS_SESSION_ID.")]
    #[serde(default)]
    pub session_id: Option<String>,

    // ========== Code-History Fields (action=history) ==========
    // Path filter for history search
    #[serde(default)]
    pub path: Option<String>,

    /// Symbol filter for history search
    #[schemars(description = "history: qualified symbol.")]
    #[serde(default)]
    pub symbol: Option<String>,

    /// Lower time bound for history search
    #[schemars(description = "since/until: 2w/14d/6h/45m, date or RFC3339.")]
    #[serde(default)]
    pub since: Option<String>,

    // Upper time bound for history search
    #[serde(default)]
    pub until: Option<String>,

    // Include merge commits in history results
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_merges: Option<bool>,

    /// Request provenance on history results
    #[schemars(description = "Task/session links. See index_status.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_provenance: Option<bool>,
}

/// Unified system operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SystemRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::system_action_schema",
        description = "Operation. report_cas_bug files a Cassy bug on GitHub: anonymize paths, credentials and proprietary code first. preflight is the bounded factory readiness report; proxy_* manage upstream MCP servers."
    )]
    pub action: String,

    /// Rebuild BM25 index (for reindex)
    #[schemars(description = "Rebuild BM25 full-text search index")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub bm25: Option<bool>,

    /// Regenerate embeddings (deprecated - semantic search via cloud only)
    #[schemars(
        description = "Deprecated; ignored (cloud-only)."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub embeddings: Option<bool>,

    /// Only generate for entries missing embeddings (deprecated)
    #[schemars(
        description = "Deprecated; ignored (cloud-only)."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub missing_only: Option<bool>,

    /// Force maintenance run even if not idle
    #[schemars(description = "Force maintenance run even if not idle")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub force: Option<bool>,

    /// Search query for config_search action
    #[schemars(
        description = "Config search; estimate accepts clock, run:<id>, pipeline:<stage>:<sha>, walk:<id>, task:<id>, epic:<id> or release:<version>"
    )]
    #[serde(default)]
    pub query: Option<String>,

    /// Audience receiving an estimate.
    #[schemars(description = "Estimate recipient: operator (default) or client")]
    #[serde(default)]
    pub recipient: Option<String>,

    // ========== Bug Reporting Fields (report_cas_bug) ==========
    /// Bug title (for report_cas_bug)
    #[schemars(
        description = "report_cas_bug (required): anonymized bug title"
    )]
    #[serde(default)]
    pub title: Option<String>,

    /// Bug description (for report_cas_bug)
    #[schemars(
        description = "report_cas_bug (optional): reproduction steps. Anonymize paths; omit credentials and proprietary code."
    )]
    #[serde(default)]
    pub description: Option<String>,

    /// Expected behavior (for report_cas_bug)
    #[schemars(description = "What you expected to happen")]
    #[serde(default)]
    pub expected: Option<String>,

    /// Actual behavior (for report_cas_bug)
    #[schemars(description = "report_cas_bug (required): verbatim refusal first, then what happened; anonymize")]
    #[serde(default)]
    pub actual: Option<String>,

    // ========== Proxy Management Fields (proxy_add/proxy_remove/proxy_list) ==========
    /// Server name for proxy operations
    #[schemars(description = "Server name for proxy_add/proxy_remove")]
    #[serde(default)]
    pub name: Option<String>,

    /// Transport type for proxy_add: 'stdio', 'http', or 'sse'
    #[schemars(description = "Transport type: 'stdio', 'http', or 'sse' (default: stdio)")]
    #[serde(default)]
    pub transport: Option<String>,

    /// URL for http/sse proxy servers
    #[schemars(description = "URL for http/sse transport")]
    #[serde(default)]
    pub url: Option<String>,

    /// Command for stdio proxy servers
    #[schemars(description = "Command for stdio transport")]
    #[serde(default)]
    pub command: Option<String>,

    /// Arguments for stdio proxy command (JSON array of strings)
    #[schemars(
        description = "Arguments for stdio command (JSON array of strings, e.g. '[\"--port\", \"3000\"]')"
    )]
    #[serde(default)]
    pub args: Option<String>,

    /// Environment variables for stdio proxy (JSON object)
    #[schemars(
        description = "Environment variables for stdio command (JSON object, e.g. '{\"API_KEY\": \"...\"}')"
    )]
    #[serde(default)]
    pub env: Option<String>,

    /// Auth token for http/sse proxy servers
    #[schemars(description = "Bearer auth token for http/sse transport")]
    #[serde(default)]
    pub auth: Option<String>,
}

/// Unified verification operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct VerificationRequest {
    /// PASS tasks covered by one staging walk; duplicates are collapsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(description = "batch_receipt: 1 to 500 PASS task IDs; duplicates collapse")]
    pub task_ids: Option<Vec<String>>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(description = "batch_receipt: published ledger artifact ID in this project")]
    pub ledger_artifact_id: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(description = "batch_receipt: full 40-hex staging SHA in each task's configured target")]
    pub staging_sha: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(description = "batch_receipt: agent id or name that walked the ledger; refused if it implemented a listed tier 1/2 task unless the operator ran `cas qa author-override <task>`")]
    pub ledger_author: Option<String>,
    /// Typed shadow-review operation, encoded as bounded JSON. These records
    /// never contribute verification verdicts to task or merge gates.
    #[schemars(
        description = "shadow: JSON operation (start, context, report, cross_check, show, apply); see cas-shadow-review. Requires separate registered Spec/Standards children; apply requires supervisor opt-in."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,

    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::verification_action_schema",
        description = "Operation. batch_receipt: immutable supervisor-only batch PASS. qa_record: independent verdict; qa_waive: logged waiver; qa_status: read QA. qa_reconcile: retire obsolete children, preserving current evidence. review_prompt: Cassy-written independent review prompt for task_id. external_verify: supervisor-only checks."
    )]
    pub action: String,

    /// Verification ID (for show)
    #[schemars(description = "Verification ID")]
    #[serde(default)]
    pub id: Option<String>,

    /// Task ID (for add, list, latest)
    #[schemars(description = "Task ID")]
    #[serde(default)]
    pub task_id: Option<String>,

    /// Status (for add): approved, rejected, supervisor_call, error, skipped
    #[schemars(description = "Status: 'approved', 'rejected', 'supervisor_call' (question in summary; supervisor answers with add on the same dispatch), 'error', 'skipped'")]
    #[serde(default)]
    pub status: Option<String>,

    /// Summary (for add)
    #[schemars(description = "Verification summary")]
    #[serde(default)]
    pub summary: Option<String>,

    /// Confidence score 0.0-1.0 (for add)
    #[schemars(description = "Confidence score from 0.0 to 1.0")]
    #[serde(default)]
    pub confidence: Option<f32>,

    /// Issues found as JSON array (for add)
    #[schemars(description = "JSON array of issues found")]
    #[serde(default)]
    pub issues: Option<String>,

    /// Areas checked, as a JSON object (for add); required to reject
    #[schemars(description = "add, required to reject: JSON object, each review area `clean` or `findings`")]
    #[serde(default)]
    pub coverage: Option<String>,

    /// The approach judged, as a JSON object (for add); required to reject again
    #[schemars(description = "add, required to reject again: JSON object {stands, why, simplest}")]
    #[serde(default)]
    pub approach: Option<String>,

    /// Files reviewed, comma-separated (for add). `files_reviewed` is
    /// accepted as an alias: verifier templates used that name, and this
    /// request does not deny unknown fields, so it used to be dropped silently.
    #[schemars(
        description = "Comma-separated list of files reviewed (add). files_reviewed is accepted as an alias."
    )]
    #[serde(default, alias = "files_reviewed")]
    pub files: Option<String>,

    /// Duration of verification in milliseconds (for add)
    #[schemars(description = "Duration in milliseconds")]
    #[serde(default, deserialize_with = "deser::option_u64")]
    pub duration_ms: Option<u64>,

    /// Limit for list or the bounded QA-child reconciliation.
    #[schemars(description = "Maximum items to return; qa_reconcile: maximum children to retire, 1..100 (default 25)")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Verification type: 'task' (default) or 'epic'. batch_receipt records QA only; release cuts compute review from existing delivery approvals.
    #[schemars(description = "task (default), epic; batch_receipt: omit or task=QA; release review is computed")]
    #[serde(default)]
    pub verification_type: Option<String>,

    /// Legacy explicit bearer compatibility. New task-verifier children use
    /// a sealed server-side handoff and omit this field.
    #[schemars(
        description = "Legacy explicit task-verifier bearer; new registered verifier children omit it"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_capability: Option<String>,

    /// Exact dispatch to resolve (required for supervisor-direct add).
    #[schemars(description = "Exact durable verification dispatch ID")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,

    /// Supervisor-owned external verification prompt.
    #[schemars(description = "external_verify: bounded read-only verification request")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// Durable local proof that must exist before external delegation.
    #[schemars(description = "external_verify: non-secret local proof reference")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_proof_reference: Option<String>,

    /// Exact checks the structured external response must satisfy.
    #[schemars(description = "external_verify: JSON array of {name, expected} check objects")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_checks: Option<String>,

    /// cas-619f: absolute path of the independent QA round's LEDGER.md.
    #[schemars(description = "qa_record or batch_receipt: absolute ledger path; batch_receipt revalidates bytes against ledger_artifact_id")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_path: Option<String>,

    /// Explicit waiver or reopened QA binding, checked against the live pushed task tip.
    #[schemars(
        description = "qa_waive: full SHA of the delivery's pushed task branch tip. Must match the live origin branch exactly."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
}

/// Unified published-artifact operations request (cassy#910).
///
/// One call, one local path: the runtime resolves the path against the task's
/// publishable roots, hashes and measures the bytes, records the artifact, and
/// uploads it when Cloud storage is live. A harness never computes a digest or
/// touches an upload URL.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ArtifactRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::artifact_action_schema",
        description = "Operation. publish turns a local file (at most 25 MiB) into a durable, citable artifact for a task."
    )]
    pub action: String,

    /// Non-empty audit reason for supervisor-only revocation.
    #[schemars(description = "Required audit reason for supervisor-only revoke; local denial is immediate, Cloud deletion may remain pending")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,

    /// Receipt appended with a portable artifact reference after Cloud commits.
    #[schemars(
        description = "Optional task proof receipt to append after publish commits to Cloud; one call publishes and attaches the log"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,

    /// Category of the attached receipt.
    #[schemars(
        description = "Note type for publish with notes (default platform_proof; also loaded_proof)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,

    /// Task the artifact belongs to (publish, list, fetch)
    #[schemars(
        description = "Task ID owning the artifact, e.g. 'cas-b72a' (publish, list, fetch)"
    )]
    #[serde(default)]
    pub task_id: Option<String>,

    /// Local file to publish (publish)
    #[schemars(
        description = "Absolute or relative path to the file to publish. Must resolve inside the task's artifacts directory ([factory] artifacts_root/<task-id>/) or the project checkout; symlinks that escape either root are refused (publish)"
    )]
    #[serde(default)]
    pub path: Option<String>,

    /// Artifact record ID (show, fetch, post)
    #[schemars(description = "Artifact record ID, e.g. 'art-7f3a9c21' (show, fetch, post)")]
    #[serde(default)]
    pub id: Option<String>,

    /// Slack channel to post the artifact to (post)
    #[schemars(description = "Slack channel name or id (post)")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,

    /// Parent message to reply under (post)
    #[schemars(description = "Slack message_id to reply under (post)")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,

    /// Slack file title (post)
    #[schemars(description = "Slack file title (post)")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// Message text shared with the file (post)
    #[schemars(description = "Text shown with the file (post)")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_comment: Option<String>,
}

/// Unified distilled-knowledge (project wiki) operations request.
///
/// This is the page surface of the knowledge store (EPIC cas-7d31). It is
/// distinct from `MemoryRequest`'s `opinion_*` actions, which operate on
/// belief-typed memory entries and happen to live in a source file also named
/// `knowledge.rs`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct KnowledgeRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::knowledge_action_schema",
        description = "Operation. read takes id or rel_path; write hand-authors a page stored locked:true so distillation never overwrites it."
    )]
    pub action: String,

    /// Full-text query (for search)
    #[schemars(description = "Full-text query across page titles, snippets and bodies")]
    #[serde(default)]
    pub query: Option<String>,

    /// Page ID (for read)
    #[schemars(description = "Page ID, e.g. 'cas-kn007' (read)")]
    #[serde(default)]
    pub id: Option<String>,

    /// Page path relative to the knowledge dir (for read/write)
    #[schemars(
        description = "Page path relative to the knowledge directory, e.g. 'subsystem/hooks.md' (read, or write to an existing page)"
    )]
    #[serde(default)]
    pub rel_path: Option<String>,

    /// Page title (for write)
    #[schemars(
        description = "Page title — with page_type it determines the canonical path (write)"
    )]
    #[serde(default)]
    pub title: Option<String>,

    /// Page type (for write)
    #[schemars(
        description = "Page category: 'architecture', 'subsystem', 'workflow', 'guide', 'configuration', … (write; default 'guide')"
    )]
    #[serde(default)]
    pub page_type: Option<String>,

    /// Markdown body (for write)
    #[schemars(description = "Markdown body of the page (write)")]
    #[serde(default)]
    pub body: Option<String>,

    /// One-or-two sentence index-injectable summary (for write)
    #[schemars(
        description = "Short summary used for index injection (write; derived from the body when omitted)"
    )]
    #[serde(default)]
    pub snippet: Option<String>,

    /// Comma-separated provenance paths (for write)
    #[schemars(
        description = "Comma-separated source paths this page was written from (write; defaults to 'manual://mcp')"
    )]
    #[serde(default)]
    pub sources: Option<String>,

    /// Include the full markdown body in list/search output
    #[schemars(description = "Include full page bodies in the response (default: false)")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub include_body: Option<bool>,

    /// Limit for list/search operations
    #[schemars(description = "Maximum items to return")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,
}

/// Commander theme and team library request.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ThemeRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::theme_action_schema",
        description = "apply_from_library: preview by name, then confirm with name, preview_id and intent. rename: change a saved theme in place. delete: remove a saved theme from the team library."
    )]
    pub action: String,

    /// Theme spec for preview.
    #[schemars(
        description = "preview: {name, seeds:{canvas,accent}, roles?, radius?, shadow?, motion?, surface?, parts?, css?, background_image? (path or {light, dark} paths)}; surface is {knob: value} for shape, type, density, depth, motion and icons, parts is {part: {knob: value}}; read lists the bounds, every surface knob and part"
    )]
    #[serde(default)]
    pub spec: Option<serde_json::Value>,

    /// Preview to save or apply.
    #[schemars(description = "Local preview ID. Required to confirm a library theme, optional for save.")]
    #[serde(default)]
    pub preview_id: Option<String>,

    /// History entry to re-apply (set).
    #[schemars(description = "set: id of a history entry from read")]
    #[serde(default)]
    pub history_id: Option<String>,

    /// Built-in colourway to apply (set).
    #[schemars(description = "set: built-in colourway key from read")]
    #[serde(default)]
    pub colourway: Option<String>,

    /// Why the theme is being applied.
    #[schemars(description = "set/apply_from_library: requested (the operator asked) or mood (your own)")]
    #[serde(default)]
    pub intent: Option<String>,

    /// Revert target.
    #[schemars(description = "revert: previous (default) or default")]
    #[serde(default)]
    pub to: Option<String>,

    /// Name in the team library.
    #[schemars(description = "Required library name for apply_from_library, rename, delete, save_show, rename_show, delete_show and play_show. For save it defaults to the theme's name.")]
    #[serde(default)]
    pub name: Option<String>,

    /// Free-text description in the team library.
    #[schemars(description = "save and save_show: optional free-text description, up to 2,000 characters")]
    #[serde(default)]
    pub description: Option<String>,

    /// Firework show to fire or save.
    #[schemars(
        description = "celebrate or save_show: {name?, shells:[{shape, x, y, delay, size, sparks, spread, rotation, colours, gravity, trail, fade, custom}]} or a preset name. read lists bounds and an example. For save_show, supply exactly one of show or show_seq."
    )]
    #[serde(default)]
    pub show: Option<serde_json::Value>,

    /// A recent local show to save.
    #[schemars(description = "save_show: seq of a recent show from read. Use this or show.")]
    #[serde(default, deserialize_with = "deser::option_u64")]
    pub show_seq: Option<u64>,

    /// New name for a saved theme or show.
    #[schemars(description = "rename or rename_show: new library name, 1 to 40 characters on one line")]
    #[serde(default)]
    pub new_name: Option<String>,
}

// Parameter errors reach the caller before the Guide can screen the request.
fn guide_flag<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<bool>, D::Error> {
    deser::option_bool(input).map_err(|_| serde::de::Error::custom("apply and local_only must be booleans"))
}

/// Hitchhiker's Guide project directory request.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuideRequest {
    /// Action to perform
    #[schemars(schema_with = "crate::actions::guide_action_schema")]
    pub action: String,

    #[schemars(description = "onboard: whole returned plan with only entry.project edited. Keep evidence and revision, including null for a new project. No credentials.")]
    #[serde(default)]
    pub plan: Option<serde_json::Value>,

    #[schemars(description = "onboard: preview by default. True saves and syncs the project and its infrastructure snapshot after approval.")]
    #[serde(default, deserialize_with = "guide_flag")]
    pub apply: Option<bool>,

    #[schemars(description = "onboard with apply: save locally without syncing")]
    #[serde(default, deserialize_with = "guide_flag")]
    pub local_only: Option<bool>,

    /// Project to act on.
    #[schemars(
        description = "Registered Cassy project key. show also takes a Guide slug. preview defaults to this project, save to the entry's cassy_project_id."
    )]
    #[serde(default)]
    pub project: Option<String>,

    /// Scope filter.
    #[schemars(description = "list: internal|client")]
    #[serde(default)]
    pub scope: Option<String>,

    /// Edited entry.
    #[schemars(description = "save locally: whole show or preview result with project edited and revision unchanged. No credentials.")]
    #[serde(default)]
    pub entry: Option<serde_json::Value>,
}

/// Unified team operations request
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct TeamRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::team_action_schema",
        description = "Operation. sync triggers a team push and pull."
    )]
    pub action: String,

    /// Team ID (for show, members, sync)
    #[schemars(description = "Team ID for operations targeting a specific team")]
    #[serde(default)]
    pub team_id: Option<String>,

    /// Limit for list operations
    #[schemars(description = "Maximum items to return")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,
}

/// Unified factory operations request for dynamic worker management
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FactoryRequest {
    /// Action to perform
    #[schemars(
        description = "Action: 'spawn_workers', 'staff_ready' (supervisor only, one isolated worker per approved ready task), 'shutdown_workers', 'recycle_worker' (recycle one idle worker in place while preserving its name, worktree, and recipe), 'hold_worker', 'release_worker', 'worker_status', 'worker_queue' (inspect, reorder or clear pending task_ids for id=<worker>), 'worker_activity', 'clear_context' (real harness context reset — confirmed against the recipient's new session id, or it errors; never reports an unverified success), 'my_context', 'sync_all_workers', 'gc_report', 'gc_cleanup', 'epic_status' (per-child branch merge state), 'focus_epic' (pin or clear displayed epic focus), 'epic_split' (split an epic's children with a peer supervisor: propose with id=<epic> target=<peer> mine= theirs=; answer, cancel, or release a moved child with id=<split> decision= and task_id=<child>; list with no arguments), 'remind' (create reminder), 'remind_list' (list reminders), 'remind_cancel' (cancel a reminder), 'server_start' (run a long-lived server under CAS), 'server_stop', 'server_list' (what is listening and who started it), 'candidate_request' (worker: the daemon builds your task's binary at revision= and messages you), 'restart_spawn_queue' (supervisor-only: recover a stalled spawn queue without restarting the session), 'restart_supervisor' (supervisor-only: replace only this supervisor's session; workers keep running. Record a handoff first), 'standby' (supervisor-only: park the session; status=resume)"
    )]
    pub action: String,

    /// Return complete GC inventory as one JSON document.
    #[schemars(description = "gc_report/gc_cleanup: one JSON document with report_text, full_report and complete machine_status")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub json: Option<bool>,

    /// Return the original unabridged GC report.
    #[schemars(description = "worker_status, epic_status, remind_list, gc_report/gc_cleanup: full detail. gc_report/gc_cleanup: incompatible with limit/offset")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub full: Option<bool>,

    /// Inspect every deferred supervisor relay with its age and next action.
    #[schemars(description = "worker_status: list every deferred supervisor relay, including its age, next readiness check and recorded operator escalation")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub detail: Option<bool>,

    /// Generic id field used by entity-targeted actions. For
    /// `shutdown_workers`, this accepts either the worker's registered id or
    /// exact display name.
    #[schemars(
        description = "ID for actions that target a specific entity (e.g., worker id/name for shutdown_workers, epic id for epic_status or sync_all_workers)"
    )]
    #[serde(default)]
    pub id: Option<String>,

    /// Explicit label for server_start; id remains a compatibility alias.
    #[schemars(description = "server_start: explicit server name; takes precedence over id")]
    #[serde(default)]
    pub name: Option<String>,

    /// Number of workers to spawn/shutdown
    #[schemars(
        description = "Number of workers (for spawn: how many to create, for shutdown: how many to stop, 0 = all)"
    )]
    #[serde(default, deserialize_with = "deser::option_i32")]
    pub count: Option<i32>,

    /// Maximum rows for epic_status/server_list or detail lines per gc_report page.
    #[schemars(
        description = "gc_report: maximum full-detail lines per page (default 100 when paging, capped at 100; must be positive). epic_status: maximum child rows to inspect/render, with offset for paging. server_list: maximum server rows (default 20, capped at 50; must be positive)"
    )]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Number of rows/lines to skip before a page for gc_report or epic_status.
    #[schemars(
        description = "gc_report: zero-based number of full-report detail lines to skip; specifying limit or offset selects paged detail instead of the bounded summary. epic_status: number of child rows to skip before the page"
    )]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub offset: Option<usize>,

    /// Use the bounded ancestry-only epic_status view without expensive content proofs.
    #[schemars(
        description = "worker_status: one liveness line per worker without Git/history reads; epic_status: fast summary omitting expensive delivery-content proofs"
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub summary: Option<bool>,

    /// Specific worker names (comma-separated). `target` is accepted as an
    /// alias for shutdown_workers.
    #[schemars(
        description = "Comma-separated worker names (optional for spawn, specific targets for shutdown); target is accepted as an alias for shutdown_workers"
    )]
    #[serde(default)]
    pub worker_names: Option<String>,

    /// Task to pre-assign to a worker, own a server, or filter server_list.
    #[schemars(
        description = "spawn_workers: task ID to pre-assign once the worker boots (single-worker requests only). server_start: owning task. server_list: exact owning task filter."
    )]
    #[serde(default)]
    pub task_id: Option<String>,

    /// staff_ready takes distinct approved IDs for independent isolated workers.
    /// spawn_workers keeps one ordered queue. worker_queue replaces pending IDs.
    #[serde(default)]
    pub task_ids: Option<Vec<String>>,

    /// worker_queue: replace only at this queue revision.
    #[serde(default, deserialize_with = "deser::option_u64")]
    pub expected_generation: Option<u64>,

    /// Server lifecycle filter; history is opt-in.
    #[schemars(
        description = "server_list: 'running' (default), 'stopped', 'dead', 'unverified', or 'all' (includes history)"
    )]
    #[serde(default)]
    pub status: Option<String>,

    /// Exact registered worker name or immutable agent ID.
    #[schemars(description = "server_list: exact owner worker name or registered agent ID")]
    #[serde(default)]
    pub owner: Option<String>,

    /// Factory delivery route for spawn_workers/focus_epic.
    #[schemars(
        description = "Factory delivery mode: 'push_branch' (default) or 'local_merge' (supervisor merges local worker branches)"
    )]
    #[serde(default)]
    pub delivery_mode: Option<String>,

    /// Target agent for hold_worker, release_worker, recycle_worker, clear_context, or remind.
    /// `worker_names` is accepted as an alias for hold_worker/release_worker.
    #[schemars(
        description = "Agent for hold_worker/release_worker/clear_context/message/remind; hold/release also accept worker_names. all_workers where supported; remind defaults to self."
    )]
    #[serde(default)]
    pub target: Option<String>,

    /// Optional audit reason for shutdown_workers.
    #[schemars(description = "shutdown_workers only: optional audit reason")]
    #[serde(default)]
    pub reason: Option<String>,

    /// Message text for remind
    #[schemars(description = "Message text for remind operations")]
    #[serde(default)]
    pub message: Option<String>,

    /// Explicit consent for shutdown/sync safety overrides.
    #[schemars(
        description = "sync_all_workers: consent to rebase worktrees that are dirty (WIP is stashed and restored) or whose assignee is mid-task; a worktree already mid-rebase is refused regardless. shutdown_workers: required when any selected worker is mid-task or has dirty/unpushed work. Default false."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub force: Option<bool>,

    /// Preview target-cache reclamation without deleting artifacts.
    #[schemars(
        description = "gc_cleanup: preview exact target-cache candidates and bytes without deleting them (target-cache cleanup defaults to dry-run unless explicitly false)"
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub dry_run: Option<bool>,

    /// Explicitly opt into deleting durable task artifacts.
    #[schemars(description = "gc_cleanup: opt-in; force=true dry_run=false; retention applies.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub artifacts: Option<bool>,

    /// gc_cleanup only: exact absolute retired worker or legacy unknown-owner target.
    /// Requires force=true, dry_run=false and the configured positive quiet window.
    #[schemars(description = "gc_cleanup: exact retired worker or unknown-owner target; force=true dry_run=false.")]
    #[serde(default)]
    pub reclaim_unknown_target: Option<String>,

    /// Clear the pinned epic focus for focus_epic
    #[schemars(description = "Clear the pinned epic focus (focus_epic only)")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub clear: Option<bool>,

    /// Branch/ref target for sync, or a read-only task-target assertion at spawn.
    #[schemars(description = "Target branch/ref for sync. spawn_workers with task_id: expected effective task target; refuses disagreement before enqueue, without retargeting. origin/<branch> and refs/heads/<branch> are accepted aliases. Persist target changes with task action=update target_branch= first; spawn_brief is not target authority.")]
    #[serde(default)]
    pub branch: Option<String>,

    /// Threshold used by cleanup/report actions (seconds)
    #[schemars(description = "Optional threshold in seconds for cleanup/report actions")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub older_than_secs: Option<i64>,

    /// Whether spawned workers need isolated worktrees (git worktree per worker)
    #[schemars(
        description = "Give each worker its own git worktree (branch and directory); prefer true. false or omitted shares one mutable checkout across workers and is contamination-prone: HEAD can switch between tool calls, commits can land on a foreign worker's branch, HEAD:<mine> pushes can graft foreign commits, and skill files can change mid-session. Such spawn receipts warn."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub isolate: Option<bool>,

    /// cas-ee68 (communication contract v2, P3.7): a supervisor brief for
    /// the pre-assigned task. It is written to the task notes at spawn time
    /// and quoted in the worker's spawn message, so the worker has it before
    /// it starts the task.
    #[schemars(
        description = "spawn_workers with task_id: your brief for the worker. Stored on the task and shown in its spawn message, so it is read before task start."
    )]
    #[serde(default)]
    pub spawn_brief: Option<String>,

    // spawn_workers with task_id: nextest filter for the repair's whole test class.
    #[serde(default)]
    pub class_audit: Option<String>,

    /// Reminder message to deliver when triggered
    #[schemars(description = "Reminder message to deliver when triggered")]
    #[serde(default)]
    pub remind_message: Option<String>,

    /// Delay in seconds before reminder fires (time-based trigger)
    #[schemars(description = "Delay in seconds before reminder fires (time-based trigger)")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub remind_delay_secs: Option<i64>,

    /// Event type that triggers the reminder (event-based trigger). External
    /// durable conditions are `branch_contained_in` with filter
    /// `{"commit":"<sha-or-ref>","target_branch":"main"}` and
    /// `tag_exists` with filter `{"tag":"<tag>"}`; external conditions
    /// require `cross_session=true` and default to a seven-day TTL.
    #[schemars(
        description = "Event type that triggers reminder: 'task_completed', 'task_blocked', 'worker_idle', 'epic_completed', 'epic_split_decided', 'process_exit' (local factory session), 'branch_contained_in', 'tag_exists', or 'ci_completed'. The external conditions branch_contained_in, tag_exists and ci_completed require cross_session=true and a remind_filter (see remind_filter)."
    )]
    #[serde(default)]
    pub remind_event: Option<String>,

    /// JSON filter for event matching. GH #1207: each external event's
    /// required keys are published here, not learnt from rejections.
    #[schemars(
        description = "JSON filter for event matching. Task events match any event field, e.g. '{\"task_id\":\"cas-a1b2\"}' or '{\"worker\":\"worker-3\"}'. Required keys: process_exit {\"pid\":12345} (positive OS PID); epic_split_decided {\"split_id\":\"<split>\"}; branch_contained_in {\"commit\":\"<sha-or-ref>\",\"target_branch\":\"main\"} (commit aliases branch_tip/branch/sha; target_branch alias target); tag_exists {\"tag\":\"<tag>\"}; ci_completed {\"sha\":\"<full 40-character sha>\"} (optional workflow: use a file path or numeric ID for shared names). Other keys are refused."
    )]
    #[serde(default)]
    pub remind_filter: Option<String>,

    /// Reminder ID for cancel operations
    #[schemars(description = "Reminder ID for cancel operations")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub remind_id: Option<i64>,

    /// TTL in seconds for the reminder (default: 0 for task_completed/task_blocked with a task_id filter, 604800 for branch_contained_in/tag_exists/ci_completed, otherwise 3600; zero means no expiry)
    #[schemars(
        description = "Time-to-live in seconds before an undelivered reminder expires (default: 0 for task_completed/task_blocked with a task_id filter, 604800 for branch_contained_in/tag_exists/ci_completed, otherwise 3600; zero means no expiry). A time reminder's TTL counts from its due time, so any delay still fires; an event reminder's counts from creation."
    )]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub remind_ttl_secs: Option<i64>,

    /// Allow a reminder to survive its creator's session end. Cross-session
    /// reminders always identify their origin and creation time on delivery.
    #[schemars(
        description = "Opt in to a reminder surviving its creator session (default false). Cross-session deliveries include origin-session and created-at context."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub cross_session: Option<bool>,

    // ========== Spawn-time worker spec overrides (cas-2992) ==========
    /// Registry lane to resolve for spawn_workers. A lane is mutually
    /// exclusive with explicit cli/model/effort recipe fields.
    #[schemars(
        description = "staff_ready (default standard) or spawn_workers: registry lane to resolve (for example 'light', 'standard', 'taste', or 'heavy'). The lane chooses the ordered recipe; do not combine it with cli, model, or effort."
    )]
    #[serde(default)]
    pub lane: Option<String>,

    /// Worker harness override for spawn_workers.
    /// Applies to every spawned worker in this request.
    #[schemars(
        description = "Worker harness for spawned workers: 'claude' (default), 'codex', 'grok' or 'opencode'. Applies to all workers in this spawn request."
    )]
    #[serde(default)]
    pub cli: Option<String>,

    /// Worker model override for spawn_workers.
    /// Applies to every spawned worker in this request.
    #[schemars(
        description = "Worker model override (e.g. 'claude-opus-5-5'). Applies to all workers in this spawn request."
    )]
    #[serde(default)]
    pub model: Option<String>,

    /// Worker reasoning effort override for spawn_workers.
    /// Applies to every spawned worker in this request.
    #[schemars(
        description = "spawn_workers effort: minimal, low, medium, high, xhigh, max. max requires a supporting registry recipe (Claude Fable/Opus, Codex Astra/Sol); Luna stays xhigh. Applies to every worker."
    )]
    #[serde(default)]
    pub effort: Option<String>,

    /// Account directory override for spawn_workers: CLAUDE_CONFIG_DIR for
    /// Claude workers, CODEX_HOME for Codex workers.
    #[schemars(
        description = "spawn_workers: Claude CLAUDE_CONFIG_DIR (explicit drops inherited ANTHROPIC_API_KEY for OAuth); Codex CODEX_HOME (auth.json required); Grok warns, unsupported. Default: supervisor's harness directory, captured at enqueue; never shared across providers."
    )]
    #[serde(default)]
    pub config_dir: Option<String>,

    /// Per-worker spawn overrides as a JSON array. Entries are applied in
    /// worker_names/count order after the batch cli/model/effort/config_dir
    /// defaults, for example
    /// `[{"name":"research","cli":"codex","config_dir":"~/.codex-work"}]`.
    #[schemars(
        description = "spawn_workers only: JSON array of per-worker {name?, cli?, model?, effort?, config_dir?} overrides. Entries align with worker_names (or count slots) and override the batch cli/model/effort/config_dir defaults; account directories stay provider-scoped (CLAUDE_CONFIG_DIR for Claude, CODEX_HOME for Codex)."
    )]
    #[serde(default)]
    pub workers: Option<String>,

    // ========== Server registry (cas-7c93, GH #87) ==========
    /// Shell command for `server_start`.
    #[schemars(
        description = "server_start: sh -c in cwd; stdout/stderr to a log. Use registered servers, not raw &."
    )]
    #[serde(default)]
    pub command: Option<String>,

    /// Working directory for `server_start`.
    #[schemars(
        description = "server_start working directory (default current)."
    )]
    #[serde(default)]
    pub cwd: Option<String>,

    /// Expected listening port for `server_start`.
    #[schemars(
        description = "server_start expected port (advisory)."
    )]
    #[serde(default, deserialize_with = "deser::option_i32")]
    pub port: Option<i32>,

    /// Whether a registered server outlives its worker.
    #[schemars(
        description = "server_start: true outlives worker teardown outside containment; false stays contained (default)."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub shared: Option<bool>,

    /// Exact revision for `candidate_request`.
    #[schemars(
        description = "candidate_request: full commit SHA."
    )]
    #[serde(default)]
    pub revision: Option<String>,

    // ========== Epic split between peer supervisors (cas-4736) ==========
    /// Children of the epic the caller takes.
    #[schemars(
        description = "epic_split: CSV child ids you claim now in Cloud, all or nothing. Optional for grants; mine/theirs cannot both be empty."
    )]
    #[serde(default)]
    pub mine: Option<String>,

    /// Children of the epic offered to the peer.
    #[schemars(
        description = "epic_split: CSV child ids offered to target, claimed on accept. Optional for requests; mine/theirs cannot both be empty."
    )]
    #[serde(default)]
    pub theirs: Option<String>,

    /// Answer to, or end of, an epic split.
    #[schemars(
        description = "epic_split id=<split>: accept (claim your share), reject (with reason), cancel (release own claims, notify peer), status (decision, decider, observed claims)."
    )]
    #[serde(default)]
    pub decision: Option<String>,

    /// Lifetime of an unanswered epic split proposal.
    #[schemars(
        description = "epic_split proposal TTL seconds (default 1800, max 86400)."
    )]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub ttl_secs: Option<i64>,
}

/// Unified coordination operations request combining agent, factory, and worktree operations.
///
/// Agent actions: register, unregister, whoami, heartbeat, agent_list, agent_cleanup,
///   session_start, session_end, loop_start, loop_cancel, loop_status, lease_history,
///   queue_notify, queue_poll, queue_peek, queue_ack, inbox_poll, message,
///   message_ack, message_status.
/// Factory actions: spawn_workers, staff_ready, shutdown_workers, recycle_worker, hold_worker, release_worker, worker_status, worker_activity,
///   clear_context, my_context, sync_all_workers, gc_report, gc_cleanup, focus_epic,
///   remind, remind_list, remind_cancel, restart_spawn_queue, restart_supervisor, claim, claim_status,
///   release_claim, transfer_claim, accept_claim.
/// Worktree actions: worktree_create, worktree_list, worktree_show, worktree_cleanup,
///   worktree_merge, worktree_status.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoordinationRequest {
    /// Action to perform
    #[schemars(
        schema_with = "crate::actions::coordination_action_schema",
        description = "Operation. `inbox` is an alias of `inbox_poll`; `interrupt` is `message` with urgent=true. Per-action rules are on the parameters they govern."
    )]
    pub action: String,

    /// Expand peer supervisors, or inspect deferred supervisor relays.
    #[schemars(
        description = "peers: include task claims, live workers and branches. worker_status: list every deferred relay with its age and next action (read-only)"
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub detail: Option<bool>,

    /// Select one peer supervisor; implies detail.
    #[schemars(description = "peers: supervisor name or name@machine; peer_transcript requires peer and message (regex). Workers use supervisor. Supervisors may name an own-account supervisor or one of their workers.")]
    #[serde(default)]
    pub peer: Option<String>,

    /// Machine-readable peer or GC report with untruncated values.
    #[schemars(description = "peers/gc_report/gc_cleanup: one JSON document, untruncated")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub json: Option<bool>,

    /// Original GC report including complete machine-status lines.
    #[schemars(description = "worker_status, epic_status, remind_list, gc_report/gc_cleanup: full detail; GC not with limit/offset")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub full: Option<bool>,

    /// cas-2a5a: `all` lists every supervisor of the caller's own account.
    #[schemars(description = "peers only: `all` lists your account's supervisors in every project")]
    #[serde(default)]
    pub scope: Option<String>,

    // ========== Shared Fields ==========
    /// Agent ID, worktree ID, or branch name
    #[schemars(description = "Agent ID or worktree ID/branch name")]
    #[serde(default)]
    pub id: Option<String>,

    /// Slack permalink for factory action=claim.
    #[schemars(description = "claim only: Slack thread permalink; Violet resolves and verifies the canonical thread. managed=false (next_action reply_via_violet_v1) means the channel has no managed binding for this project: no claim is needed; reply through Violet v1")]
    #[serde(default)]
    pub external_ref: Option<String>,

    /// Immutable idempotency key for external-work mutations; claim_status lookup key.
    #[schemars(description = "spawn_workers or external-work mutation: optional UUID identifying one dispatch. Reuse it with the same arguments to recover an uncertain outcome, or use a new UUID for a deliberate new dispatch. claim_status: required original request_id")]
    #[serde(default)]
    pub request_id: Option<String>,

    /// External-work claim resource; accept_claim instead uses handoff_id.
    #[schemars(description = "release/transfer/renew_claim, reply_intent: claim resource id")]
    #[serde(default)]
    pub resource_id: Option<String>,

    /// Handoff offer id for accept_claim.
    #[schemars(description = "accept_claim only: handoff offer id")]
    #[serde(default)]
    pub handoff_id: Option<String>,

    /// Current claim generation required for release, transfer, and accept.
    #[schemars(description = "release/transfer/accept/renew_claim, reply_intent: current generation")]
    #[serde(default, deserialize_with = "deser::option_u64")]
    pub expected_generation: Option<u64>,

    /// Logical supervisor slot to receive a transfer offer.
    #[schemars(description = "transfer_claim only: eligible destination supervisor slot id")]
    #[serde(default)]
    pub to_slot_id: Option<String>,

    /// Transfer offer lifetime.
    #[schemars(description = "transfer_claim only: offer lifetime in seconds (default 600)")]
    #[serde(default, deserialize_with = "deser::option_u32")]
    pub offer_ttl_secs: Option<u32>,

    /// cas-f869: reply_intent's optional caller-generated Cloud occurrence id.
    #[schemars(
        description = "reply_intent only: optional; when supplied, use a caller-generated UUID, not a Slack message ts; omit it or pass a UUID"
    )]
    #[serde(default)]
    pub occurrence_id: Option<String>,

    /// Task ID (for loop_start, worktree_create, spawn_workers, server_start,
    /// server_list, remind, or a
    /// merge_request message).
    /// A reminder linked to this task is quarantined when it closes unless
    /// `cross_session=true` explicitly keeps it.
    #[schemars(
        description = "Task ID. loop_start/worktree_create: its task. spawn_workers: pre-assign the one spawned worker (an open task_id authorizes a spawn without an active EPIC). server_start: owner; server_list: owner filter. remind: bind stale-context cleanup (close quarantines it unless cross_session=true). message merge_request=true: the parked delivery."
    )]
    #[serde(default)]
    pub task_id: Option<String>,

    /// staff_ready takes distinct approved IDs for independent isolated workers.
    /// spawn_workers keeps one ordered queue. worker_queue replaces pending IDs.
    #[serde(default)]
    pub task_ids: Option<Vec<String>>,

    /// Factory delivery route for spawn_workers/focus_epic.
    #[schemars(
        description = "Delivery mode: 'push_branch' (default) or 'local_merge' (supervisor merges local worker branches)"
    )]
    #[serde(default)]
    pub delivery_mode: Option<String>,

    /// Explicit worker merge-request message type. Only this type receives
    /// CAS's structured merge envelope and stale-merge suppression.
    #[schemars(
        description = "message action only: mark this worker-to-supervisor message as a merge request. CAS attaches the cas-merge-request envelope and suppresses it only if its branch tip is already integrated. Omit or false for blockers, questions, close failures, and all other free-form messages."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub merge_request: Option<bool>,

    /// Explicit blocker escalation (cas-8725). Only this type receives CAS's
    /// `<cas-blocker …>` envelope, which is what wakes an idle supervisor.
    #[schemars(
        description = "message action only: mark this message as a blocker escalation. CAS attaches the cas-blocker envelope so an idle supervisor is woken now instead of reading the row at its next turn. Omit or false for status updates, questions and ordinary traffic."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub blocker: Option<bool>,

    /// Suppress an idle supervisor wake while retaining ordinary inbox delivery.
    #[schemars(description = "message: false keeps this directed message inbox-only; acknowledgements and broadcasts never wake")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub wake: Option<bool>,

    /// Explicit notification this message acknowledges or answers.
    #[schemars(
        description = "message action only: notification_id of the direct message this response explicitly acknowledges. CAS validates the endpoints, confirms that exact message, and includes the reference in the delivered reply."
    )]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub in_reply_to: Option<i64>,

    /// Typed Commander turn kind for `target=operator`, or a worker action sent
    /// to its same-session supervisor.
    #[schemars(
        description = "message: target=operator Commander kind: answer, status, receipt, ask, or blocker. Worker to same-session supervisor: kind=ask wakes it for a supervisor-only step; kind=status with need: none waits for its next turn."
    )]
    #[serde(default)]
    pub kind: Option<String>,

    /// Quick-reply choices for a Commander ask.
    #[schemars(description = "message target=operator kind=ask: non-empty quick-reply labels; the selected label returns with in_reply_to")]
    #[serde(default)]
    pub options: Option<Vec<String>>,

    /// Published artifact id to attach to a Commander turn.
    #[schemars(description = "Published artifact id to attach to a Commander turn")]
    #[serde(default)]
    pub attachment: Option<String>,

    /// cas-6853: a newer `all_workers` broadcast with the same key replaces
    /// this one for every worker that has not read it yet.
    #[schemars(
        description = "message target=all_workers only: supersede key. A later broadcast with the same key replaces this one for every worker that has not read it yet (e.g. 'epic-tip')."
    )]
    #[serde(default)]
    pub supersede_key: Option<String>,

    /// cas-6853: standing policy that also reaches workers registered after
    /// the broadcast. Other broadcasts reach only workers already registered.
    #[schemars(
        description = "message target=all_workers only: standing policy that workers spawned later still receive. Omit for ordinary broadcasts, which reach only workers registered when sent."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub sticky: Option<bool>,

    /// Target agent name for hold_worker/release_worker/clear_context/message/remind.
    /// `worker_names` is accepted as an alias for hold_worker/release_worker.
    #[schemars(
        description = "Agent for hold_worker/release_worker/clear_context/message/remind; hold/release also accept worker_names. all_workers where supported; remind defaults to self."
    )]
    #[serde(default)]
    pub target: Option<String>,

    /// Message content for message action
    #[schemars(
        description = "Message text to send. For peer_transcript, the required search regex."
    )]
    #[serde(default)]
    pub message: Option<String>,

    /// Short summary of the message (shown in UI notifications)
    #[schemars(
        description = "Required for action=message and action=interrupt (rejected without it): a short one-line summary of the message, shown as a preview in the UI"
    )]
    #[serde(default)]
    pub summary: Option<String>,

    /// Urgent (interrupt-and-redirect) delivery for message/interrupt actions.
    #[schemars(
        description = "When true (or with action=interrupt), deliver the message URGENTLY: break the target worker's in-flight turn (Esc) and inject the correction as its next prompt, bypassing the Claude Code inbox even in agent-teams mode. This DISCARDS the worker's in-flight reasoning/partial work — use only when the worker is demonstrably off the rails. Default false = normal, non-disruptive inbox/queue delivery."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub urgent: Option<bool>,

    /// Force operation (shutdown, worktree cleanup/merge, gc_cleanup, sync_all_workers)
    #[schemars(
        description = "Override the dirty/in-progress guard. shutdown_workers: stop a mid-task, dirty or unpushed worker (check its worktree). worktree_cleanup/worktree_merge: proceed despite uncommitted changes; never trunk (allow_trunk). sync_all_workers: rebase a stale or offline worker that is dirty (WIP stashed, restored) or mid-task; a live worker's worktree is always skipped and a mid-rebase one refused, even forced."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub force: Option<bool>,

    /// Explicit intent to use the configured trunk fallback when no epic or
    /// task WorkTarget is declared (cas-0b32/cas-84df). Independent of `force`
    /// so authorizing trunk never bypasses dirty-worktree protection.
    #[schemars(
        description = "worktree_merge only: allow the fallback to the configured trunk when no epic or task WorkTarget is declared (a declared one never needs it). Refusals name the trunk first; trunk pushes warn. Separate from force=."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub allow_trunk: Option<bool>,

    /// worktree_merge only: remove the worktree directory and delete the
    /// factory branch after a successful merge (cas-369f). Independent of
    /// `force` (dirty-tree override). Default for System-B factory workers is
    /// preserve (mid-session merges leave the worker cwd intact); pass
    /// `cleanup=true` for end-of-lane consume.
    #[schemars(
        description = "worktree_merge only: remove worktree + delete branch after merge (end-of-lane). Separate from force= (dirty only). System-B default is preserve so mid-epic merges do not destroy a live worker cwd."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub cleanup: Option<bool>,

    /// worktree_merge: with `reason`, merges past a gate-run hold (G-178); never waives CI.
    #[schemars(
        description = "worktree_merge only: with reason=, merge now past a target gate-run hold. Never waives CI."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub supervisor_override: Option<bool>,

    /// Clear the pinned epic focus for focus_epic
    #[schemars(description = "Clear the pinned epic focus (focus_epic only)")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub clear: Option<bool>,

    /// Maximum items to return
    #[schemars(
        description = "Maximum items to return; server_list defaults to 20 and caps at 50 (must be positive)"
    )]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub limit: Option<usize>,

    /// Number of child rows to skip before the epic_status page.
    #[schemars(description = "epic_status only: number of child rows to skip before the page")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub offset: Option<usize>,

    /// Use the bounded ancestry-only epic_status view without expensive content proofs.
    /// `summary` is already the message preview field on this unified request,
    /// so this field is named explicitly to avoid changing message callers.
    #[schemars(
        description = "worker_status: one liveness line per worker without Git/history reads; epic_status: fast summary omitting expensive delivery-content proofs"
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub summary_mode: Option<bool>,

    // ========== Agent Fields ==========
    /// Human-readable agent name (for register)
    #[schemars(
        description = "register: agent name; server_start: explicit server name (id is an alias)"
    )]
    #[serde(default)]
    pub name: Option<String>,

    /// Agent type: primary, sub_agent, worker, ci
    #[schemars(description = "Agent type: 'primary', 'sub_agent', 'worker', 'ci'")]
    #[serde(default)]
    pub agent_type: Option<String>,

    /// Parent agent ID (for sub-agents)
    #[schemars(description = "Parent agent ID if this is a sub-agent")]
    #[serde(default)]
    pub parent_id: Option<String>,

    /// Session ID from Claude Code (used as agent ID)
    #[schemars(description = "Session ID from Claude Code (used as agent ID)")]
    #[serde(default)]
    pub session_id: Option<String>,

    /// Loop prompt (for loop_start). spawn_workers rejects a non-empty value;
    /// a worker brief goes in spawn_brief with task_id (cas-ee68).
    #[schemars(
        description = "loop_start only: prompt to repeat each iteration. spawn_workers rejects this field; pass a worker brief as spawn_brief with task_id."
    )]
    #[serde(default)]
    pub prompt: Option<String>,

    /// Max iterations (for loop_start, 0 = unlimited)
    #[schemars(description = "Maximum iterations (0 = unlimited)")]
    #[serde(default, deserialize_with = "deser::option_u32")]
    pub max_iterations: Option<u32>,

    /// Completion promise (for loop_start)
    #[schemars(description = "Text that signals completion")]
    #[serde(default)]
    pub completion_promise: Option<String>,

    /// Reason for loop_cancel, train_freeze or a worktree_merge override.
    #[schemars(
        description = "Reason for loop_cancel, train_freeze or worktree_merge supervisor_override."
    )]
    #[serde(default)]
    pub reason: Option<String>,

    /// Stale threshold seconds (for agent_cleanup)
    #[schemars(description = "Seconds since last heartbeat to consider stale")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub stale_threshold_secs: Option<i64>,

    /// Supervisor ID (for queue operations)
    #[schemars(description = "Supervisor agent ID for queue operations")]
    #[serde(default)]
    pub supervisor_id: Option<String>,

    /// Event type (for queue_notify)
    #[schemars(
        description = "Event type for notification: 'task_completed', 'task_blocked', 'worker_died', 'worker_idle'"
    )]
    #[serde(default)]
    pub event_type: Option<String>,

    /// Event details or exact-tip supervisor test evidence.
    #[schemars(description = "queue_notify: event JSON. record_test_receipt (supervisor, with task_id): {head: full SHA, repo, cargo_args: nextest argv, log_path: one-run log, exit_code: 0}; both checkouts clean at head; never runs Cargo.")]
    #[serde(default)]
    pub payload: Option<String>,

    /// Notification priority (for queue_notify)
    #[schemars(
        description = "Notification priority: 'critical' (0), 'high' (1), 'normal' (2, default)"
    )]
    #[serde(default)]
    pub priority: Option<String>,

    /// Notification ID (for queue_ack, message_ack, message_status)
    #[schemars(
        description = "Notification ID for queue_ack, message_ack, or message_status. The message action returns this value as notification_id."
    )]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub notification_id: Option<i64>,

    /// message_ack only. Explicitly acknowledge these IDs instead of notification_id.
    #[serde(default)]
    pub notification_ids: Option<Vec<i64>>,

    // ========== Factory Fields ==========
    /// Number of workers (for spawn/shutdown)
    #[schemars(
        description = "Number of workers (for spawn: how many to create, for shutdown: how many to stop, 0 = all)"
    )]
    #[serde(default, deserialize_with = "deser::option_i32")]
    pub count: Option<i32>,

    /// Comma-separated worker names. `target` is accepted as an alias for
    /// shutdown_workers.
    #[schemars(
        description = "Comma-separated worker names (optional for spawn, specific targets for shutdown); target is accepted as an alias for shutdown_workers"
    )]
    #[serde(default)]
    pub worker_names: Option<String>,

    /// Target branch/ref for sync actions
    #[schemars(
        description = "Target branch/ref for sync actions (e.g., 'epic/my-epic'); for db_branch_create, the non-production Neon parent (a recorded label such as dev or staging, a branch id, or a name)"
    )]
    #[serde(default)]
    pub branch: Option<String>,

    /// Threshold in seconds for cleanup/report actions
    #[schemars(description = "Optional threshold in seconds for cleanup/report actions")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub older_than_secs: Option<i64>,

    /// Whether workers need isolated git worktrees
    #[schemars(
        description = "Give each worker its own git worktree; prefer true. false or omitted shares one mutable checkout: HEAD can switch between calls, commits can land on another worker's branch, HEAD:<mine> pushes can graft foreign commits, skill files can change mid-session. Such spawns warn."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub isolate: Option<bool>,

    /// Registry lane to resolve for spawn_workers. Mutually exclusive with
    /// explicit cli/model/effort recipe fields.
    #[schemars(
        description = "staff_ready (default standard) or spawn_workers: registry lane to resolve (for example 'light', 'standard', 'taste', or 'heavy'). The lane chooses the ordered recipe; do not combine it with cli, model, or effort."
    )]
    #[serde(default)]
    pub lane: Option<String>,

    /// Worker harness override for spawn_workers.
    /// Applies to every spawned worker in this request.
    #[schemars(
        description = "Worker harness for spawned workers: 'claude' (default), 'codex', 'grok' or 'opencode'. Applies to all workers in this spawn_workers request."
    )]
    #[serde(default)]
    pub cli: Option<String>,

    /// Worker model override for spawn_workers.
    /// Applies to every spawned worker in this request.
    #[schemars(
        description = "Worker model override (e.g. 'claude-opus-5-5'). Applies to all workers in this spawn_workers request."
    )]
    #[serde(default)]
    pub model: Option<String>,

    /// Worker reasoning effort override for spawn_workers.
    /// Applies to every spawned worker in this request.
    #[schemars(
        description = "spawn_workers effort: minimal, low, medium, high, xhigh, max. max requires a supporting registry recipe (Claude Fable/Opus, Codex Astra/Sol); Luna stays xhigh. Applies to every worker."
    )]
    #[serde(default)]
    pub effort: Option<String>,

    /// Account directory override for spawn_workers: CLAUDE_CONFIG_DIR for
    /// Claude workers, CODEX_HOME for Codex workers.
    #[schemars(
        description = "spawn_workers: Claude CLAUDE_CONFIG_DIR (explicit drops inherited ANTHROPIC_API_KEY for OAuth); Codex CODEX_HOME (auth.json required); Grok warns, unsupported. Default: supervisor's harness directory, captured at enqueue; never shared across providers."
    )]
    #[serde(default)]
    pub config_dir: Option<String>,

    /// Per-worker spawn overrides as a JSON array. Entries align with
    /// worker_names/count slots and override batch spawn defaults.
    #[schemars(
        description = "spawn_workers only: JSON array of per-worker {name?, cli?, model?, effort?, config_dir?} overrides. Entries align with worker_names (or count slots) and override batch cli/model/effort/config_dir defaults."
    )]
    #[serde(default)]
    pub workers: Option<String>,

    /// cas-ee68 (communication contract v2, P3.7): a supervisor brief for
    /// the pre-assigned task. It is written to the task notes at spawn time
    /// and quoted in the worker's spawn message, so the worker has it before
    /// it starts the task.
    #[schemars(
        description = "spawn_workers with task_id: your brief for the worker. Stored on the task and shown in its spawn message, so it is read before task start."
    )]
    #[serde(default)]
    pub spawn_brief: Option<String>,

    // spawn_workers with task_id: nextest filter for the repair's whole test class.
    #[serde(default)]
    pub class_audit: Option<String>,

    /// Reminder message to deliver when triggered
    #[schemars(description = "Reminder message to deliver when triggered")]
    #[serde(default)]
    pub remind_message: Option<String>,

    /// Delay in seconds before reminder fires (time-based trigger)
    #[schemars(description = "Delay in seconds before reminder fires (time-based trigger)")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub remind_delay_secs: Option<i64>,

    /// Event type that triggers reminder. External durable conditions are
    /// `branch_contained_in` with `{\"commit\":\"<sha-or-ref>\",\"target_branch\":\"main\"}`
    /// and `tag_exists` with `{\"tag\":\"<tag>\"}`; both require
    /// `cross_session=true` and default to a seven-day TTL.
    #[schemars(
        description = "Event type that triggers reminder: 'task_completed', 'task_blocked', 'worker_idle', 'epic_completed', 'epic_split_decided', 'process_exit' (local factory session), 'branch_contained_in', 'tag_exists', or 'ci_completed'. The external conditions branch_contained_in, tag_exists and ci_completed require cross_session=true and a remind_filter (see remind_filter)."
    )]
    #[serde(default)]
    pub remind_event: Option<String>,

    /// JSON filter for event matching. GH #1207: each external event's
    /// required keys are published here, not learnt from rejections.
    #[schemars(
        description = "JSON filter for event matching. Task events match any event field, e.g. '{\"task_id\":\"cas-a1b2\"}' or '{\"worker\":\"worker-3\"}'. Required keys: process_exit {\"pid\":12345} (positive OS PID); epic_split_decided {\"split_id\":\"<split>\"}; branch_contained_in {\"commit\":\"<sha-or-ref>\",\"target_branch\":\"main\"} (commit aliases branch_tip/branch/sha; target_branch alias target); tag_exists {\"tag\":\"<tag>\"}; ci_completed {\"sha\":\"<full 40-character sha>\"} (optional workflow: use a file path or numeric ID for shared names). Other keys are refused."
    )]
    #[serde(default)]
    pub remind_filter: Option<String>,

    /// Reminder ID for cancel operations
    #[schemars(description = "Reminder ID for cancel operations")]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub remind_id: Option<i64>,

    /// Time-to-live in seconds for the reminder (default: 0 for task_completed/task_blocked with a task_id filter, 604800 for branch_contained_in/tag_exists/ci_completed, otherwise 3600; zero means no expiry)
    #[schemars(
        description = "Time-to-live in seconds before an undelivered reminder expires (default: 0 for task_completed/task_blocked with a task_id filter, 604800 for branch_contained_in/tag_exists/ci_completed, otherwise 3600; zero means no expiry). A time reminder's TTL counts from its due time, so any delay still fires; an event reminder's counts from creation."
    )]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub remind_ttl_secs: Option<i64>,

    /// Explicitly keep a reminder across its creator's session end and a
    /// linked task close. Delivery includes origin, creation-time, and task
    /// status context.
    #[schemars(
        description = "Explicitly keep a reminder across creator session end and linked task close (default false). Deliveries include origin-session, created-at, and linked-task status context."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub cross_session: Option<bool>,

    // ========== Worktree Fields ==========
    /// Show all worktrees including removed/merged (for worktree_list)
    #[schemars(description = "Show all worktrees including removed/merged")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub all: Option<bool>,

    /// Worktree or server lifecycle status filter.
    #[schemars(
        description = "worktree_list: 'active', 'merged', 'abandoned', 'conflict', 'removed'. server_list: 'running' (default), 'stopped', 'dead', 'unverified', or 'all' (includes history)"
    )]
    #[serde(default)]
    pub status: Option<String>,

    /// Server owner filter.
    #[schemars(description = "server_list: exact owner worker name or registered agent ID")]
    #[serde(default)]
    pub owner: Option<String>,

    /// Show only orphaned worktrees (for worktree_list)
    #[schemars(description = "Show only orphaned worktrees")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub orphans: Option<bool>,

    /// Preview destructive cleanup; gc_cleanup still performs baseline metadata maintenance.
    #[schemars(
        description = "Preview destructive cleanup; gc_cleanup still performs baseline metadata maintenance and caches default to dry-run."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub dry_run: Option<bool>,

    /// Explicitly opt into deleting durable task artifacts.
    #[schemars(description = "gc_cleanup: opt-in; force=true dry_run=false; retention applies.")]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub artifacts: Option<bool>,

    /// gc_cleanup only: exact absolute retired worker or legacy unknown-owner target.
    /// Requires force=true, dry_run=false and the configured positive quiet window.
    #[schemars(description = "gc_cleanup: exact retired worker or unknown-owner target; force=true dry_run=false.")]
    #[serde(default)]
    pub reclaim_unknown_target: Option<String>,

    // ========== Server registry (cas-7c93, GH #87) ==========
    /// Shell command for `server_start`.
    #[schemars(
        description = "server_start: sh -c in cwd; stdout/stderr to a log. Use registered servers, not raw &."
    )]
    #[serde(default)]
    pub command: Option<String>,

    /// Working directory for `server_start`.
    #[schemars(
        description = "server_start working directory (default current)."
    )]
    #[serde(default)]
    pub cwd: Option<String>,

    /// Expected listening port for `server_start`.
    #[schemars(
        description = "server_start expected port (advisory)."
    )]
    #[serde(default, deserialize_with = "deser::option_i32")]
    pub port: Option<i32>,

    /// Whether a registered server outlives its worker.
    #[schemars(
        description = "server_start: true outlives worker teardown outside containment; false stays contained (default)."
    )]
    #[serde(default, deserialize_with = "deser::option_bool")]
    pub shared: Option<bool>,

    /// Exact revision for `candidate_request`.
    #[schemars(
        description = "candidate_request: full commit SHA."
    )]
    #[serde(default)]
    pub revision: Option<String>,

    // ========== Epic split between peer supervisors (cas-4736) ==========
    /// Children of the epic the caller takes.
    #[schemars(
        description = "epic_split: CSV child ids you claim now in Cloud, all or nothing. Optional for grants; mine/theirs cannot both be empty."
    )]
    #[serde(default)]
    pub mine: Option<String>,

    /// Children of the epic offered to the peer.
    #[schemars(
        description = "epic_split: CSV child ids offered to target, claimed on accept. Optional for requests; mine/theirs cannot both be empty."
    )]
    #[serde(default)]
    pub theirs: Option<String>,

    /// Answer to, or end of, an epic split.
    #[schemars(
        description = "epic_split id=<split>: accept (claim your share), reject (with reason), cancel (release own claims, notify peer), status (decision, decider, observed claims)."
    )]
    #[serde(default)]
    pub decision: Option<String>,

    /// Lifetime of an unanswered epic split proposal.
    #[schemars(
        description = "epic_split proposal TTL seconds (default 1800, max 86400)."
    )]
    #[serde(default, deserialize_with = "deser::option_i64")]
    pub ttl_secs: Option<i64>,
}

/// Request type for MCP proxy execute/search operations.
///
/// Used by both `mcp_search` (discover tools) and `mcp_execute` (call tools).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(title = "ExecuteRequest")]
pub struct ExecuteRequest {
    /// Dispatch or query text.
    ///
    /// For `mcp_execute`: a JSON dispatch object, a JSON array of them, or
    /// dot-call syntax (parsed by the proxy's `parse_dispatch`).
    /// For `mcp_search`: a keyword query, optionally `server:name`.
    #[schemars(
        description = "mcp_execute: a JSON dispatch {\"server\":\"github\",\"tool\":\"list_issues\",\"args\":{\"repo\":\"org/app\"}}, a JSON array of such objects for a batch, or dot-call syntax github.list_issues({\"repo\":\"org/app\"}). mcp_search: a keyword query matched against tool names and descriptions; 'server:name' filters by server."
    )]
    pub code: String,

    /// Max response length in characters. Default: 40000.
    #[schemars(description = "Max response length in characters. Default: 40000.")]
    #[serde(default, deserialize_with = "deser::option_usize")]
    pub max_length: Option<usize>,
}

impl CoordinationRequest {
    /// Convert to AgentRequest, mapping agent_list→list, agent_cleanup→cleanup
    pub fn to_agent_request(&self, action: &str) -> super::AgentRequest {
        super::AgentRequest {
            action: action.to_string(),
            id: self.id.clone(),
            name: self.name.clone(),
            agent_type: self.agent_type.clone(),
            parent_id: self.parent_id.clone(),
            session_id: self.session_id.clone(),
            task_id: self.task_id.clone(),
            merge_request: self.merge_request,
            blocker: self.blocker,
            wake: self.wake,
            remind_delay_secs: self.remind_delay_secs,
            remind_message: self.remind_message.clone(),
            in_reply_to: self.in_reply_to,
            kind: self.kind.clone(),
            options: self.options.clone(),
            attachment: self.attachment.clone(),
            supersede_key: self.supersede_key.clone(),
            sticky: self.sticky,
            prompt: self.prompt.clone(),
            max_iterations: self.max_iterations,
            completion_promise: self.completion_promise.clone(),
            reason: self.reason.clone(),
            stale_threshold_secs: self.stale_threshold_secs,
            limit: self.limit,
            supervisor_id: self.supervisor_id.clone(),
            event_type: self.event_type.clone(),
            payload: self.payload.clone(),
            priority: self.priority.clone(),
            notification_id: self.notification_id,
            target: self.target.clone(),
            message: self.message.clone(),
            summary: self.summary.clone(),
            urgent: self.urgent,
        }
    }

    /// Convert to FactoryRequest
    pub fn to_factory_request(&self) -> super::FactoryRequest {
        super::FactoryRequest {
            action: self.action.clone(),
            json: self.json,
            full: self.full,
            detail: self.detail,
            id: self.id.clone(),
            name: self.name.clone(),
            count: self.count,
            limit: self.limit,
            offset: self.offset,
            summary: self.summary_mode,
            worker_names: self.worker_names.clone().or_else(|| {
                (self.action == "shutdown_workers")
                    .then(|| self.target.clone())
                    .flatten()
            }),
            task_id: self.task_id.clone(),
            task_ids: self.task_ids.clone(),
            expected_generation: self.expected_generation,
            status: self.status.clone(),
            owner: self.owner.clone(),
            delivery_mode: self.delivery_mode.clone(),
            target: self.target.clone().or_else(|| {
                matches!(self.action.as_str(), "hold_worker" | "release_worker")
                    .then(|| self.worker_names.clone())
                    .flatten()
            }),
            message: self.message.clone(),
            force: self.force,
            reason: self.reason.clone(),
            dry_run: self.dry_run,
            artifacts: self.artifacts,
            reclaim_unknown_target: self.reclaim_unknown_target.clone(),
            clear: self.clear,
            branch: self.branch.clone(),
            older_than_secs: self.older_than_secs,
            isolate: self.isolate,
            spawn_brief: self.spawn_brief.clone(),
            class_audit: self.class_audit.clone(),
            remind_message: self.remind_message.clone(),
            remind_delay_secs: self.remind_delay_secs,
            remind_event: self.remind_event.clone(),
            remind_filter: self.remind_filter.clone(),
            remind_id: self.remind_id,
            remind_ttl_secs: self.remind_ttl_secs,
            cross_session: self.cross_session,
            lane: self.lane.clone(),
            cli: self.cli.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            config_dir: self.config_dir.clone(),
            workers: self.workers.clone(),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            port: self.port,
            shared: self.shared,
            revision: self.revision.clone(),
            mine: self.mine.clone(),
            theirs: self.theirs.clone(),
            decision: self.decision.clone(),
            ttl_secs: self.ttl_secs,
        }
    }
}
