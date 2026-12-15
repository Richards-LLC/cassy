use super::append_spawn_audit;
use super::delivery_wakes::is_exact_agent_name_match;
use super::spawn_verification::{boot_model_error_detail, enqueue_spawn_outcome_notice};
use crate::store::open_agent_store;
use crate::ui::factory::set_terminal_title;
use crate::ui::factory::app::EpicStateChange;
use crate::ui::factory::daemon::{FactoryDaemon, SpawnVerification};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

/// Return a bounded, readable final pane excerpt for a timeout diagnosis.
/// The pane buffer has already been capped at 256 KiB; the error detail must
/// stay small enough for the spawn-lifecycle row and supervisor relay.
const WORKER_EXIT_TAIL_MAX_CHARS: usize = 2_000;

/// Cap for the pane tail embedded in a worker-death relay (cas-b06f, P2.8).
/// The cas-447d storm carried ~2.9K-char bodies, mostly spinner frames.
pub(super) const WORKER_DEATH_TAIL_MAX_CHARS: usize = 600;

/// Most lines of real output a death relay keeps (cas-b06f).
const WORKER_DEATH_TAIL_MAX_LINES: usize = 12;

/// TUI chrome, not output: box drawing, block elements, Braille spinner
/// frames, and the dingbat/asterisk spinner glyphs Claude and Codex cycle.
fn is_tui_glyph(ch: char) -> bool {
    matches!(ch,
        '\u{2500}'..='\u{259F}'   // box drawing + block elements
        | '\u{2800}'..='\u{28FF}' // Braille spinner frames
        | '\u{2720}'..='\u{274B}' // dingbat stars and asterisks (✢✳✶✻✽…)
        | '\u{00B7}' | '\u{2022}' | '\u{2219}' | '\u{25CF}' | '\u{25CB}' | '\u{25E6}'
        | '\u{23F5}' | '\u{23FA}' | '\u{276F}'
    )
}

/// A spinner status line: after its glyphs are gone, a single "Verbing…"
/// word with optional "(12s · esc to interrupt)" style chrome.
fn is_spinner_status(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("esc to interrupt") || lower.contains("ctrl+c to interrupt") {
        return true;
    }
    let head = line.split('(').next().unwrap_or(line).trim();
    !head.is_empty()
        && (head.ends_with('…') || head.ends_with("..."))
        && head.split_whitespace().count() <= 2
}

/// Strip TUI chrome from a pane tail before it is embedded in a death relay,
/// then keep only the last few lines, capped (cas-b06f, spec-6194 P2.8).
pub(crate) fn clean_death_tail(text: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line: String = raw.chars().filter(|ch| !is_tui_glyph(*ch)).collect();
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() || is_spinner_status(&line) {
            continue;
        }
        if kept.last() == Some(&line) {
            continue;
        }
        kept.push(line);
    }
    let start = kept.len().saturating_sub(WORKER_DEATH_TAIL_MAX_LINES);
    let joined = kept[start..].join("\n");
    let tail: String = joined
        .chars()
        .rev()
        .take(WORKER_DEATH_TAIL_MAX_CHARS)
        .collect();
    tail.chars().rev().collect()
}

pub(super) fn bounded_tail_text(text: &str) -> String {
    let tail: String = text
        .chars()
        .rev()
        .take(WORKER_EXIT_TAIL_MAX_CHARS)
        .collect();
    tail.chars().rev().collect()
}

pub(super) fn timeout_pane_tail(buffer: Option<&super::super::relay::PaneBuffer>) -> Option<String> {
    let text = buffer?.as_plain_text();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(bounded_tail_text(trimmed))
}

/// A PTY exit in plain words: the signal wins, then the code; a missing status
/// stays explicitly unavailable rather than becoming a guessed code.
fn pane_exit_status(exit_code: Option<i32>, exit_signal: Option<&str>) -> String {
    match exit_signal.filter(|signal| !signal.trim().is_empty()) {
        Some(signal) => format!("terminated by signal {signal}"),
        None => match exit_code {
            Some(code) => format!("exited with code {code}"),
            None => "exit status unavailable".to_string(),
        },
    }
}

/// cas-c095: the supervisor's end reason is shown to the operator in the
/// session-ended receipt, so it is plain words, never `Option` debug text.
pub(super) fn supervisor_exit_reason(exit_code: Option<i32>, exit_signal: Option<&str>) -> String {
    let signalled = exit_signal.is_some_and(|signal| !signal.trim().is_empty());
    if exit_code == Some(0) && !signalled {
        return "exited normally".to_string();
    }
    format!("supervisor {}", pane_exit_status(exit_code, exit_signal))
}

/// Render only child-wait evidence for a genuine PTY exit. The pane tail is
/// already bounded by `timeout_pane_tail`; keeping it alongside the status
/// makes a crash actionable after the pane is removed and the live process
/// disappears. Missing status remains explicitly unavailable rather than
/// being converted into a guessed exit code.
pub(super) fn worker_exit_info(
    exit_code: Option<i32>,
    exit_signal: Option<&str>,
    pane_tail: Option<&str>,
) -> String {
    let status = pane_exit_status(exit_code, exit_signal);
    let tail = pane_tail
        .filter(|tail| !tail.trim().is_empty())
        .map(|tail| {
            let tail = bounded_tail_text(tail.trim());
            format!("\n\nLast worker PTY output (bounded):\n{tail}")
        })
        .unwrap_or_else(|| "\n\nLast worker PTY output: unavailable".to_string());
    format!("{status}{tail}")
}

/// cas-2ffe (GH #915): the structured exit cause carried by the worker-died
/// relay. The tail is redacted (credential patterns and key=value secrets)
/// before it leaves the daemon, and bounded like the timeout tail.
pub(super) fn worker_exit_cause(
    exit_code: Option<i32>,
    exit_signal: Option<&str>,
    pane_tail: Option<&str>,
) -> crate::prompt_revalidation::WorkerExitCause {
    let output_tail = pane_tail
        .map(str::trim)
        .filter(|tail| !tail.is_empty())
        .map(|tail| {
            let (redacted, _) =
                crate::hooks::handlers::handlers_events::message_display::redact_secrets(
                    tail.to_string(),
                );
            clean_death_tail(crate::ai_enrichment::redact_string(&redacted).trim())
        })
        .filter(|tail| !tail.is_empty());
    crate::prompt_revalidation::WorkerExitCause {
        exit_code,
        exit_signal: exit_signal
            .map(str::trim)
            .filter(|signal| !signal.is_empty())
            .map(str::to_string),
        output_tail,
    }
}

