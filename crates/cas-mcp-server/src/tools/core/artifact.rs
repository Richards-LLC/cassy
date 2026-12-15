//! MCP handlers for published artifacts (cassy#910).
//!
//! The harness-agnostic half of the feature: a worker on Claude, Codex or Grok
//! calls `artifact` with `action=publish` and a local path, and the runtime
//! does the rest. Nothing here ever hands a harness a digest to compute, a
//! size to check, or an upload URL to hold — those are exactly the steps an
//! agent would get subtly wrong, so they live in [`crate::artifacts`].
//!
//! These handlers are deliberately thin: the CLI at `cas artifact …` and this
//! tool call the same `publish`/store functions.

use crate::mcp::tools::core::imports::*;

use cas_mcp::ArtifactRequest;
use cas_store::{PublishedArtifact, SqliteArtifactStore};
use std::path::PathBuf;

use crate::artifacts::{
    PublishContext, PublishOutcome, StorageDisposition, cloud::ArtifactUploadClient,
    paths::PublishRoots, publish,
};

// Match the CLI artifact listing, including decimal units and revoked status.
fn human_size(bytes: u64) -> String {
    const KB: u64 = 1_000;
    const MB: u64 = 1_000_000;
    const GB: u64 = 1_000_000_000;
    match bytes {
        bytes if bytes < KB => format!("{bytes} B"),
        bytes if bytes < MB => format!("{} KB", bytes.div_ceil(KB)),
        bytes if bytes < GB => format!("{:.1} MB", bytes as f64 / MB as f64),
        bytes => format!("{:.1} GB", bytes as f64 / GB as f64),
    }
}

fn render_artifact_line(artifact: &PublishedArtifact) -> String {
    format!(
        "{} - {} - {} [{}]",
        artifact.name,
        human_size(artifact.size_bytes),
        artifact.id,
        artifact.access_status()
    )
}

