//! Merge idle prompts require worker completion, settled CI and live target evidence.
use super::{DirectorData, DirectorEvent, services};
use crate::factory::director::{
    MergeAlertEvidence, MergeAlertFreshness, check_merge_alert_freshness,
};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

const RETRY_INTERVAL: chrono::Duration = chrono::Duration::minutes(1);
const UNKNOWN_AFTER: chrono::Duration = chrono::Duration::minutes(10);
const SETTLED_RETRY: chrono::Duration = chrono::Duration::minutes(10);

pub(super) type ProbeCache = Arc<Probes>;

#[derive(Debug, Default)]
pub(super) struct Probes {
    reads: Mutex<HashMap<String, ProbeRead>>,
    last_cleanup: Mutex<Option<DateTime<Utc>>>,
}

#[derive(Debug, Clone)]
pub(super) struct ProbeRead {
    fingerprint: String,
    checked_at: DateTime<Utc>,
    ready: Option<Ready>,
    wait: Option<(String, WorkerWait)>,
    ci: &'static str,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ReadyReceipt {
    evidence: MergeAlertEvidence,
    worker: Option<String>,
}

fn ready_receipt_path(cas_dir: &Path, task: &str, tip: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let key = serde_json::to_vec(&(task, tip)).expect("string receipt key");
    cas_dir.join("receipts/merge-ready").join(format!("{:x}.json", Sha256::digest(&key)))
}

fn prior_ready(cas_dir: &Path, task: &str, tip: &str) -> Option<Ready> {
    let receipt: ReadyReceipt = serde_json::from_slice(
        &std::fs::read(ready_receipt_path(cas_dir, task, tip)).ok()?,
    ).ok()?;
    (receipt.evidence.task_id == task && receipt.evidence.factory_tip == tip).then(|| Ready {
        tip: tip.to_string(), ci: "success", ci_source: String::new(), evidence: receipt.evidence, worker: receipt.worker,
    })
}

/// Receipts stay while a merge/verdict is pending, then retire with the task.
/// This runs at most once per slow-retry interval on the external read lane.
pub(super) fn prune_ready_receipts(cache: &ProbeCache, cas_dir: &Path, now: DateTime<Utc>) {
    {
        let mut last = cache.last_cleanup.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.is_some_and(|last| now.signed_duration_since(last) < SETTLED_RETRY) { return; }
        *last = Some(now);
    }
    let Ok(tasks) = crate::store::open_task_store_local(cas_dir) else { return; };
    // cas-d49a: an idle episode retires with its task too.
    for entry in std::fs::read_dir(cas_dir.join("receipts/idle-signal")).into_iter().flatten().flatten() {
        if std::fs::read(entry.path()).ok()
            .and_then(|bytes| serde_json::from_slice::<IdleSignal>(&bytes).ok())
            .is_some_and(|signal| tasks.get(&signal.task).is_ok_and(|task| task.is_terminal()))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let Ok(entries) = std::fs::read_dir(cas_dir.join("receipts/merge-ready")) else { return; };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(receipt) = std::fs::read(&path).ok()
            .and_then(|bytes| serde_json::from_slice::<ReadyReceipt>(&bytes).ok()) else { continue; };
        if tasks.get(&receipt.evidence.task_id).is_ok_and(|task| task.is_terminal()) {
            let _ = std::fs::remove_file(path);
            cache.reads.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&receipt.evidence.task_id);
        }
    }
}

/// Atomic per-delivery admission, shared across daemon lifetimes. Failure to
/// write defers the signal instead of claiming a receipt that cannot survive.
// gate[W-48 watchdog]: WorkerIdle MERGE REQUIRED merge alert
pub(super) fn admit_ready(cas_dir: &Path, ready: &Ready) -> bool {
    use std::io::Write;
    let path = ready_receipt_path(cas_dir, &ready.evidence.task_id, &ready.tip);
    let write = || -> std::io::Result<bool> {
        let parent = path.parent().expect("receipt parent");
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        let receipt = ReadyReceipt { evidence: ready.evidence.clone(), worker: ready.worker.clone() };
        file.write_all(&serde_json::to_vec(&receipt)?)?;
        file.as_file().sync_all()?;
        match file.persist_noclobber(&path) {
            Ok(_) => { std::fs::File::open(parent)?.sync_all()?; Ok(true) }
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error.error),
        }
    };
    write().unwrap_or_else(|error| {
        tracing::warn!(%error, task = %ready.evidence.task_id, "READY receipt failed; deferring signal");
        false
    })
}

