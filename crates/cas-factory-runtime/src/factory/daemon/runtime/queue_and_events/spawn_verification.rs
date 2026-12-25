use cas_observe::orphan_recovery::DeathRelay;
use super::CLAUDE_FIRST_PROMPT_GRACE;
use super::event_dispatch::{bounded_tail_text, timeout_pane_tail};
use super::super::store_worker::{self, Persisted};
use crate::store::{open_agent_store, open_prompt_queue_store};
use crate::factory::daemon::{FactoryDaemon, hooks, PendingSpawn, SpawnVerification};
pub use cas_notices::spawn_brief::{latest_spawn_brief, spawn_brief_note};
use crate::factory::session::{daemon_log_path, daemon_trace_log_path};
use cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore;
use std::time::{Duration, Instant};

const SPAWN_REGISTRATION_TIMEOUT: Duration = Duration::from_secs(60);

/// Registration proves that the MCP child answered, not that the interactive
/// harness accepted the selected model. Keep watching the pane for this long
/// after registration so a boot-time model rejection cannot remain a false
/// `registered` lifecycle result.
fn spawn_boot_verification_window() -> Duration {
    Duration::from_secs(cas_notices::timing::SPAWN_BOOT_VERIFICATION_WINDOW_SECS as u64)
}

/// Operator-facing detail for a worker that launched but never registered.
///
/// A timeout alone says nothing about project trust. Name that hypothesis
/// only when the launched worker's actual profile has no entry for its cwd.
pub(super) fn registration_timeout_detail(
    timeout: Duration,
    cli: cas_mux::SupervisorCli,
    pane_tail: Option<&str>,
    codex_project: Option<(&std::path::Path, &std::path::Path)>,
) -> String {
    let base = format!(
        "Worker process launched but did not register with Cassy within {} seconds; \
         inspect the worker pane/process and daemon logs.",
        timeout.as_secs()
    );
    let detail = match cli {
        cas_mux::SupervisorCli::Codex
            if codex_project
                .is_some_and(|(config, cwd)| codex_project_entry_missing(config, cwd)) =>
        {
            format!("{base} {}", cas_pty::CODEX_TRUST_TIMEOUT_HINT)
        }
        _ => base,
    };
    match pane_tail.filter(|tail| !tail.trim().is_empty()) {
        Some(tail) => format!("{detail}\n\nLast worker pane output:\n{tail}"),
        None => detail,
    }
}

/// Read failures and invalid TOML are unknown, not evidence of missing trust.
pub(super) fn codex_project_entry_missing(config: &std::path::Path, cwd: &std::path::Path) -> bool {
    let contents = match std::fs::read_to_string(config) {
        Ok(contents) => contents,
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    let Ok(absolute) = std::path::absolute(cwd) else {
        return false;
    };
    let canonical = absolute.canonicalize().ok();
    std::iter::once(absolute.as_path())
        .chain(canonical.as_deref())
        .all(|path| {
            path.to_str().is_some_and(|key| {
                matches!(
                    cas_pty::codex_trust::config_has_project(&contents, key),
                    Ok(false)
                )
            })
        })
}

/// Keep the diagnostic before a secret assignment while dropping the rest
/// of that line, including quoted or incomplete values. The shared pass
/// handles other credential shapes and PEM blocks before this is persisted.
fn boot_output_tail(text: Option<&str>) -> Option<String> {
    static ASSIGNMENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?im)\b(?:api[_-]?key|token|secret|password)\b[ \t]*[:=][^\r\n]*").unwrap()
    });
    let text = text?.trim();
    if text.is_empty() { return None; }
    let text = ASSIGNMENT.replace_all(text, "[REDACTED SECRET]");
    let text = crate::ai_enrichment::redact_secrets(text.into_owned()).0;
    Some(bounded_tail_text(&crate::ai_enrichment::redact_string(&text)))
}

/// Return a bounded pane excerpt when a harness reports a model rejection
/// during boot. Claude Code emits these messages before a rejected worker
/// necessarily exits, so polling this signal closes the gap between pane
/// output and `PaneExited` delivery.
// gate[W-13 watchdog]: Boot model error before registration
pub(super) fn boot_model_error_detail(cli: cas_mux::SupervisorCli, pane_tail: Option<&str>) -> Option<String> {
    let tail = pane_tail.filter(|tail| !tail.trim().is_empty())?;
    let lower = tail.to_ascii_lowercase();
    let marker = match cli {
        cas_mux::SupervisorCli::Claude => [
            "there's an issue with the selected model",
            "there is an issue with the selected model",
            "is not a model this version of claude code recognizes",
            "not a model this version of claude code recognizes",
            "may not exist or you may not have access to it",
        ]
        .into_iter()
        .find(|marker| lower.contains(marker)),
        _ => None,
    }?;
    Some(format!(
        "Harness reported boot model error ({marker}):\n{tail}"
    ))
}