impl CasCore {
    /// Shared CLI/MCP authority boundary. No role environment override is accepted.
    pub(crate) fn revoke_artifact(&self, id: &str, reason: &str) -> Result<crate::artifacts::RevokeOutcome, McpError> {
        let actor = self.resolve_live_supervisor_authority().map_err(|error| {
            use super::task::lifecycle::close_ops::SupervisorAuthorityError;
            let (stage, cause) = match error {
                SupervisorAuthorityError::Identity(error) => ("identity", error),
                SupervisorAuthorityError::Store(error) | SupervisorAuthorityError::StoreBusy(error) => ("store", error),
                SupervisorAuthorityError::NotRegistered { caller_id, error } =>
                    ("registration", format!("caller {caller_id} is not registered: {error}")),
                SupervisorAuthorityError::NotLive(caller) =>
                    ("liveness", format!("caller {} has role {} and status {}", caller.id, caller.role, caller.status)),
            };
            McpError {
                code: ErrorCode::INVALID_REQUEST,
                message: crate::gates::tag("H-45", format!("Artifact revocation requires a live registered supervisor ({stage}): {cause}")).into(),
                data: Some(serde_json::json!({
                    "rule_id": "artifact_revoke_supervisor_only", "authority_stage": stage,
                })),
            }
        })?;
        let id = id.trim();
        let reason = reason.trim();
        if id.is_empty() || reason.is_empty() {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, "artifact revoke requires id and a non-empty reason"));
        }
        let store = self.open_artifact_store()?;
        if store.get(id).map_err(internal)?.is_none() {
            // Import only portable metadata; revocation never opens the object's bytes.
            let metadata = crate::artifacts::lookup_metadata(&self.cas_root, None, id).map_err(metadata_error)?;
            crate::artifacts::proof::validate(&metadata, &metadata.task_id).map_err(metadata_error)?;
            store.record_local(&cas_store::NewArtifact {
                id: metadata.id.clone(), task_id: metadata.task_id, name: metadata.name,
                mime: metadata.mime, size_bytes: metadata.size_bytes, sha256: metadata.sha256,
            }).map_err(internal)?;
            if let Some(cloud_id) = metadata.cloud_artifact_id {
                store.mark_uploaded(id, &cloud_id).map_err(internal)?;
                store.mark_committed(id, None).map_err(internal)?;
            }
        }
        crate::artifacts::revoke(&store, upload_client(&self.cas_root).as_ref(), id, &actor.id, reason)
            .map_err(metadata_error)
    }

    pub async fn artifact_revoke(&self, Parameters(req): Parameters<ArtifactRequest>) -> Result<CallToolResult, McpError> {
        let id = req.id.unwrap_or_default();
        let reason = req.reason.unwrap_or_default();
        let core = self.clone();
        let outcome = tokio::task::spawn_blocking(move || core.revoke_artifact(&id, &reason))
            .await.map_err(internal)??;
        let mut result = if outcome.cloud_state == "pending" {
            Self::tool_error(outcome.summary())
        } else {
            Self::success(outcome.summary())
        };
        result.structured_content = Some(serde_json::to_value(&outcome).map_err(internal)?);
        Ok(result)
    }

    fn open_artifact_store(&self) -> Result<SqliteArtifactStore, McpError> {
        SqliteArtifactStore::open(&self.cas_root).map_err(|error| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open artifact store: {error}")),
            data: None,
        })
    }

    /// Publish a local file. The response names the record id first, because
    /// that is the only part a caller carries forward.
    pub async fn artifact_publish(
        &self,
        Parameters(req): Parameters<ArtifactRequest>,
    ) -> Result<CallToolResult, McpError> {
        let task_id = required(&req.task_id, "artifact publish requires 'task_id'")?;
        let path = required(&req.path, "artifact publish requires 'path'")?;

        if req.note_type.is_some() && req.notes.is_none() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "note_type requires notes",
            ));
        }
        if let Some(note) = &req.notes {
            if note.trim().is_empty() {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "proof notes must not be empty",
                ));
            }
            self.open_task_store()?.get(&task_id).map_err(internal)?;
        }
        let store = self.open_artifact_store()?;
        let config = crate::config::Config::load(&self.cas_root).unwrap_or_default();
        let artifacts_root = crate::config::resolved_factory_artifacts_root(
            config.factory().artifacts_root.as_deref(),
        );
        let context = PublishContext {
            store: &store,
            roots: PublishRoots::new(&self.cas_root, &artifacts_root, &task_id),
            task_id: task_id.clone(),
            cloud: upload_client(&self.cas_root),
        };

        let outcome = publish(&context, &PathBuf::from(&path)).map_err(|error| {
            // A refused path or an oversized file is the caller's mistake to
            // fix, not an internal fault; the message already says what to do.
            Self::error(ErrorCode::INVALID_PARAMS, error.to_string())
        })?;

        let mut rendered = render_publish(&outcome);
        if let Some(note) = req.notes {
            // Cloud answering task_not_found (host-only or no-code task it never
            // synced) keeps the note on this machine; any other uncommitted
            // outcome still refuses, since no peer could fetch the log.
            let local_only = !outcome.disposition.is_committed();
            if local_only && !outcome.cloud_task_missing {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "{rendered}\nProof note was not attached: the log must commit to Cloud before another machine can fetch it. Publish again after resolving the storage outcome."
                    ),
                ));
            }
            let receipt = if local_only {
                format!("{note} {} (local-only)", outcome.artifact.id)
            } else {
                format!("{note} {}", outcome.artifact.id)
            };
            self.cas_task_notes(Parameters(crate::mcp::tools::TaskNotesRequest {
                id: task_id,
                note: receipt,
                note_type: req.note_type.unwrap_or_else(|| "platform_proof".into()),
                supervisor_override: None,
                reason: None,
            }))
            .await
            .map_err(|error| {
                Self::error(
                    error.code,
                    format!(
                        "Recorded {}; proof note was not attached: {}",
                        outcome.artifact.id, error.message
                    ),
                )
            })?;
            rendered.push_str(if local_only {
                "\nProof note attached locally only: Cloud has no copy of this task, so another machine cannot fetch the log.\n"
            } else {
                "\nProof note attached with portable artifact reference.\n"
            });
        }
        Ok(Self::success(rendered))
    }

    pub async fn artifact_fetch(
        &self,
        Parameters(req): Parameters<ArtifactRequest>,
    ) -> Result<CallToolResult, McpError> {
        let task_id = required(&req.task_id, "artifact fetch requires 'task_id'")?;
        let id = required(&req.id, "artifact fetch requires 'id'")?;
        let root = self.cas_root.clone();
        let (artifact, path) = tokio::task::spawn_blocking(move || {
            crate::artifacts::proof::fetch_task(&root, &task_id, &id)
        })
        .await
        .map_err(internal)?
        .map_err(metadata_error)?;
        Ok(Self::success(format!(
            "Fetched {}\npath: {}\nsha256: {}\nsize_bytes: {}",
            artifact.id,
            path.display(),
            artifact.sha256,
            artifact.size_bytes
        )))
    }

    pub async fn artifact_show(
        &self,
        Parameters(req): Parameters<ArtifactRequest>,
    ) -> Result<CallToolResult, McpError> {
        let id = required(&req.id, "artifact show requires 'id'")?;
        let artifact = crate::artifacts::lookup_metadata(&self.cas_root, None, &id)
            .map_err(metadata_error)?;
        Ok(Self::success(render_detail(&artifact)))
    }

    pub async fn artifact_list(
        &self,
        Parameters(req): Parameters<ArtifactRequest>,
    ) -> Result<CallToolResult, McpError> {
        let task_id = required(&req.task_id, "artifact list requires 'task_id'")?;
        let listing = crate::artifacts::proof::list_task_metadata(&self.cas_root, &task_id)
            .map_err(metadata_error)?;
        let mut out = format!("Partial artifact inventory for {task_id} ({})\nLocal records and synced publication references; Cloud inventory not checked.\n\n", listing.artifacts.len());
        if listing.artifacts.is_empty() {
            out.push_str("No locally known records. Sync this receiver or fetch a known artifact ID.\n");
        }
        for artifact in &listing.artifacts {
            out.push_str(&format!("- {}\n", render_artifact_line(artifact)));
        }
        for warning in &listing.warnings { out.push_str(&format!("Warning: {warning}\n")); }
        let mut result = Self::success(out);
        result.structured_content = Some(serde_json::to_value(&listing).map_err(internal)?);
        Ok(result)
    }
}