/// Local ref reads are cheap; network evidence belongs to the external lane.
/// Keep both refs: a push can change origin without moving the local tip.
fn fingerprint(event: &DirectorEvent, data: &DirectorData, repo: &Path) -> Option<(String, String, String, bool, String)> {
    let DirectorEvent::WorkerIdle { worker, active_task: Some(active) } = event else { return None; };
    let task = crate::store::open_task_store_local(&repo.join(".cas")).ok()?.get(&active.task_id).ok()?;
    let resolve = |branch: &str| crate::git_evidence::resolve_ref_commit_sha(repo, branch);
    let (branch, tip) = crate::factory::director::task_delivery_ref(
        &task.id, worker, task.deliverables.parked_branch.as_deref(), None,
        |branch| resolve(branch).or_else(|| resolve(&format!("origin/{branch}"))), |_, _| false,
    );
    let lease = data.agents.iter().find(|agent| agent.name == *worker)
        .and_then(|agent| agent.active_lease.as_ref()).map(|lease| lease.task_id.as_str());
    // cas-43d2: batch staging and a declined tip settle reads without moving
    // a ref, so they belong to the fingerprint that decides when to re-read.
    let staged = task.deliverables.integration_batch.is_some();
    let declined = tip.as_ref().is_some_and(|tip| task.deliverables.declined_factory_anchors().contains(tip));
    let marked_ready = tip.as_deref().is_some_and(|tip| {
        crate::factory::director::delivery_marked_ready(&task, tip)
            && (task.status == cas_types::TaskStatus::AwaitingMerge
                || services().delivery_belongs(repo, &task, &branch, tip))
    });
    let refs = format!("{:?}", (task.status, &branch, resolve(&branch), resolve(&format!("origin/{branch}")), lease, staged, declined, marked_ready));
    Some((task.id, tip.unwrap_or_default(), refs, marked_ready, branch))
}

/// Missing CI is not an actionable merge decision for a no-code or
/// documentation-only delivery, or for a branch no workflow at its tip runs
/// on push (cas-0c47, GH #2273): that state can never resolve. Unknown Git
/// evidence stays eligible so a failed read cannot silently hide a code delivery.
fn suppress_unknown_ci(repo: &Path, data: &DirectorData, task_id: &str, branch: &str, tip: &str) -> bool {
    let Some(task) = crate::store::open_task_store_local(&repo.join(".cas"))
        .ok().and_then(|store| store.get(task_id).ok()) else { return false; };
    if task.execution_note.as_deref() == Some("no-code") { return true; }
    if !push_ci_may_cover(repo, tip, branch) { return true; }
    let (_, target, _) = crate::factory::director::resolve_merge_target_for_task(data, task_id);
    let Some(target) = target else { return false; };
    let base = format!("origin/{target}");
    let Some(paths) = crate::git_evidence::git_text(repo, &["diff", "--name-only", &base, tip, "--"])
    else { return false; };
    !paths.is_empty() && paths.lines().all(|path| {
        let path = path.to_ascii_lowercase();
        path.ends_with(".md") || path.starts_with("docs/") || path.contains("/docs/")
    })
}

/// Whether a GitHub Actions workflow at `tip` may run on a push to `branch`.
/// Only a readable workflow set that provably lacks a matching push trigger
/// answers false. An unreadable file, an empty set (an external CI app may
/// still post checks) or a filter this cannot evaluate counts as covered.
fn push_ci_may_cover(repo: &Path, tip: &str, branch: &str) -> bool {
    let Some(listing) = crate::git_evidence::git_text(repo, &["ls-tree", "--name-only", tip, ".github/workflows/"])
    else { return true; };
    let files: Vec<&str> = listing.lines().filter(|path| path.ends_with(".yml") || path.ends_with(".yaml")).collect();
    files.is_empty() || files.iter().any(|path| {
        crate::git_evidence::git_text(repo, &["show", &format!("{tip}:{path}")])
            .and_then(|text| serde_yaml::from_str::<serde_yaml::Value>(&text).ok())
            .and_then(|workflow| workflow_push_covers(&workflow, branch))
            .unwrap_or(true)
    })
}

fn workflow_push_covers(workflow: &serde_yaml::Value, branch: &str) -> Option<bool> {
    use serde_yaml::Value;
    let on = workflow.get("on").or_else(|| workflow.as_mapping()?.get(Value::Bool(true)))?;
    match on {
        Value::String(event) => Some(event == "push"),
        Value::Sequence(events) => Some(events.iter().any(|event| event.as_str() == Some("push"))),
        Value::Mapping(events) => match events.get("push") {
            None => Some(false),
            Some(Value::Null) => Some(true),
            Some(Value::Mapping(filters)) => {
                let patterns = |key: &str| filters.get(key).map(|value| value.as_sequence()?
                    .iter().map(|pattern| pattern.as_str()).collect::<Option<Vec<_>>>());
                if let Some(patterns) = patterns("branches") {
                    // Ordered filters: a later `!pattern` excludes an earlier match.
                    let mut matched = false;
                    for pattern in patterns? {
                        match pattern.strip_prefix('!') {
                            Some(negated) => if branch_glob(negated, branch)? { matched = false },
                            None => if branch_glob(pattern, branch)? { matched = true },
                        }
                    }
                    Some(matched)
                } else if let Some(patterns) = patterns("branches-ignore") {
                    let mut ignored = false;
                    for pattern in patterns? { ignored |= branch_glob(pattern, branch)?; }
                    Some(!ignored)
                } else {
                    // Tag-only push filters never run for a branch push.
                    Some(!(filters.contains_key("tags") || filters.contains_key("tags-ignore")))
                }
            }
            Some(_) => None,
        },
        _ => None,
    }
}

