use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::sync_queue::TaskRows;
use crate::syncer::{
    CloudSyncer, PushItemizedFailure, PushRowResult, SyncResult, TeamPushResponse,
    itemized_failures_for, row_results_for,
};
use crate::{EntityType, QueuedSync, SyncOperation, canonical_project_id_with_pin};
use crate::error::CasError;
use chrono::Utc;

fn prepare_task_origin_project(value: &mut serde_json::Value, project_id: &str) -> bool {
    if let Some(task) = value.as_object_mut() {
        // Global tasks are personal-only and deliberately carry no project
        // identity in their queued payload. Leave both fields untouched if a
        // legacy caller routes one through this helper.
        if task.get("scope").and_then(serde_json::Value::as_str) == Some("global") {
            return false;
        }

        // Team task rows are project-scoped. Legacy queue payloads may have
        // been serialized before Task::scope existed, but the cloud contract
        // requires the explicit field or it may accept the batch while
        // silently skipping the row.
        task.insert(
            "scope".to_string(),
            serde_json::Value::String("project".to_string()),
        );

        // The stored origin is authoritative. A legacy payload without it
        // cannot safely claim the project performing this push.
        let explicit_origin = task
            .get("origin_project")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|origin| !origin.is_empty());
        if let Some(origin) = explicit_origin.filter(|origin| {
            *origin != "unknown" && crate::project_ids_match(origin, project_id)
        }) {
            if let Some(canonical) = canonical_project_id_with_pin(origin, Some(project_id)) {
                task.insert(
                    "origin_project".to_string(),
                    serde_json::Value::String(canonical),
                );
                return true;
            }
        }
    }
    false
}

/// Skills have no stored origin column yet, so only a missing payload origin
/// may be stamped with the project selected for this push.
pub(super) fn stamp_row_origin_project(value: &mut serde_json::Value, project_id: &str) -> bool {
    let Some(row) = value.as_object_mut() else {
        return false;
    };
    if let Some(origin) = row.get("origin_project") {
        return origin.as_str().is_some_and(|origin| {
            let origin = origin.trim();
            !origin.is_empty()
                && origin != "unknown"
                && crate::project_ids_match(origin, project_id)
        });
    }
    if row.get("scope").and_then(serde_json::Value::as_str) == Some("global") {
        return true;
    }
    let Some(canonical) = canonical_project_id_with_pin(project_id, Some(project_id)) else {
        return false;
    };
    row.insert(
        "origin_project".to_string(),
        serde_json::Value::String(canonical),
    );
    true
}

fn stamp_task_dependency_origin_project(value: &mut serde_json::Value, project_id: &str) -> bool {
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    let explicit_origin = object
        .get("origin_project")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|origin| !origin.is_empty());
    if let Some(origin) = explicit_origin.filter(|origin| {
        *origin != "unknown" && crate::project_ids_match(origin, project_id)
    }) {
        if let Some(canonical) = canonical_project_id_with_pin(origin, Some(project_id)) {
            object.insert(
                "origin_project".to_string(),
                serde_json::Value::String(canonical),
            );
            return true;
        }
    }
    false
}

/// Preserve the response diagnostics that ureq otherwise hides behind its
/// status error. Vercel's request identifiers are the only reliable way to
/// correlate a client-observed 5xx with the cloud-side logs, especially when
/// the response body is empty.
fn team_push_http_failure(status: u16, response: ureq::Response) -> CasError {
    let request_id = response
        .header("x-request-id")
        .unwrap_or("<missing>")
        .to_owned();
    let vercel_id = response
        .header("x-vercel-id")
        .unwrap_or("<missing>")
        .to_owned();
    let body = response.into_string().unwrap_or_default();
    CasError::Other(format!(
        "Team push failed with status {status}: {body}; response headers: x-request-id={request_id}, x-vercel-id={vercel_id}"
    ))
}

impl CloudSyncer {
    fn rearm_after_successful_team_contact(&self, team_id: &str, errors: &mut Vec<String>) {
        match self
            .queue
            .rearm_transient_network_failures_after_success(team_id, self.config.max_retries)
        {
            Ok(0) => {}
            Ok(rearmed) => tracing::debug!(
                team_id,
                rearmed,
                "re-armed exhausted transient network sync rows after successful team contact"
            ),
            Err(error) => {
                let diagnostic = format!(
                    "could not re-arm transient network sync rows after successful team contact: {error}"
                );
                tracing::warn!(
                    team_id,
                    error = %error,
                    "could not re-arm transient network sync rows after successful team contact"
                );
                errors.push(diagnostic);
            }
        }
    }

    pub fn push_team(&self, team_id: &str) -> Result<SyncResult, CasError> {
        self.push_team_filtered(team_id, None)
    }

