//! Client for server-protected memory scopes. Negotiation discovers protection
//! established by Cloud without activating a scope.

use cas_store::{
    MemoryIdentity, MemoryPageRecord, MemorySyncDraft, MemorySyncScope, MemorySyncState,
    SqliteStore, StoredMemoryRevision,
};
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::CloudSyncer;
use crate::error::CasError;

const MEMORY_PATH: &str = "/api/sync/memory";
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const PAGE_SIZE: usize = 50;

#[derive(Debug, Serialize)]
pub struct MemoryMutation {
    pub id: String,
    /// Decimal server revision. Use "0" to create.
    pub revision: String,
    /// Keep this ID and payload identical across retries.
    pub client_mutation_id: String,
    #[serde(flatten)]
    pub change: MemoryChange,
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MemoryChange {
    Replace {
        data: Map<String, Value>,
        valid_from: Option<DateTime<Utc>>,
        valid_until: Option<DateTime<Utc>>,
        change_reason: Option<String>,
        source_ids: Vec<String>,
    },
    Delete,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MemoryMutationOutcome {
    Accepted {
        mutation_id: String,
        revision: String,
    },
    Conflict {
        mutation_id: String,
        current_revision: String,
    },
    Rejected {
        mutation_id: String,
        code: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum MemorySyncOutcome {
    Legacy,
    Protected {
        pulled: usize,
        mutations: Vec<MemoryMutationOutcome>,
    },
}

impl MemorySyncOutcome {
    /// Applied revisions and accepted mutations, in pull and push order.
    pub(crate) fn transfer_counts(&self) -> (usize, usize) {
        match self {
            Self::Legacy => (0, 0),
            Self::Protected { pulled, mutations } => (
                *pulled,
                mutations
                    .iter()
                    .filter(|mutation| matches!(mutation, MemoryMutationOutcome::Accepted { .. }))
                    .count(),
            ),
        }
    }
}

/// Scoped outbox and accepted-cache transport for explicit memory operations.
pub struct VersionedMemorySync<'a> {
    syncer: &'a CloudSyncer,
    store: SqliteStore,
    pub(crate) scope: MemorySyncScope,
    http: ureq::Agent,
}

impl CloudSyncer {
    pub(crate) fn sync_project_memory(
        &self,
        team_id: Option<&str>,
    ) -> Result<MemorySyncOutcome, CasError> {
        self.cloud_config.validate_team_only().map_err(CasError::Other)?;
        let root = self.queue.cas_dir();
        let Some(fingerprint) = self.cloud_config.memory_auth_fingerprint() else {
            return Ok(MemorySyncOutcome::Legacy);
        };
        if !root.join("cas.db").is_file() || self.ephemeral_project_refusal().is_some() {
            return Ok(MemorySyncOutcome::Legacy);
        }
        crate::store::detect::guard_implicit_worktree_write(root, "sync protected memory")?;
        let store = SqliteStore::open(root)?;
        if !store.has_memory_sync_schema()? {
            return Ok(MemorySyncOutcome::Legacy);
        }
        let project = self.personal_push_project_id()?;
        let http = ureq::AgentBuilder::new().redirects(0).build();
        let known = store
            .protected_memory_domains(&project)?
            .iter()
            .any(|team| team == team_id.unwrap_or_default());
        let discovery = if known {
            None
        } else {
            // Discovery carries only the project and team. Legacy team-only
            // cycles never need a separate account lookup.
            let body = wire_body(&project, team_id, &json!({ "op": "negotiate" }))?;
            let reply = request(self, &http, MEMORY_PATH, Some(&body))?;
            if reply.is_legacy_negotiation() {
                return Ok(MemorySyncOutcome::Legacy);
            }
            Some(reply)
        };
        let account = request(self, &http, "/api/me", None)?;
        let viewer = if account.status == 200 {
            account.body["user_id"].as_str().map(str::to_owned)
        } else {
            // Use the credential-bound viewer only to process an authorization
            // failure. It cannot stand in for a successful /api/me response.
            store.memory_sync_viewer(&project, team_id, &fingerprint)?
        };
        let viewer = viewer.ok_or_else(|| protocol_error("could not verify the Cloud account"))?;
        let memory = self.versioned_memory(&viewer, team_id)?;
        let observed = memory.store.memory_sync_state(&memory.scope)?;
        let refreshed = memory.refresh_with_account(observed, account, discovery)?;
        memory.drain(refreshed)
    }

    pub(crate) fn authenticated_memory(
        &self,
        team_id: Option<&str>,
    ) -> Result<(VersionedMemorySync<'_>, MemorySyncState), CasError> {
        let root = self.memory_sync_root(team_id)?;
        let project = self.personal_push_project_id()?;
        let fingerprint = self.memory_auth_fingerprint()?;
        let store = SqliteStore::open(root)?;
        // Capture the matching generation before asking Cloud. A denial must
        // not revoke a grant renewed while the request was in flight.
        let cached = store
            .memory_sync_viewer(&project, team_id, &fingerprint)?
            .map(|viewer| {
                let scope = self.memory_sync_scope(viewer, &project, team_id, &fingerprint)?;
                let observed = store.memory_sync_state(&scope)?;
                Ok::<_, CasError>((scope, observed))
            })
            .transpose()?;
        let http = ureq::AgentBuilder::new().redirects(0).build();
        let account = request(self, &http, "/api/me", None)?;
        let (scope, observed) = match account.status {
            401 | 403 => cached.ok_or_else(account_rejected)?,
            200 => {
                let viewer = account.body["user_id"]
                    .as_str()
                    .ok_or_else(|| protocol_error("could not verify the Cloud account"))?;
                match cached {
                    Some((scope, observed)) if scope.viewer_id == viewer => (scope, observed),
                    _ => {
                        let scope =
                            self.memory_sync_scope(viewer.into(), &project, team_id, &fingerprint)?;
                        let observed = store.memory_sync_state(&scope)?;
                        (scope, observed)
                    }
                }
            }
            _ => return Err(protocol_error("could not verify the Cloud account")),
        };
        let memory = VersionedMemorySync {
            syncer: self,
            store,
            scope,
            http,
        };
        let (state, _) = memory
            .refresh_with_account(observed, account, None)?
            .ok_or_else(|| protocol_error("memory scope is not protected"))?;
        Ok((memory, state))
    }

    pub fn versioned_memory(
        &self,
        viewer_id: &str,
        team_id: Option<&str>,
    ) -> Result<VersionedMemorySync<'_>, CasError> {
        let root = self.memory_sync_root(team_id)?;
        let scope = self.memory_sync_scope(
            viewer_id.into(),
            &self.personal_push_project_id()?,
            team_id,
            &self.memory_auth_fingerprint()?,
        )?;
        Ok(VersionedMemorySync {
            syncer: self,
            store: SqliteStore::open(root)?,
            scope,
            http: ureq::AgentBuilder::new().redirects(0).build(),
        })
    }

    fn memory_sync_root(&self, team_id: Option<&str>) -> Result<&std::path::Path, CasError> {
        if team_id.is_some_and(|id| !valid_id(id)) {
            return Err(protocol_error("invalid cache viewer or team"));
        }
        let cas_dir = self.queue.cas_dir();
        if self.push_cas_root.as_deref() != Some(cas_dir) {
            return Err(protocol_error("queue and project use different stores"));
        }
        crate::store::detect::guard_implicit_worktree_write(cas_dir, "sync protected memory")?;
        self.cloud_config
            .validate_team_only()
            .map_err(CasError::Other)?;
        if self.cloud_config.team_only && self.cloud_config.active_team_id().as_deref() != team_id {
            return Err(CasError::Other(
                "protected memory is restricted to the active team".into(),
            ));
        }
        if self.ephemeral_project_refusal().is_some() {
            return Err(CasError::Other(
                "protected memory requires a durable project".into(),
            ));
        }
        if !cas_dir.join("cas.db").is_file() {
            return Err(CasError::Other(
                "protected memory requires an initialized SQLite store".into(),
            ));
        }
        Ok(cas_dir)
    }

    fn memory_auth_fingerprint(&self) -> Result<String, CasError> {
        self.cloud_config
            .memory_auth_fingerprint()
            .ok_or_else(|| CasError::Other("not logged in to Cloud".into()))
    }

    fn memory_sync_scope(
        &self,
        viewer_id: String,
        project: &str,
        team_id: Option<&str>,
        fingerprint: &str,
    ) -> Result<MemorySyncScope, CasError> {
        if !valid_id(&viewer_id) {
            return Err(protocol_error("invalid cache viewer or team"));
        }
        Ok(MemorySyncScope {
            viewer_id,
            auth_fingerprint: fingerprint.into(),
            endpoint_fingerprint: hex::encode(Sha256::digest(
                self.cloud_config.endpoint.trim_end_matches('/').as_bytes(),
            )),
            project_canonical_id: project.into(),
            team_id: team_id.map(str::to_owned),
        })
    }
}

fn account_rejected() -> CasError {
    CasError::Other("Cloud account authorization was rejected".into())
}

impl VersionedMemorySync<'_> {
    /// Persist a draft offline once this credential has verified the scope.
    pub fn enqueue(&self, mutation: MemoryMutation) -> Result<(), CasError> {
        self.queue_mutation(mutation).map(|_| ())
    }

    fn queue_mutation(&self, mut mutation: MemoryMutation) -> Result<MemorySyncDraft, CasError> {
        if !valid_id(&mutation.id)
            || !valid_id(&mutation.client_mutation_id)
            || decimal_revision(&mutation.revision).is_none()
        {
            return Err(protocol_error("invalid mutation identity"));
        }
        if let MemoryChange::Replace {
            data,
            source_ids,
            valid_from,
            valid_until,
            ..
        } = &mut mutation.change
        {
            if ["private_only", "local_only"]
                .iter()
                .any(|key| data.get(*key) == Some(&Value::Bool(true)))
                || ["share", "visibility"]
                    .iter()
                    .any(|key| data.get(*key).and_then(Value::as_str) == Some("private"))
            {
                return Err(CasError::Other(
                    "private memory cannot enter the Cloud outbox".into(),
                ));
            }
            if [valid_from.as_ref(), valid_until.as_ref()]
                .into_iter()
                .flatten()
                .any(|date| {
                    !(1..=9999).contains(&date.year())
                        || date.timestamp_subsec_nanos() >= 1_000_000_000
                        || !date.timestamp_subsec_nanos().is_multiple_of(1_000)
                })
                || valid_from
                    .as_ref()
                    .zip(valid_until.as_ref())
                    .is_some_and(|(from, until)| until <= from)
            {
                return Err(protocol_error(
                    "invalid validity window or timestamp precision",
                ));
            }
            if data
                .remove("source_ids")
                .is_some_and(|embedded| embedded != json!(source_ids))
                || source_ids.len() > PAGE_SIZE
                || !source_ids.iter().all(|id| valid_id(id))
            {
                return Err(protocol_error("invalid source IDs"));
            }
        }
        let payload = serde_json::to_value(&mutation)?;
        wire_body(
            &self.scope.project_canonical_id,
            self.scope.team_id.as_deref(),
            &payload,
        )?;
        let draft = MemorySyncDraft {
            mutation_id: mutation.client_mutation_id,
            entry_id: mutation.id,
            payload,
            rejection: None,
        };
        self.store.enqueue_memory_draft(&self.scope, &draft)?;
        Ok(draft)
    }

    pub fn drafts(&self) -> Result<Vec<MemorySyncDraft>, CasError> {
        Ok(self.store.memory_sync_drafts(&self.scope)?)
    }

    pub fn discard_draft(&self, mutation_id: &str) -> Result<bool, CasError> {
        let Some(state) = self.store.memory_sync_state(&self.scope)? else {
            return Ok(false);
        };
        let Some(draft) = self
            .drafts()?
            .into_iter()
            .find(|draft| draft.mutation_id == mutation_id)
        else {
            return Ok(false);
        };
        self.store
            .settle_memory_draft(&self.scope, &state, &draft, None, false, None)?;
        Ok(true)
    }

    /// Re-authorize, pull any missed deletions, drain drafts, and read back
    /// server judgments. An interrupted request leaves the same draft queued.
    pub fn sync(&self) -> Result<MemorySyncOutcome, CasError> {
        self.drain(self.refresh()?)
    }

    fn drain(
        &self,
        refreshed: Option<(MemorySyncState, usize)>,
    ) -> Result<MemorySyncOutcome, CasError> {
        let Some((mut state, mut pulled)) = refreshed else {
            return Ok(MemorySyncOutcome::Legacy);
        };
        let mut mutations = Vec::new();
        while let Some(draft) = self.store.next_memory_sync_draft(&self.scope, &state)? {
            let (outcome, count) = self.submit_draft(&mut state, &draft)?;
            mutations.push(outcome);
            pulled += count;
        }
        Ok(MemorySyncOutcome::Protected { pulled, mutations })
    }

    pub(crate) fn submit(
        &self,
        mut state: MemorySyncState,
        mutation: MemoryMutation,
    ) -> Result<MemoryMutationOutcome, CasError> {
        let draft = self.queue_mutation(mutation)?;
        self.submit_draft(&mut state, &draft)
            .map(|(outcome, _)| outcome)
    }

    pub(crate) fn read_revisions(
        &self,
        state: MemorySyncState,
        id: &str,
        author_id: Option<&str>,
        at: Option<DateTime<Utc>>,
        limit: usize,
    ) -> Result<Vec<StoredMemoryRevision>, CasError> {
        let owner = author_id.unwrap_or(&self.scope.viewer_id);
        if self.scope.team_id.is_none() && owner != self.scope.viewer_id {
            return Ok(Vec::new());
        }
        let identity = MemoryIdentity {
            owner_id: owner.into(),
            project_canonical_id: self.scope.project_canonical_id.clone(),
            team_id: self.scope.team_id.clone(),
            entry_id: id.into(),
        };
        let revisions = match at {
            Some(at) => self
                .store
                .memory_revision_at(&identity, at)?
                .into_iter()
                .collect(),
            None => self.store.memory_revision_history(&identity, limit)?,
        };
        // Discard the read if the cache changed scope or pulled a deletion
        // concurrently with it.
        if self.store.memory_sync_state(&self.scope)?.as_ref() != Some(&state) {
            return Err(protocol_error("scope changed during history read; retry"));
        }
        Ok(revisions)
    }

    fn refresh(&self) -> Result<Option<(MemorySyncState, usize)>, CasError> {
        let observed = self.store.memory_sync_state(&self.scope)?;
        let account = request(self.syncer, &self.http, "/api/me", None)?;
        self.refresh_with_account(observed, account, None)
    }

    fn refresh_with_account(
        &self,
        observed: Option<MemorySyncState>,
        account: WireReply,
        discovery: Option<WireReply>,
    ) -> Result<Option<(MemorySyncState, usize)>, CasError> {
        if matches!(account.status, 401 | 403) {
            if let Some(state) = observed
                .as_ref()
                .filter(|state| state.matches_credentials(&self.scope))
            {
                self.store
                    .record_memory_scope_access(&self.scope, Some(state), false)?;
            }
            return Err(account_rejected());
        }
        if account.status != 200
            || account.body["user_id"].as_str() != Some(self.scope.viewer_id.as_str())
        {
            return Err(protocol_error(
                "could not verify the cache viewer against the Cloud account",
            ));
        }

        // A concurrent grant supersedes discovery performed without a grant.
        let reply = match discovery.filter(|_| observed.is_none()) {
            Some(reply) => reply,
            None => self.post(&json!({ "op": "negotiate" }))?,
        };
        if observed.is_none() && reply.is_legacy_negotiation() {
            return Ok(None);
        }
        self.check_scope(&reply, observed.as_ref())?;
        match (reply.status, reply.body["protected"].as_bool()) {
            (200, Some(false)) => {
                self.store
                    .record_memory_scope_access(&self.scope, observed.as_ref(), false)?;
                return Err(protocol_error("protected scope downgrade refused"));
            }
            (200, Some(true)) => {}
            _ => return Err(protocol_error("invalid scope negotiation")),
        }

        let mut state =
            self.store
                .record_memory_scope_access(&self.scope, observed.as_ref(), true)?;
        let pulled = self.pull_pages(&mut state)?;
        Ok(Some((state, pulled)))
    }

    fn submit_draft(
        &self,
        state: &mut MemorySyncState,
        draft: &MemorySyncDraft,
    ) -> Result<(MemoryMutationOutcome, usize), CasError> {
        let reply = self.post(&draft.payload)?;
        self.check_scope(&reply, Some(state))?;
        let (outcome, rejection, deleted) = draft_outcome(&reply, draft)?;
        let refresh = deleted || !matches!(outcome, MemoryMutationOutcome::Rejected { .. });
        let deletion_revision = match &outcome {
            MemoryMutationOutcome::Accepted { revision, .. } if deleted => Some(revision.as_str()),
            _ => None,
        };
        self.store.settle_memory_draft(
            &self.scope,
            state,
            draft,
            rejection.as_deref(),
            deleted,
            deletion_revision,
        )?;
        let pulled = if refresh { self.pull_pages(state)? } else { 0 };
        Ok((outcome, pulled))
    }

    fn pull_pages(&self, state: &mut MemorySyncState) -> Result<usize, CasError> {
        let mut pulled = 0;
        loop {
            let reply =
                self.post(&json!({ "op": "pull", "cursor": state.cursor, "limit": PAGE_SIZE }))?;
            self.check_scope(&reply, Some(state))?;
            if reply.status != 200 {
                return Err(protocol_error(&format!(
                    "page request failed (HTTP {})",
                    reply.status
                )));
            }
            let page: MemoryPage = serde_json::from_value(reply.body)?;
            if page.entry_versions.len() > PAGE_SIZE
                || page.next_cursor.is_empty()
                || ((page.has_more || !page.entry_versions.is_empty())
                    && state.cursor.as_deref() == Some(&page.next_cursor))
                || (page.has_more && page.entry_versions.is_empty())
            {
                return Err(protocol_error("invalid page or cursor progress"));
            }
            let records: Vec<_> = page
                .entry_versions
                .into_iter()
                .map(WireRecord::into_record)
                .collect::<Result<_, _>>()?;
            *state = self.store.apply_memory_sync_page(
                &self.scope,
                state,
                &records,
                &page.next_cursor,
            )?;
            pulled += records.len();
            if !page.has_more {
                return Ok(pulled);
            }
        }
    }

    fn check_scope(
        &self,
        reply: &WireReply,
        observed: Option<&MemorySyncState>,
    ) -> Result<(), CasError> {
        let reason = reply.body["error"].as_str();
        if matches!(
            (reply.status, reason),
            (401, _) | (403, Some("scope_revoked"))
        ) {
            if let Some(state) = observed {
                self.store
                    .record_memory_scope_access(&self.scope, Some(state), false)?;
            }
            return Err(protocol_error("scope access revoked"));
        }
        if reply.body["memory_versions"].as_u64() != Some(1) {
            return Err(protocol_error("Cloud did not negotiate memory_versions=1"));
        }
        if (reply.status, reason) == (409, Some("scope_not_protected")) {
            self.store
                .record_memory_scope_access(&self.scope, observed, false)?;
            return Err(protocol_error("protected scope downgrade refused"));
        }
        Ok(())
    }

    fn post(&self, operation: &Value) -> Result<WireReply, CasError> {
        let body = wire_body(
            &self.scope.project_canonical_id,
            self.scope.team_id.as_deref(),
            operation,
        )?;
        request(self.syncer, &self.http, MEMORY_PATH, Some(&body))
    }
}

fn wire_body(project: &str, team: Option<&str>, operation: &Value) -> Result<String, CasError> {
    let mut body = operation
        .as_object()
        .cloned()
        .ok_or_else(|| protocol_error("request payload must be a JSON object"))?;
    body.insert("memory_versions".into(), json!(1));
    body.insert("project_canonical_id".into(), json!(project));
    body.insert("team_id".into(), json!(team));
    let body = serde_json::to_string(&body)?;
    if body.len() > MAX_REQUEST_BYTES {
        return Err(protocol_error("request exceeds 64 KiB"));
    }
    Ok(body)
}

fn request(
    syncer: &CloudSyncer,
    http: &ureq::Agent,
    path: &str,
    body: Option<&str>,
) -> Result<WireReply, CasError> {
    let config = &syncer.cloud_config;
    let url = format!("{}{path}", config.endpoint.trim_end_matches('/'));
    let token = config
        .token
        .as_deref()
        .ok_or_else(|| CasError::Other("not logged in to Cloud".into()))?;
    let request = http
        .request(if body.is_some() { "POST" } else { "GET" }, &url)
        .timeout(syncer.config.timeout)
        .set("Authorization", &format!("Bearer {token}"));
    let response = match body {
        Some(body) => request
            .set("Content-Type", "application/json")
            .send_string(body),
        None => request.call(),
    };
    let response = match response {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(error)) => {
            return Err(CasError::Other(format!(
                "protected memory network error: {error}"
            )));
        }
    };
    let status = response.status();
    let body = match response.into_json() {
        Ok(body) => body,
        Err(_) if status != 200 => Value::Null,
        Err(_) => return Err(protocol_error("invalid Cloud JSON response")),
    };
    Ok(WireReply { status, body })
}