/// cas-4984: a Codex pane parked on its interactive hook-trust review never
/// registers. Fail the spawn with the named reason as soon as the screen shows
/// instead of waiting out the generic registration timeout. A registered
/// worker is past that screen, so its pane text is never judged (cas-6591).
// gate[W-14 watchdog]: Codex hook-review screen during boot
pub(super) fn boot_hook_review_detail(
    cli: cas_mux::SupervisorCli,
    registered: bool,
    pane_tail: Option<&str>,
) -> Option<String> {
    if registered {
        return None;
    }
    let tail = pane_tail.filter(|tail| !tail.trim().is_empty())?;
    // Codex's TUI skips blank cells with cursor moves, which the plain-text
    // pane drops, so the words arrive unspaced: compare without whitespace.
    let squash = |text: &str| -> String {
        text.chars()
            .filter(|ch| !ch.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    (cli == cas_mux::SupervisorCli::Codex
        && squash(tail).contains(&squash(cas_pty::CODEX_HOOK_REVIEW_MARKER)))
    .then(|| {
        format!(
            "{}\n\nLast worker pane output:\n{tail}",
            cas_pty::CODEX_HOOK_REVIEW_FAILURE
        )
    })
}

/// cas-28a4 (GH #84): bind `task_id` to the worker that just registered, and
/// prove it stuck.
///
/// The prepare-time bind is optimistic — it runs before the worker process
/// exists, so anything that touches the task in between (a competing claim, a
/// failed write, a store that was never reachable) leaves the promise in the
/// spawn receipt unfulfilled with nobody the wiser. Re-running it at
/// registration makes the assignment self-healing, and the returned title is
/// what the worker's brief is built from.
///
/// `Ok(title)` when the task is bound to this worker; `Err(reason)` carries
/// supervisor-facing text explaining why it is not.
pub(super) fn ensure_worker_preassignment(
    cas_dir: &std::path::Path,
    task_id: &str,
    worker_name: &str,
) -> Result<(String, Option<String>), String> {
    let review = crate::factory::app::render_and_ops::epic_workers::assign_task_to_new_worker_with_review(
        cas_dir,
        task_id,
        worker_name,
    )?;
    if let Some(reason) = preassign_failure_reason(cas_dir, task_id, worker_name) {
        return Err(reason);
    }
    let store = crate::store::open_task_store_cached(cas_dir)
        .map_err(|e| format!("task {task_id} is bound but unreadable: {e}"))?;
    store
        .get(task_id)
        .map(|task| (task.title, review))
        .map_err(|e| format!("task {task_id} is bound but unreadable: {e}"))
}

/// cas-28a4 (GH #84): tell the newly-registered worker what it was spawned for.
///
/// A pre-assigned worker that boots with no message sits idle burning a seat —
/// the assignment alone is invisible from inside the worker's session.
pub fn deliver_worker_task_brief(
    cas_dir: &std::path::Path,
    factory_session: &str,
    worker_name: &str,
    task_id: &str,
    task_title: &str,
    worker_cli: cas_mux::SupervisorCli,
    review: Option<&str>,
) -> crate::Result<i64> {
    let key = crate::task_assignment::assignment_key(factory_session, worker_name, task_id);
    let queue = open_prompt_queue_store(cas_dir)?;
    let message = worker_spawn_prompt(cas_dir, worker_name, task_id, task_title, worker_cli, review);
    match queue.enqueue_spawn_brief(
        worker_name, factory_session, task_id, &message, &key,
    )? {
        cas_store::EnqueueIdempotentResult::Created(id) => {
            super::super::delivery::wake_daemon_after_enqueue(cas_dir);
            Ok(id)
        }
        cas_store::EnqueueIdempotentResult::AlreadyExists(id) => Ok(id),
    }
}

pub(super) fn deliver_or_defer_worker_task_brief(
    deliver: impl Fn() -> crate::Result<i64> + Send + 'static,
) -> crate::Result<Persisted> {
    match deliver() {
        Ok(_) => Ok(Persisted::Now),
        Err(error) if error.is_busy() => {
            // Replay only the enqueue. The insert checks the live owner
            // and status atomically, without reclaiming the task or lease.
            Ok(store_worker::defer("queue spawn assignment brief", &error.to_string(), move || {
                match deliver() {
                    Err(error) if error.is_busy() => Err(error),
                    Err(error) => {
                        tracing::warn!(%error, "deferred spawn assignment brief refused");
                        Ok(())
                    }
                    Ok(_) => Ok(()),
                }
            }))
        }
        Err(error) => Err(error),
    }
}

/// Compose before launching: the first model turn has startup, task and brief.
pub fn worker_spawn_prompt(
    cas_dir: &std::path::Path, worker_name: &str, task_id: &str,
    task_title: &str, worker_cli: cas_mux::SupervisorCli, review: Option<&str>,
) -> String {
    let worker_prefix = worker_cli.backend().capabilities().tool_prefix;
    let mut message = format!(
        "You were spawned for task {task_id} — \"{task_title}\". This is your task to start.\n\
         Start with `{worker_prefix}task action=show id={task_id}`, then \
         `{worker_prefix}task action=start id={task_id}` before you change any code.\n\n\
         {test_policy}",
        test_policy = crate::task_assignment::WORKER_ASSIGNMENT_TEST_POLICY,
    );
    if let Some(review) = review {
        message.push_str(&cas_landing::repair_hold::mismatch_brief(review));
    }
    // cas-ee68: the supervisor's spawn brief reaches the worker in this
    // message, before it can start the task.
    if let Some(task) = crate::store::open_task_store_cached(cas_dir)
        .ok()
        .and_then(|store| store.get(task_id).ok())
        && let Some(brief) = latest_spawn_brief(&task.notes)
    {
        message.push_str("\n\nYour supervisor's brief for this task (read it before you start):\n");
        message.push_str(brief);
    }
    message.push_str(&crate::finding_triage::focus_brief(cas_dir));
    append_workspace_contract_brief(cas_dir, worker_name, task_id, &mut message);
    if let Some(clone_path) = open_agent_store(cas_dir)
        .ok()
        .and_then(|store| store.list(None).ok())
        .and_then(|agents| {
            agents
                .into_iter()
                .find(|agent| agent.name == worker_name)
                .and_then(|agent| agent.metadata.get("clone_path").cloned())
        })
        && let Some(instruction) =
            crate::worktree::node_modules_setup_instruction(std::path::Path::new(&clone_path), cas_dir, worker_cli)
    {
        message.push_str("\n\n");
        message.push_str(&instruction);
    }
    let startup = format!(
        "Cassy worker startup: run {worker_prefix}coordination action=whoami. Your session is automatically registered; do not call session_start.\nSuccessful task action=start is authoritative assignment acceptance; no prose ACK is required.\n"
    );
    // Claude and agy have no rules flag, so their role contract rides this
    // initial prompt; the other harnesses carry it in their native
    // developer/rules surface.
    let contract = match worker_cli {
        cas_mux::SupervisorCli::Claude => Some(cas_mux::claude_worker_contract(worker_name)),
        cas_mux::SupervisorCli::Agy => Some(cas_mux::agy_worker_contract(worker_name)),
        _ => None,
    };
    let message = match contract {
        Some(contract) => format!("{contract}\n\n{startup}\n{message}"),
        None => format!("{startup}\n{message}"),
    };
    crate::prompt_revalidation::attach_assignment_envelope(&message, Some(task_id))
}

/// Surface stale output-path instructions before a worker acts on them. This is
/// deliberately advisory: task prose is historical data, while the PreToolUse
/// gate remains the authority that enforces the workspace contract.
fn append_workspace_contract_brief(
    cas_dir: &std::path::Path,
    worker_name: &str,
    task_id: &str,
    message: &mut String,
) {
    let artifacts_root = crate::config::Config::load(cas_dir)
        .ok()
        .map(|config| {
            crate::config::resolved_factory_artifacts_root(
                config.factory().artifacts_root.as_deref(),
            )
        })
        .unwrap_or_else(|| crate::config::resolved_factory_artifacts_root(None));
    let artifacts_root = crate::config::project_factory_artifacts_root(cas_dir, &artifacts_root);
    let task_artifacts = artifacts_root.join(task_id);
    message.push_str(&format!(
        "\n\nDurable artifacts for this task belong under `{}/`. Write respawn notes to `{}/HANDOFF.md`; read that checkpoint first when resuming.",
        task_artifacts.display(), task_artifacts.display()
    ));

    let Some(task) = crate::store::open_task_store_cached(cas_dir)
        .ok()
        .and_then(|store| store.get(task_id).ok())
    else {
        return;
    };
    if !task.demo_statement.trim().is_empty() {
        message.push_str(&format!("\nDemo statement: {}", task.demo_statement.trim()));
    }
    // cas-ea9c (GH #1005): the daemon holds the operator's GitHub
    // credentials, the worker does not. Attach the cited issues in the
    // background and point the worker at where they land.
    crate::github_issue_attach::spawn_attach_cited_issues(cas_dir, &task);
    if let Some(section) = crate::github_issue_attach::cited_issue_section(cas_dir, &task) {
        message.push_str(&format!(
            "\n\n{section}\nThe files land under `{}/` as they are fetched; `task action=show` lists them.",
            crate::github_issue_attach::attachment_dir(&artifacts_root, task_id).display()
        ));
    }
    let worktree = open_agent_store(cas_dir)
        .ok()
        .and_then(|store| store.list(None).ok())
        .and_then(|agents| agents.into_iter().find(|agent| agent.name == worker_name))
        .and_then(|agent| agent.metadata.get("clone_path").cloned())
        .map(std::path::PathBuf::from);
    let texts = [
        task.description,
        task.design,
        task.acceptance_criteria,
        task.notes,
    ];
    let stale = texts.iter().find_map(|text| {
        let words: Vec<_> = text.split_whitespace().collect();
        words.iter().enumerate().find_map(|(index, word)| {
            let path = word.trim_matches(|c: char| {
                matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | '.' | ':')
            });
            // A path cited in background context is not an output instruction.
            let directive = words[index.saturating_sub(6)..index].iter().any(|prior| {
                matches!(
                    prior.to_ascii_lowercase().trim_matches(|c: char| !c.is_alphabetic()),
                    "write" | "save" | "store" | "put" | "emit" | "output" | "create" | "place"
                )
            });
            let target_preposition = words.get(index.wrapping_sub(1)).is_some_and(|prior| {
                matches!(
                    prior.to_ascii_lowercase().trim_matches(|c: char| !c.is_alphabetic()),
                    "to" | "under" | "in" | "into" | "at" | "write" | "save" | "store" | "put" | "emit"
                )
            });
            (directive
                && target_preposition
                && prescribed_path_is_outside_contract(path, worktree.as_deref(), &artifacts_root))
            .then_some(path)
        })
    });
    if let Some(path) = stale {
        message.push_str(&format!(
            "\n\n⚠️ Workspace-contract warning: this task brief prescribes `{path}`, outside the worker worktree and durable artifacts root. Do not use it for output; use `{}/` instead (or the harness scratchpad only for ephemeral notes).",
            task_artifacts.display()
        ));
    }
}

fn prescribed_path_is_outside_contract(
    raw: &str,
    worktree: Option<&std::path::Path>,
    artifacts_root: &std::path::Path,
) -> bool {
    if raw == "/" {
        return false;
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let path = if let Some(suffix) = raw.strip_prefix("~/") {
        home.map(|home| home.join(suffix))
    } else if let Some(suffix) = raw.strip_prefix("$HOME/") {
        home.map(|home| home.join(suffix))
    } else if raw.starts_with('/') {
        Some(std::path::PathBuf::from(raw))
    } else {
        None
    };
    let Some(path) = path else {
        return false;
    };
    !worktree.is_some_and(|root| path.starts_with(root)) && !path.starts_with(artifacts_root)
}

/// cas-2702: verify a spawn-time `task_id` pre-assignment actually landed on
/// the worker that was launched. Returns `Some(reason)` when it did not, so the
/// daemon can surface it instead of leaving a booted worker with no task and a
/// supervisor that believes the task was handed over.
pub(super) fn preassign_failure_reason(
    cas_dir: &std::path::Path,
    task_id: &str,
    worker_name: &str,
) -> Option<String> {
    let store = match crate::store::open_task_store_cached(cas_dir) {
        Ok(store) => store,
        Err(e) => {
            return Some(format!(
                "could not open the task store to confirm the pre-assignment: {e}"
            ));
        }
    };
    match store.get(task_id) {
        Ok(task)
            if matches!(
                task.status,
                cas_types::TaskStatus::Closed | cas_types::TaskStatus::Cancelled
            ) =>
        {
            Some(format!(
                "task {task_id} is terminal ({}) and must not be pre-assigned or briefed",
                task.status
            ))
        }
        Ok(task) => match task.assignee.as_deref() {
            Some(assignee) if cas_types::task_assignee_matches(Some(assignee), "", worker_name) => None,
            Some(assignee) => Some(format!(
                "task {task_id} is assigned to '{assignee}', not '{worker_name}'"
            )),
            None => Some(format!(
                "task {task_id} has no assignee — the pre-assignment did not persist"
            )),
        },
        Err(e) => Some(format!("task {task_id} could not be read: {e}")),
    }
}

pub(in super::super) fn append_spawn_audit(
    cas_dir: &std::path::Path,
    factory_session: &str,
    request_id: Option<i64>,
    worker_name: Option<&str>,
    stage: &str,
    outcome: &str,
    detail: &str,
) {
    append_spawn_audit_with_scope(
        cas_dir,
        factory_session,
        request_id,
        worker_name,
        stage,
        outcome,
        detail,
        false,
    );
}

pub(in super::super) fn append_whole_request_spawn_audit(
    cas_dir: &std::path::Path,
    factory_session: &str,
    request_id: Option<i64>,
    stage: &str,
    outcome: &str,
    detail: &str,
) {
    append_spawn_audit_with_scope(
        cas_dir,
        factory_session,
        request_id,
        None,
        stage,
        outcome,
        detail,
        true,
    );
}

#[allow(clippy::too_many_arguments)]
fn append_spawn_audit_with_scope(
    cas_dir: &std::path::Path,
    factory_session: &str,
    request_id: Option<i64>,
    worker_name: Option<&str>,
    stage: &str,
    outcome: &str,
    detail: &str,
    whole_request: bool,
) {
    let request_id_text = request_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| "direct".to_string());
    let worker = worker_name.unwrap_or("");
    tracing::info!(
        target: "cas::factory::spawn",
        request_id = %request_id_text,
        worker = %worker,
        stage = %stage,
        outcome = %outcome,
        detail = %detail,
        "factory spawn lifecycle"
    );

    let _ = cas_runtime::config::operator_policy::append_factory_session_event(
        cas_dir,
        "worker_spawn_stage",
        &[
            ("request_id", request_id_text.as_str()),
            ("worker", worker),
            ("stage", stage),
            ("outcome", outcome),
            ("detail", detail),
        ],
    );

    if let Some(id) = request_id {
        if let Some(state) = cas_store::SpawnLifecycleState::from_stage_outcome(stage, outcome) {
            let worker_name = worker_name.filter(|name| !name.is_empty());
            if state.is_terminal() {
                let unnamed_slot = !whole_request
                    && worker_name.is_none()
                    && (matches!(stage, "prepare" | "provision" | "launch")
                        || (stage == "dequeue" && outcome == "cancelled"));
                record_terminal_spawn_state(cas_dir, id, state, worker_name, detail, unnamed_slot);
            } else if let Ok(queue) = crate::store::open_spawn_queue_store(cas_dir) {
                let _ = queue.record_spawn_state(
                    id,
                    state,
                    worker_name,
                    (!detail.is_empty()).then_some(detail),
                );
            }
        }
    }

    // Fork-first daemons can inherit an already-installed tracing subscriber;
    // replacing it after fork then fails, leaving daemon.log and
    // daemon-trace.log empty. Spawn audit is load-bearing, so append the
    // compact JSON record directly as well as emitting tracing/session events.
    let record = serde_json::json!({
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "event": "worker_spawn_stage",
        "factory_session": factory_session,
        "request_id": request_id_text,
        "worker": worker,
        "stage": stage,
        "outcome": outcome,
        "detail": detail,
    });
    let Ok(mut line) = serde_json::to_string(&record) else {
        return;
    };
    line.push('\n');
    append_spawn_audit_line(
        [
            daemon_log_path(factory_session),
            daemon_trace_log_path(factory_session),
        ],
        &line,
    );
}

pub(super) fn append_spawn_audit_line(paths: impl IntoIterator<Item = std::path::PathBuf>, line: &str) {
    for path in paths {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = std::io::Write::write_all(&mut file, line.as_bytes());
        }
    }
}