    pub(super) fn push_team_filtered(&self, team_id: &str, only: Option<TaskRows<'_>>) -> Result<SyncResult, CasError> {
        crate::store::detect::guard_implicit_worktree_write(
            self.queue.cas_dir(),
            "start cloud sync",
        )?;
        let mut result = SyncResult::default();
        let start = Instant::now();

        self.queue.drop_queued_user_prompts()?;

        self.requeue_version_gated_items()?;
        self.queue.classify_unattributed_origin_parks(team_id, self.config.max_retries)?;

        if !self.is_available() {
            return Ok(result);
        }

        // Keep team-scoped writes behind the same per-root identity guard as
        // personal writes. Otherwise a `cas cloud sync` from an unpinned,
        // no-remote fixture could still mint a team bucket after personal
        // push declined the root.
        if let Some(refusal) = self.ephemeral_project_refusal() {
            tracing::warn!("[Cassy sync] {refusal}");
            return Ok(result);
        }

        // cas-3a90: a pulled row this project did not author is never
        // published under it, whatever local write enqueued it.
        self.drop_unauthored_queued_pushes()?;

        // A project-level link authorizes recovery; inheriting a user default
        // does not. Reuse the explicit migration's sharing/origin checks and
        // preserve deletes, foreign rows and existing team intents.
        let explicitly_linked = self.cloud_config.team_id.as_deref() == Some(team_id);
        if explicitly_linked {
            let project_id = self.personal_push_project_id()?;
            self.queue.neutralize_team_only_personal(team_id, &project_id)?;
            self.queue.migrate_personal_to_team(team_id, &project_id, true)?;
        }
        self.queue.fold_unrouted_team_upserts(team_id, &self.personal_push_project_id()?)?;
        self.queue.settle_waiting_team_rows(team_id, self.config.max_retries)?;

        // Fetch (but do NOT delete) pending team items so we can
        // mark_failed / mark_synced per item after the HTTP call completes.
        // Using drain_by_team here would delete items up-front and then
        // re-enqueue them via enqueue_for_team on failure, which resets
        // retry_count to 0 (ON CONFLICT DO UPDATE) — preventing items from
        // ever reaching the `failed` bucket (defect B / cas-8dd8).
        let queued = if let Some(rows) = only {
            let items = self.queue.task_rows(rows, Some(team_id), self.config.max_retries)?;
            if matches!(rows, TaskRows::Reconciled) {
                for item in &items { self.queue.record_row_outcome(item.id, "retrying", None)?; }
            }
            items
        } else { self
            .queue
            .pending_for_team(team_id, usize::MAX, self.config.max_retries)? };

        if queued.is_empty() {
            result.duration_ms = start.elapsed().as_millis() as u64;
            return Ok(result);
        }

        let token = self
            .cloud_config
            .token
            .as_ref()
            .ok_or_else(|| CasError::Other("Not logged in".to_string()))?;

        // The same stale-tombstone hazard applies to the team copy of a
        // dual-enqueued task/entry delete. Filter those rows before grouping,
        // otherwise `cas cloud sync` would protect the personal row and then
        // immediately replay the destructive team delete.
        let mut sendable = Vec::with_capacity(queued.len());
        for item in queued {
            if item.operation == SyncOperation::Delete && item.project_id.is_none() {
                match self.queue.neutralize_delete_if_local_entity_exists(&item) {
                    Ok(true) => {
                        tracing::warn!(
                            entity_type = %item.entity_type,
                            entity_id = %item.entity_id,
                            queue_id = item.id,
                            team_id,
                            "Neutralized stale team cloud delete because the entity still exists locally"
                        );
                        continue;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        let error = format!(
                            "Team delete safety check failed for {} {}: {e}",
                            item.entity_type, item.entity_id
                        );
                        let _ = self.queue.mark_failed(item.id, &error);
                        result.errors.push(error);
                        continue;
                    }
                }
            }
            sendable.push(item);
        }
        let queued = sendable;

        if queued.is_empty() {
            result.duration_ms = start.elapsed().as_millis() as u64;
            return Ok(result);
        }

        // Include project_canonical_id (required for project scoping)
        let project_id = self.personal_push_project_id()?;

        // cas-8ca5 / contract §5: include the normalized git remote so the
        // server's project resolver can map an unpinned machine onto the team's
        // canonical bucket instead of fragmenting onto github.com/<org>/<repo>.
        // Lowercased to match the server's `normalizeGitRemote` rule.
        let git_remote = self
            .push_cas_root
            .as_deref()
            .and_then(crate::normalized_git_remote_for_push);

        let has_deletes = queued
            .iter()
            .any(|item| item.operation == SyncOperation::Delete);

        // A project move must remove the old (project, id) key before the
        // replacement upsert is sent. A failed move-delete blocks only its
        // matching upsert, leaving both rows queued with the same diagnostic.
        let move_deletes: Vec<&QueuedSync> = queued
            .iter()
            .filter(|item| item.operation == SyncOperation::Delete && item.project_id.is_some())
            .collect();
        let mut blocked_upserts = HashSet::new();
        if !move_deletes.is_empty() {
            let (successful, failures) =
                self.send_team_deletes(team_id, &move_deletes, token, &project_id);
            if !successful.is_empty() {
                self.rearm_after_successful_team_contact(team_id, &mut result.errors);
            }
            for queue_id in successful {
                let _ = self.queue.mark_synced(queue_id);
            }
            for (queue_id, error) in failures {
                let _ = self.queue.mark_failed(queue_id, &error);
                if let Some(delete) = queued.iter().find(|item| item.id == queue_id) {
                    for upsert in queued.iter().filter(|item| {
                        item.operation == SyncOperation::Upsert
                            && item.entity_type == delete.entity_type
                            && item.entity_id == delete.entity_id
                    }) {
                        let _ = self.queue.mark_failed(upsert.id, &error);
                        blocked_upserts.insert(upsert.id);
                    }
                }
                result.errors.push(error);
            }
        }

        for (entity_type, entity_key) in [
            (EntityType::Entry, "entries"),
            (EntityType::Task, "tasks"),
            (EntityType::Rule, "rules"),
            (EntityType::Skill, "skills"),
            (EntityType::Session, "sessions"),
            (EntityType::Verification, "verifications"),
            (EntityType::Event, "events"),
            (EntityType::Prompt, "prompts"),
            (EntityType::FileChange, "file_changes"),
            (EntityType::CommitLink, "commit_links"),
            (EntityType::Agent, "agents"),
            (EntityType::Worktree, "worktrees"),
            (EntityType::TaskDependency, "task_dependencies"),
        ] {
            let (synced, errors) = self.push_team_upserts_for_type(
                team_id,
                &queued,
                entity_type,
                entity_key,
                token,
                &project_id,
                git_remote.as_deref(),
                &blocked_upserts,
            );
            Self::add_team_count(&mut result, entity_key, synced);
            result.errors.extend(errors);
        }

        let normal_deletes: Vec<&QueuedSync> = queued
            .iter()
            .filter(|item| item.operation == SyncOperation::Delete && item.project_id.is_none())
            .collect();
        if result.errors.is_empty() && has_deletes && !normal_deletes.is_empty() {
            // Ordinary deletes retain the historical after-upsert ordering.
            let (successful, failures) =
                self.send_team_deletes(team_id, &normal_deletes, token, &project_id);
            if !successful.is_empty() {
                self.rearm_after_successful_team_contact(team_id, &mut result.errors);
            }
            for queue_id in successful {
                let _ = self.queue.mark_synced(queue_id);
            }
            for (queue_id, error) in failures {
                let _ = self.queue.mark_failed(queue_id, &error);
                result.errors.push(error);
            }
        }

        // Retire personal copies only after durable, itemized delivery proof.
        // Both explicit CLI sync and background sync drain through this path.
        if explicitly_linked {
            self.queue
                .neutralize_team_only_personal(team_id, &project_id)?;
        }

        // Update team sync timestamp on success
        if result.errors.is_empty() {
            let _ = self.queue.set_metadata(
                &format!("last_team_push_at_{team_id}"),
                &Utc::now().to_rfc3339(),
            );
        }

        result.duration_ms = start.elapsed().as_millis() as u64;
        Ok(result)
    }

