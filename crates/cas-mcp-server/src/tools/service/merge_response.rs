use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{CallToolResult, ContentBlock, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{CasService, mutation_receipt::Receipt};
use crate::tools::core::workflow::premerge_verification as premerge;

type ToolResult = Result<CallToolResult, rmcp::ErrorData>;
pub type Joined = Result<ToolResult, tokio::task::JoinError>;

pub(super) enum Admission {
    Start(MutationResponseReceipt),
    Replay(CallToolResult),
}

#[derive(Deserialize, Serialize)]
struct SpawnDispatch {
    receipt_id: String,
    fingerprint: String,
}

/// What the receipt answers for: a merge, a spawn admission or (cas-c475,
/// GH #2323) a supervisor test-receipt record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Merge,
    Spawn,
    Record,
}

#[derive(Clone)]
pub(super) struct MutationResponseReceipt {
    id: String,
    path: PathBuf,
    task: Option<String>,
    source: Option<String>,
    kind: Kind,
    allow_trunk: bool,
    _merge_owner: Option<Arc<File>>,
}

impl MutationResponseReceipt {
    pub(super) fn begin(root: &Path, arguments: Option<&serde_json::Map<String, Value>>, kind: Kind) -> io::Result<Admission> {
        let spawn = kind == Kind::Spawn;
        let get = |key| arguments.and_then(|args| args.get(key)).and_then(Value::as_str).map(str::to_string);
        if kind == Kind::Record {
            return Self::begin_record(root, get("task_id"), get("payload"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let task = get("task_id").or_else(|| {
            if !spawn { return None; }
            let ids = arguments?.get("task_ids")?.as_array()?;
            let [task] = ids.as_slice() else { return None };
            task.as_str().map(str::to_string)
        });
        let directory = if spawn { "spawn-receipts" } else { "merge-receipts" };
        let receipt = Self { path: root.join(directory).join(format!("{id}.json")), id,
            task, source: get("id"), kind, _merge_owner: None,
            allow_trunk: arguments.and_then(|args| args.get("allow_trunk")).and_then(Value::as_bool).unwrap_or(false) };
        if kind == Kind::Merge && receipt.task.is_some() {
            return receipt.begin_tracked_merge(arguments);
        }
        let explicit = spawn.then(|| get("request_id")).flatten()
            .map(|key| uuid::Uuid::parse_str(&key)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error)))
            .transpose()?;
        if !spawn || (receipt.task.is_none() && explicit.is_none()) {
            receipt.save(json!({"state":"preparing", "mutation_outcome":"IN_PROGRESS"}))?;
            return Ok(Admission::Start(receipt));
        }
        let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&arguments)?));
        let identity = explicit.map(|key| key.to_string()).unwrap_or_else(|| fingerprint.clone());
        let scope = (std::env::var("CAS_FACTORY_SESSION").ok(), std::env::var("CAS_AGENT_NAME").ok(), identity);
        let key = Sha256::digest(serde_json::to_vec(&scope)?);
        let directory = root.join("spawn-dispatches");
        std::fs::create_dir_all(&directory)?;
        let dispatch = directory.join(format!("{key:x}.json"));
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(directory.join(format!("{key:x}.lock")))?;
        let _wait = cas_store::wait_budget::bound_waits_for(Duration::from_millis(100));
        cas_store::wait_budget::lock_file_exclusive_within_budget(&lock, "spawn dispatch")?;
        let binding = SpawnDispatch { receipt_id: receipt.id.clone(), fingerprint };
        match std::fs::read(&dispatch) {
            Ok(bytes) => {
                let existing: SpawnDispatch = serde_json::from_slice(&bytes)?;
                if existing.fingerprint != binding.fingerprint {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "spawn request_id was already used with different arguments"));
                }
                let id = uuid::Uuid::parse_str(&existing.receipt_id)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?.to_string();
                let path = receipt.path.with_file_name(format!("{id}.json"));
                let value: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
                let outcome = value["mutation_outcome"].as_str().unwrap_or("UNKNOWN");
                let request_id = value["request_id"].as_i64();
                if explicit.is_some() || !implicit_spawn_settled(root, outcome, request_id) {
                    let previous = Self { id, path, ..receipt };
                    let connector_notice = value["connector_notice"].as_str().unwrap_or_default();
                    return Ok(Admission::Replay(previous.spawn_answer(
                        outcome,
                        request_id,
                        connector_notice,
                    )));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        receipt.save(json!({"state":"preparing", "mutation_outcome":"IN_PROGRESS"}))?;
        persist_json(&dispatch, &binding)?;
        Ok(Admission::Start(receipt))
    }

    fn begin_tracked_merge(mut self, arguments: Option<&serde_json::Map<String, Value>>) -> io::Result<Admission> {
        let fingerprint = Sha256::digest(serde_json::to_vec(&arguments)?);
        let dispatch = self.path.with_file_name(format!("{fingerprint:x}.active"));
        std::fs::create_dir_all(dispatch.parent().unwrap())?;
        let open_lock = |extension| OpenOptions::new().read(true).write(true).create(true)
            .truncate(false).open(dispatch.with_extension(extension));
        let admission = open_lock("admit")?;
        let _wait = cas_store::wait_budget::bound_waits_for(Duration::from_millis(100));
        cas_store::wait_budget::lock_file_exclusive_within_budget(&admission, "merge admission")?;
        let owner = open_lock("running")?;
        let running = match fs2::FileExt::try_lock_exclusive(&owner) {
            Ok(()) => false,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => true,
            Err(error) => return Err(error),
        };
        match std::fs::read(&dispatch) {
            Ok(bytes) => {
                let stored_id: String = serde_json::from_slice(&bytes)?;
                let id = uuid::Uuid::parse_str(&stored_id)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                let path = self.path.with_file_name(format!("{id}.json"));
                let mut status: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
                let interrupted = !running && matches!(status["state"].as_str(), Some("preparing" | "merged"));
                if running && status["state"] == "preparing"
                    && status["target_lock_wait"]["deadline"].as_str()
                        .and_then(|deadline| chrono::DateTime::parse_from_rfc3339(deadline).ok())
                        .is_some_and(|deadline| deadline < chrono::Utc::now())
                {
                    status["state"] = "wedged".into();
                    status["mutation_outcome"] = "UNKNOWN".into();
                }
                if interrupted {
                    status["state"] = "interrupted".into();
                    if status["mutation_outcome"] != "COMMITTED" {
                        status["mutation_outcome"] = "UNKNOWN".into();
                    }
                    persist_json(&path, &status)?;
                }
                if running || interrupted {
                    let previous = Self { id: id.to_string(), path, ..self };
                    return Ok(Admission::Replay(previous.merge_answer(
                        status["state"].as_str().unwrap_or("interrupted"),
                        status["mutation_outcome"].as_str().unwrap_or("UNKNOWN"),
                        status["commit"].as_str(),
                        status["timings"].as_str(),
                    )));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && !running => {}
            Err(error) => return Err(error),
        }
        self._merge_owner = Some(Arc::new(owner));
        self.save(json!({"state":"preparing", "mutation_outcome":"IN_PROGRESS"}))?;
        persist_json(&dispatch, &self.id)?;
        Ok(Admission::Start(self))
    }

    /// cas-c475 (GH #2323): one receipt per exact (task, payload), so a retry of
    /// a record that outlived its response finds that record, still running or
    /// already committed, instead of writing it again. A refused or abandoned
    /// record (another process's, or a refusal) starts afresh.
    fn begin_record(root: &Path, task: Option<String>, payload: Option<String>) -> io::Result<Admission> {
        let id = format!("{:x}", Sha256::digest(serde_json::to_vec(&(&task, &payload))?));
        let receipt = Self { path: root.join("test-receipt-records").join(format!("{id}.json")),
            id, task, source: None, kind: Kind::Record, allow_trunk: false, _merge_owner: None };
        if let Some(previous) = std::fs::read(&receipt.path).ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        {
            let running = previous["state"] != "completed" && previous["process_id"] == std::process::id();
            if running || previous["mutation_outcome"] == "COMMITTED" {
                return Ok(Admission::Replay(receipt.record_answer(
                    if running { "IN_PROGRESS" } else { "COMMITTED" })));
            }
        }
        receipt.save(json!({"state":"preparing", "mutation_outcome":"IN_PROGRESS"}))?;
        Ok(Admission::Start(receipt))
    }

    fn record_answer(&self, outcome: &str) -> CallToolResult {
        let (state, detail) = if outcome == "COMMITTED" {
            ("committed", "The test receipt is recorded; this request did not record it again.")
        } else {
            ("preparing", "The test receipt is still being recorded; its final state is in the receipt.")
        };
        let mut answer = CallToolResult::success(vec![ContentBlock::text(format!(
            "{outcome}: {detail} Receipt: {}. Do not retry: an identical retry returns this receipt.", self.path.display()))]);
        answer.structured_content = Some(json!({"mutation_outcome":outcome, "state":state,
            "receipt_id":self.id, "receipt_path":self.path, "task_id":self.task}));
        answer
    }

    fn save(&self, mut value: Value) -> io::Result<()> {
        value["receipt_id"] = json!(self.id);
        value["task_id"] = json!(self.task);
        value["source"] = json!(self.source);
        value["process_id"] = std::process::id().into();
        persist_json(&self.path, &value)
    }

    pub(super) fn finish(&self, joined: &Joined, receipt: &Receipt, task_status: Option<&str>) -> io::Result<&'static str> {
        let result = match joined {
            Ok(Ok(result)) => json!({"ok":result}),
            Ok(Err(error)) => json!({"error":error}),
            Err(error) => json!({"handler_error":error.to_string()}),
        };
        if self.kind == Kind::Spawn {
            let admission = receipt.spawn.get();
            let request_id = admission.map(|spawn| spawn.request_id);
            let connector_notice = admission.map(|spawn| spawn.connector_notice.as_str());
            let outcome = match (request_id, joined) {
                (Some(_), _) => "COMMITTED",
                (None, Ok(Err(error))) if matches!(error.code, ErrorCode::INVALID_PARAMS | ErrorCode::INVALID_REQUEST) => "NOT_ADMITTED",
                (None, _) => "UNKNOWN",
            };
            self.save(json!({"state":"completed", "result":result,
                "mutation_outcome":outcome, "request_id":request_id, "connector_notice":connector_notice}))?;
            return Ok("completed");
        }
        let commit = receipt.commit.get();
        let (state, outcome) = match commit {
            Some(_) => ("completed", "COMMITTED"),
            None if self.kind == Kind::Record => ("completed", "NOT_COMMITTED"),
            None if joined.is_err() || receipt.merge_unconfirmed.load(std::sync::atomic::Ordering::Relaxed) => ("interrupted", "UNKNOWN"),
            None if queued_dispatch(joined).is_some() => ("queued_on_verdict", "NOT_COMMITTED"),
            None if merge_is_held(joined) => ("held", "NOT_COMMITTED"),
            None => ("refused", "NOT_COMMITTED"),
        };
        self.save(json!({"state":state, "result":result, "task_status":task_status,
            "mutation_outcome":outcome, "commit":commit.map(|commit| &commit.description),
            "timings":receipt.timings(),
            "merge_close_outcome":receipt.followup.lock().ok().and_then(|followup| followup.clone())}))?;
        Ok(state)
    }

    pub(super) fn answer(&self, receipt: &Receipt) -> CallToolResult {
        if self.kind == Kind::Spawn {
            return match receipt.spawn.get() {
                Some(spawn) => self.spawn_answer(
                    "COMMITTED",
                    Some(spawn.request_id),
                    &spawn.connector_notice,
                ),
                None => self.spawn_answer("IN_PROGRESS", None, ""),
            };
        }
        if self.kind == Kind::Record {
            return self.record_answer(if receipt.commit.get().is_some() { "COMMITTED" } else { "IN_PROGRESS" });
        }
        let committed = receipt.commit.get();
        let outcome = if committed.is_some() { "COMMITTED" } else { "IN_PROGRESS" };
        let state = if committed.is_some() { "merged" } else { "preparing" };
        self.merge_answer(state, outcome, committed.map(|commit| commit.description.as_str()), Some(&receipt.timings()))
    }

    pub(super) fn target_lock_wait(&self, wait: Option<(&Path, chrono::DateTime<chrono::Utc>)>) {
        let mut value = json!({"state":"preparing", "mutation_outcome":"IN_PROGRESS"});
        if let Some((lock, deadline)) = wait {
            value["target_lock_wait"] = json!({"lock": lock, "deadline": deadline.to_rfc3339()});
        }
        if let Err(error) = self.save(value) {
            tracing::warn!(%error, receipt_id = %self.id, "Merge receipt lock wait could not be recorded");
        }
    }

    pub(super) fn merge_published(&self, receipt: &Receipt, commit: &str) {
        if let Err(error) = self.save(json!({"state":"merged", "mutation_outcome":"COMMITTED",
            "commit":commit, "timings":receipt.timings()}))
        {
            tracing::warn!(%error, receipt_id = %self.id, "Published merge receipt could not be updated");
        }
    }

    fn merge_answer(&self, state: &str, outcome: &str, commit: Option<&str>, timings: Option<&str>) -> CallToolResult {
        let detail = match state {
            "preparing" | "merged" => "Work continues in the background. Read the receipt for the outcome before retrying.",
            "interrupted" => "The handler stopped. Check the receipt and current target before retrying.",
            "wedged" => "The handler is still waiting on the merge target lock past its bound and is wedged; nothing was merged. The receipt names the lock: check its holder before retrying.",
            _ => "The request has finished. Read the receipt for the outcome.",
        };
        let mut answer = CallToolResult::success(vec![ContentBlock::text(format!(
            "{outcome}: merge {state}. {}{detail} Receipt: {}.",
            commit.map(|commit| format!("{commit}. ")).unwrap_or_default(), self.path.display()))]);
        answer.structured_content = Some(json!({"mutation_outcome":outcome, "state":state,
            "receipt_id":self.id, "receipt_path":self.path, "task_id":self.task,
            "commit":commit, "timings":timings}));
        answer
    }

    fn queued_answer(&self, dispatch: &str, batch_qa: Option<&str>) -> CallToolResult {
        let batch = batch_qa.map_or_else(String::new, |refusal| format!(
            " The approved merge also needs production batch QA; staff its browser walk now: {refusal}."));
        let mut answer = CallToolResult::success(vec![ContentBlock::text(format!(
            "NOT_COMMITTED: merge queued_on_verdict. Verification dispatch {dispatch} is reviewing this exact candidate. Its approval lands this merge through the normal merge path and wakes you once; a rejection or a changed candidate drops the request and wakes you once, naming why. Do not retry the merge or spawn another verifier.{batch} Receipt: {}.",
            self.path.display()))]);
        answer.structured_content = Some(json!({"mutation_outcome":"NOT_COMMITTED", "state":"queued_on_verdict",
            "receipt_id":self.id, "receipt_path":self.path, "task_id":self.task, "dispatch_id":dispatch,
            "production_batch_qa":batch_qa}));
        answer
    }

    fn spawn_answer(
        &self,
        outcome: &str,
        request_id: Option<i64>,
        connector_notice: &str,
    ) -> CallToolResult {
        let (state, detail) = match (outcome, request_id) {
            ("COMMITTED", Some(id)) => ("queued", format!("Spawn request {id} was queued. Use worker_status to check launch.")),
            ("IN_PROGRESS", _) => ("preparing", "Spawn admission is not yet confirmed.".to_owned()),
            _ => ("completed", "Spawn admission was not confirmed.".to_owned()),
        };
        let mut answer = CallToolResult::success(vec![ContentBlock::text(format!(
            "{outcome}: {detail} Read receipt {} for the outcome.{connector_notice}", self.path.display()
        ))]);
        answer.structured_content = Some(json!({"mutation_outcome":outcome, "state":state,
            "receipt_id":self.id, "receipt_path":self.path, "task_id":self.task, "request_id":request_id}));
        answer
    }

    pub(super) fn watch(self, service: CasService, handle: tokio::task::JoinHandle<ToolResult>, receipt: Arc<Receipt>) {
        // Backend replacement waits for both the execution and its durable notice.
        let work = service.tool_work.permit();
        tokio::spawn(async move {
            let _work = work;
            let joined = handle.await;
            if self.kind == Kind::Record {
                let summary = super::server_handler::late_close_summary(&joined);
                let recorded = tokio::task::spawn_blocking(move || -> Result<(), String> {
                    self.finish(&joined, &receipt, None).map_err(|error| error.to_string())?;
                    let outcome = if receipt.commit.get().is_some() { "COMMITTED" } else { "NOT_COMMITTED" };
                    let task = self.task.as_deref().ok_or("receipt has no task")?;
                    // qa_evidence::is_system_outcome_note consumes this prefix.
                    service.inner.open_task_store().map_err(|error| error.to_string())?
                        .append_note(task, &format!("[{}] 📝 PROGRESS POST_COMMIT_OUTCOME: Test receipt record finished after its response: {outcome}. {summary}. Full result: {}",
                            chrono::Utc::now().format("%Y-%m-%d %H:%M"), self.path.display()))
                        .map(|_| ()).map_err(|error| error.to_string())
                }).await;
                if !matches!(&recorded, Ok(Ok(()))) {
                    tracing::warn!(?recorded, "Test receipt outcome could not be recorded");
                }
                return;
            }
            if let Err(error) = tokio::task::spawn_blocking(move || self.finish(&joined, &receipt, None))
                .await.map_err(|error| error.to_string())
                .and_then(|saved| saved.map_err(|error| error.to_string()))
            {
                tracing::warn!(%error, "Spawn outcome receipt could not be updated");
            }
        });
    }

    pub(super) async fn wait_merge(
        &self,
        service: CasService,
        handle: tokio::task::JoinHandle<ToolResult>,
        receipt: Arc<Receipt>,
        deadline: tokio::time::Instant,
        grace: impl std::future::Future<Output = ()>,
    ) -> ToolResult {
        let durable = self.clone();
        let execution = receipt.clone();
        let work = service.tool_work.permit();
        let (answered, mut result) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _work = work;
            let joined = handle.await;
            let recorded = tokio::task::spawn_blocking(move || {
                durable.finish_merge(&service, joined, &execution, answered);
            }).await;
            if let Err(error) = recorded {
                tracing::warn!(%error, "MCP merge outcome writer ended abnormally");
            }
        });
        tokio::select! {
            biased;
            completed = &mut result => return completed.unwrap_or_else(|_| Ok(self.answer(&receipt))),
            _ = tokio::time::timeout_at(deadline, grace) => {}
        }
        result.close();
        result.try_recv().unwrap_or_else(|_| Ok(self.answer(&receipt)))
    }

    // gate-audit[allow_trunk]: input Forwarded to the held-merge record for the approval's continuation merge, which passes it to the G-140 resolver; no refusal is decided here.
    fn finish_merge(
        &self,
        service: &CasService,
        joined: Joined,
        receipt: &Receipt,
        answered: tokio::sync::oneshot::Sender<ToolResult>,
    ) {
        let current = {
            let _wait = cas_store::wait_budget::bound_waits_for(Duration::from_millis(100));
            self.task.as_deref().and_then(|task| service.inner.open_task_store().ok()?.get(task).ok())
        };
        let status = current.as_ref().map(|task| task.status.to_string());
        let state = self.finish(&joined, receipt, status.as_deref());
        if let Err(error) = &state {
            tracing::warn!(%error, receipt_id = %self.id, "MCP merge receipt could not be finalized");
        }
        let summary = super::server_handler::late_close_summary(&joined);
        let automatic_hold = hold_needs_no_action(&joined);
        let settled = (!state.as_ref().is_ok_and(|state| *state == "interrupted")).then(|| settle(
            &service.inner, self.task.as_deref(), self.allow_trunk, &joined, service.tool_work.permit()));
        let mut result = joined.unwrap_or_else(|error| Err(rmcp::ErrorData::internal_error(
            format!("Merge handler ended abnormally: {error}"), None)));
        let failed = !matches!(&result, Ok(result) if result.is_error != Some(true));
        match &settled {
            None => result = Ok(self.merge_answer("interrupted", "UNKNOWN", None, Some(&receipt.timings()))),
            Some(Settled::QueuedOnVerdict { dispatch, batch }) => result = Ok(self.queued_answer(dispatch, batch.as_deref())),
            Some(_) => {}
        }
        if let Ok(answer) = &mut result {
            let timings = receipt.timings();
            if !timings.is_empty() {
                answer.content.push(ContentBlock::text(format!("Timing (inclusive): {timings}")));
            }
        }
        if answered.send(result).is_ok() {
            return;
        }
        let recorded = (|| -> Result<(), String> {
            let state = state.map_err(|error| error.to_string())?;
            let close = receipt.followup.lock().ok().and_then(|followup| followup.clone());
            let outcome = match close {
                Some(close) if failed => format!("{close}. Merge failure: {summary}"),
                Some(close) => close,
                None => summary,
            };
            let detail = format!("Merge {state} for {} (receipt {}); task status now `{}`. Close outcome: {outcome}. Full result: {}",
                self.source.as_deref().unwrap_or("<unknown>"), self.id,
                status.as_deref().unwrap_or("unknown"), self.path.display());
            if let Some(task) = &self.task {
                let noted = (|| -> Result<(), String> {
                    let store = service.inner.open_task_store().map_err(|error| error.to_string())?;
                    store.append_note(task, &format!("[{}] 📝 PROGRESS POST_COMMIT_OUTCOME: {detail}", chrono::Utc::now().format("%Y-%m-%d %H:%M")))
                        .map(|_| ()).map_err(|error| error.to_string())
                })();
                    if let Err(error) = noted {
                        tracing::warn!(%task, %error, "Merge receipt saved; task note unavailable");
                    }
                }
                if state == "queued_on_verdict" {
                    return Ok(());
                }
                let owner = service.inner.get_registered_agent_id_read_only().ok();
                let occurrence = current.as_ref().and_then(crate::supervisor_notices::merge_outcome_occurrence)
                    .unwrap_or_else(|| self.id.clone());
                crate::supervisor_notices::publish_merge_outcome(&service.inner.cas_root, owner.as_deref(),
                    &detail, &occurrence, json!({"receipt_id":self.id, "receipt_path":self.path, "task_id":self.task,
                        "task_status":status, "merge_close_outcome":receipt.followup.lock().ok().and_then(|followup| followup.clone()),
                        "no_action":state == "held" && automatic_hold && self.task.is_some()}))
        })();
        if let Err(error) = recorded {
            tracing::warn!(%error, "MCP merge outcome notice could not be recorded");
        }
    }
}

