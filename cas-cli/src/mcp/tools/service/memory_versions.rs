use std::sync::Arc;

use cas_store::{MemorySyncState, StoredMemoryRevision};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::imports::*;
use crate::cloud::{
    CloudConfig, CloudSyncer, CloudSyncerConfig, MemoryChange, MemoryMutation,
    MemoryMutationOutcome, SyncQueue, VersionedMemorySync,
};
use crate::cloud::CloudSyncerExt;
use crate::error::CasError;

impl CasService {
    pub(super) async fn memory_replace(
        &self,
        req: MemoryRequest,
    ) -> Result<CallToolResult, McpError> {
        validate_scope(&req)?;
        if req.author_id.is_some() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "replace uses the signed-in author",
            ));
        }
        let id = req.id.ok_or_else(|| self.missing_id("memory", "replace"))?;
        let content = required(req.content, "content", "replace")?;
        let revision = required(req.expected_revision, "expected_revision", "replace")?;
        let mutation_id = required(req.client_mutation_id, "client_mutation_id", "replace")?;
        if let Some(found) = crate::memory_secrets::find(req.title.as_deref(), Some(&content)) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::memory_secrets::refusal(&found, "changed"),
            ));
        }
        if req
            .change_reason
            .as_deref()
            .and_then(crate::qa_evidence::first_secret)
            .is_some()
        {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "change_reason contains a credential",
            ));
        }
        let valid_from = req
            .valid_from
            .map(|time| timestamp(&time, "valid_from"))
            .transpose()?;
        let valid_until = req
            .valid_until
            .map(|time| timestamp(&time, "valid_until"))
            .transpose()?;
        let mut data = serde_json::Map::new();
        data.insert("content".into(), json!(content));
        if let Some(title) = req.title {
            data.insert("title".into(), json!(title));
        }
        if let Some(tags) = req.tags {
            let tags: Vec<_> = tags
                .split(',')
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .collect();
            data.insert("tags".into(), json!(tags));
        }
        if let Some(importance) = req.importance {
            data.insert("importance".into(), json!(importance.clamp(0.0, 1.0)));
        }
        let mutation = MemoryMutation {
            id: id.clone(),
            revision: revision.clone(),
            client_mutation_id: mutation_id,
            change: MemoryChange::Replace {
                data,
                valid_from,
                valid_until,
                change_reason: req.change_reason,
                source_ids: req.source_ids.unwrap_or_default(),
            },
        };
        let result = self
            .with_protected_memory(req.team_id, move |memory, state| {
                memory.submit(state, mutation)
            })
            .await?;
        Ok(match result {
            MemoryMutationOutcome::Accepted {
                mutation_id,
                revision,
            } => CallToolResult::structured(
                json!({"id": id, "revision": revision, "client_mutation_id": mutation_id}),
            ),
            MemoryMutationOutcome::Conflict {
                mutation_id,
                current_revision,
            } => CallToolResult::structured_error(json!({
                "error": "revision_conflict", "id": id, "expected_revision": revision,
                "current_revision": current_revision, "client_mutation_id": mutation_id
            })),
            MemoryMutationOutcome::Rejected { mutation_id, code } => {
                CallToolResult::structured_error(
                    json!({"error": code, "id": id, "client_mutation_id": mutation_id}),
                )
            }
        })
    }

    pub(super) async fn memory_history(
        &self,
        req: MemoryRequest,
    ) -> Result<CallToolResult, McpError> {
        validate_scope(&req)?;
        let id = req.id.ok_or_else(|| self.missing_id("memory", "history"))?;
        let lookup_id = id.clone();
        let limit = req.limit.unwrap_or(10);
        let revisions = self
            .with_protected_memory(req.team_id, move |memory, state| {
                memory.read_revisions(state, &lookup_id, req.author_id.as_deref(), None, limit)
            })
            .await?;
        Ok(CallToolResult::structured(json!({
            "id": id, "revisions": revisions.into_iter().map(revision_json).collect::<Vec<_>>()
        })))
    }

    pub(super) async fn memory_as_of(
        &self,
        req: MemoryRequest,
    ) -> Result<CallToolResult, McpError> {
        validate_scope(&req)?;
        let id = req.id.ok_or_else(|| self.missing_id("memory", "as_of"))?;
        let at = timestamp(&required(req.as_of, "as_of", "as_of")?, "as_of")?;
        let lookup_id = id.clone();
        let revisions = self
            .with_protected_memory(req.team_id, move |memory, state| {
                memory.read_revisions(state, &lookup_id, req.author_id.as_deref(), Some(at), 1)
            })
            .await?;
        Ok(CallToolResult::structured(json!({
            "id": id, "as_of": at, "revision": revisions.into_iter().next().map(revision_json)
        })))
    }

    async fn with_protected_memory<T: Send + 'static>(
        &self,
        team_id: Option<String>,
        operation: impl FnOnce(&VersionedMemorySync<'_>, MemorySyncState) -> Result<T, CasError>
        + Send
        + 'static,
    ) -> Result<T, McpError> {
        let root = self.inner.cas_root.clone();
        if crate::mcp::qa_sandbox(&root)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            .is_some()
        {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                "Cloud memory is disabled in a QA sandbox",
            ));
        }
        tokio::task::spawn_blocking(move || {
            let config = CloudConfig::load_from_cas_dir(&root)?;
            let queue = Arc::new(SyncQueue::open_read_only(&root)?);
            let syncer = CloudSyncer::new(queue, config, CloudSyncerConfig::default());
            let (memory, state) = syncer.authenticated_memory(team_id.as_deref())?;
            operation(&memory, state)
        })
        .await
        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))
    }
}

fn validate_scope(req: &MemoryRequest) -> Result<(), McpError> {
    if req.scope.as_deref().is_some_and(|scope| scope != "project") || req.personal == Some(true) {
        return Err(CasService::error(
            ErrorCode::INVALID_PARAMS,
            "Versioned decisions require a Cloud project scope",
        ));
    }
    Ok(())
}

fn required(value: Option<String>, field: &str, action: &str) -> Result<String, McpError> {
    value
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            CasService::error(
                ErrorCode::INVALID_PARAMS,
                format!("{field} required for {action}"),
            )
        })
}

fn timestamp(time: &str, field: &str) -> Result<DateTime<Utc>, McpError> {
    DateTime::parse_from_rfc3339(time)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| {
            CasService::error(
                ErrorCode::INVALID_PARAMS,
                format!("{field} must be RFC3339"),
            )
        })
}

fn revision_json(revision: StoredMemoryRevision) -> Value {
    let snapshot = revision.snapshot;
    let source_status = if snapshot.source_ids.is_empty() {
        "unknown"
    } else {
        "references"
    };
    json!({
        "revision": snapshot.revision,
        "supersedes_revision": snapshot.supersedes_revision,
        "author_id": snapshot.author_id,
        "recorded_at": snapshot.recorded_at,
        "valid_from": snapshot.valid_from,
        "valid_until": snapshot.valid_until,
        "effective_until": revision.effective_until,
        "change_reason": snapshot.change_reason,
        "source_ids": snapshot.source_ids,
        "source_status": source_status,
        "content": snapshot.data.get("content"),
        "title": snapshot.data.get("title"),
        "tags": snapshot.data.get("tags"),
        "importance": snapshot.data.get("importance"),
    })
}