fn draft_outcome(
    reply: &WireReply,
    draft: &MemorySyncDraft,
) -> Result<(MemoryMutationOutcome, Option<String>, bool), CasError> {
    let mutation_id = draft.mutation_id.clone();
    match (reply.status, reply.body["error"].as_str()) {
        (200, None) => {
            let expected = draft.payload["revision"]
                .as_str()
                .and_then(decimal_revision)
                .and_then(|base| base.checked_add(1));
            let revision = reply.body["revision"].as_str().unwrap_or_default();
            if reply.body["id"].as_str() != Some(draft.entry_id.as_str())
                || reply.body["client_mutation_id"].as_str() != Some(mutation_id.as_str())
                || decimal_revision(revision).is_none()
                || decimal_revision(revision) != expected
            {
                return Err(protocol_error("mutation receipt did not match draft"));
            }
            Ok((
                MemoryMutationOutcome::Accepted {
                    mutation_id,
                    revision: revision.into(),
                },
                None,
                draft.payload["op"] == "delete",
            ))
        }
        (409, Some("revision_conflict")) => {
            let current_revision = reply.body["current_revision"]
                .as_str()
                .filter(|number| decimal_revision(number).is_some())
                .ok_or_else(|| protocol_error("conflict did not carry a valid revision"))?
                .to_owned();
            let rejection =
                json!({ "error": "revision_conflict", "current_revision": current_revision });
            Ok((
                MemoryMutationOutcome::Conflict {
                    mutation_id,
                    current_revision,
                },
                Some(rejection.to_string()),
                false,
            ))
        }
        (410, Some("entry_deleted")) => Ok((
            MemoryMutationOutcome::Rejected {
                mutation_id,
                code: "entry_deleted".into(),
            },
            None,
            true,
        )),
        (
            400 | 403 | 404 | 409 | 413,
            Some(
                code @ ("invalid_request" | "invalid_validity" | "invalid_source_ids"
                | "private_memory" | "not_author" | "entry_not_found"
                | "mutation_id_reused" | "payload_too_large"),
            ),
        ) => Ok((
            MemoryMutationOutcome::Rejected {
                mutation_id,
                code: code.into(),
            },
            Some(json!({ "error": code }).to_string()),
            false,
        )),
        _ => Err(protocol_error(&format!(
            "mutation interrupted (HTTP {})",
            reply.status
        ))),
    }
}