/// Deaths closer together than this are one incident (cas-2ffe, GH #915):
/// three Codex workers exited with code 0 within 1.2 s of each other.
pub(in super::super) const WORKER_DEATH_CORRELATION_WINDOW: std::time::Duration =
    std::time::Duration::from_secs(5);

/// cas-26c8: how old an unstamped `worker_died` row may be and still be
/// injected by the sweep. Older rows predate this daemon's watch and are left
/// to `worker_status` rather than surfacing as a fresh alarm.
pub(in super::super) const UNSTAMPED_WORKER_DEATH_MAX_AGE: chrono::Duration = chrono::Duration::minutes(30);

/// cas-ff42 L3: how long after aging out a row is still reported as given
/// up, so each one is warned about once without scanning history.
pub(in super::super) const DEATH_SWEEP_GIVE_UP_REPORT_WINDOW: chrono::Duration = chrono::Duration::hours(1);

/// cas-ff42 L3: a recorded death whose prompt the sweep stopped trying to
/// send. Recipients the sweep never re-drives (`operator`, or a supervisor
/// outside this factory session) are not listed; their rows stay in their
/// own queue.
#[derive(Debug, Clone)]
pub(crate) struct GivenUpDeath {
    pub notification_id: i64,
    pub event_type: String,
    pub supervisor: String,
    pub worker: String,
}

/// cas-26c8: what to do with a death group after one folded-relay attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FoldedGroupStep {
    /// The fold's durable row is committed, which stamped the held
    /// per-worker rows in the same transaction, and either its prompt is
    /// queued or the death sweep re-drives it: the group is done.
    Fold,
    /// Not finished yet: keep the group and try again next tick.
    Retry,
    /// Not committed after ten minutes: relay each death on its own. Its
    /// members were never stamped, so they still can be.
    FallBack,
    /// cas-ff42 review: committed, but its prompt is not queued and the sweep
    /// never re-drives this recipient (`operator`, or one outside this
    /// session). After ten minutes of retries, stop and say so.
    GiveUp,
}

/// cas-ff42 L1: a committed fold has exactly one recovery path. The death
/// sweep re-drives the prompt of a fold to this session's live supervisors;
/// for any other recipient the group write keeps retrying, then gives up with
/// a warning. The per-worker fallback only covers a fold whose row never
/// committed, so it never sends twice. (cas-26c8 L2's guarantee stands: an
/// enqueued prompt implies a committed row.)
pub(crate) fn folded_group_step(
    fold_recorded: bool,
    prompt_enqueued: bool,
    sweep_redrives: bool,
    age: chrono::Duration,
) -> FoldedGroupStep {
    let young = age < chrono::Duration::minutes(10);
    match (fold_recorded, prompt_enqueued || sweep_redrives, young) {
        (true, true, _) => FoldedGroupStep::Fold,
        (_, _, true) => FoldedGroupStep::Retry,
        (true, false, false) => FoldedGroupStep::GiveUp,
        (false, _, false) => FoldedGroupStep::FallBack,
    }
}

/// cas-26c8 L1: every closed death group, in order. Each is relayed on its
/// own, so a group whose folded relay must be retried never holds back the
/// groups after it.
pub(crate) fn closed_death_groups(
    exits: &[ObservedWorkerExit],
    now: chrono::DateTime<chrono::Utc>,
    window: std::time::Duration,
) -> Vec<Vec<ObservedWorkerExit>> {
    let mut groups = Vec::new();
    let mut rest = exits;
    while let Some(group) = closed_death_group(rest, now, window) {
        rest = &rest[group.len()..];
        groups.push(group);
    }
    groups
}

/// cas-26c8: the write-lane key of one death group.
pub(crate) fn death_group_key(group: &[ObservedWorkerExit]) -> String {
    let first = &group[0];
    format!(
        "correlated-deaths:{}:{}",
        first.worker,
        first.at.timestamp_millis()
    )
}

/// cas-26c8 (write lane): relay one closed death group. A lone death sends
/// its held worker_died relay; a group sends one folded relay that stamps
/// its members in the same transaction (review M1). Once that row commits the
/// group is done and the death sweep owns its prompt (cas-ff42 L1); only a
/// fold that never committed is retried, then falls back to per-worker
/// relays after ten minutes. Returns false when the group must be retried.
pub(crate) fn relay_death_group_io(
    cas_dir: &std::path::Path,
    factory_session: &str,
    group: &[ObservedWorkerExit],
    age: chrono::Duration,
) -> bool {
    if group.len() < 2 {
        relay_held_worker_deaths_io(cas_dir, group);
        return true;
    }
    let attempt = super::super::lifecycle::enqueue_folded_worker_deaths_relay(cas_dir, group);
    let sweep_redrives = attempt.recipient.as_deref().is_some_and(|recipient| {
        open_agent_store(cas_dir).is_ok_and(|agents| {
            crate::mcp::tools::service::orphan_recovery::live_session_supervisors(
                agents.as_ref(),
                factory_session,
            )
            .iter()
            .any(|live| live == recipient)
        })
    });
    match folded_group_step(attempt.recorded, attempt.prompt_enqueued, sweep_redrives, age) {
        FoldedGroupStep::Retry => false,
        FoldedGroupStep::Fold => true,
        FoldedGroupStep::FallBack => {
            relay_held_worker_deaths_io(cas_dir, group);
            true
        }
        FoldedGroupStep::GiveUp => {
            tracing::warn!(
                target: "cas::coordination",
                stage = "worker_death_fold_gave_up",
                recipient = %attempt.recipient.as_deref().unwrap_or("unknown"),
                workers = %group.iter().map(|exit| exit.worker.as_str()).collect::<Vec<_>>().join(","),
                "a folded worker-death relay was recorded but its prompt never reached the queue \
                 in ten minutes; the death sweep does not re-drive this recipient, so retries stop \
                 (the row stays in the recipient's queue)"
            );
            true
        }
    }
}

