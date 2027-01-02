use crate::tools::core::imports::*;
pub use cas_notices::holds::note_notification_ids;

/// Decision notes a live supervisor recorded on this task, oldest first. The
/// notes tool stamps their body on the event, so a worker cannot author one.
pub fn supervisor_decisions(cas_root: &std::path::Path, task_id: &str) -> Vec<String> {
    use cas_types::{EventEntityType, EventType};
    let Ok(events) = crate::store::open_event_store(cas_root)
        .and_then(|store| Ok(store.list_for_entity(EventEntityType::Task, task_id, 10_000)?))
    else {
        return Vec::new();
    };
    let mut decisions: Vec<_> = events.into_iter()
        .filter(|event| event.event_type == EventType::TaskNoteAdded)
        .filter_map(|event| {
            let note = event.metadata.as_ref()?.get("supervisor_decision")?.as_str()?.to_string();
            Some((event.id, note))
        })
        .collect();
    decisions.sort();
    decisions.into_iter().map(|(_, note)| note).collect()
}

fn record_platform_proof(
    store: &dyn cas_store::TaskStore,
    task_id: &str,
    receipt: &str,
) -> cas_store::Result<()> {
    for attempt in 0..3 {
        let latest = store.get(task_id)?;
        let mut next = latest.clone();
        next.deliverables.platform_proofs.push(receipt.to_string());
        match store.update_if_current(&next, &latest) {
            Err(cas_store::StoreError::Other(_)) if attempt < 2 => {}
            result => return result.map(drop),
        }
    }
    unreachable!("the final attempt returns its result")
}

/// GH #2309: ordinary blocks, newest first, a compaction leaves in place.
const COMPACT_KEEP_NEWEST: usize = 20;

fn is_lifecycle_audit(block: &str) -> bool {
    use super::audit::{
        CANCELLED, CLOSED, MERGE_RECOVERY, PARKED, PROOF_SCOPE_FIX, REOPENED, RESET,
        REVIEW_SCOPE_RESET, UNBLOCKED,
    };
    crate::cloud::syncer::pull::lifecycle_audit_note(block).is_some_and(|(_, event)| {
        [REOPENED, REVIEW_SCOPE_RESET, UNBLOCKED, PROOF_SCOPE_FIX, MERGE_RECOVERY, CANCELLED, RESET, PARKED, CLOSED, cas_store::REQUEST_CHANGES_AUDIT_PREFIX]
            .iter()
            .any(|prefix| event.starts_with(prefix))
    })
}

/// Move the older ordinary note blocks into an archive file and replace them
/// with one retained record that every peer honors when it merges notes.
/// Proof, lifecycle, earlier compaction records, the newest evidence summary
/// and the newest blocks stay. A note appended meanwhile is never touched.
pub fn compact_task_notes(
    store: &dyn cas_store::TaskStore,
    archive_dir: &std::path::Path,
    task_id: &str,
) -> anyhow::Result<String> {
    use cas_store::task_note_markers as markers;
    use sha2::{Digest, Sha256};
    let task = store.get(task_id)?;
    let blocks = markers::note_blocks(&task.notes);
    let newest_evidence = blocks.iter().rposition(|block| markers::is_evidence_sync_block(block));
    let ordinary = blocks
        .iter()
        .enumerate()
        .filter(|(index, block)| {
            Some(*index) != newest_evidence
                && !block.lines().any(markers::is_reserved_line)
                && !markers::is_compaction_note(block)
                && !markers::is_gate_snapshot(block)
                && !is_lifecycle_audit(block)
        })
        .map(|(_, block)| *block)
        .collect::<Vec<_>>();
    let archived = &ordinary[..ordinary.len().saturating_sub(COMPACT_KEEP_NEWEST)];
    anyhow::ensure!(!archived.is_empty(), "nothing to compact for task {task_id}");
    let body = archived.join("\n\n");
    let sha256 = format!("{:x}", Sha256::digest(body.as_bytes()));
    std::fs::create_dir_all(archive_dir)?;
    let path = archive_dir.join(format!("notes-archive-{}.md", &sha256[..12]));
    std::fs::write(&path, &body)?;
    let at = chrono::Utc::now().format("%Y-%m-%d %H:%M").to_string();
    let record = markers::compaction_note(&at, &sha256, &path.display().to_string(), archived);
    store.append_trusted_note(task_id, &record)?;
    Ok(format!(
        "Compacted {} note blocks of task {task_id}; archive {} sha256={sha256}",
        archived.len(),
        path.display()
    ))
}