/// GitHub's `*` and `**` branch globs; other operators are not evaluated.
fn branch_glob(pattern: &str, branch: &str) -> Option<bool> {
    if pattern.contains(['?', '+', '[', ']', '\\']) { return None; }
    let regex = pattern.split("**").map(|part| part.split('*').map(regex::escape)
        .collect::<Vec<_>>().join("[^/]*")).collect::<Vec<_>>().join(".*");
    regex::Regex::new(&format!("^{regex}$")).ok().map(|regex| regex.is_match(branch))
}

/// One observation supplies both readiness and worker waits. Settled results
/// are reused until refs change; failed CI is revisited slowly for same-SHA
/// reruns, while pending/unknown retains the existing retry cadence.
pub(super) fn read_delivery(
    cache: &ProbeCache, event: &DirectorEvent, data: &DirectorData, repo: &Path, now: DateTime<Utc>,
    supervisor: &str,
) -> (Option<Ready>, Option<(String, WorkerWait)>) {
    let cas_dir = repo.join(".cas");
    let Some((task, tip, refs, marked_ready, branch)) = fingerprint(event, data, repo) else {
        return (None, read_worker_wait(event, data, &cas_dir, repo, supervisor));
    };
    // Check live task evidence before reusing either an in-memory read or a
    // durable READY receipt: a same-tip checkpoint note can withdraw readiness.
    // Completion controls merge readiness, not the separate idle/build/CI
    // wait signal. An unfinished checkpoint still has its own pushed tip.
    if !marked_ready { return (None, read_worker_wait(event, data, &cas_dir, repo, supervisor)); }
    let record = crate::store::open_task_store_local(&cas_dir).ok()
        .and_then(|store| store.get(&task).ok());
    if record.as_ref().is_some_and(|task| crate::factory::director::hold_decision_after_park(&task.notes)) {
        return (None, None);
    }
    if cas_store::project_hold::is_held(&cas_dir)
        || crate::phase_outcome::merge_hold(&cas_dir, &task).is_some()
        || data
            .merge_pipeline_states
            .get(&task)
            .is_some_and(cas_factory::MergePipelineState::is_merge_in_flight)
        || record
            .as_ref()
            .is_some_and(|t| cas_factory::task_merge_in_flight(&cas_dir, t))
    {
        return (None, None);
    }
    let crown_route = if let Some(holder) = record.as_ref()
        .and_then(|task| crate::factory_delivery_wake::crown_merge(&cas_dir, task))
        .map(|(holder, _)| holder)
    {
        let sender = crate::store::open_agent_store(&cas_dir).ok()
            .and_then(|store| store.list(None).ok())
            .and_then(|agents| agents.into_iter().filter(crate::supervisor_notices::is_live)
                .filter(|agent| agent.id == supervisor || agent.name == supervisor)
                .max_by_key(|agent| agent.registered_at));
        let Some(sender) = sender else { return (None, None) };
        (sender.id != holder.agent_id).then_some((sender.id, holder))
    } else { None };
    let route = |ready: Option<Ready>, wait| {
        let Some((sender, holder)) = &crown_route else { return (ready, wait) };
        if let Some(ready) = ready.filter(|ready| ready.ci == "success")
            && let Err(error) = relay_crown_readiness(&cas_dir, sender, holder, &ready)
        {
            tracing::warn!(task_id = %task, %error, "crown delivery readiness not queued");
        }
        (None, None)
    };
    if crown_route.is_none() && let Some(ready) = prior_ready(&cas_dir, &task, &tip) {
        return (Some(ready), None);
    }
    let previous = cache.reads.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&task).cloned();
    if let Some(previous) = previous
        && previous.fingerprint == refs
        && !matches!(previous.ci, "pending" | "unknown")
        && (previous.ready.as_ref().is_some_and(|ready| ready.ci == "success")
            || matches!(previous.ci, "merged" | "unpushed" | "declined")
            || now.signed_duration_since(previous.checked_at) < SETTLED_RETRY)
    {
        let mut wait = previous.wait.clone();
        if let Some((worker, read)) = &mut wait {
            read.waiting = worker_build_pending(data, &cas_dir, worker) || read.ci == "pending";
            read.completion = crate::factory_worker_runs::snapshot(&cas_dir, worker, Some(&read.task), now)
                .ok().and_then(|snapshot| snapshot.completion);
        }
        return route(previous.ready.clone(), wait);
    }
    let wait = read_worker_wait(event, data, &cas_dir, repo, supervisor);
    let mut ci = wait.as_ref().map(|(_, wait)| wait.ci).unwrap_or("unknown");
    let ready = read(event, data, repo, wait.as_ref().map(|(_, wait)| wait), &mut ci);
    if (ci == "unknown" || ready.as_ref().is_some_and(|ready| ready.ci == "unknown"))
        && suppress_unknown_ci(repo, data, &task, &branch, &tip)
    {
        return (None, None);
    }
    let refs = fingerprint(event, data, repo).map(|(_, _, refs, _, _)| refs).unwrap_or(refs);
    let mut reads = cache.reads.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // An older in-flight observation cannot overwrite a newer request's read.
    if reads.get(&task).is_none_or(|previous| previous.checked_at <= now) {
        reads.insert(task.clone(), ProbeRead { fingerprint: refs, checked_at: now, ready: ready.clone(), wait: wait.clone(), ci });
    }
    drop(reads);
    route(ready, wait)
}