    fn push_team_upserts_for_type(
        &self,
        team_id: &str,
        queued: &[QueuedSync],
        entity_type: EntityType,
        entity_key: &str,
        token: &str,
        project_id: &str,
        git_remote: Option<&str>,
        blocked_upserts: &HashSet<i64>,
    ) -> (usize, Vec<String>) {
        // A move replacement (and every later edit to a moved task) carries
        // its destination in the queue row. Keep those rows out of the
        // pusher's envelope: the cloud keys the upsert by this envelope's
        // project_canonical_id, not by the row's origin_project field.
        let mut upserts_by_project: HashMap<String, Vec<(&QueuedSync, serde_json::Value)>> =
            HashMap::new();

        for item in queued.iter().filter(|item| {
            item.operation == SyncOperation::Upsert
                && item.entity_type == entity_type
                && !blocked_upserts.contains(&item.id)
        }) {
            match item.payload.as_deref() {
                Some(payload) => match serde_json::from_str::<serde_json::Value>(payload) {
                    Ok(mut value) => {
                        let target_project = item.project_id.as_deref().unwrap_or(project_id);
                        if matches!(
                            entity_type,
                            EntityType::Task | EntityType::Entry | EntityType::Rule
                        ) {
                            match self.restore_queued_origin(
                                &mut value,
                                entity_type,
                                &item.entity_id,
                                project_id,
                            ) {
                                Ok(true) => {}
                                Ok(false) => {
                                    let _ = self.queue.park_intentionally(
                                        item.id,
                                        "unattributed_origin",
                                        self.config.max_retries,
                                    );
                                    continue;
                                }
                                Err(error) => {
                                    let _ = self.queue.mark_failed(item.id, &error.to_string());
                                    continue;
                                }
                            }
                        }
                        // The outer project_canonical_id is a routing key; it
                        // cannot establish a legacy row's authoring project.
                        if entity_type == EntityType::Task
                            && !prepare_task_origin_project(&mut value, target_project)
                        {
                            let _ = self.queue.park_failed(
                                item.id,
                                "task has no attributable origin_project",
                                self.config.max_retries,
                            );
                            continue;
                        }
                        if (entity_type == EntityType::TaskDependency
                            && !stamp_task_dependency_origin_project(&mut value, target_project))
                            || (entity_type == EntityType::Skill
                                && !stamp_row_origin_project(&mut value, target_project))
                        {
                            let _ = self.queue.park_failed(
                                item.id,
                                "row has no local attributable origin_project",
                                self.config.max_retries,
                            );
                            continue;
                        }
                        if entity_type == EntityType::TaskDependency
                            && let (Some(from), Some(to)) = (
                                value.get("from_id").and_then(|v| v.as_str()),
                                value.get("to_id").and_then(|v| v.as_str()),
                            )
                        {
                            match self.release_dependency_edge(item, from, to, team_id) {
                                Ok(true) => {}
                                Ok(false) => continue,
                                Err(error) => {
                                    let _ = self.queue.mark_failed(item.id, &error.to_string());
                                    continue;
                                }
                            }
                        }
                        upserts_by_project
                            .entry(target_project.to_string())
                            .or_default()
                            .push((item, self.with_base_revision(item, value)));
                    }
                    Err(_) => {
                        let _ = self
                            .queue
                            .mark_failed(item.id, "invalid JSON payload for team upsert");
                    }
                },
                None => {
                    let _ = self
                        .queue
                        .mark_failed(item.id, "missing payload for team upsert operation");
                }
            }
        }

        let mut synced = 0;
        let mut errors = Vec::new();

        let sub_batches: Vec<_> = upserts_by_project
            .into_iter()
            .flat_map(|(target_project, upserts)| {
                self.split_into_sub_batches(upserts)
                    .into_iter()
                    .map(move |sub_batch| (target_project.clone(), sub_batch))
            })
            .collect();

        for (target_project, sub_batch) in sub_batches {
            let (batch_items, values): (Vec<&QueuedSync>, Vec<serde_json::Value>) =
                sub_batch.into_iter().unzip();
            let sent_count = values.len();
            // Capture before HTTP. A concurrent personal mutation must not gain
            // deletion authority from this older request's acknowledgment.
            let personal_snapshots = match self.queue.personal_delivery_snapshots() {
                Ok(snapshots) => snapshots,
                Err(error) => {
                    errors.push(format!("could not capture delivery snapshots: {error}"));
                    continue;
                }
            };

            match self.push_team_sub_batch(
                team_id,
                entity_key,
                values.clone(),
                token,
                &target_project,
                git_remote,
            ) {
                Ok(response) => {
                    self.rearm_after_successful_team_contact(team_id, &mut errors);
                    if let Some(body) = response.as_ref() {
                        // Preserve a rejected known base until reconciliation;
                        // clearing it would turn the next team push into an
                        // unguarded timestamp write over unseen peer notes.
                        if matches!(entity_type, EntityType::Task | EntityType::Entry)
                            && let Some(accepted) = body.synced.get(entity_key)
                            .and_then(|detail| detail.get("accepted"))
                            .and_then(serde_json::Value::as_object)
                        {
                            for (id, receipt) in accepted {
                                if let Some(revision) = crate::parse_wire_revision(receipt.get("revision")) {
                                    let _ = self.queue.record_revision(entity_type, id, revision);
                                }
                            }
                        }
                        self.maybe_adopt_team_canonical_id(body);
                    }

                    let raw_response = response.as_ref().map_or("", |body| body.raw_body.as_str());
                    match response.as_ref() {
                        Some(body) => match Self::team_row_results_for(
                            body,
                            entity_key,
                            batch_items.iter().map(|item| item.entity_id.clone()),
                        ) {
                            Ok(Some(rows)) => {
                                self.settle_team_row_results(
                                    &batch_items,
                                    entity_key,
                                    raw_response,
                                    rows,
                                    &values,
                                    &personal_snapshots,
                                    team_id,
                                    &target_project,
                                    body.canonical_id
                                        .as_deref()
                                        .is_none_or(|id| id == target_project),
                                    &mut synced,
                                    &mut errors,
                                );
                                continue;
                            }
                            Err(error) => {
                                let diagnostic = format!(
                                    "team {entity_key} push returned invalid per-row results: {error}; marking {} row(s) failed; server response: {raw_response}",
                                    batch_items.len()
                                );
                                for item in &batch_items {
                                    let _ = self.queue.mark_failed(item.id, &diagnostic);
                                }
                                errors.push(diagnostic);
                                continue;
                            }
                            Ok(None) => {}
                        },
                        None => {}
                    }

                    let (accepted, skipped) = match response.as_ref() {
                        Some(body) => match Self::team_counts_for(body, entity_key) {
                            Ok(Some(counts)) => counts,
                            Ok(None) => (sent_count, 0),
                            Err(error) => {
                                let diagnostic = format!(
                                    "{entity_key} push returned an unrecognized count/skip signal: {error}; marking {} team row(s) failed; server response: {}",
                                    batch_items.len(),
                                    body.raw_body
                                );
                                for item in &batch_items {
                                    let _ = self.queue.mark_failed(item.id, &diagnostic);
                                }
                                errors.push(diagnostic);
                                continue;
                            }
                        },
                        None => (sent_count, 0),
                    };
                    if skipped > 0 {
                        if skipped > batch_items.len() {
                            let diagnostic = format!(
                                "cloud reported {skipped} skipped team {entity_key} row(s) for a {}-row sub-batch; marking sub-batch failed; server response: {raw_response}",
                                batch_items.len()
                            );
                            for item in &batch_items {
                                let _ = self.queue.mark_failed(item.id, &diagnostic);
                            }
                            errors.push(diagnostic);
                            continue;
                        }
                        let itemized = Self::team_itemized_failures_for(
                            response
                                .as_ref()
                                .expect("skipped counts require a team response body"),
                            entity_key,
                            skipped,
                            batch_items.iter().map(|item| item.entity_id.clone()),
                        );
                        let itemized = match itemized {
                            Ok(Some(rejections)) => rejections,
                            Ok(None) => {
                                let diagnostic = format!(
                                    "cloud skipped {skipped} of {} team {entity_key} row(s); treating skips as LWW acknowledgements",
                                    batch_items.len(),
                                );
                                tracing::warn!(
                                    entity_type = entity_key,
                                    skipped,
                                    batch_size = batch_items.len(),
                                    "{diagnostic}"
                                );
                                for item in &batch_items {
                                    let _ = self.queue.mark_synced(item.id);
                                }
                                synced += batch_items.len();
                                continue;
                            }
                            Err(error) => {
                                let diagnostic = format!(
                                    "team {entity_key} push returned invalid itemized failures: {error}; marking {} row(s) failed; server response: {}",
                                    batch_items.len(),
                                    raw_response
                                );
                                for item in &batch_items {
                                    let _ = self.queue.mark_failed(item.id, &diagnostic);
                                }
                                errors.push(diagnostic);
                                continue;
                            }
                        };

                        let mut failure_details = Vec::new();
                        for item in &batch_items {
                            if let Some(failure) = itemized.get(&item.entity_id) {
                                let reason = match failure {
                                    PushItemizedFailure::Rejection(rejection) => {
                                        rejection.reason.as_str().to_string()
                                    }
                                    PushItemizedFailure::Invalid(invalid) => {
                                        format!("{}: {}", invalid.reason.as_str(), invalid.detail)
                                    }
                                };
                                let diagnostic = match failure {
                                    PushItemizedFailure::Rejection(rejection) => format!(
                                        "{}: reason={}; entity={entity_key}; id={}; existing_project={}",
                                        if reason == "revision_conflict" { "revision_reconciliation_required" } else { "cloud rejection" },
                                        rejection.reason.as_str(),
                                        rejection.id,
                                        rejection.existing_canonical_id,
                                    ),
                                    PushItemizedFailure::Invalid(invalid) => format!(
                                        "cloud invalid team {entity_key} {}: {} ({}); server response: {}",
                                        invalid.id,
                                        invalid.reason.as_str(),
                                        invalid.detail,
                                        raw_response
                                    ),
                                };
                                let _ = self.queue.record_row_outcome(item.id, "rejected", Some(&reason));
                                if reason == "revision_conflict" || matches!(failure, PushItemizedFailure::Rejection(rejection) if rejection.reason.is_permanent())
                                {
                                    let _ = self.queue.park_failed(
                                        item.id,
                                        &diagnostic,
                                        self.config.max_retries,
                                    );
                                } else {
                                    let _ = self.queue.mark_failed(item.id, &diagnostic);
                                }
                                failure_details.push(format!("{} ({reason})", item.entity_id));
                            } else {
                                let _ = self.queue.mark_synced(item.id);
                                synced += 1;
                            }
                        }
                        if !failure_details.is_empty() {
                            errors.push(format!(
                                "cloud rejected {} of {} team {entity_key} row(s): {}",
                                failure_details.len(),
                                batch_items.len(),
                                failure_details.join(", ")
                            ));
                        }
                        continue;
                    }

                    for item in &batch_items {
                        let _ = self.queue.mark_synced(item.id);
                    }
                    synced += accepted;
                }
                Err(e) => {
                    let reason = crate::syncer::push_reason_from_error(&e);
                    for item in &batch_items {
                        let _ = self.queue.mark_failed(item.id, &e.to_string());
                        if let Some(reason) = reason.as_deref() {
                            let _ =
                                self.queue
                                    .record_row_outcome(item.id, "rejected", Some(reason));
                        }
                    }
                    errors.push(format!("{entity_key} push failed: {e}"));
                }
            }
        }

        (synced, errors)
    }