impl CasCore {
    pub async fn cas_task_notes_read(
        &self,
        Parameters(req): Parameters<TaskNotesReadRequest>,
    ) -> Result<CallToolResult, McpError> {
        let task_store = self.open_task_store()?;
        let task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;

        let full = if task.notes.is_empty() {
            format!("No notes recorded for task {}", task.id)
        } else {
            format!(
                "Notes for task {}\n{}\n\n{}",
                task.id,
                "=".repeat(task.id.len() + 15),
                task.notes
            )
        };
        use super::query::{
            ReadClipping, TASK_PAGE_LIMIT, render_task_page, task_execution_state, task_read_state,
            task_read_target, task_show_notes,
        };
        if let Some(page) = render_task_page(&full, "notes", &req.read)? {
            return Ok(Self::success(page));
        }
        let target = task_read_target(task_store.as_ref(), &task)?;
        let state = task_execution_state(task_store.as_ref(), &task.id)?;
        let details = self.task_read_details(&task, target, state.as_ref(), false)?;
        let navigation = if task.acceptance_criteria.is_empty() {
            String::new()
        } else {
            format!(
                "\nAcceptance Criteria: task show id={} full=true (or offset=0 limit={TASK_PAGE_LIMIT})",
                task.id
            )
        };
        let mut clipping = ReadClipping::default();
        let summary = if task.notes.is_empty() {
            full
        } else {
            format!(
                "Notes for task {}\n{}",
                task.id,
                task_show_notes(&task.notes, &task.id, &mut clipping)
            )
        };
        Ok(Self::success(details.render(
            &task.id,
            "notes",
            &task_read_state(&task, None),
            &navigation,
            clipping.clipped,
            |_| summary,
        )))
    }