fn relay_crown_readiness(
    root: &Path, sender: &str, holder: &crate::cloud::crown::Holder, ready: &Ready,
) -> anyhow::Result<()> {
    use crate::cloud::peer_mailbox::{PeerScope, PeerSend, attach_message_intent, enqueue_feedback};
    let project_id = crate::cloud::resolve_canonical_id(root)
        .ok_or_else(|| anyhow::anyhow!("delivery project identity is unavailable"))?;
    let task = &ready.evidence.task_id;
    let tip = &ready.tip;
    let branch = &ready.evidence.factory_branch;
    let body = format!("READY TO MERGE — lane CI passed for {task} on {branch} at {tip}. Recheck the live delivery and apply the repository's merge gates.");
    enqueue_feedback(root, PeerSend {
        project_id,
        sender_agent_id: sender.into(),
        recipient_agent_id: holder.agent_id.clone(),
        body: attach_message_intent(&body, Some("ready"), false).map_err(anyhow::Error::msg)?,
        summary: Some(format!("Delivery ready for {task}")),
        in_reply_to: None,
        dedupe_key: format!("crown-ready:{}:{}:{task}:{tip}", holder.agent_id, holder.epoch),
        scope: PeerScope::Project,
        recipient_project_id: None,
    }, &format!("{}@{}", holder.name, holder.machine)).map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(())
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct IdleSignal {
    task: String,
    tip: Option<String>,
    ci: String,
    completed_run: Option<String>,
}

fn idle_signal_path(cas_dir: &Path, worker: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    cas_dir.join("receipts/idle-signal").join(format!("{:x}.json", Sha256::digest(worker.as_bytes())))
}

/// cas-d49a: the admitted episode outlives a daemon restart. A failed write
/// keeps the in-memory episode; it never withholds the relay.
fn save_idle_signal(cas_dir: &Path, worker: &str, signal: &IdleSignal) {
    use std::io::Write;
    let path = idle_signal_path(cas_dir, worker);
    let write = || -> std::io::Result<()> {
        let parent = path.parent().expect("idle signal parent");
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&serde_json::to_vec(signal)?)?;
        file.persist(&path).map_err(|error| error.error)?;
        Ok(())
    };
    if let Err(error) = write() {
        tracing::warn!(%error, worker, "idle signal receipt failed; dedupe is in memory only");
    }
}

struct Retry {
    event: DirectorEvent,
    next_probe: DateTime<Utc>,
    unknown_since: Option<(String, DateTime<Utc>)>,
}

#[derive(Default)]
pub(super) struct Retries {
    pub(super) probes: ProbeCache,
    entries: HashMap<String, Retry>,
    /// One relay per unchanged worker/task/delivery/completed-run episode.
    /// Timer expiration and temporary waits never create another episode.
    idle_signals: HashMap<String, IdleSignal>,
    /// Workers whose persisted episode this daemon has already read.
    idle_loaded: std::collections::HashSet<String>,
    #[cfg(any(test, feature = "test-support"))]
    pub now: Option<DateTime<Utc>>,
}

impl Retries {
    /// Probe deliveries even while their workers execute or a close gate refuses
    /// to park. This only schedules external reads; it performs no Git/CI I/O.
    fn discover(&mut self, data: &DirectorData, workers: &[String], now: DateTime<Utc>) {
        for task in data.in_progress_tasks.iter().chain(&data.ready_tasks) {
            if !matches!(task.status, cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Blocked) {
                continue;
            }
            let Some(assignee) = task.assignee.as_deref() else { continue; };
            let Some(agent) = data.agents.iter().find(|agent| agent.id == assignee || agent.name == assignee) else {
                continue;
            };
            if !workers.contains(&agent.name) { continue; }
            self.entries.entry(task.id.clone()).or_insert_with(|| Retry {
                event: DirectorEvent::WorkerIdle {
                    worker: agent.name.clone(),
                    active_task: Some(cas_factory::ActiveLeaseSummary {
                        task_id: task.id.clone(), task_title: task.title.clone(),
                        task_status: task.status, close_rejected_reason: None,
                    }),
                },
                next_probe: now,
                unknown_since: None,
            });
        }
    }