/// cas-26c8 (write lane): the per-worker worker_died relays held for `group`.
fn relay_held_worker_deaths_io(cas_dir: &std::path::Path, group: &[ObservedWorkerExit]) {
    let Ok(agent_store) = open_agent_store(cas_dir) else {
        return;
    };
    for death in group.iter().filter_map(|exit| exit.death.as_ref()) {
        crate::mcp::tools::service::orphan_recovery::relay_worker_death(
            cas_dir,
            agent_store.as_ref(),
            &death.agent,
            &death.summary,
            &death.reason,
            Some(&death.exit),
        );
    }
}

/// cas-58a3: how many times a crashed worker's cleanup is submitted before
/// it is given up and its name released.
pub(in super::super) const CRASH_CLEANUP_MAX_ATTEMPTS: u32 = 5;

/// cas-58a3: the job key of one crashed worker's reap and worktree check.
pub(crate) fn worker_crash_cleanup_key(worker: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    format!("worker-crash:{worker}:{}", at.timestamp_nanos_opt().unwrap_or_default())
}

/// cas-ff42 C6: the write-lane key of one exit's death record.
pub(crate) fn worker_death_record_key(worker: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    format!("worker-death:{worker}:{}", at.timestamp_nanos_opt().unwrap_or_default())
}

/// cas-ff42 C6 (write lane): mark an exited worker's registration stale,
/// park its leases and record its death. A death relayed later
/// ([`DeathRelay::Deferred`](crate::mcp::tools::service::orphan_recovery::DeathRelay))
/// comes back for the correlation window.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_worker_death_io(
    cas_dir: &std::path::Path,
    factory_session: &str,
    worker_name: &str,
    cached_agent_id: Option<&str>,
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
    relay: crate::mcp::tools::service::orphan_recovery::DeathRelay,
    exit_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<DeferredWorkerDeath> {
    let Ok(agent_store) = open_agent_store(cas_dir) else {
        return None;
    };
    let cached = cached_agent_id.and_then(|id| agent_store.get(id).ok());
    // cas-2ffe (GH #915): the harness can take its `cas serve` child down
    // first, and that child unregisters the row. A missed lookup used to
    // return silently, so the death reached nobody. Fall back to any
    // registration of this worker in this session, then to a stand-in row
    // carrying the name and session, so an exit is never silent.
    let agent = cached
        .or_else(|| {
            agent_store.list(None).ok().and_then(|agents| {
                agents
                    .into_iter()
                    .filter(|agent| {
                        agent.name == worker_name
                            && agent.factory_session.as_deref() == Some(factory_session)
                            // cas-ff42 review: a same-name respawn that
                            // registered after this exit is not the dead one.
                            && exit_at.is_none_or(|at| agent.last_heartbeat <= at)
                    })
                    .max_by_key(|agent| agent.last_heartbeat)
            })
        })
        .unwrap_or_else(|| {
            let mut stand_in = cas_types::Agent::new(
                format!("{worker_name}-exited-{}", chrono::Utc::now().timestamp_millis()),
                worker_name.to_string(),
            );
            stand_in.role = cas_types::AgentRole::Worker;
            stand_in.agent_type = cas_types::AgentType::Worker;
            stand_in.factory_session = Some(factory_session.to_string());
            stand_in
        });
    let held = agent_store
        .list_agent_leases(&agent.id)
        .unwrap_or_default()
        .into_iter()
        .map(|lease| lease.task_id)
        .collect::<Vec<_>>();
    let _ = agent_store.mark_stale(&agent.id);
    if relay == crate::mcp::tools::service::orphan_recovery::DeathRelay::Deferred {
        return crate::mcp::tools::service::orphan_recovery::recover_worker_deferring_relay(
            cas_dir,
            agent_store.as_ref(),
            &agent,
            &held,
            reason,
            exit,
        )
        .map(|summary| DeferredWorkerDeath {
            agent,
            summary,
            reason: reason.to_string(),
            exit: exit.cloned().unwrap_or_default(),
        });
    }
    crate::mcp::tools::service::orphan_recovery::recover_worker(
        cas_dir,
        agent_store.as_ref(),
        &agent,
        &held,
        reason,
        exit,
        relay,
    );
    None
}