    // gate-audit[supervisor_override]: bypass G-131 Explicitly accepts an oversized decision/discovery note after supervisor authorization.
    // gate-audit[override_accepted]: selector Derived oversized-note waiver already authorized under G-131; final note response carries its tag.
    pub async fn cas_task_notes(
        &self,
        Parameters(req): Parameters<TaskNotesRequest>,
    ) -> Result<CallToolResult, McpError> {
        let task_store = self.open_task_store()?;

        let task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;

        if let Some(message) = super::caller_note_marker_rejection(&req.note) {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(message),
                data: None,
            });
        }

        let supervisor_override = req.supervisor_override.unwrap_or(false);
        let registered_supervisor = if supervisor_override {
            self.resolve_live_supervisor_authority().map_err(|error| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "SUPERVISOR OVERRIDE REJECTED: supervisor_override=true requires a live registered supervisor ({error:?})."
                )),
                data: None,
            })?;
            true
        } else {
            false
        };
        let outcome_kind = req.note_type.to_ascii_lowercase();
        let config = self.load_config();
        let validated = crate::tools::traffic_limits::validate_note_body(
            &req.note_type,
            &req.note,
            &config,
            &req.id,
            supervisor_override,
            registered_supervisor,
            req.reason.as_deref(),
        );
        // A worker's over-cap prose is kept whole as a file of its own task and
        // noted as a preview. Proof and measurement notes are parsed, so a cut
        // one would be a false record: those stay refused.
        let prose = matches!(
            outcome_kind.as_str(),
            "progress" | "blocker" | "decision" | "discovery" | "question"
        );
        let (override_accepted, recorded_note) = match validated {
            Ok(accepted) => (accepted, req.note.clone()),
            Err(refusal) if prose && !supervisor_override => {
                let caller = self.get_agent_id().ok()
                    .and_then(|id| self.open_agent_store().ok()?.get(&id).ok());
                let preview = crate::tools::traffic_limits::attach_worker_evidence(
                    &self.cas_root,
                    &config,
                    caller.as_ref(),
                    Some(&req.id),
                    &req.note,
                    &req.note,
                    crate::tools::traffic_limits::note_body_limit(&config),
                )
                .map_err(|reason| Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("{refusal} Nothing was recorded: {reason}."),
                ))?;
                (false, preview)
            }
            Err(refusal) => return Err(Self::error(ErrorCode::INVALID_PARAMS, refusal)),
        };

        if outcome_kind == "compact_notes" {
            self.resolve_live_supervisor_authority().map_err(|error| Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("NOTES COMPACTION REJECTED: only a live registered supervisor compacts task notes ({error:?})"),
            ))?;
            let config = self.load_config();
            let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
            let [archive_dir, _] = crate::config::factory_task_artifact_dirs(&self.cas_root, &base, &req.id);
            let summary = compact_task_notes(task_store.as_ref(), &archive_dir, &req.id)
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            crate::tools::service::mutation_receipt::task_terminal_committed(&req.id);
            return Ok(Self::success(summary));
        }
        if matches!(outcome_kind.as_str(), "model_eval_target" | "model_eval_receipt") {
            if outcome_kind == "model_eval_target" {
                self.resolve_live_supervisor_authority().map_err(|error| Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("MODEL EVAL TARGET REJECTED: only a live registered supervisor declares eval bars ({error:?})"),
                ))?;
            } else if self.resolve_live_supervisor_authority().is_err() {
                let agents = self.open_agent_store()?;
                let caller = agents.get(&self.get_agent_id()?)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                if !super::task_assignee_matches_agent(agents.as_ref(), task.assignee.as_deref(), &caller) {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS,
                        "MODEL EVAL RECEIPT REJECTED: only the task assignee or a live registered supervisor may record model evaluation proof"));
                }
            }
            let verdict = crate::model_eval::record_note(&self.cas_root, task_store.as_ref(), &req.id, &outcome_kind, &req.note)
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            crate::tools::service::mutation_receipt::task_terminal_committed(&req.id);
            if let Err(error) = self.record_task_note_activity(&req.id, &outcome_kind, &req.note, &req.note, None) {
                tracing::warn!(%error, "could not record model evaluation activity");
            }
            return Ok(Self::success(format!("Added {outcome_kind} note to task {}: {verdict}", req.id)));
        }
        if matches!(outcome_kind.as_str(), "outcome_target" | "outcome_receipt") {
            self.resolve_live_supervisor_authority().map_err(|error| Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("OUTCOME RECORD REJECTED: only a live registered supervisor records phase targets and measurements ({error:?})"),
            ))?;
            crate::phase_outcome::record_note(&self.cas_root, task_store.as_ref(), &req.id, &outcome_kind, &req.note)
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            crate::tools::service::mutation_receipt::task_terminal_committed(&req.id);
            if let Err(error) = self.record_task_note_activity(&req.id, &outcome_kind, &req.note, &req.note, None) {
                tracing::warn!(%error, "could not record phase outcome activity");
            }
            return Ok(Self::success(format!("Added {outcome_kind} note to task {}", req.id)));
        }

        let proof_note = matches!(
            req.note_type.to_ascii_lowercase().as_str(),
            "platform_proof" | "loaded_proof"
        );
        let base = crate::config::resolved_factory_artifacts_root(
            config.factory().artifacts_root.as_deref(),
        );
        let prepared = cas_store::SqliteArtifactStore::open(&self.cas_root)
            .map_err(anyhow::Error::from)
            .and_then(|artifacts| {
                crate::artifacts::proof::prepare_note(
                    &artifacts, &req.id, &recorded_note, &base, proof_note,
                )
            });
        let (note, warnings) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                tracing::warn!(task_id = %req.id, error = %error, "artifact proof lookup unavailable; saving note without references");
                (
                    recorded_note.clone(),
                    vec![format!(
                        "artifact proof lookup unavailable; note saved without attached references: {error}"
                    )],
                )
            }
        };

        let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
        let type_prefix = match req.note_type.to_lowercase().as_str() {
            "blocker" => "🚫 BLOCKER",
            "decision" => "✅ DECISION",
            "discovery" => "💡 DISCOVERY",
            "question" => "❓ QUESTION",
            "platform_proof" => "🧪 PLATFORM_PROOF",
            "loaded_proof" => "🧪 LOADED_PROOF",
            _ => "📝 PROGRESS",
        };

        let formatted_note = format!("[{}] {} {}", timestamp, type_prefix, note);

        // prepare_note adds only committed ledger records after the caller's
        // raw note has passed the marker rejection above.
        let append = if formatted_note
            .lines()
            .any(cas_store::task_note_markers::is_reserved_line)
        {
            task_store.append_trusted_note(&req.id, &formatted_note)
        } else {
            task_store.append_note(&req.id, &formatted_note)
        };
        append.map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to append task note: {e}")),
            data: None,
        })?;
        if req.note_type.eq_ignore_ascii_case("platform_proof") {
            record_platform_proof(task_store.as_ref(), &req.id, &req.note).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to record platform proof: {e}")),
                data: None,
            })?;
        }

        crate::tools::service::mutation_receipt::task_terminal_committed(&req.id);
        if let Err(e) = self.record_task_note_activity(
            &req.id,
            &req.note_type,
            &recorded_note,
            &req.note,
            override_accepted.then_some(req.reason.as_deref().unwrap_or_default()),
        ) {
            tracing::warn!(
                task_id = %req.id,
                error = %e,
                "failed to record task note activity"
            );
        }

        let mut response = format!("Added {} note to task {}", req.note_type, req.id);
        if recorded_note != req.note {
            response.push_str("\nThe note was over the limit: it shows a preview and the path of the full text.");
        }
        for warning in warnings {
            response.push_str(&format!("\nWarning: {warning}"));
        }
        if override_accepted && req.note.chars().count() > crate::tools::traffic_limits::note_body_limit(&self.load_config()) {
            response = crate::gates::override_tag("G-131", response);
        }
        Ok(Self::success(response))
    }

    // gate-audit[supervisor_override_reason]: selector Records accepted note-waiver provenance; it does not admit another oversized note.
    fn record_task_note_activity(
        &self,
        task_id: &str,
        note_type: &str,
        note: &str,
        full_note: &str,
        supervisor_override_reason: Option<&str>,
    ) -> anyhow::Result<()> {
        use cas_types::{Event, EventEntityType, EventType};

        let agent_id = self
            .get_agent_id()
            .map_err(|e| anyhow::anyhow!(e.message.to_string()))?;
        let event_store = crate::store::open_event_store(&self.cas_root)?;
        let summary = format!("Task note added ({note_type}): {}", truncate_str(note, 120));
        let mut metadata = match supervisor_override_reason {
            Some(reason) => serde_json::json!({
                "note_type": note_type,
                "supervisor_override": true,
                "supervisor_override_reason": reason,
            }),
            None => serde_json::json!({
                "note_type": note_type,
            }),
        };
        metadata["notification_ids"] = serde_json::json!(note_notification_ids(full_note));
        // Readers of `supervisor_decisions` trust this stamp: only a live supervisor's ruling carries it.
        let supervisor = note_type.eq_ignore_ascii_case("decision")
            .then(|| self.resolve_live_supervisor_authority().ok()).flatten();
        if supervisor.is_some() {
            metadata["supervisor_decision"] = serde_json::json!(note);
            let criteria = crate::store::open_task_store(&self.cas_root)?.get(task_id)?.acceptance_criteria;
            metadata["acceptance"] = serde_json::json!(cas_types::acceptance_digest(&criteria));
        } else if note_type.eq_ignore_ascii_case("decision") {
            let agents = self.open_agent_store().map_err(|e| anyhow::anyhow!(e.message.to_string()))?;
            let task = crate::store::open_task_store(&self.cas_root)?.get(task_id)?;
            if let Ok(caller) = agents.get(&agent_id)
                && super::repeat_review::owner_may_rule(agents.as_ref(), &task, &caller)?
            {
                metadata["owner_decision"] = serde_json::json!(note);
            }
        }
        let event = Event::new(
            EventType::TaskNoteAdded,
            EventEntityType::Task,
            task_id,
            summary,
        )
        .with_session(agent_id)
        .with_metadata(metadata);

        let event_id = event_store.record(&event)?;
        if let Some(supervisor) = supervisor {
            super::block_hold::record_supervisor_decision(&self.cas_root, &supervisor, task_id, event_id)
                .map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }
}