    /// Consume only a rendered live relay. A new completed run re-arms the
    /// episode even at the same tip; changing message ages never does.
    /// `None` is a repeat; `Some(report)` admits it, `report` saying whether
    /// its detached-job exit is new to this task (cas-d49a: once per run).
    /// A read missing the worker's row, or with unknown CI at an admitted
    /// pushed tip, is uncertainty: it opens an episode only when none exists.
    /// A push since the admitted episode is a real change, even without CI.
    pub fn admit_idle(&mut self, cas_dir: &Path, worker: &str, task: &str, read: Option<&WorkerWait>) -> Option<bool> {
        if self.idle_loaded.insert(worker.to_string()) && !self.idle_signals.contains_key(worker)
            && let Some(saved) = std::fs::read(idle_signal_path(cas_dir, worker)).ok()
                .and_then(|bytes| serde_json::from_slice::<IdleSignal>(&bytes).ok())
        {
            self.idle_signals.insert(worker.to_string(), saved);
        }
        let old = self.idle_signals.get(worker).filter(|old| old.task == task).cloned();
        if let Some(old) = &old
            && read.is_none_or(|read| read.ci == "unknown" && read.tip == old.tip && old.ci != "unpushed"
                && read.completion.as_ref().is_none_or(|run| old.completed_run.as_ref() == Some(&run.id)))
        {
            return None;
        }
        let old_run = old.and_then(|old| old.completed_run);
        let completed_run = read.and_then(|read| read.completion.as_ref())
            .map(|run| run.id.clone()).or_else(|| old_run.clone());
        let signal = IdleSignal {
            task: task.to_string(), tip: read.and_then(|read| read.tip.clone()),
            ci: read.map_or("unknown", |read| read.ci).to_string(), completed_run,
        };
        if self.idle_signals.get(worker) == Some(&signal) { return None; }
        let report = signal.completed_run.is_some() && signal.completed_run != old_run;
        save_idle_signal(cas_dir, worker, &signal);
        self.idle_signals.insert(worker.to_string(), signal);
        Some(report)
    }

    pub fn clock(&self) -> DateTime<Utc> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(now) = self.now {
            return now;
        }
        Utc::now()
    }

    pub fn remember(&mut self, event: &DirectorEvent, now: DateTime<Utc>) {
        let DirectorEvent::WorkerIdle { active_task: Some(task), .. } = event else {
            return;
        };
        if !matches!(task.task_status, cas_types::TaskStatus::InProgress | cas_types::TaskStatus::AwaitingMerge) {
            return;
        }
        let entry = self
            .entries
            .entry(task.task_id.clone())
            .or_insert_with(|| Retry {
                event: event.clone(),
                next_probe: now + RETRY_INTERVAL,
                unknown_since: None,
            });
        entry.event = event.clone();
        entry.next_probe = now + RETRY_INTERVAL;
    }

    pub fn actionable(&mut self, ready: &Ready, now: DateTime<Utc>) -> bool {
        let Some(retry) = self.entries.get_mut(&ready.evidence.task_id) else {
            return false;
        };
        if ready.ci == "unknown" {
            if let Some((tip, since)) = &retry.unknown_since {
                if tip == &ready.tip {
                    return now.signed_duration_since(*since) >= UNKNOWN_AFTER;
                }
            }
            retry.unknown_since = Some((ready.tip.clone(), now));
            return false;
        }
        // A known pending answer is not a missing answer. It never times out
        // into a merge demand, and resets the unknown observation interval.
        retry.unknown_since = None;
        ready.ci != "pending"
    }

    pub fn due(&mut self, now: DateTime<Utc>, data: &DirectorData) -> Vec<DirectorEvent> {
        self.idle_signals.retain(|worker, _| data.agents.iter().any(|agent| agent.name == *worker));
        // A dropped worker re-reads its persisted episode if it returns.
        self.idle_loaded.retain(|worker| self.idle_signals.contains_key(worker));
        self.entries.retain(|task_id, retry| {
            let DirectorEvent::WorkerIdle { worker, .. } = &retry.event else {
                return false;
            };
            data.in_progress_tasks.iter().chain(&data.ready_tasks).any(|task| {
                task.id == *task_id
                    && matches!(task.status, cas_types::TaskStatus::InProgress | cas_types::TaskStatus::AwaitingMerge | cas_types::TaskStatus::Blocked)
                    && task.assignee.as_deref().is_some_and(|assignee| {
                        assignee == worker || data.agent_id_to_name.get(assignee) == Some(worker)
                    })
            })
        });
        self.entries
            .values_mut()
            .filter_map(|retry| {
                if now < retry.next_probe {
                    return None;
                }
                retry.next_probe = now + RETRY_INTERVAL;
                Some(retry.event.clone())
            })
            .collect()
    }
}

impl super::FactoryApp {
    pub fn merge_alert_retry_events_at(&mut self, now: DateTime<Utc>) -> Vec<DirectorEvent> {
        // Only this supervisor's session workers may seed a delivery probe.
        self.merge_alert_retries.discover(&self.director_data, &self.worker_names, now);
        self.merge_alert_retries
            .due(now, &self.unfiltered_director_data)
    }
}

