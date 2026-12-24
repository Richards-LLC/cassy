use super::*;

fn parse_rfc3339_utc(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|ts| ts.with_timezone(&Utc))
}

fn premerge_repair_resolved_at(
    conn: &Connection,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<Option<DateTime<Utc>>> {
    if !conn.table_exists(None, "verification_dispatches")? {
        return Ok(None);
    }
    let resolved: Option<String> = conn
        .query_row(
            "SELECT resolved_at FROM verification_dispatches
             WHERE id = ?1 AND task_id = ?2 AND resolved_at IS NOT NULL",
            params![repair.dispatch_id, task_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(resolved.as_deref().and_then(parse_rfc3339_utc))
}

fn supervisor_decisions_after(
    conn: &Connection,
    task_id: &str,
    resolved_at: DateTime<Utc>,
) -> Result<Vec<(String, Option<String>)>> {
    if !conn.table_exists(None, "events")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT created_at,
                json_extract(metadata, '$.supervisor_decision'),
                json_extract(metadata, '$.acceptance')
         FROM events
         WHERE entity_type = 'task'
           AND entity_id = ?1
           AND event_type = 'task_note_added'
           AND json_valid(metadata)
           AND json_type(metadata, '$.supervisor_decision') = 'text'",
    )?;
    let rows = stmt
        .query_map(params![task_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(created_at, _, _)| {
            parse_rfc3339_utc(created_at).is_some_and(|at| at > resolved_at)
        })
        .map(|(_, decision, acceptance)| (decision, acceptance))
        .collect())
}

fn valid_artifact_identity(record: &crate::PublishedArtifact, task_id: &str) -> bool {
    record.task_id == task_id
        && record.id.starts_with("art-")
        && record.id.len() > 4
        && record
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !record.name.trim().is_empty()
        && !record.name.contains('/')
        && !record.name.contains('\\')
        && record.name != "."
        && record.name != ".."
        && !record.mime.trim().is_empty()
        && record.size_bytes > 0
        && record.sha256.len() == 64
        && record.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        && parse_rfc3339_utc(&record.created_at).is_some()
}

fn same_artifact_identity(a: &crate::PublishedArtifact, b: &crate::PublishedArtifact) -> bool {
    a.id == b.id
        && a.task_id == b.task_id
        && a.name == b.name
        && a.mime == b.mime
        && a.size_bytes == b.size_bytes
        && a.sha256 == b.sha256
        && a.cloud_artifact_id == b.cloud_artifact_id
}

fn authoritative_task_artifacts_with_conn(
    conn: &Connection,
    task_id: &str,
) -> Result<Vec<crate::PublishedArtifact>> {
    let mut records = crate::list_task_artifacts_with_conn(conn, task_id)?
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect::<std::collections::BTreeMap<_, _>>();
    if conn.table_exists(None, "tasks")?
        && let Some(notes) = conn
            .query_row(
                "SELECT notes FROM tasks WHERE id = ?1",
                params![task_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
    {
        for json in notes
            .lines()
            .filter_map(|line| line.strip_prefix("ARTIFACT_PROOF: "))
        {
            let Ok(record) = serde_json::from_str::<crate::PublishedArtifact>(json) else {
                continue;
            };
            if records
                .get(&record.id)
                .is_some_and(|local| local.revocation.is_some())
            {
                continue;
            }
            let valid_committed = record.revocation.is_none()
                && record.status == "committed"
                && record
                    .cloud_artifact_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty())
                && valid_artifact_identity(&record, task_id);
            if !valid_committed {
                continue;
            }
            if let Some(local) = records.get(&record.id) {
                let mut importing = local.clone();
                importing.cloud_artifact_id = importing
                    .cloud_artifact_id
                    .or_else(|| record.cloud_artifact_id.clone());
                if same_artifact_identity(&importing, &record) && local.status != "committed" {
                    records.insert(record.id.clone(), record);
                }
            } else {
                records.insert(record.id.clone(), record);
            }
        }
    }
    Ok(records.into_values().collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtifactNameMatch {
    ExactId,
    ExactName,
}

fn strip_token_wrappers(mut token: &str) -> &str {
    loop {
        let before = token;
        token = token.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
        });
        token = token.trim_end_matches(|c: char| matches!(c, ',' | ';' | ':' | '.' | '!' | '?'));
        if token == before {
            return token;
        }
    }
}

fn candidate_matches_artifact(
    cand: &str,
    artifact: &crate::PublishedArtifact,
    task_id: &str,
) -> Option<ArtifactNameMatch> {
    if cand.is_empty() {
        return None;
    }
    if cand == artifact.id {
        return Some(ArtifactNameMatch::ExactId);
    }
    if cand == artifact.name {
        return Some(ArtifactNameMatch::ExactName);
    }
    if (cand.contains('/') || cand.contains('\\'))
        && !cand.ends_with('/')
        && !cand.ends_with('\\')
    {
        let segments: Vec<&str> = cand
            .split(['/', '\\'])
            .filter(|segment| !segment.is_empty())
            .collect();
        if segments.contains(&"..") {
            return None;
        }
        let (&last, parents) = segments.split_last()?;
        if last == artifact.name
            && parents.iter().all(|parent| {
                !(parent.starts_with("cas-") && parent.len() > 4 && *parent != task_id)
            })
        {
            return Some(ArtifactNameMatch::ExactName);
        }
    }
    None
}

fn decision_matches_artifact(
    decision: &str,
    artifact: &crate::PublishedArtifact,
    task_id: &str,
) -> Option<ArtifactNameMatch> {
    let mut best = None;
    for raw in decision.split_whitespace() {
        let cleaned = strip_token_wrappers(raw);
        let mut candidates = vec![cleaned];
        for sep in ['=', ':'] {
            if let Some((lhs, rhs)) = cleaned.split_once(sep)
                && !lhs.is_empty()
                && lhs
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                let rhs = strip_token_wrappers(rhs);
                if !rhs.is_empty() {
                    candidates.push(rhs);
                }
            }
        }
        for cand in candidates {
            match candidate_matches_artifact(cand, artifact, task_id) {
                Some(ArtifactNameMatch::ExactId) => return Some(ArtifactNameMatch::ExactId),
                Some(ArtifactNameMatch::ExactName) => best = Some(ArtifactNameMatch::ExactName),
                None => {}
            }
        }
    }
    best
}

/// cas-e54c: whether the task's criteria stand amended since the rejected review
/// and a live registered supervisor ruled on exactly those criteria after it
/// closed.
fn premerge_repair_criteria_amended_with_conn(
    conn: &Connection,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<bool> {
    let Some(rejected) = repair.acceptance.as_deref() else {
        return Ok(false);
    };
    if !conn.table_exists(None, "tasks")? {
        return Ok(false);
    }
    let Some(criteria) = conn
        .query_row(
            "SELECT acceptance_criteria FROM tasks WHERE id = ?1",
            params![task_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let current = cas_types::acceptance_digest(&criteria);
    if current == rejected {
        return Ok(false);
    }
    let Some(resolved_at) = premerge_repair_resolved_at(conn, task_id, repair)? else {
        return Ok(false);
    };
    let decisions = supervisor_decisions_after(conn, task_id, resolved_at)?;
    Ok(decisions
        .into_iter()
        .any(|(_, acceptance)| acceptance.as_deref() == Some(current.as_str())))
}

/// See [`premerge_repair_criteria_amended_with_conn`].
pub fn premerge_repair_criteria_amended(
    cas_dir: &Path,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<bool> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    premerge_repair_criteria_amended_with_conn(&conn, task_id, repair)
}

/// cas-6ef5: fresh, non-revoked, same-task authoritative artifacts published
/// after the rejected dispatch closed and explicitly named by a live
/// registered supervisor's DECISION note recorded after the rejection.
///
/// Naming by `artifact.id` binds that exact non-revoked artifact. Naming by
/// filename binds the newest fresh artifact of that exact name only when that
/// newest artifact is itself non-revoked, so revoking a replacement never
/// resurrects an earlier copy.
fn premerge_repair_named_artifacts_with_conn(
    conn: &Connection,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<Vec<crate::PublishedArtifact>> {
    let Some(resolved_at) = premerge_repair_resolved_at(conn, task_id, repair)? else {
        return Ok(Vec::new());
    };
    let decisions = supervisor_decisions_after(conn, task_id, resolved_at)?;
    if decisions.is_empty() {
        return Ok(Vec::new());
    }
    let mut fresh: Vec<(DateTime<Utc>, crate::PublishedArtifact)> =
        authoritative_task_artifacts_with_conn(conn, task_id)?
            .into_iter()
            .filter(|artifact| valid_artifact_identity(artifact, task_id))
            .filter_map(|artifact| {
                let created_at = parse_rfc3339_utc(&artifact.created_at)?;
                (created_at > resolved_at).then_some((created_at, artifact))
            })
            .collect();
    if fresh.is_empty() {
        return Ok(Vec::new());
    }
    fresh.sort_by(|(at_a, a), (at_b, b)| at_b.cmp(at_a).then_with(|| b.id.cmp(&a.id)));

    // Track the newest fresh artifact per filename (including revoked) so a
    // name-only reference never resurrects an older copy after revocation.
    let mut newest_by_name: HashMap<&str, &crate::PublishedArtifact> = HashMap::new();
    for (_, artifact) in &fresh {
        newest_by_name.entry(artifact.name.as_str()).or_insert(artifact);
    }

    let mut selected: std::collections::BTreeMap<String, (DateTime<Utc>, crate::PublishedArtifact)> =
        std::collections::BTreeMap::new();
    for (decision, _) in &decisions {
        for (created_at, artifact) in &fresh {
            match decision_matches_artifact(decision, artifact, task_id) {
                Some(ArtifactNameMatch::ExactId) => {
                    if artifact.revocation.is_none() {
                        selected
                            .entry(artifact.id.clone())
                            .or_insert_with(|| (*created_at, artifact.clone()));
                    }
                }
                Some(ArtifactNameMatch::ExactName) => {
                    if let Some(&newest) = newest_by_name.get(artifact.name.as_str())
                        && newest.id == artifact.id
                        && newest.revocation.is_none()
                    {
                        selected
                            .entry(artifact.id.clone())
                            .or_insert_with(|| (*created_at, artifact.clone()));
                    }
                }
                None => {}
            }
        }
    }

    let mut ordered: Vec<(DateTime<Utc>, crate::PublishedArtifact)> =
        selected.into_values().collect();
    ordered.sort_by(|(at_a, a), (at_b, b)| at_a.cmp(at_b).then_with(|| a.id.cmp(&b.id)));
    Ok(ordered.into_iter().map(|(_, artifact)| artifact).collect())
}

/// See [`premerge_repair_named_artifacts_with_conn`].
pub fn premerge_repair_named_artifacts(
    cas_dir: &Path,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<Vec<crate::PublishedArtifact>> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    premerge_repair_named_artifacts_with_conn(&conn, task_id, repair)
}

/// cas-e54c / cas-6ef5: whether an unchanged rejected tip earns a fresh review
/// — either because acceptance criteria stand amended with a post-rejection
/// live supervisor DECISION note stamped on those criteria, or because a fresh,
/// non-revoked, same-task authoritative repair artifact is named by a live
/// supervisor DECISION note after the rejection.
pub fn premerge_repair_amended_with_conn(
    conn: &Connection,
    task_id: &str,
    repair: &cas_types::PremergeRepair,
) -> Result<bool> {
    if premerge_repair_criteria_amended_with_conn(conn, task_id, repair)? {
        return Ok(true);
    }
    Ok(!premerge_repair_named_artifacts_with_conn(conn, task_id, repair)?.is_empty())
}

/// Result of recording supervisor-requested changes on a task that was already
/// returned/reopened (`open` or `in_progress`) from an earlier delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReopenedChangesOutcome {
    pub delivery_cycle: u32,
    pub already_recorded: bool,
    pub merge_sources_added: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LifecycleNoteKind {
    RequestChanges,
    OtherLifecycle,
}

fn lifecycle_note_event(block: &str) -> Option<&str> {
    let trimmed = block.trim();
    let (timestamp, rest) = trimmed.strip_prefix('[')?.split_once(']')?;
    chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M").ok()?;
    Some(rest.trim_start())
}

fn classify_lifecycle_note(block: &str) -> Option<(LifecycleNoteKind, &str)> {
    let event = lifecycle_note_event(block)?;
    if let Some(rest) = event.strip_prefix(REQUEST_CHANGES_AUDIT_PREFIX) {
        return Some((LifecycleNoteKind::RequestChanges, rest));
    }
    let is_other = event.starts_with("Reopened:")
        || event.starts_with("Review scope reset:")
        || event.starts_with("Unblocked:")
        || event.starts_with("DECISION: proof scope corrected by supervisor ")
        || event.starts_with("Decision: resume from awaiting_merge for merge recovery. ")
        || event.starts_with("CANCELLED: supervisor ")
        || event.starts_with("reset: force-transitioned ")
        || (event.starts_with("Close rejected:")
            && event.contains("Task parked as awaiting_merge;"))
        || event.starts_with("Closed:");
    is_other.then_some((LifecycleNoteKind::OtherLifecycle, event))
}

fn latest_lifecycle_note_kind(notes: &str) -> Option<LifecycleNoteKind> {
    crate::task_note_markers::note_blocks(notes)
        .into_iter()
        .rev()
        .find_map(|block| classify_lifecycle_note(block).map(|(kind, _)| kind))
}

fn reason_already_in_current_cycle_notes(notes: &str, reason: &str) -> bool {
    for block in crate::task_note_markers::note_blocks(notes).into_iter().rev() {
        let Some((kind, body)) = classify_lifecycle_note(block) else {
            continue;
        };
        match kind {
            LifecycleNoteKind::OtherLifecycle => break,
            LifecycleNoteKind::RequestChanges => {
                let recorded_reason = body
                    .split_once("\n\nBranch handling: ")
                    .map_or(body, |(head, _)| head)
                    .trim();
                if recorded_reason == reason {
                    return true;
                }
            }
        }
    }
    false
}

fn is_already_reopened_delivery_with_conn(
    conn: &Connection,
    task_id: &str,
    status: TaskStatus,
    notes: &str,
    deliverables: &TaskDeliverables,
) -> Result<bool> {
    if !matches!(status, TaskStatus::Open | TaskStatus::InProgress) {
        return Ok(false);
    }
    if deliverables.factory_branch_anchor.is_some() || deliverables.parked_branch.is_some() {
        return Ok(false);
    }
    let latest_lifecycle = latest_lifecycle_note_kind(notes);
    if latest_lifecycle == Some(LifecycleNoteKind::OtherLifecycle) {
        return Ok(false);
    }
    let current_cycle = crate::delivery_cycle::row_counter(deliverables);
    if deliverables
        .premerge_repair
        .as_ref()
        .is_some_and(|repair| repair.repair_cycle == current_cycle)
    {
        return Ok(true);
    }
    let latest_delivery_changes_requested =
        if conn.table_exists(None, "worker_delivery_transactions")?
            && conn.table_exists(None, "worker_completion_receipts")?
        {
            conn.query_row(
                "SELECT t.state
                 FROM worker_delivery_transactions t
                 JOIN worker_completion_receipts r ON t.receipt_id = r.id
                 WHERE t.task_id = ?1 ORDER BY r.created_at DESC LIMIT 1",
                params![task_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .as_deref()
                == Some("changes_requested")
        } else {
            false
        };
    if latest_delivery_changes_requested {
        return Ok(true);
    }
    Ok(latest_lifecycle == Some(LifecycleNoteKind::RequestChanges)
        && (deliverables
            .declined_factory_branch_anchors
            .as_ref()
            .is_some_and(|anchors| !anchors.is_empty())
            || current_cycle >= 2))
}

/// cas-6ef5: whether `task_id` is currently `open` or `in_progress` as the
/// result of an earlier delivery return/auto-reopen (not a never-parked task
/// and not a task closed/reopened/reset since).
pub fn is_already_reopened_delivery(cas_dir: &Path, task_id: &str) -> Result<bool> {
    let store = SqliteVerificationStore::open(cas_dir)?;
    let conn = crate::shared_db::lock_connection(&store.conn)?;
    if !conn.table_exists(None, "tasks")? {
        return Ok(false);
    }
    let Some((status_raw, notes, deliverables_json)): Option<(String, String, String)> = conn
        .query_row(
            "SELECT status, notes, deliverables FROM tasks WHERE id = ?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
    else {
        return Ok(false);
    };
    let status = TaskStatus::from_str(&status_raw)
        .map_err(|error| StoreError::Parse(format!("invalid task status: {error}")))?;
    let deliverables: TaskDeliverables = serde_json::from_str(&deliverables_json)
        .map_err(|error| StoreError::Parse(format!("invalid task deliverables: {error}")))?;
    is_already_reopened_delivery_with_conn(&conn, task_id, status, &notes, &deliverables)
}

/// cas-6ef5: idempotently record supervisor-requested changes on a task that
/// already auto-reopened (`open` or `in_progress`), preserving its status,
/// assignee, lease, delivery cycle, `premerge_repair`, review history, and any
/// concurrent edits to unrelated task fields.
///
/// Returns `Err` if the task is not currently in an already-reopened delivery
/// state under the write lock.
pub fn record_changes_for_reopened_task(
    cas_dir: &Path,
    task_id: &str,
    supervisor_agent_id: &str,
    reason: &str,
    source_commits: &[String],
) -> Result<ReopenedChangesOutcome> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(StoreError::Parse(
            "request_changes requires a non-empty supervisor reason".to_string(),
        ));
    }
    if supervisor_agent_id.trim().is_empty() {
        return Err(StoreError::Parse(
            "request_changes requires an authenticated supervisor".to_string(),
        ));
    }

    SqliteTaskStore::open(cas_dir)?.init()?;
    SqliteEventStore::open(cas_dir)?;
    let store = SqliteVerificationStore::open(cas_dir)?;
    crate::shared_db::lock_connection(&store.conn)?
        .execute_batch(crate::delivery_store::DELIVERY_SCHEMA)?;
    let tx = crate::shared_db::begin_immediate_pooled(&store.conn)?;

    let (status_raw, notes, deliverables_json): (String, String, String) = tx
        .query_row(
            "SELECT status, notes, deliverables FROM tasks WHERE id = ?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => StoreError::TaskNotFound(task_id.to_string()),
            other => StoreError::Database(other),
        })?;
    let status = TaskStatus::from_str(&status_raw)
        .map_err(|error| StoreError::Parse(format!("invalid task status: {error}")))?;
    let mut deliverables: TaskDeliverables = serde_json::from_str(&deliverables_json)
        .map_err(|error| StoreError::Parse(format!("invalid task deliverables: {error}")))?;

    if !is_already_reopened_delivery_with_conn(&tx, task_id, status, &notes, &deliverables)? {
        return Err(StoreError::Parse(format!(
            "task {task_id} changed state before changes could be recorded; inspect the current task and retry"
        )));
    }

    let current_cycle = crate::delivery_cycle::row_counter(&deliverables);
    let mut merge_sources_added = 0usize;
    for source in source_commits {
        if !matches!(source.len(), 40 | 64)
            || !source.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(StoreError::Parse(
                "merge_source requires a full immutable commit SHA".into(),
            ));
        }
        let work_target = deliverables.work_target.clone().ok_or_else(|| {
            StoreError::Parse("merge_source requires a declared task work target".into())
        })?;
        let commit = source.to_ascii_lowercase();
        if !deliverables
            .authorized_merge_sources
            .iter()
            .any(|known| known.commit == commit && known.work_target == work_target)
        {
            deliverables
                .authorized_merge_sources
                .push(cas_types::AuthorizedMergeSource {
                    commit,
                    supervisor_id: supervisor_agent_id.to_string(),
                    work_target,
                });
            merge_sources_added += 1;
        }
    }

    let already_in_notes = reason_already_in_current_cycle_notes(&notes, reason);
    let already_in_events = if tx.table_exists(None, "events")? {
        tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM events
                WHERE entity_type = 'task'
                  AND entity_id = ?1
                  AND event_type = 'task_note_added'
                  AND json_valid(metadata)
                  AND json_extract(metadata, '$.request_changes_reopened_cycle') = ?2
                  AND json_extract(metadata, '$.request_changes_reason') = ?3
            )",
            params![task_id, i64::from(current_cycle), reason],
            |row| row.get::<_, bool>(0),
        )?
    } else {
        false
    };
    let already_recorded = already_in_notes || already_in_events;
    if already_recorded && merge_sources_added == 0 {
        return Ok(ReopenedChangesOutcome {
            delivery_cycle: current_cycle,
            already_recorded: true,
            merge_sources_added: 0,
        });
    }

    let now = Utc::now();
    let recorded_note = (!already_recorded).then(|| {
        format!(
            "[{}] {REQUEST_CHANGES_AUDIT_PREFIX}{reason}",
            now.format("%Y-%m-%d %H:%M")
        )
    });
    let updated_notes = if let Some(note) = &recorded_note {
        let candidate = if notes.is_empty() {
            note.clone()
        } else {
            format!("{notes}\n\n{note}")
        };
        crate::task_note_markers::neutralize_new_markers(&candidate, Some(&notes)).into_owned()
    } else {
        notes
    };
    let updated_deliverables = if merge_sources_added > 0 {
        serde_json::to_string(&deliverables).map_err(|error| {
            StoreError::Parse(format!("failed to serialize task deliverables: {error}"))
        })?
    } else {
        deliverables_json
    };

    let changed = tx.execute(
        "UPDATE tasks
         SET notes = ?2, deliverables = ?3, updated_at = ?4
         WHERE id = ?1 AND status = ?5",
        params![
            task_id,
            updated_notes,
            updated_deliverables,
            now.to_rfc3339(),
            status_raw,
        ],
    )?;
    if changed != 1 {
        return Err(StoreError::Parse(
            "request_changes reopened task update raced".to_string(),
        ));
    }
    if let Some(note) = &recorded_note {
        let event = Event::new(
            EventType::TaskNoteAdded,
            EventEntityType::Task,
            task_id,
            note.clone(),
        )
        .with_session(supervisor_agent_id)
        .with_metadata(serde_json::json!({
            "request_changes_reopened_cycle": current_cycle,
            "request_changes_reason": reason,
        }));
        record_event_with_conn(&tx, &event)?;
    }
    tx.commit()?;
    Ok(ReopenedChangesOutcome {
        delivery_cycle: current_cycle,
        already_recorded,
        merge_sources_added,
    })
}

#[cfg(test)]
pub(super) fn assert_cas_6ef5_reopened_and_named_artifacts(
    cas_dir: &Path,
    task_id: &str,
    receipt: &cas_types::PremergeRepair,
) {
    use crate::EventStore as _;

    assert!(is_already_reopened_delivery(cas_dir, task_id).unwrap());
    let replay_auto =
        record_changes_for_reopened_task(cas_dir, task_id, "owner", "evidence repair", &[])
            .unwrap();
    assert!(
        replay_auto.already_recorded,
        "replaying initial auto-return reason must be idempotent"
    );
    let added = record_changes_for_reopened_task(
        cas_dir,
        task_id,
        "owner",
        "also attach backfill.sql",
        &[],
    )
    .unwrap();
    assert!(!added.already_recorded);
    assert_eq!(added.delivery_cycle, receipt.repair_cycle);
    let replayed = record_changes_for_reopened_task(
        cas_dir,
        task_id,
        "owner",
        "also attach backfill.sql",
        &[],
    )
    .unwrap();
    assert!(replayed.already_recorded);

    let art_store = crate::SqliteArtifactStore::open(cas_dir).unwrap();
    let art_old = art_store
        .record_local(&crate::NewArtifact {
            id: "art-old11111".into(),
            task_id: task_id.into(),
            name: "backfill.sql".into(),
            mime: "application/octet-stream".into(),
            size_bytes: 16,
            sha256: "1".repeat(64),
        })
        .unwrap();
    let art_new = art_store
        .record_local(&crate::NewArtifact {
            id: "art-new22222".into(),
            task_id: task_id.into(),
            name: "backfill.sql".into(),
            mime: "application/octet-stream".into(),
            size_bytes: 24,
            sha256: "2".repeat(64),
        })
        .unwrap();
    {
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        let newer = (Utc::now() + Duration::seconds(5)).to_rfc3339();
        conn.execute(
            "UPDATE artifacts SET created_at = ?2 WHERE id = ?1",
            params![art_new.id, newer],
        )
        .unwrap();
    }
    let event_store = SqliteEventStore::open(cas_dir).unwrap();
    let dec = Event::new(
        EventType::TaskNoteAdded,
        EventEntityType::Task,
        task_id,
        "decision",
    )
    .with_metadata(serde_json::json!({
        "note_type": "decision",
        "supervisor_decision": "Accept backfill.sql for same-commit re-review",
    }));
    event_store.record(&dec).unwrap();
    let named = premerge_repair_named_artifacts(cas_dir, task_id, receipt).unwrap();
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].id, art_new.id);
    art_store.revoke(&art_new.id, "owner", "bad sql").unwrap();
    assert!(
        premerge_repair_named_artifacts(cas_dir, task_id, receipt)
            .unwrap()
            .is_empty(),
        "revoking newest backfill.sql must not silently resurrect older copy"
    );
    let dec_id = Event::new(
        EventType::TaskNoteAdded,
        EventEntityType::Task,
        task_id,
        "decision by id",
    )
    .with_metadata(serde_json::json!({
        "note_type": "decision",
        "supervisor_decision": format!("Use {} instead", art_old.id),
    }));
    event_store.record(&dec_id).unwrap();
    let named_by_id = premerge_repair_named_artifacts(cas_dir, task_id, receipt).unwrap();
    assert_eq!(named_by_id.len(), 1);
    assert_eq!(named_by_id[0].id, art_old.id);
    art_store
        .revoke(&art_old.id, "owner", "cleanup before next cycle")
        .unwrap();
    assert!(
        premerge_repair_named_artifacts(cas_dir, task_id, receipt)
            .unwrap()
            .is_empty()
    );
}