fn required(value: &Option<String>, message: &str) -> Result<String, McpError> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| CasCore::error(ErrorCode::INVALID_PARAMS, message.to_string()))
}

fn internal(error: impl std::fmt::Display) -> McpError {
    CasCore::error(ErrorCode::INTERNAL_ERROR, error.to_string())
}

fn metadata_error(error: anyhow::Error) -> McpError {
    if let Some(revoked) = error.downcast_ref::<crate::artifacts::ArtifactRevoked>() {
        return McpError {
            code: ErrorCode::INVALID_REQUEST,
            message: error.to_string().into(),
            data: Some(serde_json::json!({"state": "artifact_revoked", "artifact_id": revoked.artifact_id})),
        };
    }
    if let Some(missing) = error.downcast_ref::<crate::artifacts::MetadataUnavailable>() {
        return McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(error.to_string()),
            data: Some(serde_json::json!({
                "state": "metadata_unavailable",
                "artifact_id": missing.artifact_id,
                "task_id": missing.task_id,
            })),
        };
    }
    internal(error)
}

/// Build the upload client, or `None` when this installation has no cloud
/// credentials — a supported state, reported in the response rather than
/// failing the call.
fn upload_client(cas_root: &std::path::Path) -> Option<ArtifactUploadClient> {
    crate::artifacts::cloud_client(cas_root)
}

fn render_publish(outcome: &PublishOutcome) -> String {
    let artifact = &outcome.artifact;
    let verdict = if outcome.disposition.qa_portability_error().is_some() { "QA bundle not portable" } else if outcome.disposition.is_committed() { "Published" } else { "Local-only artifact" };
    let mut out = format!(
        "{verdict} {}\n\nartifact_id: {}\nname: {}\nmime: {}\nsize_bytes: {}\nsha256: {}\nstatus: {}\nstorage: {}\nmetadata_state: {}\n",
        artifact.id,
        artifact.id,
        artifact.name,
        artifact.mime,
        artifact.size_bytes,
        artifact.sha256,
        artifact.access_status(),
        outcome.disposition.summary(),
        outcome.disposition.metadata_state(),
    );
    if let Some(url) = &artifact.cloud_url {
        out.push_str(&format!("cloud_url: {url}\n"));
    }
    if let StorageDisposition::UploadFailed { reason } = outcome.disposition.storage_disposition() {
        out.push_str(&format!(
            "\nThe record is usable; the upload is not.\n{reason}\n"
        ));
    }
    if let StorageDisposition::CommittedMetadataUnavailable { reason } = outcome.disposition.storage_disposition() {
        out.push_str(&format!("\nCloud committed the bytes, but the task reference was not recorded.\n{reason}\n"));
    }
    if let Some(warning) = outcome.commander_preview_warning() {
        out.push_str(&format!("\n{warning}\n"));
    }
    out
}