#[derive(Debug, Clone)]
pub(super) struct Ready {
    pub evidence: MergeAlertEvidence,
    pub tip: String,
    pub ci: &'static str,
    /// cas-2421: for unknown CI, the check-runs query and what it observed.
    pub ci_source: String,
    /// Present for an active delivery whose readiness does not depend on idle/park.
    pub worker: Option<String>,
}

impl Ready {
    /// cas-33fb: an unread CI answer because GitHub or this machine's backoff
    /// refused the lookup. That is temporary, unlike a missing workflow.
    pub(super) fn lookup_throttled(&self) -> bool {
        self.ci == "unknown" && crate::gh_budget::names_rate_limit(&self.ci_source)
    }
}

pub(super) fn ready_prompt(
    ready: &Ready, data: &DirectorData, supervisor: &str, cli: cas_mux::SupervisorCli,
) -> Option<crate::factory::director::Prompt> {
    let worker = ready.worker.as_deref()?;
    let (_, target, _) = crate::factory::director::resolve_merge_target_for_task(data, &ready.evidence.task_id);
    let target = target?;
    let prefix = cli.backend().capabilities().tool_prefix;
    let action = if let Some(pipeline) = data.merge_pipeline_states.get(&ready.evidence.task_id) {
        crate::factory::director::merge_pipeline_action_guidance(
            pipeline,
            &ready.evidence.task_id,
            worker,
            &target,
            prefix,
        )
    } else if crate::factory::director::target_is_protected_default(&target) {
        crate::factory::director::pr_publication_guidance(
            &ready.evidence.task_id, &ready.evidence.factory_branch, &target, &ready.tip,
        )
    } else {
        format!("Merge now: `{prefix}factory action=worktree_merge id={worker} task_id={}` into {target}.", ready.evidence.task_id)
    };
    Some(crate::factory::director::Prompt {
        merge_ready: true, merge_alert: Some(ready.evidence.clone()), target: supervisor.to_string(),
        text: format!(
            "READY TO MERGE — worker-declared delivery {} has green lane CI.\nTask {} on {}.\nMerge target: {target}.\nLive evidence: {} unmerged commit(s) on {} vs {target} (checked {} at {}).\n{action}\nThe worker declared this exact tip ready. Existing CI and QA merge gates still apply.",
            ready.tip, ready.evidence.task_id, ready.evidence.factory_branch,
            ready.evidence.unmerged_count, ready.evidence.factory_branch,
            ready.evidence.checked_epic_ref, ready.evidence.epic_sha,
        ),
        retract_task: Some(ready.evidence.task_id.clone()), retract_worker: None,
        retract_epic: None, drop_if_worker_assigned: None, stall_nudge_task: None, durable_retry: false,
    })
}

pub(super) fn task_id(event: &DirectorEvent) -> Option<&str> {
    match event {
        DirectorEvent::WorkerIdle {
            active_task: Some(task),
            ..
        } if task.task_status == cas_types::TaskStatus::AwaitingMerge => Some(&task.task_id),
        _ => None,
    }
}

/// Active-task idle events can be rebound to an in-progress delivery during
/// fresh revalidation, so they need the same external lane as merge reads.
pub(super) fn needs_ci_read(event: &DirectorEvent) -> bool {
    matches!(event, DirectorEvent::WorkerIdle { active_task: Some(_), .. })
}

#[derive(Debug, Clone)]
pub(super) struct WorkerWait {
    pub task: String,
    pub tip: Option<String>,
    pub ci: &'static str,
    pub waiting: bool,
    pub completion: Option<crate::factory_worker_runs::Completion>,
}

/// Live registered commands and candidate requests outlive harness turns.
/// Lane locks and native descendants remain additional positive evidence.
fn worker_build_pending(data: &DirectorData, cas_dir: &Path, worker: &str) -> bool {
    use cas_runtime::agent_liveness::{RealProcessTable, find_worker_pid};
    let Some(agent) = data.agents.iter().find(|agent| agent.name == worker) else { return false; };
    // cas-f767 (GH #2132): a refused capped check records a capacity wait and
    // its scheduled retry; that exit is a routine wait, not an idle worker.
    if crate::factory_capacity_wait::view(cas_dir, &agent.id, Utc::now()).is_ok_and(|wait| wait.is_some()) {
        return true;
    }
    let Some(stored) = crate::store::open_agent_store(cas_dir).ok().and_then(|store| store.get(&agent.id).ok()) else {
        return false;
    };
    if stored.machine_id != Some(cas_types::Agent::get_or_generate_machine_id()) { return false; }
    if crate::factory_worker_runs::snapshot(cas_dir, worker, None, Utc::now())
        .is_ok_and(|run| run.running)
        || crate::factory_candidate_queue::worker_build_pending(cas_dir, worker, stored.factory_session.as_deref())
    { return true; }
    if stored.metadata.get("clone_path").is_some_and(|clone| {
        crate::factory_worker_check::lane_is_busy(cas_dir, Path::new(clone)).unwrap_or(false)
    }) { return true; }
    // Match worker_status's harness discovery. Trust a stored PID only while
    // alive and, when recorded, still the same process incarnation.
    let pid = find_worker_pid(&RealProcessTable, &stored.name)
        .or_else(|| stored.pid.filter(|&pid| {
            stored.pid_starttime.map_or_else(
                || cas_runtime::process_liveness::pid_alive(pid),
                |start| cas_runtime::process_liveness::pid_matches_fingerprint(pid, start),
            )
        }));
    // An unavailable tree is not positive evidence of background work.
    pid.is_some_and(|pid| services().background_active(pid))
}