/// cas-38c3: a red lane refusal's structured reason.
pub const CI_RED: &str = "ci_red";
/// cas-38c3: the production batch QA refusal's structured reason.
pub const PRODUCTION_BATCH_QA_REQUIRED: &str = "production_batch_qa_required";

/// cas-38c3: how one merge settled, for every caller: the tool handler,
/// the daemon's queued-merge re-entry and an approval's continuation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    Landed { close_held: bool },
    /// Held on a verdict whose queued-merge marker is now recorded; the
    /// verdict continues the merge. `batch` is the production batch QA ask.
    QueuedOnVerdict { dispatch: String, batch: Option<String> },
    /// CI, this delivery's own merge or the target lock: retry as queued.
    Pending,
    /// GH #2833: queued behind the target's in-flight gate run.
    GateHeld(String),
    /// An automatic continuation owns the next step (`hold_needs_no_action`).
    HeldQuiet,
    /// A hold only a person clears: `hold` names it.
    HeldNeedsAction { hold: String, message: String },
    /// `ci_red` is the red lane SHA when red CI refused it.
    Refused { message: String, ci_red: Option<String> },
}

/// cas-38c3: the one post-processor of a merge result. Records the held
/// merge's allow_trunk and its queued-merge marker, drops a retired verdict's
/// queued merge, continues an approval given before the marker existed, and
/// classifies the outcome from structured reasons and gate codes only.
/// `work` is held by that continuation until it ends.
// gate-audit[allow_trunk]: input Forwarded to the held-merge record for the approval's continuation merge, which passes it to the G-140 resolver; no refusal is decided here.
pub fn settle(
    core: &crate::CasCore,
    task: Option<&str>,
    allow_trunk: bool,
    joined: &Joined,
    work: impl Send + 'static,
) -> Settled {
    let queued = queued_dispatch(joined);
    let held_on_verdict = queued.is_some() || matches!(joined, Ok(Err(error))
        if error.data.as_ref().is_some_and(|data| data["reason"] == "candidate_preparation_pending"));
    if held_on_verdict
        && let Some(task) = task
        && let Err(error) = premerge::record_held_allow_trunk(&core.cas_root, task, allow_trunk)
    {
        tracing::warn!(%task, %error, "held merge's allow_trunk not recorded; its approval cannot replay it");
    }
    if let Some((dispatch, batch)) = queued
        && premerge::record_queued_merge(&core.cas_root, dispatch)
    {
        premerge::notify_if_retired(core, dispatch);
        if let Some(approved) = premerge::approved_queued_dispatch(&core.cas_root, dispatch) {
            let core = core.clone();
            tokio::runtime::Handle::current().spawn(async move {
                let _work = work;
                if let Err(error) = core.continue_premerge_after_verdict(&approved, cas_types::VerificationStatus::Approved).await {
                    tracing::warn!(dispatch_id = %approved.id, error = %error.message, "approval given before the merge queued was not landed");
                }
            });
        }
        return Settled::QueuedOnVerdict { dispatch: dispatch.to_owned(), batch: batch.map(str::to_owned) };
    }
    let (data, message) = match joined {
        Err(error) => return Settled::Refused { message: format!("Merge handler ended abnormally: {error}"), ci_red: None },
        Ok(Ok(result)) => (result.structured_content.as_ref(), result.content.iter()
            .filter_map(|content| content.as_text()).map(|text| text.text.as_str()).collect::<Vec<_>>().join("\n")),
        Ok(Err(error)) => (error.data.as_ref(), error.message.to_string()),
    };
    let reason = data.and_then(|data| data["reason"].as_str());
    if let Ok(Ok(result)) = joined && result.is_error != Some(true) && reason != Some(crate::factory_ci_retry::PR_MERGE_QUEUED) {
        let open = task.and_then(|task| core.open_task_store().ok()?.get(task).ok()).is_some_and(|task| !task.is_terminal());
        return Settled::Landed { close_held: open };
    }
    match reason {
        Some(crate::factory_ci_retry::CI_PENDING_RETRY_ARMED | "delivery_merge_in_progress"
            | cas_types::TARGET_LOCK_QUEUED_RETRY) => return Settled::Pending,
        Some(crate::tools::core::workflow::gate_hold::GATE_HOLD_QUEUED) => return Settled::GateHeld(message),
        _ => {}
    }
    if hold_needs_no_action(joined) {
        return Settled::HeldQuiet;
    }
    match hold_name(data, &message) {
        Some(hold) => Settled::HeldNeedsAction { hold, message },
        None => Settled::Refused {
            ci_red: (reason == Some(CI_RED)).then(|| data.and_then(|data| data["sha"].as_str()).map(str::to_owned)).flatten(),
            message: format!("merge admission refused: {message}"),
        },
    }
}