/// cas-ecf7 (GH #118): deliver a spawn-time base warning (e.g. "the branch this
/// worker was cut from is 25 commits behind origin/main") to the supervisor's
/// inbox. Separate from [`enqueue_spawn_outcome_notice`] because the spawn did
/// NOT fail — the worker exists, it just started on old history, and calling
/// that a failure would train supervisors to ignore it.
pub fn enqueue_spawn_warning_notice(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
    request_id: Option<i64>,
    worker_name: &str,
    warning: &str,
) -> anyhow::Result<i64> {
    let queue = open_prompt_queue_store(cas_dir)?;
    let request = request_id
        .map(|id| format!("request {id}"))
        .unwrap_or_else(|| "direct spawn".to_string());
    let summary = format!("Worker spawn base warning: {worker_name}");
    let message = format!("Factory spawn {request} for worker '{worker_name}': {warning}");
    let kind = [
        "SPAWN BASE REFRESHED",
        "EPIC BRANCH UNPUBLISHED",
        "EPIC BRANCH PRESERVED",
        "EPIC BRANCH UNVERIFIED",
        "EPIC BRANCH LOCAL-ONLY",
    ]
    .into_iter()
    .find(|kind| warning.starts_with(kind));
    let identity = kind.and_then(|kind| {
        let (_, rest) = warning.split_once("'")?;
        let (branch, rest) = rest.split_once("'")?;
        let (_, rest) = rest.split_once('(')?;
        let (tip, _) = rest.split_once(')')?;
        Some(format!("spawn-base-notice:{factory_session}:{kind}:{branch}:{tip}"))
    });
    let id = if let Some(identity) = identity {
        // Identity contains the branch and original stale tip, never a worker,
        // request or changing remote tip. All provisioners share this ledger.
        match queue.enqueue_idempotent(
            "director", supervisor_name, &message, Some(factory_session), Some(&summary),
            None, &identity, Some(&cas_store::QueueOrigin::Daemon),
        )? {
            cas_store::EnqueueIdempotentResult::Created(id) => id,
            cas_store::EnqueueIdempotentResult::AlreadyExists(id) => return Ok(id),
        }
    } else {
        // An unkeyed spawn warning is informational state (cas-7a05).
        crate::factory::app::enqueue_state_notice(
            queue.as_ref(), "director", supervisor_name, Some(factory_session), Some(&summary), &message,
        )?
    };
    super::super::delivery::wake_daemon_after_enqueue(cas_dir);
    Ok(id)
}