/// Read the current delivery, not the remembered event's task. Local build
/// evidence comes from its OS lane lock or live harness children; CI is exact-tip.
/// Runs with the existing external delivery job, never on the control lane.
pub(super) fn read_worker_wait(
    event: &DirectorEvent,
    data: &DirectorData,
    cas_dir: &Path,
    repo: &Path,
    _supervisor: &str,
) -> Option<(String, WorkerWait)> {
    let DirectorEvent::WorkerIdle { worker, active_task: Some(_), .. } = event else {
        return None;
    };
    // Match delivery-time rebinding: an old parked idle event can now refer
    // to the worker's next task, whose own tip is the only relevant CI.
    let agent = data.agents.iter().find(|agent| agent.name == *worker)?;
    let active = agent.active_lease.as_ref()?;
    let task = data.in_progress_tasks.iter().find(|task| {
        task.id == active.task_id && task.status == cas_types::TaskStatus::InProgress
            && task.assignee.as_deref().is_some_and(|assignee| {
                assignee == worker || data.agent_id_to_name.get(assignee) == Some(worker)
            })
    })?;
    let build_pending = worker_build_pending(data, cas_dir, worker);
    let completion = crate::factory_worker_runs::snapshot(cas_dir, worker, Some(&task.id), Utc::now())
        .ok().and_then(|snapshot| snapshot.completion);
    let mut read = WorkerWait { task: task.id.clone(), tip: None, ci: "unknown", waiting: build_pending, completion };
    if build_pending { return Some((worker.clone(), read)); }
    let resolve = |branch: &str| crate::git_evidence::resolve_ref_commit_sha(repo, branch)
        .or_else(|| crate::git_evidence::resolve_ref_commit_sha(repo, &format!("origin/{branch}")));
    let parked = crate::store::open_task_store_cached(cas_dir).ok()
        .and_then(|store| store.get(&task.id).ok()).and_then(|task| task.deliverables.parked_branch);
    let (branch, tip) = crate::factory::director::task_delivery_ref(
        &task.id, worker, parked.as_deref(), None, resolve, |_, _| false,
    );
    read.tip = tip;
    let Some(tip) = read.tip.as_deref() else { return Some((worker.clone(), read)); };
    if crate::git_evidence::fetch_parent_branch_result(repo, &branch)
        != crate::git_evidence::BoundedFetch::Succeeded {
        return Some((worker.clone(), read));
    }
    if crate::git_evidence::resolve_ref_commit_sha(repo, &format!("origin/{branch}")).as_deref() != Some(tip) {
        read.ci = "unpushed";
        return Some((worker.clone(), read));
    }
    read.ci = services().tip_ci(tip, repo).0;
    // Do not borrow a running old tip if the worker committed during the probe.
    if resolve(&branch).as_deref() != Some(tip) { return None; }
    read.waiting = read.ci == "pending";
    Some((worker.clone(), read))
}

/// Runs off the loop. No result means defer; it never consumes the dedupe key.
fn read(event: &DirectorEvent, data: &DirectorData, repo: &Path, known: Option<&WorkerWait>, observed_ci: &mut &'static str) -> Option<Ready> {
    *observed_ci = "unknown";
    if let DirectorEvent::WorkerIdle { worker, active_task: Some(active) } = event {
        let summary = data.in_progress_tasks.iter().chain(&data.ready_tasks)
            .find(|task| task.id == active.task_id)?;
        if matches!(summary.status, cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Blocked) {
            return read_active(worker, &active.task_id, data, repo, known, observed_ci);
        }
    }
    let evidence = match check_merge_alert_freshness(event, data, repo) {
        MergeAlertFreshness::Fresh(evidence) => evidence,
        MergeAlertFreshness::Stale => { *observed_ci = "merged"; return None; }
        _ => return None,
    };
    let tip = evidence.factory_tip.clone();
    let (ci, ci_source) = services().tip_ci(&tip, repo);
    // cas-e48d: the target can gain this delivery while GitHub answers the
    // CI probe. Refresh containment too, so a completed-CI relay cannot quote
    // the pre-CI target. This remains one bounded exact-target check on the
    // external lane; an unavailable target defers the demand.
    let evidence = match check_merge_alert_freshness(event, data, repo) {
        MergeAlertFreshness::Fresh(evidence) => evidence,
        MergeAlertFreshness::Stale => { *observed_ci = "merged"; return None; }
        _ => { *observed_ci = "unknown"; return None; }
    };
    // Never attach another tip's CI if the worker pushed during either probe.
    let current = crate::git_evidence::resolve_ref_commit_sha(repo, &evidence.factory_branch)
        .or_else(|| {
            crate::git_evidence::resolve_ref_commit_sha(
                repo,
                &format!("origin/{}", evidence.factory_branch),
            )
        })?;
    if tip != evidence.factory_tip || tip != current { return None; }
    *observed_ci = ci;
    Some(Ready { evidence, tip, ci, ci_source, worker: None })
}