fn render_detail(artifact: &PublishedArtifact) -> String {
    let mut out = format!(
        "{}\n\ntask_id: {}\nname: {}\nmime: {}\nsize_bytes: {}\nsha256: {}\nstatus: {}\ncreated_at: {}\n",
        artifact.id,
        artifact.task_id,
        artifact.name,
        artifact.mime,
        artifact.size_bytes,
        artifact.sha256,
        artifact.access_status(),
        artifact.created_at,
    );
    if let Some(cloud_id) = &artifact.cloud_artifact_id {
        out.push_str(&format!("cloud_artifact_id: {cloud_id}\n"));
    }
    if let Some(revocation) = &artifact.revocation {
        out.push_str(&format!("revocation: {}\n", serde_json::to_string(revocation).unwrap_or_default()));
        if artifact.cloud_artifact_id.is_some() && revocation.cloud_revoked_at.is_none() {
            out.push_str("cloud revocation pending: bytes may still be retrievable\n");
        }
        return out;
    }
    if let Some(url) = &artifact.cloud_url {
        out.push_str(&format!("cloud_url: {url}\n"));
    }
    if let Some(permalink) = &artifact.slack_permalink {
        out.push_str(&format!("slack_permalink: {permalink}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::PublishDisposition;

    fn artifact() -> PublishedArtifact {
        PublishedArtifact {
            id: "art-7f3a9c21".to_string(),
            task_id: "cas-b72a".to_string(),
            name: "brief.pdf".to_string(),
            mime: "application/pdf".to_string(),
            size_bytes: 812_345,
            sha256: "b".repeat(64),
            cloud_artifact_id: None,
            status: "local".to_string(),
            cloud_url: None,
            slack_permalink: None,
            created_at: "2026-09-18T20:00:00Z".to_string(),
            revocation: None,
        }
    }

    #[tokio::test]
    async fn artifact_revoke_supervisor_tombstone_cas_6d35() {
        use crate::test_env_guard::TestEnvGuard;
        use crate::mcp::tools::service::CasService;
        use cas_store::{AgentStore, NewArtifact};
        use cas_types::{Agent, AgentRole, AgentStatus};
        let mut env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let file = temp.path().join("harmless.txt");
        std::fs::write(&file, "disposable evidence only\n").unwrap();
        let (sha256, size_bytes) = crate::artifacts::digest_file(&file).unwrap();
        let store = SqliteArtifactStore::open(&root).unwrap();
        for id in ["art-6d35", "art-6d36", "art-6d37", "art-6d38"] {
            store.record_local(&NewArtifact {
                id: id.into(), task_id: "cas-6d35".into(), name: "harmless.txt".into(),
                mime: "text/plain".into(), size_bytes, sha256: sha256.clone(),
            }).unwrap();
        }
        store.mark_uploaded("art-6d37", "cloud-uploaded").unwrap();
        store.mark_uploaded("art-6d38", "cloud-committed").unwrap();
        store.mark_committed("art-6d38", None).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        agents.register(&Agent::new_with_role(
            "revoke-supervisor".into(), "supervisor".into(), AgentRole::Supervisor,
        )).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("revoke-supervisor".into());
        let service = CasService::new(core, None);
        let reason = "Disposable fixture cleanup";
        let request = serde_json::json!({"action":"revoke", "id":"art-6d35", "reason":reason});
        let response = service.artifact(Parameters(serde_json::from_value(request).unwrap()))
            .await.expect("registered supervisor can revoke a disposable artifact");
        let data = response.structured_content.unwrap();
        assert_eq!(data["local_state"], "revoked");
        assert_eq!(data["cloud_state"], "not_applicable");
        let first = serde_json::to_value(store.get("art-6d35").unwrap().unwrap()).unwrap();
        assert_eq!(first["revocation"]["actor_id"], "revoke-supervisor");
        assert_eq!(first["revocation"]["reason"], reason);
        let retry = serde_json::json!({"action":"revoke", "id":"art-6d35", "reason":"Retry cleanup"});
        service.artifact(Parameters(serde_json::from_value(retry).unwrap())).await.unwrap();
        let repeated = serde_json::to_value(store.get("art-6d35").unwrap().unwrap()).unwrap();
        assert_eq!(repeated["revocation"], first["revocation"]);
        let fetch = serde_json::json!({"action":"fetch", "id":"art-6d35", "task_id":"cas-6d35"});
        let error = service.artifact(Parameters(serde_json::from_value(fetch).unwrap())).await.unwrap_err();
        assert_eq!(error.data.unwrap()["state"], "artifact_revoked");
        env.set("CAS_AGENT_ROLE", "supervisor");
        for (id, role, status) in [
            ("worker", AgentRole::Worker, AgentStatus::Active),
            ("retired-supervisor", AgentRole::Supervisor, AgentStatus::Shutdown),
        ] {
            let mut agent = Agent::new_with_role(id.into(), id.into(), role);
            agent.status = status;
            agents.register(&agent).unwrap();
            let caller = CasCore::with_daemon(root.clone(), None, None);
            caller.set_agent_id_for_testing(id.into());
            let unauthorized = CasService::new(caller, None);
            for artifact_id in ["art-6d35", "art-6d36", "art-6d37", "art-6d38"] {
                let before = store.get(artifact_id).unwrap().unwrap();
                let request = serde_json::json!({"action":"revoke", "id":artifact_id, "reason":reason});
                let error = unauthorized.artifact(Parameters(serde_json::from_value(request).unwrap()))
                    .await.unwrap_err();
                let data = error.data.unwrap();
                assert_eq!(data["rule_id"], "artifact_revoke_supervisor_only");
                assert_eq!(data["authority_stage"], "liveness");
                assert_eq!(store.get(artifact_id).unwrap().unwrap(), before);
            }
        }
        let anonymous = CasService::new(CasCore::with_daemon(root.clone(), None, None), None);
        for artifact_id in ["art-6d35", "art-6d36", "art-6d37", "art-6d38"] {
            let before = store.get(artifact_id).unwrap().unwrap();
            let request = serde_json::json!({"action":"revoke", "id":artifact_id, "reason":reason});
            let error = anonymous.artifact(Parameters(serde_json::from_value(request).unwrap())).await.unwrap_err();
            let data = error.data.unwrap();
            assert_eq!(data["rule_id"], "artifact_revoke_supervisor_only");
            assert_eq!(data["authority_stage"], "identity");
            assert_eq!(store.get(artifact_id).unwrap().unwrap(), before);
        }
        for artifact_id in ["art-6d36", "art-6d37", "art-6d38"] {
            let request = serde_json::json!({"action":"revoke", "id":artifact_id, "reason":reason});
            let response = service.artifact(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
            let expected = if artifact_id == "art-6d36" { "not_applicable" } else { "pending" };
            assert_eq!(response.is_error, Some(expected == "pending"));
            let data = response.structured_content.unwrap();
            assert_eq!(data["local_state"], "revoked");
            assert_eq!(data["cloud_state"], expected);
        }
    }

    #[test]
    fn the_publish_response_leads_with_the_id_a_caller_carries_forward() {
        let outcome = PublishOutcome {
            artifact: artifact(),
            disposition: PublishDisposition::NotLoggedIn,
            source: PathBuf::from("/tmp/brief.pdf"),
            cloud_task_missing: false,
            commander_preview_source_recorded: false,
        };
        let rendered = render_publish(&outcome);
        assert!(rendered.contains(&outcome.artifact.id), "{rendered}");

        assert!(rendered.contains(&outcome.artifact.sha256), "{rendered}");
    }

    #[test]
    fn an_upload_failure_is_reported_without_losing_the_record() {
        let outcome = PublishOutcome {
            artifact: artifact(),
            disposition: PublishDisposition::UploadFailed {
                reason: "artifact upload failed: the object store answered 403".to_string(),
            },
            source: PathBuf::from("/tmp/brief.pdf"),
            cloud_task_missing: false,
            commander_preview_source_recorded: false,
        };
        let rendered = render_publish(&outcome);
        assert!(rendered.contains("art-7f3a9c21"), "{rendered}");

        assert!(rendered.contains("403"), "{rendered}");
    }

    #[test]
    fn a_committed_artifact_reports_its_durable_location() {
        let mut committed = artifact();
        committed.status = "committed".to_string();
        committed.cloud_artifact_id = Some("cloud-42".to_string());
        committed.cloud_url = Some("https://cloud.example/a/cloud-42".to_string());
        let detail = render_detail(&committed);
        assert!(detail.contains("cloud-42"), "{detail}");
        assert!(detail.contains("https://cloud.example/a/cloud-42"), "{detail}");
    }

    #[test]
    fn a_missing_required_field_names_the_field() {
        let error = required(&None, "artifact publish requires 'task_id'").unwrap_err();
        assert!(error.message.contains("task_id"), "{}", error.message);
        assert!(
            required(&Some("  ".to_string()), "m").is_err(),
            "blank is missing"
        );
        assert_eq!(required(&Some(" x ".to_string()), "m").unwrap(), "x");
    }
}