    fn settle_team_row_results(
        &self,
        batch_items: &[&QueuedSync],
        entity_key: &str,
        raw_response: &str,
        rows: HashMap<String, PushRowResult>,
        transmitted: &[serde_json::Value],
        personal_snapshots: &[QueuedSync],
        team_id: &str,
        project_id: &str,
        canonical_unchanged: bool,
        synced: &mut usize,
        errors: &mut Vec<String>,
    ) {
        let mut rejected = Vec::new();
        for (item, value) in batch_items.iter().zip(transmitted) {
            let row = rows
                .get(&item.entity_id)
                .expect("row_results_for validates every queue identity");
            if row.acknowledges() {
                let result = if canonical_unchanged
                    && matches!(
                        row.outcome,
                        crate::syncer::PushRowOutcome::Inserted
                            | crate::syncer::PushRowOutcome::Updated
                    ) {
                    self.queue.acknowledge_team_write(
                        item,
                        value,
                        team_id,
                        project_id,
                        personal_snapshots,
                    )
                } else {
                    self.queue.mark_synced(item.id)
                };
                if let Err(error) = result {
                    errors.push(format!("could not persist team delivery: {error}"));
                    continue;
                }
                *synced += 1;
                continue;
            }

            let reason = row.reason.as_deref().unwrap_or("unspecified");
            let context = row.rejection_context();
            let diagnostic = format!(
                "cloud rejected team {entity_key} {}: reason={context} ({}); server response: {raw_response}",
                item.entity_id,
                crate::syncer::push_reason_hint(reason)
            );
            let _ = self
                .queue
                .record_row_outcome(item.id, "rejected", Some(reason));
            if row.rejection_is_retryable() {
                let _ = self.queue.mark_failed(item.id, &diagnostic);
            } else {
                let _ = self
                    .queue
                    .park_failed(item.id, &diagnostic, self.config.max_retries);
            }
            rejected.push(format!("{} ({context})", item.entity_id));
        }

        if !rejected.is_empty() {
            errors.push(format!(
                "cloud rejected {} of {} team {entity_key} row(s): {}",
                rejected.len(),
                batch_items.len(),
                rejected.join(", ")
            ));
        }
    }