/// The same worker-owned pushed delivery as worktree_merge, with the stricter
/// signal requirement that origin and the observed lane tip still agree.
fn read_active(worker: &str, task_id: &str, data: &DirectorData, repo: &Path, known: Option<&WorkerWait>, observed_ci: &mut &'static str) -> Option<Ready> {
    use crate::git_evidence::{BoundedFetch, fetch_parent_branch_result, resolve_ref_commit_sha};
    use crate::factory::director::{fresh_merge_alert_tip_evidence, resolve_merge_target_for_task};
    // A successful CI lookup alone cannot settle an unavailable delivery.
    *observed_ci = "unknown";
    let task = crate::store::open_task_store_local(&repo.join(".cas")).ok()?.get(task_id).ok()?;
    if !matches!(task.status, cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Blocked) {
        return None;
    }
    let (_, target, _) = resolve_merge_target_for_task(data, task_id);
    let target = target?;
    let resolve = |branch: &str| resolve_ref_commit_sha(repo, branch)
        .or_else(|| resolve_ref_commit_sha(repo, &format!("origin/{branch}")));
    let (branch, tip) = crate::factory::director::task_delivery_ref(
        task_id, worker, task.deliverables.parked_branch.as_deref(), None, resolve, |_, _| false,
    );
    let tip = tip?;
    if !crate::factory::director::delivery_marked_ready(&task, &tip) {
        *observed_ci = "not-ready";
        return None;
    }
    let known = known.filter(|known| known.task == task_id && known.tip.as_deref() == Some(&tip));
    // cas-43d2: a rejected tip stays rejected until the worker commits, which
    // moves the fingerprint; settle it instead of re-reading every minute.
    if task.deliverables.declined_factory_anchors().contains(&tip) {
        *observed_ci = "declined";
        return None;
    }
    if known.is_none() && fetch_parent_branch_result(repo, &branch) != BoundedFetch::Succeeded { return None; }
    if resolve_ref_commit_sha(repo, &format!("origin/{branch}")).as_deref() != Some(&tip) {
        *observed_ci = "unpushed";
        return None;
    }
    // cas-16e1: a refusal can also rest on state the fingerprint does not
    // watch (assignee, task type), so "not-ready" settles only for the
    // ordinary slow-retry interval, like a failed CI read.
    if services().pushed_delivery(repo, &task, &branch, &tip).is_err()
        || !services().delivery_belongs(repo, &task, &branch, &tip)
    {
        *observed_ci = "not-ready";
        return None;
    }
    let ci = known.map(|known| known.ci)
        .unwrap_or_else(|| services().tip_ci(&tip, repo).0);
    // Re-fetch the target after CI, just as the parked delivery path does.
    let evidence = match fresh_merge_alert_tip_evidence(
        repo, task_id, &branch, &target, Some(&tip),
    ) {
        MergeAlertFreshness::Fresh(evidence) => evidence,
        MergeAlertFreshness::Stale => { *observed_ci = "merged"; return None; }
        _ => return None,
    };
    if resolve(&branch).as_deref() != Some(&tip) { return None; }
    *observed_ci = ci;
    if ci != "success" { return None; }
    Some(Ready { evidence, tip, ci, ci_source: String::new(), worker: Some(worker.to_string()) })
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    /// cas-43d2: a staged delivery is cached as "merged" until its read
    /// fingerprint changes, so unstaging it must change the fingerprint.
    // app-test #[test]
    pub fn batch_staging_changes_the_delivery_read_fingerprint_cas_43d2() {
        let f = super::super::merge_alert_tests::Fixture::new();
        let cas_dir = f.app.cas_dir.clone();
        let repo = cas_dir.parent().unwrap();
        let data = DirectorData::load_with_stores_for_project(&cas_dir, None, false, None, None).unwrap();
        let unstaged = fingerprint(&f.event, &data, repo);
        let store = crate::store::open_task_store_local(&cas_dir).unwrap();
        let mut task = store.get("cas-9efb-test").unwrap();
        task.deliverables.integration_batch = Some(cas_types::IntegrationBatchEvidence {
            branch: "batch/x".into(), tip: "a".repeat(40), base: "a".repeat(40),
            delivered_head: "a".repeat(40), supervisor_id: "sup".into(), recorded_at: Utc::now(),
        });
        store.update(&task).unwrap();
        assert!(unstaged.is_some());
        assert_ne!(fingerprint(&f.event, &data, repo), unstaged);
    }
}