fn queued_dispatch(joined: &Joined) -> Option<(&str, Option<&str>)> {
    let Ok(Err(error)) = joined else { return None };
    let dispatch = crate::tools::core::workflow::premerge_verification::queued_dispatch(error)?;
    Some((dispatch, error.data.as_ref().and_then(|data| data["production_batch_qa"].as_str())))
}

pub fn hold_needs_no_action(joined: &Joined) -> bool {
    let data = match joined {
        Ok(Err(error)) => error.data.as_ref(),
        Ok(Ok(result)) => result.structured_content.as_ref(),
        Err(_) => None,
    };
    data.is_some_and(|data| {
        data["production_batch_qa"].is_null()
            && data["reason"].as_str().is_some_and(crate::supervisor_notices::hold_continues_automatically)
    })
}

fn merge_is_held(joined: &Joined) -> bool {
    match joined {
        Ok(Err(error)) => refusal_is_hold(error),
        Ok(Ok(result)) => result.structured_content.as_ref().is_some_and(|data|
            data["reason"] == crate::factory_ci_retry::PR_MERGE_QUEUED),
        Err(_) => false,
    }
}

/// cas-38c3: whether a merge refusal holds the delivery rather than ending it.
fn refusal_is_hold(error: &rmcp::ErrorData) -> bool {
    error.data.as_ref().and_then(|data| data["reason"].as_str())
        .is_some_and(crate::supervisor_notices::hold_continues_automatically)
        || crate::tools::core::workflow::premerge_verification::queued_dispatch(error).is_some()
        || hold_name(error.data.as_ref(), &error.message).is_some()
}