    fn push_team_sub_batch(
        &self,
        team_id: &str,
        entity_key: &str,
        values: Vec<serde_json::Value>,
        token: &str,
        project_id: &str,
        git_remote: Option<&str>,
    ) -> Result<Option<TeamPushResponse>, CasError> {
        let push_url = format!(
            "{}/api/teams/{}/sync/push",
            self.cloud_config.endpoint, team_id
        );

        let mut payload = serde_json::Map::new();
        payload.insert(entity_key.to_string(), serde_json::Value::Array(values));
        payload.insert(
            "project_canonical_id".to_string(),
            serde_json::json!(project_id),
        );
        if let Some(remote) = git_remote {
            payload.insert("git_remote".to_string(), serde_json::json!(remote));
        }
        Self::insert_client_version(&mut payload);

        let json_bytes = serde_json::to_vec(&payload)
            .map_err(|e| CasError::Other(format!("JSON serialization failed: {e}")))?;
        let compressed = Self::gzip_json(&json_bytes)?;

        let request = crate::mutation_request("POST", &push_url)
            .timeout(self.config.timeout)
            .set("Authorization", &format!("Bearer {token}"))
            .set("Content-Type", "application/json")
            .set("Content-Encoding", "gzip");
        let mut last_error = None;
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(self.config.backoff_duration(attempt as u32));
            }

