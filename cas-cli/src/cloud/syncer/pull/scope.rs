use std::cell::RefCell;
use std::collections::BTreeMap;

use serde::de::DeserializeOwned;

use super::PULL_PATH;
use crate::cloud::project_ids_match as canonical_project_ids_match;
use crate::error::CasError;

/// One deduplicated project-scoping warning observed during a pull or doctor
/// contamination scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyncWarningSummary {
    pub entity_kind: String,
    pub project: String,
    pub count: usize,
}

thread_local! {
    static WARNING_SINK: RefCell<Option<BTreeMap<(String, String), usize>>> = const { RefCell::new(None) };
}

/// Collect project-scope warnings for a bounded operation. The normal cloud
/// pull path has no collector and therefore logs the original warning through
/// tracing without writing directly to stderr.
pub(crate) fn collect_sync_warnings<T>(
    operation: impl FnOnce() -> T,
) -> (T, Vec<SyncWarningSummary>) {
    WARNING_SINK.with(|sink| {
        let previous = sink.replace(Some(BTreeMap::new()));
        let result = operation();
        let collected = sink.replace(previous).unwrap_or_default();
        let warnings = collected
            .into_iter()
            .map(|((entity_kind, project), count)| SyncWarningSummary {
                entity_kind,
                project,
                count,
            })
            .collect();
        (result, warnings)
    })
}

pub(super) fn record_project_warning(entity_kind: &str, project: &str, message: &str) {
    let collected = WARNING_SINK.with(|sink| {
        sink.borrow_mut()
            .as_mut()
            .map(|warnings| {
                *warnings
                    .entry((entity_kind.to_string(), project.to_string()))
                    .or_default() += 1;
            })
            .is_some()
    });
    if collected {
        return;
    }

    tracing::debug!("[Cassy sync] WARNING: {message}");
}