struct WireReply {
    body: Value,
    status: u16,
}

impl WireReply {
    fn is_legacy_negotiation(&self) -> bool {
        matches!(self.status, 404 | 405)
            || (self.status == 200
                && self.body["memory_versions"].as_u64() == Some(1)
                && self.body["protected"].as_bool() == Some(false))
    }
}

#[derive(Deserialize)]
struct MemoryPage {
    entry_versions: Vec<WireRecord>,
    next_cursor: String,
    has_more: bool,
}

#[derive(Deserialize)]
struct WireRecord {
    id: String,
    #[serde(default)]
    deleted: bool,
    #[serde(flatten)]
    record: Map<String, Value>,
}

impl WireRecord {
    fn into_record(self) -> Result<MemoryPageRecord, CasError> {
        if !valid_id(&self.id) {
            return Err(protocol_error("invalid entry ID in memory page"));
        }
        if self.deleted {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Tombstone {
                author_id: String,
                revision: String,
            }
            let tombstone: Tombstone = serde_json::from_value(Value::Object(self.record))?;
            Ok(MemoryPageRecord::Deleted {
                id: self.id,
                author_id: tombstone.author_id,
                revision: tombstone.revision,
            })
        } else {
            Ok(MemoryPageRecord::Snapshot {
                id: self.id,
                revision: serde_json::from_value(Value::Object(self.record))?,
            })
        }
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.encode_utf16().count() <= 512 && !id.chars().any(|ch| ch <= '\u{1f}')
}

fn decimal_revision(value: &str) -> Option<i64> {
    value
        .parse::<i64>()
        .ok()
        .filter(|number| *number >= 0 && number.to_string() == value)
}

fn protocol_error(message: &str) -> CasError {
    CasError::Other(format!("protected memory protocol error: {message}"))
}

#[cfg(test)]
pub(crate) mod tests;