            let response = request.clone().send_bytes(&compressed);

            match response {
                Ok(resp) => {
                    if resp.status() == 200 || resp.status() == 201 {
                        let body = resp.into_string().unwrap_or_default();
                        if body.is_empty() {
                            return Ok(None);
                        }
                        let mut parsed = serde_json::from_str::<TeamPushResponse>(&body).ok();
                        if let Some(response) = parsed.as_mut() {
                            response.raw_body = body;
                        }
                        return Ok(parsed);
                    }

                    let status = resp.status();
                    last_error = Some(team_push_http_failure(status, resp));
                    if (400..500).contains(&status) {
                        break;
                    }
                }
                Err(ureq::Error::Status(code, resp)) => {
                    last_error = Some(team_push_http_failure(code, resp));
                    if (400..500).contains(&code) {
                        break;
                    }
                }
                Err(ureq::Error::Transport(e)) => {
                    last_error = Some(CasError::Other(format!("Network error: {e}")));
                }
            }
        }

        Err(last_error.unwrap_or_else(|| CasError::Other("Team push failed".to_string())))
    }

    /// Return `(accepted, skipped)` for one entity in a team push response.
    /// `None` means an older response omitted the entity entirely, preserving
    /// the historical trust-the-2xx fallback. A present but unknown shape is
    /// an error so queue rows remain retryable.
    fn team_counts_for(
        response: &TeamPushResponse,
        entity_key: &str,
    ) -> Result<Option<(usize, usize)>, String> {
        fn count(value: &serde_json::Value, location: &str) -> Result<usize, String> {
            value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| format!("unrecognized count at {location}: {value}"))
        }

        let synced = response
            .synced
            .as_object()
            .ok_or_else(|| format!("synced is not an object: {}", response.synced))?;
        let Some(entity) = synced.get(entity_key) else {
            return Ok(None);
        };

        if entity.is_number() {
            return count(entity, &format!("synced.{entity_key}")).map(|n| Some((n, 0)));
        }

        let detail = entity
            .as_object()
            .ok_or_else(|| format!("synced.{entity_key} is not a count object: {entity}"))?;
        let inserted = detail
            .get("inserted")
            .map(|value| count(value, &format!("synced.{entity_key}.inserted")))
            .transpose()?
            .unwrap_or(0);
        let updated = detail
            .get("updated")
            .map(|value| count(value, &format!("synced.{entity_key}.updated")))
            .transpose()?
            .unwrap_or(0);
        let skipped = detail
            .get("skipped")
            .map(|value| count(value, &format!("synced.{entity_key}.skipped")))
            .transpose()?
            .unwrap_or(0);

        if !detail.contains_key("inserted")
            && !detail.contains_key("updated")
            && !detail.contains_key("skipped")
        {
            return Err(format!(
                "synced.{entity_key} has no inserted, updated, or skipped count"
            ));
        }

        Ok(Some((inserted.saturating_add(updated), skipped)))
    }

    fn team_row_results_for(
        response: &TeamPushResponse,
        entity_key: &str,
        queued_ids: impl Iterator<Item = String>,
    ) -> Result<Option<HashMap<String, PushRowResult>>, String> {
        let queued_ids = queued_ids.collect::<Vec<_>>();
        if let Some(rows) = response.rows.as_ref() {
            let wrapped = serde_json::json!({"rows": rows});
            return row_results_for(&wrapped, "rows", queued_ids.into_iter());
        }

        let Some(synced) = response.synced.as_object() else {
            return Ok(None);
        };
        let Some(entity) = synced.get(entity_key) else {
            return Ok(None);
        };
        row_results_for(
            entity,
            &format!("synced.{entity_key}"),
            queued_ids.into_iter(),
        )
    }

    fn team_itemized_failures_for(
        response: &TeamPushResponse,
        entity_key: &str,
        skipped: usize,
        queued_ids: impl Iterator<Item = String>,
    ) -> Result<
        Option<std::collections::HashMap<String, crate::syncer::PushItemizedFailure>>,
        String,
    > {
        let synced = response
            .synced
            .as_object()
            .ok_or_else(|| format!("synced is not an object: {}", response.synced))?;
        let entity = synced
            .get(entity_key)
            .ok_or_else(|| format!("synced.{entity_key} missing despite skipped count"))?;
        itemized_failures_for(entity, &format!("synced.{entity_key}"), skipped, queued_ids)
    }

    fn add_team_count(result: &mut SyncResult, entity_key: &str, count: usize) {
        match entity_key {
            "entries" => result.pushed_entries += count,
            "tasks" => result.pushed_tasks += count,
            "rules" => result.pushed_rules += count,
            "skills" => result.pushed_skills += count,
            "sessions" => result.pushed_sessions += count,
            "verifications" => result.pushed_verifications += count,
            "events" => result.pushed_events += count,
            "prompts" => result.pushed_prompts += count,
            "file_changes" => result.pushed_file_changes += count,
            "commit_links" => result.pushed_commit_links += count,
            "agents" => result.pushed_agents += count,
            "worktrees" => result.pushed_worktrees += count,
            "task_dependencies" => result.pushed_task_dependencies += count,
            _ => {}
        }
    }

    fn maybe_adopt_team_canonical_id(&self, body: &TeamPushResponse) {
        // cas-8ca5 / contract §5: adopt the server's canonical id when our git
        // remote matches the returned git_remote. Stops an unpinned machine from
        // continuing to sync the fragmented per-remote bucket instead of the
        // team's slug.
        if let Some(cas_root) = self.push_cas_root.as_deref() {
            let local_remote = crate::derive_canonical_id_from_git_remote(&cas_root);
            let current_pin = crate::canonical_id_from_config_toml(&cas_root);
            if let Some(adopted) = crate::should_adopt_canonical_id(
                local_remote.as_deref(),
                body.git_remote.as_deref(),
                body.canonical_id.as_deref(),
                current_pin.as_deref(),
            ) {
                match crate::set_canonical_id_in_config_toml(&cas_root, &adopted) {
                    Ok(()) => {
                        tracing::info!(
                            canonical_id = %adopted,
                            "cas-8ca5: adopted server canonical project id"
                        );
                        tracing::info!(
                            "[Cassy sync] adopted team canonical project id \
                             '{adopted}' (matched git remote)"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "cas-8ca5: failed to persist adopted canonical_id"
                        );
                    }
                }
            }
        }
    }

    /// Send team delete requests in queue order, retaining each row's target
    /// project when this is a project move. Normal deletes use the current
    /// pushing project as before.
    fn send_team_deletes(
        &self,
        team_id: &str,
        items: &[&QueuedSync],
        token: &str,
        project_id: &str,
    ) -> (Vec<i64>, Vec<(i64, String)>) {
        let mut successful = Vec::new();
        let mut errors = Vec::new();

        for item in items {
            let target_project = item.project_id.as_deref().unwrap_or(project_id);
            match self.send_team_delete(
                team_id,
                item.entity_type,
                &item.entity_id,
                token,
                target_project,
            ) {
                Ok(()) => successful.push(item.id),
                Err(error) => errors.push((
                    item.id,
                    format!("{} delete {}: {error}", item.entity_type, item.entity_id),
                )),
            }
        }

        (successful, errors)
    }

    /// Send a single team delete request
    fn send_team_delete(
        &self,
        team_id: &str,
        entity_type: EntityType,
        cas_id: &str,
        token: &str,
        project_id: &str,
    ) -> Result<(), CasError> {
        let delete_url = format!(
            "{}/api/teams/{}/sync/{}/{}?project_id={}",
            self.cloud_config.endpoint,
            team_id,
            entity_type.as_str(),
            cas_id,
            project_id.replace('/', "%2F")
        );

        let response = crate::mutation_request("DELETE", &delete_url)
            .timeout(self.config.timeout)
            .set("Authorization", &format!("Bearer {token}"))
            .call();

        match response {
            Ok(resp) if (200..300).contains(&resp.status()) => Ok(()),
            Ok(resp) => {
                let status = resp.status();
                let body = resp.into_string().unwrap_or_default();
                Err(CasError::Other(format!(
                    "Delete failed with status {status}: {body}"
                )))
            }
            Err(ureq::Error::Status(404, _)) => Ok(()),
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                Err(CasError::Other(format!(
                    "Delete failed with status {code}: {body}"
                )))
            }
            Err(ureq::Error::Transport(e)) => Err(CasError::Other(format!("Network error: {e}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn team_skill_push_stamps_missing_origin_but_rejects_explicit_unauthored_origin() {
        let mut local = serde_json::json!({"id": "skill-local", "scope": "project"});
        assert!(super::stamp_row_origin_project(
            &mut local,
            "acme/accounting"
        ));
        assert_eq!(local["origin_project"], "acme/accounting");

        for origin in ["unknown", "pulse-card"] {
            let mut unauthored = serde_json::json!({
                "id": "skill-foreign", "scope": "project", "origin_project": origin,
            });
            assert!(!super::stamp_row_origin_project(
                &mut unauthored,
                "acme/accounting"
            ));
            assert_eq!(unauthored["origin_project"], origin);
        }
    }

    #[test]
    fn queued_task_without_origin_is_rejected_without_stamping() {
        let mut value = serde_json::json!({"id": "cas-legacy", "title": "old payload"});
        assert!(!super::prepare_task_origin_project(
            &mut value,
            "acme/accounting"
        ));
        assert_eq!(value["scope"], "project");
        assert!(value.get("origin_project").is_none());
    }

    #[test]
    fn foreign_task_origin_is_rejected_before_team_push() {
        let mut value = serde_json::json!({
            "id": "cas-reassigned",
            "scope": "project",
            "origin_project": "pulse-card",
        });
        assert!(!super::prepare_task_origin_project(
            &mut value,
            "acme/accounting"
        ));
        assert_eq!(value["origin_project"], "pulse-card");
    }

    #[test]
    fn empty_or_unknown_task_origin_is_rejected() {
        for origin in ["", "unknown"] {
            let mut value = serde_json::json!({
                "id": "cas-legacy", "scope": "project", "origin_project": origin,
            });
            assert!(!super::prepare_task_origin_project(
                &mut value,
                "acme/accounting"
            ));
            assert_eq!(value["origin_project"], origin);
        }
    }

    #[test]
    fn global_task_remains_unstamped() {
        let mut value = serde_json::json!({
            "id": "cas-global", "scope": "global", "origin_project": null,
        });
        assert!(!super::prepare_task_origin_project(
            &mut value,
            "acme/accounting"
        ));
        assert_eq!(value["scope"], "global");
        assert!(value["origin_project"].is_null());
    }

    #[test]
    fn explicit_remote_origin_is_canonicalized_for_its_project() {
        let mut value = serde_json::json!({
            "id": "cas-alias", "scope": "project",
            "origin_project": "git@GitHub.com:Richards-LLC/gabber-studio.git",
        });
        assert!(super::prepare_task_origin_project(
            &mut value,
            "github.com/richards-llc/gabber-studio",
        ));
        assert_eq!(
            value["origin_project"],
            "github.com/richards-llc/gabber-studio"
        );
    }

    #[test]
    fn canonical_identity_team_push_stamps_dependency_alias_as_canonical() {
        let mut value = serde_json::json!({
            "id": "edge-alias",
            "origin_project": "git@GitHub.com:Richards-LLC/gabber-studio.git",
        });

        assert!(super::stamp_task_dependency_origin_project(
            &mut value,
            "github.com/richards-llc/gabber-studio"
        ));

        assert_eq!(
            value.get("origin_project").and_then(|value| value.as_str()),
            Some("github.com/richards-llc/gabber-studio")
        );
    }
}