/// Drain spawn-prep warnings into the audit trail + the supervisor inbox.
pub(super) fn report_spawn_warnings(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
    request_id: Option<i64>,
    worker_name: &str,
    warnings: &[String],
) {
    for warning in warnings {
        tracing::warn!(worker = %worker_name, "{warning}");
        append_spawn_audit(
            cas_dir,
            factory_session,
            request_id,
            Some(worker_name),
            "provision",
            "warning",
            warning,
        );
        // cas-73fa: a purely informational base (chosen, refreshed, ready,
        // materialized, preserved) stays in the audit above. Every other
        // warning names a repair and is still sent.
        if SPAWN_BASE_INFORMATIONAL.iter().any(|kind| warning.starts_with(kind)) {
            continue;
        }
        let _ = enqueue_spawn_warning_notice(
            cas_dir,
            supervisor_name,
            factory_session,
            request_id,
            worker_name,
            warning,
        );
    }
}

/// cas-73fa: spawn warnings that only report what happened and ask nothing.
const SPAWN_BASE_INFORMATIONAL: &[&str] = &[
    "SPAWN BASE: ",
    "SPAWN BASE REFRESHED",
    "SPAWN BASE MATERIALIZED",
    "EPIC BRANCH READY",
    "EPIC BRANCH MATERIALIZED",
    "EPIC BRANCH PRESERVED",
];

/// Record a terminal lifecycle state on a queue row. Tried on the loop
/// thread, then deferred to the store worker when this pass's store budget is
/// spent, so a processed request never stays at `provisioning` (cas-00d5,
/// cas-981e). A failed request refuses each routed task it carried back to
/// its requester, whose daemon re-routes or staffs it.
pub(super) fn record_terminal_spawn_state(
    cas_dir: &std::path::Path,
    request_id: i64,
    state: cas_store::SpawnLifecycleState,
    worker: Option<&str>,
    detail: &str,
    unnamed_slot: bool,
) {
    let cas_dir = cas_dir.to_path_buf();
    let worker = worker.map(str::to_owned);
    let detail = detail.to_owned();
    if state == cas_store::SpawnLifecycleState::Failed {
        let (cas_dir, detail) = (cas_dir.clone(), detail.clone());
        super::super::store_worker::persist_or_defer("refuse failed build routes", move || {
            crate::cloud::peer_mailbox::build_routes::refuse_failed_request(&cas_dir, request_id, &detail)
        });
    }
    super::super::store_worker::persist_or_defer("record lifecycle outcome", move || {
        let queue = crate::store::open_spawn_queue_store(&cas_dir)?;
        if unnamed_slot {
            queue.record_unnamed_spawn_failure(request_id, &detail)?;
        } else {
            queue.record_spawn_state(request_id, state, worker.as_deref(), Some(&detail))?;
        }
        Ok::<(), anyhow::Error>(())
    });
}

/// cas-d741: a spawn that fails in provisioning ends its request row
/// `failed` with the reason, so worker_status names it FAILED instead of
/// leaving it "queued — UNCONFIRMED" with the cause only in the session log.
pub fn report_provision_failure(
    cas_dir: &std::path::Path,
    factory_session: &str,
    supervisor_name: &str,
    request_id: Option<i64>,
    worker_name: &str,
    task_id: Option<&str>,
    detail: &str,
) {
    append_spawn_audit(
        cas_dir,
        factory_session,
        request_id,
        Some(worker_name),
        "provision",
        "failed",
        detail,
    );
    // A spent loop budget must not downgrade the deferred notice to ordinary
    // inbox traffic: retry the same blocker-bearing enqueue off the loop.
    let cas_dir = cas_dir.to_path_buf();
    let supervisor = supervisor_name.to_owned();
    let session = factory_session.to_owned();
    let worker = worker_name.to_owned();
    let task = task_id.map(str::to_owned);
    let detail = detail.to_owned();
    super::super::store_worker::persist_or_defer("notify supervisor of provision failure", move || {
        enqueue_spawn_outcome_notice(
            &cas_dir,
            &supervisor,
            &session,
            request_id,
            &worker,
            task.as_deref(),
            "provision",
            false,
            &detail,
        )
        .map(|_| ())
    });
}