/// Deserialize one raw pull entity while retaining its wire identifier in any
/// error. Pull payloads are raw JSON specifically so one malformed row does
/// not abort the rest of a sync; without this boundary the resulting warning
/// was un-actionable because it named neither the row nor its entity type.
pub(crate) fn deserialize_pulled_entity<T: DeserializeOwned>(
    mut raw: serde_json::Value,
    entity_type: &str,
) -> Result<T, String> {
    if entity_type == "task" {
        normalize_legacy_task_nulls(&mut raw);
    }
    let id = raw
        .get("id")
        .or_else(|| raw.get("entity_id"))
        .or_else(|| raw.get("commit_hash"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<missing-id>")
        .to_owned();
    serde_json::from_value(raw)
        .map_err(|error| format!("{entity_type} deserialize error (id={id}): {error}"))
}

/// Legacy task rows used nullable JSON columns for fields that are now typed.
/// An explicit JSON `null` does not trigger serde's `#[serde(default)]`, so
/// normalize those old values at the wire boundary before deserialization.
/// `metadata` is retained as an empty object for newer task models that may
/// expose it; the current task model ignores this compatibility field.
fn normalize_legacy_task_nulls(raw: &mut serde_json::Value) {
    let Some(object) = raw.as_object_mut() else {
        return;
    };
    if object
        .get("metadata")
        .is_some_and(serde_json::Value::is_null)
    {
        object.insert("metadata".to_string(), serde_json::json!({}));
    }
    for field in ["depth", "deliverables"] {
        if object.get(field).is_some_and(serde_json::Value::is_null) {
            object.remove(field);
        }
    }
}

pub(super) fn pull_wire_id(raw: &serde_json::Value) -> &str {
    raw.get("id")
        .or_else(|| raw.get("entity_id"))
        .or_else(|| raw.get("commit_hash"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<missing-id>")
}

pub(super) fn pull_scope_rejection(
    raw: &serde_json::Value,
    current_project_id: &str,
) -> (&'static str, String) {
    let id = pull_wire_id(raw);
    match row_attribution(raw) {
        Some((project, "origin_project")) => (
            "pull_foreign_origin",
            format!(
                "foreign origin_project '{project}' for {id} (requested scope '{current_project_id}')"
            ),
        ),
        Some((project, _)) => (
            "pull_project_scope",
            format!(
                "project scope '{project}' for {id} does not match requested scope '{current_project_id}'"
            ),
        ),
        None => (
            "pull_missing_project",
            format!("no project identity for {id} (requested scope '{current_project_id}')"),
        ),
    }
}

/// The row's own statement of which project it belongs to.
///
/// `origin_project` is written by the client that created the row and travels
/// with it. It is the only field on a pulled row that survives replication
/// intact — see [`row_attribution`].
pub(super) fn row_origin_project(raw: &serde_json::Value) -> Option<&str> {
    raw.get("origin_project")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|origin| !origin.is_empty())
}

/// Which project a pulled row actually belongs to (GH #701).
///
/// # Why `origin_project` outranks the scope stamp
///
/// The cloud stamps every row it returns with `project_id = <the scope you
/// asked for>`, so that field says nothing about ownership — it is an echo of
/// the request. Measured on this account 2026-09-03:
/// `GET /api/sync/pull?project_id=richards-llc-accounting` returns **1** task
/// and **3,002** task-dependency rows, and all 3,002 are stamped
/// `project_id: "richards-llc-accounting"` while carrying
/// `origin_project: "cas-src"`. Reading the stamp first — which is what this
/// client did — admits every one of them, which is the inflow behind the
/// foreign-row growth in GH #701 (1,772 → 1,862 rows across 9 → 12 projects,
/// three of them ephemeral probes).
///
/// So attribution reads `origin_project` **first**, and falls back to the scope
/// stamp only when the row does not carry one. That fallback is load-bearing,
/// not laziness: rows written before `origin_project` existed have no origin,
/// and rejecting those would silently drop real history instead of fixing the
/// leak.
///
/// Comparison runs through `project_ids_match`, so a legacy spelling folded by
/// the cloud's alias record (GH #669) is still recognized as this project's own.
pub(super) fn row_attribution<'a>(raw: &'a serde_json::Value) -> Option<(&'a str, &'static str)> {
    if let Some(origin) = row_origin_project(raw) {
        return Some((origin, "origin_project"));
    }
    raw.get("project_canonical_id")
        .or_else(|| raw.get("project_id"))
        .and_then(serde_json::Value::as_str)
        .map(|scope| (scope, "project_id"))
}

pub(crate) fn task_dependency_matches_project(
    raw: &serde_json::Value,
    current_project_id: &str,
) -> bool {
    let edge_id = raw
        .get("id")
        .or_else(|| raw.get("entity_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<unknown>");
    match row_attribution(raw) {
        Some((project, _)) if project_ids_match(project, current_project_id) => true,
        Some((project, field)) => {
            tracing::debug!(
                "[Cassy sync] WARNING: skipping task dependency '{edge_id}' from foreign project '{project}' (by {field}; expected '{current_project_id}')"
            );
            false
        }
        None => {
            tracing::debug!(
                "[Cassy sync] WARNING: parking task dependency '{edge_id}' — no project identity (expected '{current_project_id}')"
            );
            false
        }
    }
}

const PROPOSAL_PROVENANCE_BEGIN: &str = "--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---";
const PROPOSAL_PROVENANCE_END: &str = "--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---";

fn render_provenance_value(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"(unrenderable)\"".to_string())
}

fn unique_complete_provenance_block(notes: &str) -> Option<(usize, usize)> {
    let begins = notes
        .match_indices(PROPOSAL_PROVENANCE_BEGIN)
        .collect::<Vec<_>>();
    let ends = notes
        .match_indices(PROPOSAL_PROVENANCE_END)
        .collect::<Vec<_>>();
    if begins.len() != 1 || ends.len() != 1 {
        return None;
    }
    let start = begins[0].0;
    let end = ends[0].0 + PROPOSAL_PROVENANCE_END.len();
    let marker_is_line = |offset: usize, marker_len: usize| {
        (offset == 0 || notes.as_bytes().get(offset.wrapping_sub(1)) == Some(&b'\n'))
            && (offset + marker_len == notes.len()
                || notes.as_bytes().get(offset + marker_len) == Some(&b'\n'))
    };
    (start < ends[0].0
        && marker_is_line(start, PROPOSAL_PROVENANCE_BEGIN.len())
        && marker_is_line(ends[0].0, PROPOSAL_PROVENANCE_END.len()))
    .then_some((start, end))
}

/// Remove the renderer's marker block from ordinary task text. The caller
/// persists the body through the untrusted sink, then appends this block with
/// `TaskStore::append_trusted_note`. A note block alone is never attestation.
pub(crate) fn take_rendered_provenance(
    notes: &mut String,
    rendered_from_provenance: bool,
) -> Option<String> {
    if !rendered_from_provenance {
        return None;
    }
    let (start, end) = unique_complete_provenance_block(notes)?;
    let rendered = notes[start..end].to_string();
    *notes = format!("{}{}", &notes[..start], &notes[end..])
        .trim()
        .to_string();
    Some(rendered)
}

/// cas-3556: whether text carries a proposal provenance marker. Only
/// `render_task_proposal_provenance` writes the block; agent note writes that
/// contain a marker are refused so a forged block never reaches the notes.
pub(crate) fn contains_proposal_provenance_marker(text: &str) -> bool {
    text.lines().any(|line| {
        [
            PROPOSAL_PROVENANCE_BEGIN,
            PROPOSAL_PROVENANCE_END,
            "--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---",
            "--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---",
        ]
        .iter()
        .any(|marker| line.starts_with(marker))
    })
}

/// cas-3556: remember a pulled, server-attested accepted proposal as this
/// project's task. Ownership checks read only this record, never notes; the
/// row is written only when the provenance attests this very task id and
/// this project as its target.
pub(crate) fn record_pulled_accepted_proposal(
    cas_root: &std::path::Path,
    raw: &serde_json::Value,
    current_project_id: &str,
) {
    if !accepted_proposal_targets_project(raw, current_project_id) {
        return;
    }
    let Some(provenance) = raw.get("proposal_provenance").and_then(|value| {
        serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(value.clone())
            .ok()
    }) else {
        return;
    };
    let server = &provenance.server_attested;
    if let Err(error) = cas_store::record_accepted_proposal_target(
        cas_root,
        &server.target_task_id,
        &server.proposal_id,
        &server.target_project_canonical_id,
    ) {
        tracing::warn!(task_id = %server.target_task_id, %error, "could not record accepted proposal");
    }
}

/// Persist proposal provenance visibly in the ordinary local task record.
/// The cloud proposal row remains authoritative; this rendering is explicitly
/// labeled and is refreshed whenever the materialized task is pulled.
/// Returns whether valid server provenance was available to render.
pub(crate) fn render_task_proposal_provenance(raw: &mut serde_json::Value) -> bool {
    let Some(raw_provenance) = raw.get("proposal_provenance").cloned() else {
        return false;
    };
    let Ok(provenance) =
        serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(raw_provenance)
    else {
        return false;
    };
    let server = &provenance.server_attested;
    let client = &provenance.client_asserted;
    let rendered = format!(
        "{PROPOSAL_PROVENANCE_BEGIN}\n  proposal_id: {}\n  target_task_id: {}\n  creator_user_id: {}\n  team_id: {}\n  origin_project_canonical_id: {}\n  target_project_canonical_id: {}\n  received_at: {}\n  client_request_id: {}\n--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---\n\n--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---\n  origin_session_id: {}\n  origin_agent_id: {}\n  origin_agent_name: {}\n  origin_agent_role: {}\n  client_version: {}\n  client_build: {}\n{PROPOSAL_PROVENANCE_END}",
        render_provenance_value(&server.proposal_id),
        render_provenance_value(&server.target_task_id),
        render_provenance_value(&server.creator_user_id),
        render_provenance_value(&server.team_id),
        render_provenance_value(&server.origin_project_canonical_id),
        render_provenance_value(&server.target_project_canonical_id),
        render_provenance_value(&server.received_at),
        render_provenance_value(&server.client_request_id),
        client
            .origin_session_id
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .origin_agent_id
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .origin_agent_name
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .origin_agent_role
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .client_version
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
        client
            .client_build
            .as_deref()
            .map(render_provenance_value)
            .unwrap_or_else(|| "(not asserted)".to_string()),
    );
    let notes = raw
        .get("notes")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let updated = if let Some((start, end)) = unique_complete_provenance_block(notes) {
        format!("{}{}{}", &notes[..start], rendered, &notes[end..])
    } else if notes.split("\n\n").any(is_provenance_paragraph) {
        // cas-a8e2: a row that already holds several (or partial) copies is
        // normalised to the one freshly rendered block, kept where the first was.
        let mut kept = Vec::new();
        for paragraph in notes.split("\n\n") {
            if !is_provenance_paragraph(paragraph) {
                kept.push(paragraph);
            } else if !kept.contains(&rendered.as_str()) {
                kept.push(rendered.as_str());
            }
        }
        kept.join("\n\n")
    } else if notes.is_empty() {
        rendered
    } else {
        format!("{}\n\n{}", notes.trim_end(), rendered)
    };
    raw["notes"] = serde_json::Value::String(updated);
    true
}

/// cas-a8e2: one section (server-attested or client-asserted) of a rendered
/// provenance block, as one `\n\n`-separated notes paragraph.
pub(super) fn is_provenance_paragraph(paragraph: &str) -> bool {
    let paragraph = paragraph.trim();
    (paragraph.starts_with(PROPOSAL_PROVENANCE_BEGIN)
        && paragraph.ends_with("--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---"))
        || (paragraph.starts_with("--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---")
            && paragraph.ends_with(PROPOSAL_PROVENANCE_END))
}

/// Build a project-scoped `/api/sync/pull` URL, **failing closed** when the
/// supplied project scope cannot be resolved. The resolver parameter is kept
/// as a small test seam for the unresolvable (`None`) branch.
pub(crate) fn build_scoped_pull_url_with(
    endpoint: &str,
    extra_params: &[String],
    resolve_project_id: impl FnOnce() -> Option<String>,
) -> Result<(String, String), CasError> {
    let project_id = resolve_project_id().ok_or_else(|| {
        CasError::Other("Cannot pull: not inside a CAS project directory".to_string())
    })?;
    let mut params: Vec<String> = extra_params.to_vec();
    params.push(format!("project_id={}", project_id.replace('/', "%2F")));
    let url = format!("{endpoint}{PULL_PATH}?{}", params.join("&"));
    Ok((url, project_id))
}

/// Check whether a raw JSON entity belongs to the current project.
///
/// Returns `true` if the entity should be accepted, `false` if it should be skipped.
///
/// An entity is accepted only when its `project_canonical_id` or `project_id` field
/// is a string that exactly matches `current_project_id`. All other cases — missing
/// field, null field, wrong project, or unexpected type — are rejected. The legacy
/// "no field = accept" and "null = accept" paths have been removed now that the cloud
/// always echoes `project_id` in every pull-response row (cas-6479).
/// The per-row ingest guard. Shared with the knowledge pull (`knowledge.rs`)
/// so both directions of the sync client apply *one* definition of "is this
/// row mine", rather than a second implementation that can drift from this one.
///
/// Project identities are compared through the canonical cloud normalizer so
/// a legacy remote-shaped row can match an explicit bare-slug pin. Values that
/// normalize to different host/org/repository identities remain foreign.
pub(crate) fn entity_matches_project(
    raw: &serde_json::Value,
    current_project_id: &str,
    entity_kind: &str,
) -> bool {
    let entity_id = raw
        .get("id")
        .and_then(|value| value.as_str())
        .unwrap_or("<unknown>");

    // Accepted cross-project proposals are the one deliberate exception to
    // the origin-first rule below. Their task row belongs to the receiving
    // project, while `origin_project` records the proposing project. The
    // server-attested provenance binds the exception to both the requested
    // target scope and the exact task id; an ordinary foreign row cannot pass
    // this predicate.
    if entity_kind == "task" {
        if accepted_proposal_targets_project(raw, current_project_id) {
            return true;
        }
        if accepted_proposal_origin_project(raw, current_project_id) {
            return false;
        }
    }

    // GH #701: the row's own `origin_project` outranks the server's scope
    // stamp. See `row_attribution` for the measurement that forced this — the
    // stamp is an echo of the requested scope, so reading it first admits
    // every replicated row as native.
    if let Some(origin) = row_origin_project(raw) {
        if project_ids_match(origin, current_project_id) {
            return true;
        }
        record_project_warning(
            entity_kind,
            origin,
            &format!(
                "skipping {entity_kind} '{entity_id}' — origin project '{origin}' is not \
                 '{current_project_id}' (the row was replicated into this scope)"
            ),
        );
        return false;
    }

    // Check both field names the server might use
    let project_field = raw
        .get("project_canonical_id")
        .or_else(|| raw.get("project_id"));

    match project_field {
        None => {
            // Missing field — cloud now always includes project_id; treat as unscoped/foreign.
            record_project_warning(
                entity_kind,
                "<missing>",
                &format!(
                    "skipping {entity_kind} '{entity_id}' — no project_id field (expected '{current_project_id}')"
                ),
            );
            false
        }
        Some(serde_json::Value::Null) => {
            // Explicitly null — no longer accepted; cloud must scope all entities.
            record_project_warning(
                entity_kind,
                "<null>",
                &format!(
                    "skipping {entity_kind} '{entity_id}' — null project_id (expected '{current_project_id}')"
                ),
            );
            false
        }
        Some(serde_json::Value::String(s)) => {
            if project_ids_match(s, current_project_id) {
                true
            } else {
                record_project_warning(
                    entity_kind,
                    s,
                    &format!(
                        "skipping {entity_kind} '{entity_id}' from foreign project '{s}' (expected '{current_project_id}')"
                    ),
                );
                false
            }
        }
        Some(_) => {
            // Unexpected type — reject; unexpected field shapes shouldn't be silently accepted.
            record_project_warning(
                entity_kind,
                "<invalid>",
                &format!(
                    "skipping {entity_kind} '{entity_id}' — unexpected project_id type (expected string '{current_project_id}')"
                ),
            );
            false
        }
    }
}

fn accepted_proposal_targets_project(raw: &serde_json::Value, current_project_id: &str) -> bool {
    let Some(task_id) = raw.get("id").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let Some(raw_provenance) = raw.get("proposal_provenance") else {
        return false;
    };
    let Ok(provenance) = serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(
        raw_provenance.clone(),
    ) else {
        return false;
    };
    let server = &provenance.server_attested;
    if server.target_task_id != task_id
        || !project_ids_match(&server.target_project_canonical_id, current_project_id)
    {
        return false;
    }

    // Keep the normal server-scope requirement in force. The exception is
    // only for the origin-vs-target ownership distinction, never for a row
    // that lacks or contradicts the target scope stamp.
    let Some(server_scope) = task_wire_cloud_project(raw) else {
        return false;
    };
    if !project_ids_match(server_scope, current_project_id) {
        return false;
    }
    raw.get("origin_project")
        .and_then(serde_json::Value::as_str)
        .is_none_or(|origin| project_ids_match(origin, &server.origin_project_canonical_id))
}

fn accepted_proposal_origin_project(raw: &serde_json::Value, current_project_id: &str) -> bool {
    let Some(task_id) = raw.get("id").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let Some(raw_provenance) = raw.get("proposal_provenance") else {
        return false;
    };
    let Ok(provenance) = serde_json::from_value::<crate::cloud::task_proposals::ProposalProvenance>(
        raw_provenance.clone(),
    ) else {
        return false;
    };
    let server = &provenance.server_attested;
    server.target_task_id == task_id
        && project_ids_match(&server.origin_project_canonical_id, current_project_id)
        && raw
            .get("origin_project")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|origin| project_ids_match(origin, &server.origin_project_canonical_id))
        && task_wire_cloud_project(raw)
            .is_some_and(|scope| project_ids_match(scope, &server.target_project_canonical_id))
}

pub(super) fn project_ids_match(candidate: &str, current: &str) -> bool {
    canonical_project_ids_match(candidate, current)
}

/// Return the project key the cloud attached to a task row, when one exists.
///
/// This key is only used to recognize an owner row (its origin matches the
/// key). It is never copied into `origin_project`: the cloud fills it from the
/// requested scope, so a foreign row without an origin carries the puller's
/// own project here (cas-7a63). Rows without an origin are parked.
pub(super) fn task_wire_cloud_project(raw: &serde_json::Value) -> Option<&str> {
    ["project_canonical_id", "project_id"]
        .into_iter()
        .find_map(|field| {
            raw.get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|project| !project.is_empty())
        })
}

#[cfg(test)]
mod tests;