/// cas-26c8 (relay read job, review H1/M1): this session's folded relays
/// whose prompt never reached the queue, and its per-worker deaths whose
/// prompt never did either.
fn read_death_sweep(
    cas_dir: &std::path::Path,
    factory_session: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> super::super::relay_jobs::RelayOutput {
    use crate::mcp::tools::service::orphan_recovery;
    let mut folded = Vec::new();
    let mut deaths = Vec::new();
    let mut given_up = Vec::new();
    if let Ok(agent_store) = open_agent_store(cas_dir) {
        if let Ok(queue) = crate::store::open_supervisor_queue_store(cas_dir) {
            let session_row = |row: &cas_store::SupervisorNotification| {
                serde_json::from_str::<serde_json::Value>(&row.payload)
                    .ok()
                    .filter(|payload| {
                        payload.get("factory_session").and_then(serde_json::Value::as_str)
                            == Some(factory_session)
                    })
            };
            let live_since = now - UNSTAMPED_WORKER_DEATH_MAX_AGE;
            for supervisor in
                orphan_recovery::live_session_supervisors(agent_store.as_ref(), factory_session)
            {
                if let Ok(rows) = queue.list_pending_prompt_outbox_between(
                    &supervisor,
                    "workers_died_together",
                    live_since,
                    now + chrono::Duration::seconds(1),
                    20,
                ) {
                    folded.extend(
                        rows.iter()
                            .filter_map(|row| session_row(row).map(|payload| (row.id, payload))),
                    );
                }
                // cas-ff42 L3: rows that aged out of the sweep within the last
                // hour are reported, so the loop can say it gave up on them.
                for event_type in ["workers_died_together", "worker_died"] {
                    if let Ok(rows) = queue.list_pending_prompt_outbox_between(
                        &supervisor,
                        event_type,
                        live_since - DEATH_SWEEP_GIVE_UP_REPORT_WINDOW,
                        live_since,
                        20,
                    ) {
                        given_up.extend(rows.iter().filter_map(|row| {
                            let payload = session_row(row)?;
                            let worker = payload
                                .get("worker_name")
                                .or_else(|| payload.get("worker"))
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("unknown")
                                .to_string();
                            Some(GivenUpDeath {
                                notification_id: row.id,
                                event_type: event_type.to_string(),
                                supervisor: supervisor.clone(),
                                worker,
                            })
                        }));
                    }
                }
            }
        }
        deaths = orphan_recovery::list_unstamped_worker_deaths(
            cas_dir,
            agent_store.as_ref(),
            factory_session,
            now,
            UNSTAMPED_WORKER_DEATH_MAX_AGE,
        );
    }
    super::super::relay_jobs::RelayOutput::DeathSweepRead {
        folded,
        deaths,
        given_up,
    }
}

/// One observed harness exit, kept briefly to detect correlated deaths.
#[derive(Debug, Clone)]
pub(crate) struct ObservedWorkerExit {
    pub at: chrono::DateTime<chrono::Utc>,
    pub worker: String,
    pub status: String,
    /// cas-26c8: the recorded death whose supervisor relay waits for the
    /// correlation window, so a group folds into one relay.
    pub death: Option<DeferredWorkerDeath>,
    /// cas-ff42 C6: the death is still being recorded on the store worker; its
    /// group is not relayed until the record reports.
    pub recording: bool,
}

/// cas-26c8: everything the per-worker `worker_died` relay needs, held until
/// the death-correlation window closes.
#[derive(Debug, Clone)]
pub(crate) struct DeferredWorkerDeath {
    pub agent: cas_types::Agent,
    pub summary: crate::mcp::tools::service::orphan_recovery::OrphanRecoverySummary,
    pub reason: String,
    pub exit: crate::prompt_revalidation::WorkerExitCause,
}

/// The first group of at least two exits that fall within `window` of the
/// group's first exit, once that window has closed at `now`. Returns the
/// group and how many leading entries it spans. A lone exit whose window has
/// closed is reported as a group of one so the caller can drop it.
pub(crate) fn closed_death_group(
    exits: &[ObservedWorkerExit],
    now: chrono::DateTime<chrono::Utc>,
    window: std::time::Duration,
) -> Option<Vec<ObservedWorkerExit>> {
    let first = exits.first()?;
    let window = chrono::Duration::from_std(window).ok()?;
    if now - first.at < window {
        return None;
    }
    Some(
        exits
            .iter()
            .take_while(|exit| exit.at - first.at <= window)
            .cloned()
            .collect(),
    )
}

pub(super) fn take_unverified_spawn_on_exit(
    verifications: &mut HashMap<String, SpawnVerification>,
    worker_name: &str,
) -> Option<SpawnVerification> {
    verifications.remove(worker_name)
}

impl FactoryDaemon {
    pub(in super::super) async fn handle_mux_event(&mut self, event: cas_mux::MuxEvent) {
        match event {
            cas_mux::MuxEvent::PaneOutput { pane_id, data } => {
                // Always buffer raw PTY bytes (warm buffer for future viewers)
                self.buffer_pane_output(&pane_id, &data);
                self.session_summarizer.note_output(data.len());
                // Forward to any active web viewers
                self.forward_pane_output(&pane_id, &data);
                // The terminal exchange enqueues WS output after these observers.
                self.forward_pane_output_to_gui(&pane_id, &data);
            }
            cas_mux::MuxEvent::PaneExited {
                pane_id,
                exit_code,
                exit_signal,
            } => {
                let is_supervisor = pane_id == self.app.supervisor_name();
                // cas-b492: a requested restart is no exit to report or shut
                // down for; the next pass starts its replacement.
                if is_supervisor && self.absorb_supervisor_restart_exit() {
                    return;
                }
                // Notify GUI and WS clients
                self.gui_notify_pane_exited(&pane_id, exit_code);
                let is_worker = self.app.worker_names().contains(&pane_id);

                if is_supervisor {
                    if let Ok(agents) = open_agent_store(self.app.cas_dir())
                        && let Ok(rows) = agents.list(None)
                    {
                        let reason = supervisor_exit_reason(exit_code, exit_signal.as_deref());
                        for agent in rows.iter().filter(|a| a.name == pane_id && a.factory_session.as_deref() == Some(self.session_name.as_str())) {
                            if let Err(error) = crate::supervisor_continuity::record_end(self.app.cas_dir(), &agent.id, Some(&reason)) {
                                tracing::warn!(%error, "could not retain supervisor pane-exit evidence");
                            }
                        }
                    }
                    let confirmed_exit = exit_code == Some(0) && self.supervisor_exit_was_requested();
                    if self.app.worker_names().is_empty() || confirmed_exit {
                        tracing::info!("Supervisor exited with code {exit_code:?}, shutting down factory");
                        self.shutdown.store(true, Ordering::Relaxed);
                    } else {
                        let notice = format!("Supervisor exited. Workers keep running. Run `cas attach {}` to start a replacement.", self.session_name);
                        tracing::info!("{notice}");
                        self.app.set_error(notice);
                    }
                } else if is_worker {
                    let _ = self
                        .handle_worker_crash(&pane_id, exit_code, exit_signal)
                        .await;
                }
            }
            _ => {}
        }
    }

    /// Handle worker crash
    // gate[N-08 notice]: Worker died (pane exit)
    pub(in super::super) async fn handle_worker_crash(
        &mut self,
        worker_name: &str,
        exit_code: Option<i32>,
        exit_signal: Option<String>,
    ) -> anyhow::Result<()> {
        let verification =
            take_unverified_spawn_on_exit(&mut self.spawn_verifications, worker_name);
        let registered_during_boot = verification
            .as_ref()
            .and_then(|verification| verification.registered_at)
            .is_some();
        let pane_tail = timeout_pane_tail(self.pane_buffers.get(worker_name));

        let exit_info = worker_exit_info(exit_code, exit_signal.as_deref(), pane_tail.as_deref());
        // cas-2ffe (GH #915): the relay carries the cause as structured
        // fields plus a redacted tail, not spliced into its own lines.
        let exit_cause = worker_exit_cause(exit_code, exit_signal.as_deref(), pane_tail.as_deref());
        // cas-b06f (spec-6194 P2.6): a worker the supervisor already asked to
        // stop (its shutdown failed, or it was stopped out of band while the
        // request stood) is that request taking effect, not an unexpected
        // death: no Critical alarm and no workers_died_together group.
        let requested_stop = self.dead_workers.contains(worker_name);

        // A registered worker can still be a dead harness whose MCP child
        // answered first. Mark the durable agent stale before removing the
        // pane so task leases are parked and worker_status cannot retain the
        // transcript-backed active row.
        //
        // cas-26c8 (ct2_p2_died_together_folds): an unexpected death's relay
        // waits for the correlation window, so workers that die together
        // reach the supervisor as one folded relay, not N plus a group.
        //
        // cas-ff42 C6: exit handling runs inside the loop's enforced PTY
        // exchange, so the stale mark and death record are written on the
        // store worker; the exit waits in the correlation window meanwhile.
        let at = chrono::Utc::now();
        if !requested_stop {
            self.recent_worker_exits.push(ObservedWorkerExit {
                at,
                worker: worker_name.to_string(),
                status: exit_cause.status(),
                death: None,
                recording: true,
            });
        }
        // cas-58a3: the roster, detector and layout change here; the reap and
        // worktree check run after the death record, off the loop, in order:
        // recorded, then crashed, then relayed or folded.
        let cleanup = self.app.mark_worker_crashed_in_memory(worker_name);
        self.mark_registered_worker_stale(
            worker_name,
            &exit_cause.status(),
            Some(&exit_cause),
            if requested_stop {
                crate::mcp::tools::service::orphan_recovery::DeathRelay::Requested
            } else {
                crate::mcp::tools::service::orphan_recovery::DeathRelay::Deferred
            },
            (!requested_stop).then_some(at),
            Some(cleanup),
        );
        // Keep message-bound evidence from the exited incarnation from
        // applying while cas-58a3's off-loop cleanup reserves its name.
        self.forget_probe_pane(worker_name);
        self.dead_workers.insert(worker_name.to_string());

        self.app
            .set_error(format!("Worker '{worker_name}' {exit_info}"));
        self.app.notifier().notify_crash(worker_name, &exit_info);

        if let Some(verification) = verification {
            let detail = if registered_during_boot {
                boot_model_error_detail(self.app.harness_for(worker_name), pane_tail.as_deref())
                    .unwrap_or_else(|| {
                        format!(
                            "Worker process {exit_info} during post-registration boot verification."
                        )
                    })
            } else {
                format!("Worker process {exit_info} before Cassy agent registration.")
            };
            // cas-58a3: the audit row and the supervisor notice are store
            // writes; they run on the store worker, not in the PTY exchange.
            let cas_dir = self.app.cas_dir().to_path_buf();
            let session = self.session_name.clone();
            let supervisor = self.app.supervisor_name().to_string();
            let worker = worker_name.to_string();
            let request_id = verification.request_id;
            let key = format!(
                "spawn-boot-exit:{worker_name}:{}",
                at.timestamp_nanos_opt().unwrap_or_default()
            );
            let submitted = self.relay_jobs.submit_write(&mut self.queue_jobs, &key, None, move || {
                append_spawn_audit(
                    &cas_dir,
                    &session,
                    request_id,
                    Some(&worker),
                    "register",
                    "failed",
                    &detail,
                );
                if let Err(error) = enqueue_spawn_outcome_notice(
                    &cas_dir,
                    &supervisor,
                    &session,
                    request_id,
                    &worker,
                    None,
                    "register",
                    false,
                    &detail,
                ) {
                    tracing::warn!(
                        worker = %worker,
                        error = %error,
                        "failed to enqueue supervisor-visible pre-registration exit"
                    );
                }
                super::super::relay_jobs::RelayOutput::Written
            });
            // cas-58a3 review L2: a refused write is not silent.
            if !submitted {
                tracing::warn!(
                    worker = %worker_name,
                    request_id = ?request_id,
                    "cas-58a3: the boot-exit spawn notice could not be submitted; the spawn row keeps its last state"
                );
            }
        }

        Ok(())
    }

    /// Mark the current worker registration stale and park any leases before
    /// the pane is removed. The daemon-side heartbeat gate normally handles
    /// this, but boot failures can arrive before its next tick.
    ///
    /// cas-ff42 C6: the agent-store reads and the stale/death writes run on
    /// the store worker. Only the in-memory director snapshot is read here.
    /// `exit_at` names the exit waiting in the correlation window for this
    /// death's record.
    pub(in super::super) fn mark_registered_worker_stale(
        &mut self,
        worker_name: &str,
        reason: &str,
        exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
        relay: crate::mcp::tools::service::orphan_recovery::DeathRelay,
        exit_at: Option<chrono::DateTime<chrono::Utc>>,
        cleanup: Option<crate::ui::factory::app::render_and_ops::epic_workers::CrashCleanup>,
    ) {
        let cached_id = self
            .app
            .director_data()
            .agents
            .iter()
            .find(|agent| is_exact_agent_name_match(agent, worker_name))
            .map(|agent| agent.id.clone());
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let worker = worker_name.to_string();
        let reason = reason.to_string();
        let exit = exit.cloned();
        let stamp = exit_at.unwrap_or_else(chrono::Utc::now);
        let key = worker_death_record_key(worker_name, stamp);
        // cas-58a3 review M1: the crash cleanup is held here, not inside the
        // record job, so a refused or panicked record can never lose the reap.
        if let Some(cleanup) = cleanup {
            self.relay_jobs.crash_cleanups.insert(
                worker_crash_cleanup_key(worker_name, stamp),
                super::super::relay_jobs::PendingCrashCleanup {
                    worker: worker_name.to_string(),
                    at: exit_at,
                    record_key: Some(key.clone()),
                    cleanup,
                    attempts: 0,
                },
            );
        }
        #[cfg(test)]
        let record = self.relay_jobs.death_record_override.unwrap_or(record_worker_death_io);
        #[cfg(not(test))]
        let record = record_worker_death_io;
        let record_key = key.clone();
        let submitted = self.relay_jobs.submit_write(&mut self.queue_jobs, &key, None, move || {
            let death = record(
                &cas_dir,
                &session,
                &worker,
                cached_id.as_deref(),
                &reason,
                exit.as_ref(),
                relay,
                exit_at,
            );
            super::super::relay_jobs::RelayOutput::WorkerDeathRecorded {
                worker,
                at: exit_at,
                death,
                record_key,
            }
        });
        if !submitted {
            tracing::warn!(
                worker = %worker_name,
                "cas-ff42: could not submit the worker death record; the heartbeat gate will mark it stale"
            );
            self.death_record_settled(worker_name, exit_at, None, &key);
            // cas-58a3 review M1: the reap does not wait for a record that
            // will never run.
            self.advance_crash_cleanups();
        }
    }

    /// cas-58a3: a death record reported (or will never report). Hold its
    /// death on its exit, and release the crash cleanup waiting on it; the
    /// exit is relayed only once that cleanup reports (recorded, then
    /// crashed, then relayed or folded).
    pub(super) fn death_record_settled(
        &mut self,
        worker: &str,
        at: Option<chrono::DateTime<chrono::Utc>>,
        death: Option<DeferredWorkerDeath>,
        record_key: &str,
    ) {
        for pending in self.relay_jobs.crash_cleanups.values_mut() {
            if pending.record_key.as_deref() == Some(record_key) {
                pending.record_key = None;
            }
        }
        // Waiting on a cleanup is a property of the exit, not of this record:
        // an earlier result in the same batch may already have released it.
        let waits_for_cleanup = self
            .relay_jobs
            .crash_cleanups
            .values()
            .any(|pending| pending.worker == worker && pending.at.is_some() && pending.at == at);
        if let Some(at) = at {
            if waits_for_cleanup {
                if let Some(exit) = self
                    .recent_worker_exits
                    .iter_mut()
                    .find(|exit| exit.worker == worker && exit.at == at)
                {
                    exit.death = death;
                }
            } else {
                self.settle_worker_death_record(worker, at, death);
            }
        }
        // The cleanup itself is submitted only outside a drain batch (the
        // batch has already dropped its in-flight keys, so a cleanup whose
        // result is still in it would look idle and run twice).
    }

    /// cas-58a3 review M1: submit every crash cleanup whose death record has
    /// reported or vanished and which is not already running. A refused
    /// submit or a panicked job is retried here; after
    /// [`CRASH_CLEANUP_MAX_ATTEMPTS`] the cleanup is given up loudly and its
    /// name released.
    fn advance_crash_cleanups(&mut self) {
        let due = self
            .relay_jobs
            .crash_cleanups
            .iter()
            .filter(|(key, pending)| {
                pending
                    .record_key
                    .as_deref()
                    .is_none_or(|record| !self.relay_jobs.writing(record))
                    && !self.relay_jobs.writing(key)
            })
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in due {
            let Some(pending) = self.relay_jobs.crash_cleanups.get_mut(&key) else {
                continue;
            };
            pending.record_key = None;
            if pending.attempts >= CRASH_CLEANUP_MAX_ATTEMPTS {
                let pending = self.relay_jobs.crash_cleanups.remove(&key).expect("present");
                tracing::error!(
                    target: "cas::coordination",
                    worker = %pending.worker,
                    attempts = pending.attempts,
                    "cas-58a3: a crashed worker's reap and worktree check never completed; giving up and releasing its name"
                );
                self.app.abandon_crash_cleanup(&pending.worker);
                self.release_exit(&pending.worker, pending.at);
                continue;
            }
            pending.attempts += 1;
            let cleanup = pending.cleanup.clone();
            #[cfg(test)]
            let clean = self
                .relay_jobs
                .crash_cleanup_override
                .unwrap_or(crate::ui::factory::app::render_and_ops::epic_workers::crash_cleanup_io);
            #[cfg(not(test))]
            let clean = crate::ui::factory::app::render_and_ops::epic_workers::crash_cleanup_io;
            let cleanup_key = key.clone();
            if !self.relay_jobs.submit_blocking_write(&mut self.queue_jobs, &key, move || {
                let outcome = clean(&cleanup);
                super::super::relay_jobs::RelayOutput::WorkerCrashCleaned {
                    cleanup_key,
                    outcome,
                }
            }) {
                tracing::warn!(key = %key, "cas-58a3: could not submit a crashed worker's cleanup; retrying next pass");
            }
        }
    }

    pub(in crate::ui::factory::daemon) fn reconcile_crash_cleanup_completions(&mut self) {
        for done in self.relay_jobs.take_crash_completions(&mut self.queue_jobs) {
            if let super::super::relay_jobs::RelayOutput::WorkerCrashCleaned { cleanup_key, outcome } = done.output {
                self.crash_cleaned(cleanup_key, outcome);
            }
        }
    }

    /// cas-58a3: the crashed worker's cleanup reported; apply it (which
    /// releases the name), and let its exit be relayed.
    pub(super) fn crash_cleaned(
        &mut self,
        cleanup_key: String,
        outcome: crate::ui::factory::app::render_and_ops::epic_workers::CrashCleanupOutcome,
    ) {
        let Some(pending) = self.relay_jobs.crash_cleanups.remove(&cleanup_key) else {
            return;
        };
        self.app.apply_crash_cleanup(&pending.worker, outcome);
        self.release_exit(&pending.worker, pending.at);
    }

    /// An exit no longer waits for its record or cleanup.
    fn release_exit(&mut self, worker: &str, at: Option<chrono::DateTime<chrono::Utc>>) {
        if let Some(at) = at
            && let Some(exit) = self
                .recent_worker_exits
                .iter_mut()
                .find(|exit| exit.worker == worker && exit.at == at)
        {
            exit.recording = false;
        }
    }

    /// cas-ff42 review M / cas-58a3 N1: a record job that panicked (or was
    /// dropped) reports nothing and frees its key. Its exit must not stay
    /// recording, which would hold its group and the sweep's name hold
    /// forever. A pending crash cleanup is then run by
    /// [`Self::advance_crash_cleanups`]. Run only after a drain has applied
    /// every taken result, so a result still in the batch is never mistaken
    /// for a vanished job.
    fn settle_vanished_death_records(&mut self) {
        let vanished = self
            .recent_worker_exits
            .iter()
            .filter(|exit| {
                exit.recording
                    && !self
                        .relay_jobs
                        .writing(&worker_death_record_key(&exit.worker, exit.at))
                    && !self
                        .relay_jobs
                        .crash_cleanups
                        .values()
                        .any(|pending| pending.worker == exit.worker && pending.at == Some(exit.at))
            })
            .map(|exit| (exit.worker.clone(), exit.at))
            .collect::<Vec<_>>();
        for (worker, at) in vanished {
            tracing::warn!(
                target: "cas::coordination",
                worker = %worker,
                "cas-ff42: a worker's death record job ended without reporting; its exit is relayed without waiting for it"
            );
            self.release_exit(&worker, Some(at));
        }
        self.advance_crash_cleanups();
    }

    /// cas-ff42 C6: a death record reported; its exit may now be relayed.
    fn settle_worker_death_record(
        &mut self,
        worker: &str,
        at: chrono::DateTime<chrono::Utc>,
        death: Option<DeferredWorkerDeath>,
    ) {
        if let Some(exit) = self
            .recent_worker_exits
            .iter_mut()
            .find(|exit| exit.worker == worker && exit.at == at)
        {
            exit.death = death;
            exit.recording = false;
        }
    }

    /// cas-2ffe (GH #915): several harnesses exiting within
    /// [`WORKER_DEATH_CORRELATION_WINDOW`] are one incident, not unrelated
    /// deaths. Each worker's own relay still parks its tasks; once the window
    /// closes, the group is flagged to the supervisor as ONE event naming
    /// every worker and exit status, so the common cause (the host, the
    /// harness, the account) is investigated instead of three separate
    /// respawns.
    pub(in super::super) fn relay_correlated_worker_deaths(&mut self) {
        // cas-4491f: the relays are written on the store worker.
        self.drain_relay_jobs();
        // cas-58a3 N1: only after the drain, never inside a batch.
        self.settle_vanished_death_records();
        self.advance_correlated_worker_deaths();
        self.sweep_recorded_worker_deaths();
        self.drain_relay_jobs();
    }

    /// cas-26c8 L1: submit every closed group that has no write in flight,
    /// each under its own key, lone deaths included.
    // gate[W-22 watchdog]: Correlated worker deaths fold (workers_died_together)
    fn advance_correlated_worker_deaths(&mut self) {
        let now = chrono::Utc::now();
        for group in
            closed_death_groups(&self.recent_worker_exits, now, WORKER_DEATH_CORRELATION_WINDOW)
        {
            let key = death_group_key(&group);
            // cas-ff42 C6: a member whose death record is still being written
            // holds its group until the record reports.
            if self.relay_jobs.writing(&key) || group.iter().any(|exit| exit.recording) {
                continue;
            }
            let cas_dir = self.app.cas_dir().to_path_buf();
            let session = self.session_name.clone();
            let age = now - group[0].at;
            #[cfg(test)]
            let relay = self.relay_jobs.death_group_override.unwrap_or(relay_death_group_io);
            #[cfg(not(test))]
            let relay = relay_death_group_io;
            self.relay_jobs.submit_write(&mut self.queue_jobs, &key, None, move || {
                let done = relay(&cas_dir, &session, &group, age);
                super::super::relay_jobs::RelayOutput::DeathsRelayed { group, done }
            });
        }
    }

    /// A death group's relay reported (cas-4491f, cas-26c8).
    pub(super) fn settle_correlated_deaths_relay(&mut self, group: Vec<ObservedWorkerExit>, done: bool) {
        if !done {
            // Kept for the next tick; its keys make the retry idempotent.
            return;
        }
        if group.len() >= 2 {
            tracing::warn!(
                target: "cas::coordination",
                stage = "worker_deaths_correlated",
                workers = %group.iter().map(|exit| exit.worker.as_str()).collect::<Vec<_>>().join(","),
                "correlated worker deaths relayed to the supervisor as one incident"
            );
        }
        let settled = group
            .iter()
            .map(|exit| (exit.worker.clone(), exit.at))
            .collect::<std::collections::HashSet<_>>();
        self.recent_worker_exits
            .retain(|exit| !settled.contains(&(exit.worker.clone(), exit.at)));
        self.advance_correlated_worker_deaths();
    }

    /// cas-26c8 review M1/H1: after a restart, or a failed write, nothing
    /// holds a recorded death any more. A relay read job lists this
    /// session's folded relays and deaths whose prompt never reached the
    /// queue; deaths this daemon still holds (window open, or group write in
    /// flight) are skipped when the read reports.
    // gate[W-23 watchdog]: Worker-death sweep re-drive
    fn sweep_recorded_worker_deaths(&mut self) {
        use super::super::relay_jobs::Relay;
        const DEATH_SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
        let now = std::time::Instant::now();
        if self.relay_jobs.reading(Relay::DeathSweep)
            || self
                .last_death_sweep
                .is_some_and(|last| now.saturating_duration_since(last) < DEATH_SWEEP_INTERVAL)
        {
            return;
        }
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        if self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::DeathSweep, move || {
            read_death_sweep(&cas_dir, &session, chrono::Utc::now())
        }) {
            self.last_death_sweep = Some(now);
        }
    }

    /// Decide on a death-sweep read (cas-26c8): re-drive each folded relay,
    /// and inject each per-worker death no live hold covers.
    pub(super) fn decide_recorded_worker_deaths(
        &mut self,
        basis: u64,
        folded: Vec<(i64, serde_json::Value)>,
        deaths: Vec<crate::mcp::tools::service::orphan_recovery::UnstampedWorkerDeath>,
        given_up: Vec<GivenUpDeath>,
    ) {
        use super::super::relay_jobs::RelayOutput;
        // cas-ff42 L3: say so, once per row, when the sweep stops trying.
        for row in given_up {
            if self.relay_jobs.death_sweep_given_up.insert(row.notification_id) {
                tracing::warn!(
                    target: "cas::coordination",
                    stage = "worker_death_sweep_gave_up",
                    notification_id = row.notification_id,
                    event_type = %row.event_type,
                    supervisor = %row.supervisor,
                    worker = %row.worker,
                    "a recorded worker death never reached the supervisor's prompt; the sweep stopped re-sending it after {} minutes (it stays in the supervisor's queue)",
                    UNSTAMPED_WORKER_DEATH_MAX_AGE.num_minutes()
                );
            }
        }
        let held = self
            .recent_worker_exits
            .iter()
            .filter_map(|exit| exit.death.as_ref())
            .map(|death| {
                crate::mcp::tools::service::orphan_recovery::death_incident_key(&death.agent)
            })
            .collect::<std::collections::HashSet<_>>();
        for (id, payload) in folded {
            let cas_dir = self.app.cas_dir().to_path_buf();
            self.relay_jobs.submit_write(
                &mut self.queue_jobs,
                &format!("death-sweep:fold:{id}"),
                Some(basis),
                move || {
                    // cas-ff42 L2: a per-recipient copy prompts its own
                    // recipient; the fold itself replays its relay.
                    if payload.get("fold_copy_for").is_some() {
                        super::super::lifecycle::inject_fold_copy_prompt(&cas_dir, id, &payload);
                    } else {
                        super::super::lifecycle::redrive_folded_worker_deaths_relay(&cas_dir, id, &payload);
                    }
                    RelayOutput::DeathSweepWritten
                },
            );
        }
        // cas-ff42 C6: a worker whose death is still being recorded has no
        // incident in memory yet; its name holds it.
        let held_workers = self
            .recent_worker_exits
            .iter()
            .map(|exit| exit.worker.clone())
            .collect::<std::collections::HashSet<_>>();
        for death in deaths.into_iter().filter(|death| {
            !held.contains(&death.incident)
                && death
                    .payload
                    .get("worker_name")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|worker| !held_workers.contains(worker))
        }) {
            let cas_dir = self.app.cas_dir().to_path_buf();
            self.relay_jobs.submit_write(
                &mut self.queue_jobs,
                &format!("death-sweep:died:{}", death.notification_id),
                Some(basis),
                move || {
                    crate::mcp::tools::service::orphan_recovery::inject_unstamped_worker_death(
                        &cas_dir, &death,
                    );
                    RelayOutput::DeathSweepWritten
                },
            );
        }
    }

    /// Handle epic state change
    ///
    /// Manages git branches when epic state transitions:
    /// - Started: Creates epic branch, workers branch from it
    /// - Completed: Merges worker branches to epic branch
    pub(in super::super) async fn handle_epic_change(
        &mut self,
        change: EpicStateChange,
    ) -> anyhow::Result<()> {
        match change {
            EpicStateChange::Started {
                epic_id,
                epic_title,
                previous_state,
            } => {
                // Update terminal title with the new epic
                set_terminal_title(self.app.project_path(), Some(&epic_title));

                // Create epic branch when transitioning from Idle
                if matches!(previous_state, crate::ui::factory::app::EpicState::Idle) {
                    match self.app.create_epic_branch(&epic_title, &epic_id) {
                        Ok(branch) => {
                            tracing::info!(
                                "EPIC {} started - created branch '{}' for workers",
                                epic_id,
                                branch
                            );
                        }
                        Err(e) => {
                            tracing::error!("Failed to create epic branch for {}: {}", epic_id, e);
                            self.app
                                .set_error(format!("Failed to create epic branch: {e}"));
                        }
                    }
                } else if self.resumed_epic_ids.insert(epic_id.clone()) {
                    tracing::info!(
                        "EPIC {} started (resuming) - using existing branch",
                        epic_id
                    );
                }
            }

            EpicStateChange::Completed {
                epic_id,
                epic_title,
            } => {
                // Update terminal title to show no active epic
                set_terminal_title(self.app.project_path(), None);

                // Merge worker branches to epic branch
                tracing::info!(
                    "EPIC {} ({}) completed - merging worker branches",
                    epic_id,
                    epic_title
                );

                match self.app.merge_workers_to_epic() {
                    Ok(results) => {
                        let success_count = results.iter().filter(|(_, ok, _)| *ok).count();
                        let fail_count = results.len() - success_count;

                        if fail_count > 0 {
                            let failures: Vec<_> = results
                                .iter()
                                .filter(|(_, ok, _)| !ok)
                                .map(|(name, _, msg)| {
                                    format!(
                                        "{}: {}",
                                        name,
                                        msg.as_deref().unwrap_or("unknown error")
                                    )
                                })
                                .collect();
                            tracing::warn!(
                                "EPIC {} merge: {}/{} workers merged. Failures: {:?}",
                                epic_id,
                                success_count,
                                results.len(),
                                failures
                            );
                            self.app.set_error(format!(
                                "Epic merge: {fail_count} worker(s) failed to merge"
                            ));
                        } else {
                            tracing::info!(
                                "EPIC {} merge complete: all {} workers merged",
                                epic_id,
                                success_count
                            );
                        }
                    }
                    Err(e) => {
                        tracing::error!("Failed to merge workers for EPIC {}: {}", epic_id, e);
                        self.app.set_error(format!("Failed to merge workers: {e}"));
                    }
                }

                // Note: Worker branch cleanup is handled via /factory-merge-epic skill
                // to give supervisor control over the cleanup process
            }
        }
        Ok(())
    }
}