/// cas-1b4d: turn each closed rapid-response window's ledger into one
/// back-fill task under its epic and tell the supervisor.
pub(in super::super) fn backfill_closed_rapid_response_windows(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
) {
    let Ok(store) = crate::store::open_task_store(cas_dir) else {
        return;
    };
    let done = match crate::rapid_response::backfill_due(cas_dir, store.as_ref(), chrono::Utc::now()) {
        Ok(done) => done,
        Err(error) => {
            tracing::warn!(%error, "rapid-response back-fill failed; retried next refresh");
            return;
        }
    };
    for item in done {
        // A window that closed with nothing skipped asks nothing (cas-7a05).
        let quiet = item.task.is_none();
        let (summary, message) = match &item.task {
            Some(task) => (
                format!("Rapid-response back-fill: {} skipped check(s) for {}", item.skipped, item.epic),
                format!(
                    "The rapid-response window for {} has closed; normal gates apply again. Back-fill task {task} lists the {} check(s) the window skipped. Dispatch it; its close reports each result.",
                    item.epic, item.skipped
                ),
            ),
            None => (
                format!("Rapid-response window closed: {}", item.epic),
                format!(
                    "The rapid-response window for {} has closed with no skipped checks; normal gates apply again.",
                    item.epic
                ),
            ),
        };
        notify_supervisor_or_defer(cas_dir, supervisor_name, factory_session, summary, message, quiet);
    }
}

/// Queue a director notice to the supervisor that must not be lost to a spent
/// store budget: tried now, deferred to the store worker otherwise
/// (cas-00d5, cas-981e). A failed enqueue inserts nothing, so a retry cannot
/// duplicate it. A `quiet` receipt is state: readable, never a wake.
pub(super) fn notify_supervisor_or_defer(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
    summary: String,
    message: String,
    quiet: bool,
) {
    let cas_dir = cas_dir.to_path_buf();
    let supervisor = supervisor_name.to_owned();
    let session = factory_session.to_owned();
    super::super::store_worker::persist_or_defer("notify supervisor of lifecycle outcome", move || {
        let queue = open_prompt_queue_store(&cas_dir).map_err(|error| error.to_string())?;
        if quiet {
            crate::factory::app::enqueue_state_notice(
                queue.as_ref(), "director", &supervisor, Some(&session), Some(&summary), &message,
            )
        } else {
            queue.enqueue_with_summary("director", &supervisor, &message, Some(&session), Some(&summary))
        }
        .map_err(|error| error.to_string())?;
        super::super::delivery::wake_daemon_after_enqueue(&cas_dir);
        Ok::<(), String>(())
    });
}

pub(super) fn enqueue_spawn_outcome_notice(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
    request_id: Option<i64>,
    worker_name: &str,
    task_id: Option<&str>,
    stage: &str,
    success: bool,
    detail: &str,
) -> anyhow::Result<Option<i64>> {
    // cas-73fa: a verified spawn asks nothing of the supervisor; the spawn
    // audit and worker_status record it. Only a failure is sent.
    if success {
        return Ok(None);
    }
    // A deliberate retirement or an already-rebound promise cannot ask the
    // supervisor to recover the old launch. Preserve the spawn audit itself.
    let agents = crate::store::open_agent_store(cas_dir)?.list(None)?;
    if agents.iter().filter(|agent| agent.name == worker_name
        && agent.factory_session.as_deref() == Some(factory_session))
        .max_by_key(|agent| agent.registered_at)
        .is_some_and(|agent| agent.status == cas_types::AgentStatus::Shutdown)
    { return Ok(None); }
    if let Some(request_id) = request_id {
        let spawn = crate::store::open_spawn_queue_store(cas_dir)?
            .recent_spawn_lifecycle(factory_session, 100)?.into_iter().find(|row| row.id == request_id);
        if let Some(task_id) = spawn.and_then(|row| row.task_id) {
            let task = crate::store::open_task_store_local(cas_dir)?.get(&task_id)?;
            if task.is_terminal() || task.status == cas_types::TaskStatus::AwaitingMerge
                || (task.status == cas_types::TaskStatus::InProgress
                    && task.assignee.is_some()
                    && !cas_types::task_assignee_matches(task.assignee.as_deref(), "", worker_name)
                    && !agents.iter().any(|agent| agent.name == worker_name
                        && cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, "")))
            { return Ok(None); }
        }
    }
    let queue = open_prompt_queue_store(cas_dir)?;
    let request = request_id
        .map(|id| format!("request {id}"))
        .unwrap_or_else(|| "direct spawn".to_string());
    let task = task_id.map(|id| format!(" (task {id})")).unwrap_or_default();
    let (summary, message) = if success {
        (
            format!("Worker spawn verified: {worker_name}"),
            format!(
                "Factory spawn {request} for worker '{worker_name}' completed: \
                 stage={stage}, outcome=registered. {detail}"
            ),
        )
    } else {
        (
            format!("Worker spawn failed at {stage}: {worker_name}"),
            format!(
                "Factory spawn {request} for worker '{worker_name}'{task} failed: \
                 stage={stage}. {detail}"
            ),
        )
    };
    let id = if !success && matches!(stage, "provision" | "register") {
        queue.enqueue_urgent_with_outcome(
            "director",
            supervisor_name,
            &crate::prompt_revalidation::attach_blocker_envelope(&message, worker_name, task_id),
            Some(factory_session),
            Some(&summary),
            Some(cas_store::NotificationPriority::Critical),
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )?
        .id()
    } else {
        queue.enqueue_with_summary(
            "director",
            supervisor_name,
            &message,
            Some(factory_session),
            Some(&summary),
        )?
    };
    super::super::delivery::wake_daemon_after_enqueue(cas_dir);
    Ok(Some(id))
}