/// cas-38c3: the one list of holds only a person clears, named from the
/// refusal's structured reason or its gate code; never from other text.
fn hold_name(data: Option<&Value>, message: &str) -> Option<String> {
    use crate::factory_ci_retry::{CI_PENDING, CI_PENDING_RETRY_ARMED};
    let reason = data.and_then(|data| data["reason"].as_str());
    if let Some(reason) = reason.filter(|reason| matches!(*reason, CI_PENDING | CI_PENDING_RETRY_ARMED
        | cas_types::TARGET_LOCK_QUEUED_RETRY | "review_recheck_failed" | PRODUCTION_BATCH_QA_REQUIRED))
    {
        return Some(reason.to_string());
    }
    if data.is_some_and(|data| !data["production_batch_qa"].is_null()) {
        return Some(PRODUCTION_BATCH_QA_REQUIRED.to_string());
    }
    crate::gates::codes_in(message).into_iter()
        .find(|code| matches!(*code, "G-92" | "G-95" | "G-104" | "G-172" | "G-178"))
        .map(str::to_string)
}

fn implicit_spawn_settled(root: &Path, outcome: &str, request_id: Option<i64>) -> bool {
    if outcome == "NOT_ADMITTED" {
        return true;
    }
    let Some(request_id) = request_id else { return false };
    cas_store::shared_db::with_private_connections(|| {
        cas_store::SqliteSpawnQueueStore::open(root)
            .and_then(|queue| queue.find_spawn_lifecycle(&request_id.to_string()))
            .is_ok_and(|row| row.is_none_or(|row| row.state.is_terminal()))
    })
}

fn persist_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let directory = path.parent().expect("receipt directory");
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(&serde_json::to_vec_pretty(value)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}