/// cas-2327 (GH #170): a booted worker whose promised task did not bind is a
/// factory lifecycle failure, not ordinary spawn chatter. Mark this prompt as
/// a corroborated wake envelope so cas-7787 retry/undelivered reporting applies.
pub(super) fn enqueue_preassign_failure_lifecycle_relay(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    factory_session: &str,
    request_id: Option<i64>,
    worker_name: &str,
    task_id: &str,
    detail: &str,
) -> anyhow::Result<i64> {

    // Registry evidence belongs to this session's actual recipient, never the
    // daemon's harness. Keep existing enqueue/routing policy for unknown names.
    let prefix = crate::store::open_agent_store(cas_dir)
        .ok()
        .and_then(|agents| {
            let supervisor = cas_notices::supervisors::resolve_owning_supervisor(agents.as_ref(), Some(factory_session))?;
            if supervisor_name != crate::harness_policy::SUPERVISOR_ALIAS
                && supervisor_name != supervisor.name
            {
                return None;
            }
            let agent = agents.get(&supervisor.agent_id).ok()?;
            crate::harness_policy::agent_tool_prefix(&agent)
        })
        .unwrap_or("");
    let queue = open_prompt_queue_store(cas_dir)?;
    let request = request_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| "direct".to_string());
    let source =
        format!("{}spawn-preassign-failed:{request}:{worker_name}", cas_observe::orphan_recovery::LIFECYCLE_WAKE_SOURCE_PREFIX);
    let body = format!(
        "<spawn-preassign-failed task_id=\"{task_id}\" worker_name=\"{worker_name}\" notification_id=\"{request}\">\n\
         Factory spawn pre-assignment failed: {detail}\n\
         Assign the task explicitly: `{prefix}task action=update id={task_id} assignee={worker_name}`.\n\
         </spawn-preassign-failed>"
    );
    let result = queue.enqueue_idempotent(
        &source,
        supervisor_name,
        &body,
        Some(factory_session),
        Some(&format!("Worker spawn preassign failed: {worker_name}")),
        Some(crate::store::NotificationPriority::High),
        &format!("spawn-preassign-failed:{request}:{worker_name}:{task_id}"),
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    let id = match result {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    super::super::delivery::wake_daemon_after_enqueue(cas_dir);
    Ok(id)
}

/// Both a spent shared-connection budget and a foreign SQLite writer
/// surface as SQLITE_BUSY. Only replay the idempotent store operation.
pub(super) fn retry_once_on_contention<T>(
    mut attempt: impl FnMut() -> Result<T, cas_store::StoreError>,
) -> Result<T, cas_store::StoreError> {
    match attempt() {
        Err(cas_store::StoreError::Database(error)) if cas_store::shared_db::is_busy_error(&error) => {
            let _grant = cas_store::wait_budget::grant_waits_for(
                super::super::store_worker::SHUTDOWN_STORE_WAIT_BUDGET,
            );
            attempt()
        }
        other => other,
    }
}

impl FactoryDaemon {
    pub(super) fn bind_spawn_queue(
        &self,
        request_id: i64,
        worker: &str,
    ) -> cas_store::Result<SqliteWorkerTaskQueueStore> {
        retry_once_on_contention(|| {
            let queues = SqliteWorkerTaskQueueStore::open(self.app.cas_dir())?;
            queues.bind_spawn(request_id, &self.session_name, worker)?;
            Ok(queues)
        })
    }

    /// cas-0f5b: hold a respawned or recycled worker to the same boot
    /// verification as a fresh spawn, so its hook canary is checked.
    ///
    /// `launch_floor` must be captured before the PTY was started; see
    /// [`crate::factory_hook_canary::launch_floor`] (cas-2a49).
    pub(super) fn verify_respawned_worker(
        &mut self,
        name: &str,
        request_id: Option<i64>,
        launch_floor: std::time::SystemTime,
    ) {
        self.spawn_verifications.insert(
            name.to_string(),
            SpawnVerification {
                request_id,
                launched_at: Instant::now(),
                registered_at: None,
                task_id: None,
                assignment_unsettled: false,
                launched_wall: launch_floor,
            },
        );
    }

    /// cas-83b8: why a recycle request for `name` has nothing left to do,
    /// because a different request already took the worker's old process down
    /// and is relaunching it, or its replacement is still booting.
    pub(super) fn recycle_already_underway(&self, name: &str, request_id: i64) -> Option<String> {
        let sibling_relaunching = self.pending_spawns.iter().any(|pending| {
            matches!(pending, PendingSpawn::Recycle { name: other, request_id: id, stopped: true, .. }
                if other == name && *id != request_id)
        });
        if sibling_relaunching {
            return Some(format!(
                "Another recycle request already stopped {name} and is relaunching it"
            ));
        }
        let replacement_booting = self.spawn_verifications.get(name).is_some_and(|verification| {
            verification.registered_at.is_none()
                && verification.request_id.is_some_and(|id| id != request_id)
        }) && self.app.mux.get(name).is_some_and(|pane| !pane.has_exited());
        replacement_booting
            .then(|| format!("Another recycle request already launched a replacement for {name}"))
    }

    pub async fn reconcile_spawn_verifications(&mut self) {
        if self.spawn_verifications.is_empty() {
            return;
        }
        let Ok(agent_store) = open_agent_store(self.app.cas_dir()) else {
            return;
        };
        let Ok(active_agents) = agent_store.list(Some(cas_types::AgentStatus::Active)) else {
            return;
        };
        let registered: std::collections::HashSet<&str> = active_agents
            .iter()
            .filter(|agent| {
                agent.role == cas_types::AgentRole::Worker
                    && agent.factory_session.as_deref() == Some(self.session_name.as_str())
            })
            .map(|agent| agent.name.as_str())
            .collect();
        enum VerificationAction {
            Confirmed,
            /// Retry an assignment contention left unsettled; `last` reports it.
            Settle { last: bool },
            Expired,
            Failed(String),
        }

        let now = Instant::now();
        let actions: Vec<(String, VerificationAction)> = self
            .spawn_verifications
            .iter_mut()
            .filter_map(|(worker, verification)| {
                let pane_tail = timeout_pane_tail(self.pane_buffers.get(worker));
                if let Some(detail) = boot_model_error_detail(
                    self.app.harness_for(worker),
                    pane_tail.as_deref(),
                )
                .or_else(|| {
                    boot_hook_review_detail(
                        self.app.harness_for(worker),
                        registered.contains(worker.as_str()) || verification.registered_at.is_some(),
                        pane_tail.as_deref(),
                    )
                }) {
                    return Some((worker.clone(), VerificationAction::Failed(detail)));
                }

                // cas-0f5b: a Claude worker must prove its hooks run (the
                // SessionStart canary) before it is confirmed; without them it
                // has no CAS guard, so it is refused, never confirmed.
                let canary = crate::factory_hook_canary::canary_verdict(
                    self.app.harness_for(worker) == cas_mux::SupervisorCli::Claude,
                    crate::factory_hook_canary::fired_since(
                        self.app.cas_dir(),
                        worker,
                        verification.launched_wall,
                    ),
                    now.saturating_duration_since(verification.launched_at),
                    crate::factory_hook_canary::HOOK_CANARY_TIMEOUT,
                );
                // gate[W-15 watchdog]: Hook canary failed during boot
                if canary == crate::factory_hook_canary::CanaryVerdict::Failed {
                    let tail = boot_output_tail(pane_tail.as_deref());
                    return Some((
                        worker.clone(),
                        VerificationAction::Failed(format!("{}\n\nObserved worker boot output:\n{}",
                            crate::factory_hook_canary::failure_detail_since(
                            self.app.cas_dir(),
                            worker,
                            crate::factory_hook_canary::HOOK_CANARY_TIMEOUT,
                            verification.launched_wall,
                        ), tail.as_deref().unwrap_or("unavailable"))),
                    ));
                }

                if registered.contains(worker.as_str()) {
                    if canary == crate::factory_hook_canary::CanaryVerdict::Pending
                        && verification.registered_at.is_none()
                    {
                        // Registered, but the hook canary has not landed yet.
                        return None;
                    }
                    let boot_window_elapsed = verification.registered_at.is_some_and(
                        |registered_at| {
                            now.saturating_duration_since(registered_at)
                                >= spawn_boot_verification_window()
                        },
                    );
                    // Registration can precede Claude's first successful CAS
                    // MCP connection. The worker may spend 20 seconds waiting
                    // for that server while its registered child is absent or
                    // restarting. Treating one missing-process observation as
                    // an exit bypasses this boot window and kills a live pane;
                    // only judge the process after the full window has elapsed.
                    if boot_window_elapsed {
                        let process_exited = active_agents.iter().any(|agent| {
                            agent.name == *worker
                                && agent.pid.is_some()
                                && !cas_runtime::agent_liveness::agent_process_is_alive(
                                    agent,
                                )
                        });
                        // gate[W-16 watchdog]: Post-registration harness exit, disappearance or first-prompt timeout
                        if process_exited {
                            return Some((
                                worker.clone(),
                                VerificationAction::Failed(format!(
                                    "Worker harness process exited during post-registration boot verification.{}",
                                    pane_tail
                                        .as_deref()
                                        .map(|tail| format!("\n\nLast worker pane output:\n{tail}"))
                                        .unwrap_or_default()
                                )),
                            ));
                        }
                    }
                    if verification.registered_at.is_none() {
                        verification.registered_at = Some(now);
                        return Some((worker.clone(), VerificationAction::Confirmed));
                    }
                    if verification.assignment_unsettled {
                        return Some((worker.clone(), VerificationAction::Settle { last: boot_window_elapsed }));
                    }
                    if boot_window_elapsed {
                        // Registration and a repainting TUI do not prove the first prompt ran.
                        // Keep Claude's boot watch through its existing first-prompt grace.
                        let awaiting_first_prompt = self.app.harness_for(worker) == cas_mux::SupervisorCli::Claude
                            && !active_agents.iter().filter(|agent| agent.name == *worker
                                && agent.factory_session.as_deref() == Some(self.session_name.as_str()))
                                .any(|agent| {
                                    let Some(path) = cas_observe::transcripts::worker_transcript_path_for_agent(
                                        self.app.cas_dir(), agent) else { return false };
                                    cas_observe::harness_observation::claude_turn_activity_since(
                                        &path, chrono::DateTime::<chrono::Utc>::from(verification.launched_wall))
                                });
                        if awaiting_first_prompt {
                            if verification.registered_at.is_some_and(|registered_at|
                                now.saturating_duration_since(registered_at) >= CLAUDE_FIRST_PROMPT_GRACE)
                            {
                                return Some((worker.clone(), VerificationAction::Failed(crate::gates::tag("W-16", format!(
                                    "Worker did not take its first prompt within {} seconds after registration; no turn from this launch was observed. Inspect the worker's startup output, then recycle the worker or reassign its task.{}",
                                    CLAUDE_FIRST_PROMPT_GRACE.as_secs(),
                                    pane_tail.as_deref().map(|tail| format!("\n\nLast worker pane output:\n{tail}")).unwrap_or_default(),
                                )))));
                            }
                            return None;
                        }
                        return Some((worker.clone(), VerificationAction::Expired));
                    }
                } else if let Some(registered_at) = verification.registered_at {
                    if now.saturating_duration_since(registered_at)
                        >= spawn_boot_verification_window()
                    {
                        return Some((
                            worker.clone(),
                            VerificationAction::Failed(format!(
                                "Worker disappeared during post-registration boot verification; \
                                 inspect the harness process.{}",
                                pane_tail
                                    .as_deref()
                                    .map(|tail| format!("\n\nLast worker pane output:\n{tail}"))
                                    .unwrap_or_default()
                            )),
                        ));
                    }
                } else if now.saturating_duration_since(verification.launched_at)
                    >= SPAWN_REGISTRATION_TIMEOUT
                {
                    // gate[W-12 watchdog]: Spawn registration timeout (worker harness failed during boot)
                    let trust_paths = self.app.worker_codex_trust_paths(worker);
                    return Some((worker.clone(), VerificationAction::Failed(registration_timeout_detail(
                        SPAWN_REGISTRATION_TIMEOUT,
                        self.app.harness_for(worker),
                        pane_tail.as_deref(),
                        trust_paths.as_ref().map(|(config, cwd)| (config.as_path(), cwd.as_path())),
                    ))));
                }
                None
            })
            .collect();

        for (worker, action) in actions {
            if let VerificationAction::Settle { last } = action {
                if let Some((task_id, request_id)) = self.spawn_verifications.get(&worker)
                    .and_then(|verification| Some((verification.task_id.clone()?, verification.request_id)))
                {
                    self.settle_worker_preassignment(&worker, &task_id, request_id, last);
                }
                continue;
            }
            let is_confirmed = matches!(&action, VerificationAction::Confirmed);
            let is_expired = matches!(&action, VerificationAction::Expired);
            if is_expired {
                self.spawn_verifications.remove(&worker);
                continue;
            }
            let verification = if is_confirmed {
                self.spawn_verifications.get(&worker).cloned()
            } else {
                self.spawn_verifications.remove(&worker)
            };
            let Some(verification) = verification else {
                continue;
            };
            let (outcome, success, mut detail) = match action {
                VerificationAction::Confirmed => (
                    "confirmed",
                    true,
                    "Worker is active in the Cassy agent registry for this factory session."
                        .to_string(),
                ),
                VerificationAction::Failed(detail) => ("failed", false, detail),
                VerificationAction::Expired | VerificationAction::Settle { .. } => unreachable!(),
            };
            if !success {
                // A worker that failed during boot may not be reachable through
                // the normal shutdown path. Reap its PTY, stale its registry
                // row immediately, and remove it from the live pane roster.
                match self.app.mux.kill_worker(&worker, true).await {
                    Ok(()) => {
                        detail.push_str("\nPTY teardown: confirmed.");
                        if let Some(task_id) = verification.task_id.as_deref() {
                            crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                                self.app.cas_dir(), task_id, &worker,
                            );
                        }
                    }
                    Err(error) => {
                        tracing::warn!(worker = %worker, error = %error, "failed to reap boot-failed worker PTY");
                        detail.push_str(&format!("\nPTY teardown: unconfirmed ({error}); task binding retained."));
                    }
                }
                let cleanup = self.app.mark_worker_crashed_in_memory(&worker);
                self.mark_registered_worker_stale(
                    &worker,
                    "worker harness failed during boot",
                    None,
                    DeathRelay::Alarm,
                    None,
                    Some(cleanup),
                );
                self.dead_workers.insert(worker.clone());
                self.pane_buffers.remove(&worker);
                self.forget_probe_pane(&worker);
                self.app
                    .set_error(format!("Worker '{worker}' failed during harness boot"));
                self.app.notifier().notify_crash(&worker, &detail);
            }
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                verification.request_id,
                Some(&worker),
                "register",
                outcome,
                &detail,
            );
            if let Err(error) = enqueue_spawn_outcome_notice(
                self.app.cas_dir(),
                self.app.supervisor_name(),
                &self.session_name,
                verification.request_id,
                &worker,
                verification.task_id.as_deref(),
                "register",
                success,
                &detail,
            ) {
                tracing::warn!(worker = %worker, error = %error, "failed to enqueue spawn outcome");
            }

            // cas-28a4 (GH #84): registration is the only moment the worker is
            // provably alive, so it is where the promised pre-assignment is
            // settled — bound and briefed, or reported as failed. Never silence.
            if let Some(ref task_id) = verification.task_id {
                if success {
                    self.settle_worker_preassignment(&worker, task_id, verification.request_id, false);
                } else {
                    let detail = format!(
                        "Task {task_id} was promised to worker '{worker}', whose harness failed \
                         during boot. The task is not being worked — re-assign it or re-spawn."
                    );
                    append_spawn_audit(
                        self.app.cas_dir(),
                        &self.session_name,
                        verification.request_id,
                        Some(&worker),
                        "preassign",
                        "failed",
                        &detail,
                    );
                    let _ = enqueue_spawn_outcome_notice(
                        self.app.cas_dir(),
                        self.app.supervisor_name(),
                        &self.session_name,
                        verification.request_id,
                        &worker,
                        None,
                        "preassign",
                        false,
                        &detail,
                    );
                }
            }
        }
    }

    /// cas-28a4 (GH #84): bind the promised task to a worker that has just
    /// registered, brief it, and record the outcome either way. SQLite
    /// contention proves nothing about the binding, so it leaves the outcome
    /// to a later poll unless this is the `last` attempt.
    // gate-audit[last]: excluded retry selector: ends the wait and reports; accepts nothing
    pub(super) fn settle_worker_preassignment(
        &mut self,
        worker: &str,
        task_id: &str,
        request_id: Option<i64>,
        last: bool,
    ) {
        let retrying = self.spawn_verifications.get_mut(worker)
            .is_some_and(|verification| std::mem::take(&mut verification.assignment_unsettled));
        // Ordered spawn queues use the same selector/start/brief transaction
        // as successors. Do not independently preassign a stale spawn head.
        // A retry already passed this check.
        if let Some(request_id) = request_id.filter(|_| !retrying) {
            match self.bind_spawn_queue(request_id, worker)
                .and_then(|queues| queues.get(&self.session_name, worker))
            {
                Ok(queue) if queue.revision > 0 => return, // daemon repair is durable and off-loop
                Ok(_) => {},
                Err(error) => {
                    tracing::error!(%worker, %error, "spawn queue repair deferred");
                    return;
                }
            }
        }
        let (assignment, contended) = {
            let _busy = cas_store::wait_budget::busy_scope();
            let assignment = ensure_worker_preassignment(self.app.cas_dir(), task_id, worker);
            (assignment, cas_store::wait_budget::gave_up_busy())
        };
        if let Err(reason) = &assignment
            && contended
            && !last
            && let Some(verification) = self.spawn_verifications.get_mut(worker)
        {
            verification.assignment_unsettled = true;
            tracing::info!(%worker, %task_id, %reason, "pre-assignment unread under SQLite contention; retrying");
            return;
        }
        match assignment {
            Ok((title, review)) => {
                tracing::info!(
                    worker = %worker,
                    task_id = %task_id,
                    "cas-28a4: pre-assignment confirmed at registration"
                );
                let mut detail =
                    format!("Task {task_id} (\"{title}\") is assigned to this worker.");
                let cas_dir = self.app.cas_dir().to_path_buf();
                let session = self.session_name.clone();
                let cli = self.app.harness_for(worker);
                let (name, task) = (worker.to_owned(), task_id.to_owned());
                match deliver_or_defer_worker_task_brief(move || {
                    deliver_worker_task_brief(&cas_dir, &session, &name, &task, &title, cli, review.as_deref())
                }) {
                    Ok(result @ (Persisted::Now | Persisted::Deferred)) => {
                        // cas-8563b: the brief is the assignment notice for a
                        // pre-assigned spawn; the director must not send a
                        // second TaskAssigned for the same (task, worker).
                        self.app.note_assignment_briefed(task_id, worker);
                        detail.push_str(match result {
                            Persisted::Now => " Task brief queued for the worker.",
                            _ => " Task brief deferred until SQLite contention clears.",
                        });
                    }
                    Ok(Persisted::Dropped) => detail.push_str(" WARNING: the task brief retry could not be scheduled."),
                    Err(e) => {
                        tracing::warn!(
                            worker = %worker,
                            task_id = %task_id,
                            error = %e,
                            "cas-28a4: pre-assignment bound but the task brief could not be queued"
                        );
                        detail.push_str(&format!(
                            " WARNING: the task brief could not be delivered ({e}) — the worker \
                             may sit idle until you message it."
                        ));
                    }
                }
                append_spawn_audit(
                    self.app.cas_dir(),
                    &self.session_name,
                    request_id,
                    Some(worker),
                    "preassign",
                    "confirmed",
                    &detail,
                );
            }
            Err(reason) => {
                let detail = if contended {
                    format!(
                        "Worker '{worker}' registered but the pre-assignment of task {task_id} could \
                         not be confirmed: {reason}. Check the task's assignee before reassigning it."
                    )
                } else {
                    format!(
                        "Worker '{worker}' registered but the promised pre-assignment of task \
                         {task_id} did not stick: {reason}. The worker is idle without it."
                    )
                };
                tracing::warn!(
                    worker = %worker,
                    task_id = %task_id,
                    reason = %reason,
                    "cas-28a4: pre-assignment failed at registration"
                );
                append_spawn_audit(
                    self.app.cas_dir(),
                    &self.session_name,
                    request_id,
                    Some(worker),
                    "preassign",
                    "failed",
                    &detail,
                );
                // A preassign failure ends no spawn request, so the failed
                // request refusal never sees it; refuse a routed task here. Its
                // read waits for the connection without a budget, so never on the loop.
                let (cas_dir, task, refusal) = (self.app.cas_dir().to_path_buf(), task_id.to_owned(), detail.clone());
                super::super::store_worker::submit_write("refuse failed build route", move || {
                    crate::cloud::peer_mailbox::build_routes::refuse_failed_spawn(&cas_dir, &task, &refusal).map(drop)
                });
                self.app.set_error(detail.clone());
                let (cas_dir, supervisor, session) = (
                    self.app.cas_dir().to_path_buf(), self.app.supervisor_name().to_owned(), self.session_name.clone(),
                );
                let (worker, task) = (worker.to_owned(), task_id.to_owned());
                super::super::store_worker::persist_or_defer("report failed pre-assignment", move || {
                    enqueue_preassign_failure_lifecycle_relay(
                        &cas_dir, &supervisor, &session, request_id, &worker, &task, &detail,
                    ).map(drop)
                });
            }
        }
    }
}
