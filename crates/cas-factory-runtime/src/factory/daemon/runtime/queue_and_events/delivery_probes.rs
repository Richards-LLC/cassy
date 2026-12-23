use super::{
    BUSY_RECIPIENT_RECHECK_INTERVAL,
    CLAUDE_ACTIVE_TRANSCRIPT_WINDOW,
    SUPERVISOR_STARTUP_SOURCE,
    self_addressed_reminder,
    wake_starved_needs_supervisor,
};
use super::delivery_wakes::{DECLINED_WAKE_RECHECK_MAX, LIFECYCLE_RENUDGE_INTERVAL};
use crate::store::open_agent_store;
use cas_store::PANE_DELIVERY_DETAIL_PREFIX;
use crate::factory::daemon::FactoryDaemon;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// cas-d1659: dedupe key prefix for the one supervisor notice about a
/// wake-starved row; the suffix is the row's `prompt_queue.id`.
const WAKE_STARVED_DEDUPE_PREFIX: &str = "wake-starved:";

/// cas-d511: the delivery watchdog's pane nudge has no queue row of its own;
/// the turn ledger matches this exact text to attribute the turn to the daemon.
pub const DELIVERY_WATCHDOG_NUDGE: &str =
    "Cassy delivery watchdog: a message may be waiting.";

pub const LEGACY_DELIVERY_WATCHDOG_NUDGE: &str =
    "Cassy delivery watchdog: a normal supervisor message may be waiting; please surface and act on it.";

/// What a delivery probe learned about recipient activity or a satisfied message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientActivity {
    /// The message was read/resolved, or a reply/attributed task note followed delivery.
    Found,
    /// The store answered: none yet.
    Absent,
    /// The store could not answer this pass (busy or out of wait budget).
    Unknown,
}

/// cas-ac7e (GH #130): how long the daemon waits for a pane to show ANY output
/// after an urgent interrupt-and-inject before declaring the wake unobserved.
///
/// A harness that actually took the turn starts rendering within a few hundred
/// milliseconds (banner, spinner, echoed prompt). Notification 7206's target
/// emitted its next output — an unrelated idle notification — 15s after the
/// interrupt and had plainly never seen the message, so the window has to be
/// short enough to conclude "unobserved" long before the operator does.
pub(super) const URGENT_WAKE_OBSERVE_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a normal, transport-delivered message may remain unsurfaced before
/// the daemon retries a *normal* nudge.  This deliberately does not borrow the
/// urgent interrupt path: ordinary traffic must never escalate itself.
/// cas-badb (GH #1302): a recipient should start its turn within 30 seconds.
pub(super) const NORMAL_DELIVERY_OBSERVE_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);

/// A startup receipt is final after this bounded native-turn observation.
pub(in super::super) const CLAUDE_STARTUP_TURN_TIMEOUT: Duration = Duration::from_secs(15);

/// cas-badb (GH #1302): a recipient that still has not started a turn is
/// checked again every [`LIFECYCLE_RENUDGE_INTERVAL`] (60s), this many checks in
/// all, and then flagged. Five checks from the 30s first one reach about
/// five minutes, when its sender and the operator are also told. cas-765e: only
/// the first check, or one after a nudge that never landed, types a nudge; an
/// unchanged repeat is inbox state.
pub const NORMAL_DELIVERY_MAX_NUDGES: u32 = 5;

/// cas-30db (Prowl #597289): a busy pane or a held draft defers the
/// supervisor restart that follows those checks. The row stays watched and is
/// checked again every [`LIFECYCLE_RENUDGE_INTERVAL`], this many restart
/// requests in all; a replacement pane or a settled row ends it sooner.
pub(in super::super) const SUPERVISOR_RESTART_REQUESTS: u32 = 5;

/// cas-ac97 (GH #1153): how often a due probe re-reads the recipient's
/// transcript while that recipient is still inside a turn that began before
/// the delivery. The message is queued behind that turn, so the watchdog waits
/// for the boundary instead of typing a nudge into a working pane, but it must
/// not rescan a large rollout on every ~100ms poll.
pub(super) const NORMAL_DELIVERY_BUSY_RECHECK: std::time::Duration = std::time::Duration::from_secs(15);

/// A normal write that has not yet produced evidence of a harness turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalDeliveryProbe {
    pub source: String,
    pub pane: String,
    pub target: String,
    pub bytes_at_delivery: u64,
    pub delivered_at: std::time::Instant,
    /// cas-ac97: wall-clock floor for transcript turn evidence. Harness
    /// records are timestamped, so the delivery instant above cannot order
    /// them.
    pub delivered_at_utc: chrono::DateTime<chrono::Utc>,
    /// cas-ac97: the queued body, for the per-message transcript match.
    pub prompt: String,
    pub nudge_sent_at: Option<std::time::Instant>,
    /// cas-badb (GH #1302): watchdog checks that owed this row a nudge,
    /// typed or not, then (cas-30db) a supervisor restart request.
    /// `nudge_sent_at` is set only by a typed nudge (cas-1568).
    pub nudges: u32,
    /// cas-ac97: when the probe is next due for an evidence read. `None`
    /// means one observe window after delivery.
    pub next_check_at: Option<std::time::Instant>,
    /// Claude's launch brief needs native turn evidence, even before a
    /// transcript exists. Fence its single submit retry to this pane lifetime.
    pub startup_pane: Option<std::time::Instant>,
    /// cas-02e81c1a: the delivery was typed into the pane, not written to a
    /// Teams inbox. The watchdog's wake records must not change which.
    pub typed: bool,
}

/// How a watchdog record names the transport it follows up on: the durable
/// [`PANE_DELIVERY_DETAIL_PREFIX`] mark for a typed delivery, nothing for a
/// Teams copy.
fn transport_mark(typed: bool) -> String {
    if typed { format!("{PANE_DELIVERY_DETAIL_PREFIX}; ") } else { String::new() }
}

/// Recognize our unsent startup input inside Claude's ruled composer. A modal,
/// busy footer, another queue row or an empty prompt never authorizes Enter.
pub(super) fn startup_composer_unsent(rows: &[String], row_id: i64) -> bool {
    let Some(input) = rows.iter().rposition(|row| row.trim_start().starts_with('❯')) else {
        return false;
    };
    if input == 0 || !rows[input - 1].trim_start().starts_with("───") {
        return false;
    }
    let Some(end) = rows.iter().enumerate().skip(input + 1)
        .find_map(|(i, row)| row.trim_start().starts_with("───").then_some(i)) else {
        return false;
    };
    let composer = rows[input..end].join("\n");
    let text = composer.trim_start().trim_start_matches('❯').trim_start();
    (text.starts_with(&format!("[cas #{row_id} ")) || text.starts_with("[Pasted text #"))
        && !rows[end + 1..].iter().any(|row| {
            let footer = row.to_ascii_lowercase();
            footer.contains("enter to confirm") || footer.contains("esc to cancel")
                || footer.contains("esc to interrupt") || footer.contains("press enter to continue")
        })
}

/// cas-ac97 (GH #1153): what the recipient's harness says happened after a
/// normal delivery, read only when the probe is due.
///
/// Pane output growth used to be the whole verdict, and it is satisfied by the
/// PTY echo of the injected payload itself: a worker whose composer swallowed
/// the message (lost submit CR, modal screen, wedged TUI) re-renders the typed
/// text and so "reacted" without ever starting a turn. The watchdog then
/// retired itself and the supervisor read `stage=delivered` while the worker
/// sat idle. A transcript turn record is the evidence that a turn started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalDeliveryTurnEvidence {
    /// The transcript records this message, or any turn start, at or after
    /// delivery.
    TurnStarted,
    /// The latest turn began before delivery and has not ended: the message
    /// is queued behind work in flight.
    RecipientBusy,
    /// The transcript is readable and records no turn since delivery.
    NoTurn,
    /// No authoritative transcript (unregistered recipient, missing
    /// or unreadable artifact). Pane output growth is the only fallback, with
    /// the echo weakness stated above.
    Unavailable { pane_output_grew: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum NormalDeliveryProbeAction {
    Observed,
    /// The recipient is mid-turn; re-read its evidence after
    /// [`NORMAL_DELIVERY_BUSY_RECHECK`].
    WaitForTurnBoundary,
    RetryNormalNudge,
    FlagSupervisor,
}

/// Whether a probe is due for an evidence read. Cheap and pure, so the
/// transcript is read once per window rather than on every poll.
pub(in super::super) fn normal_delivery_probe_due(
    delivered_at: std::time::Instant,
    next_check_at: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    now >= next_check_at.unwrap_or(delivered_at + NORMAL_DELIVERY_OBSERVE_WINDOW)
}

/// Decision seam for the delivered-unsurfaced watchdog (GH #224, GH #1153).
/// Called only for a due probe.
// gate[W-27 watchdog]: Normal-delivery watchdog pane nudge, then supervisor flag
pub(in super::super) fn normal_delivery_probe_action(
    evidence: NormalDeliveryTurnEvidence,
    nudges: u32,
) -> NormalDeliveryProbeAction {
    match evidence {
        NormalDeliveryTurnEvidence::TurnStarted
        | NormalDeliveryTurnEvidence::Unavailable {
            pane_output_grew: true,
        } => NormalDeliveryProbeAction::Observed,
        NormalDeliveryTurnEvidence::RecipientBusy => NormalDeliveryProbeAction::WaitForTurnBoundary,
        NormalDeliveryTurnEvidence::NoTurn
        | NormalDeliveryTurnEvidence::Unavailable {
            pane_output_grew: false,
        } => {
            if nudges < NORMAL_DELIVERY_MAX_NUDGES {
                NormalDeliveryProbeAction::RetryNormalNudge
            } else {
                NormalDeliveryProbeAction::FlagSupervisor
            }
        }
    }
}

/// Classify transcript observations for a normal delivery (cas-ac97).
///
/// `message_wake` is the per-message match; `latest_start`/`latest_end` are
/// the recipient's newest turn boundaries. Any turn start at or after delivery
/// counts: the incident is a worker that never takes a turn, and a strict
/// per-message match alone would flag workers whose harness reframed the body.
pub(in super::super) fn classify_normal_delivery_turn(
    delivered_at: chrono::DateTime<chrono::Utc>,
    message_wake: Option<chrono::DateTime<chrono::Utc>>,
    latest_start: Option<chrono::DateTime<chrono::Utc>>,
    latest_end: Option<chrono::DateTime<chrono::Utc>>,
) -> NormalDeliveryTurnEvidence {
    if message_wake.is_some() || latest_start.is_some_and(|start| start >= delivered_at) {
        return NormalDeliveryTurnEvidence::TurnStarted;
    }
    match (latest_start, latest_end) {
        (Some(start), Some(end)) if start > end => NormalDeliveryTurnEvidence::RecipientBusy,
        (Some(_), None) => NormalDeliveryTurnEvidence::RecipientBusy,
        _ => NormalDeliveryTurnEvidence::NoTurn,
    }
}

/// cas-ac97: plain-language evidence for logs, row details and the flag.
pub(in super::super) fn normal_delivery_evidence_phrase(evidence: NormalDeliveryTurnEvidence) -> &'static str {
    match evidence {
        NormalDeliveryTurnEvidence::TurnStarted => "the transcript records a turn since delivery",
        NormalDeliveryTurnEvidence::RecipientBusy => {
            "the recipient is still inside a turn that began before delivery"
        }
        NormalDeliveryTurnEvidence::NoTurn => {
            "the recipient's transcript records no turn since delivery"
        }
        NormalDeliveryTurnEvidence::Unavailable {
            pane_output_grew: true,
        } => "no readable transcript; the pane printed output after delivery",
        NormalDeliveryTurnEvidence::Unavailable {
            pane_output_grew: false,
        } => "no readable transcript and no pane output after delivery",
    }
}

/// cas-ac97: the wake record for the watchdog's single normal nudge.
pub(in super::super) fn normal_delivery_watchdog_nudge_record(
    nudge: &cas_mux::Result<cas_mux::InjectOutcome>,
    evidence: NormalDeliveryTurnEvidence,
    typed: bool,
) -> (cas_store::WakeAttempt, String) {
    let mark = transport_mark(typed);
    let why = normal_delivery_evidence_phrase(evidence);
    let window = NORMAL_DELIVERY_OBSERVE_WINDOW.as_secs();
    match nudge {
        Ok(cas_mux::InjectOutcome::Delivered) => (
            cas_store::WakeAttempt::Fired,
            format!(
                "{mark}delivery watchdog: no turn started {window}s after delivery ({why}); typed one normal nudge"
            ),
        ),
        Ok(cas_mux::InjectOutcome::DeferredComposerDirty) => (
            cas_store::WakeAttempt::Failed,
            format!(
                "{mark}delivery watchdog: no turn started {window}s after delivery ({why}); nudge not typed because the composer holds a draft or an earlier payload is still awaiting its submit"
            ),
        ),
        Err(error) => (
            cas_store::WakeAttempt::Failed,
            format!(
                "{mark}delivery watchdog: no turn started {window}s after delivery ({why}); nudge failed: {error}"
            ),
        ),
    }
}

/// cas-ac97: the wake record written when the watchdog gives up and flags
/// the supervisor.
pub fn normal_delivery_watchdog_flag_detail(
    evidence: NormalDeliveryTurnEvidence,
    supervisor: bool,
    nudged: bool,
    typed: bool,
) -> String {
    let mark = transport_mark(typed);
    format!(
        "{mark}delivery watchdog: no turn started after delivery {} ({}); {}. The PTY write landed, but the recipient never took the turn",
        if nudged { "or after the watchdog nudge" } else { "and no watchdog nudge could be typed" },
        normal_delivery_evidence_phrase(evidence),
        if supervisor { "supervisor restart requested" } else { "supervisor flagged" },
    )
}

pub(super) fn normal_delivery_probe_targets_worker(pane: &str, target: &str, supervisor_pane: &str) -> bool {
    pane != supervisor_pane && target != "supervisor"
}

/// cas-ac7e (GH #130): an urgent row whose payload has been typed into a pane
/// and whose wake is still unproven.
#[derive(Debug, Clone)]
pub struct UrgentWakeProbe {
    /// Pane the interrupt was aimed at (already name-normalised).
    pub pane: String,
    /// cas-1a54: the ROW's `target`, which is not always [`Self::pane`] — a row
    /// aimed at `supervisor` is injected into the generated supervisor pane
    /// name. The receipt table is keyed by the name the recipient polls under
    /// (`prompt_queue_recipient_seen.recipient`, matched against `q.target` in
    /// `unseen_for_recipient_predicate`), so the consume arm must stamp the
    /// target — a receipt written for the pane name would satisfy no reader.
    pub target: String,
    /// The pane's cumulative PTY output byte count at inject time.
    pub bytes_at_inject: u64,
    /// When the inject completed.
    pub injected_at: std::time::Instant,
}

/// cas-ac7e (GH #130): verdict on an urgent wake probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum UrgentWakeOutcome {
    /// The pane produced output after the inject — the harness took the turn.
    /// Only now is the row's delivery a fact rather than a keystroke.
    Observed,
    /// The observation window elapsed with the pane's byte count unchanged.
    /// Bytes were typed at something that never reacted; the row must stay
    /// pending rather than be stamped delivered.
    Unobserved,
    /// Still inside the window with no output yet — no verdict, check again.
    Pending,
}

/// cas-ac7e (GH #130): resolve an urgent wake probe.
///
/// Pure so the 7206 shape is testable without a PTY or a clock: an interrupt
/// whose pane never emits a byte must resolve to `Unobserved`, and `Unobserved`
/// is what keeps the row out of `mark_transport_delivered`.
///
/// Byte-count growth is deliberately the weakest possible evidence of a wake —
/// it says the harness reacted to the keystrokes at all. That is still strictly
/// more than the previous rule, which was "we called write() and it returned
/// Ok". A pane whose count is frozen for the whole window did not react by any
/// definition.
/// cas-ac7e (GH #130): what `resolve_urgent_wake_probes` must DO with a
/// verdict.
///
/// Split from [`UrgentWakeOutcome`] so the arm mapping — the part that decides
/// whether a row is consumed or held — is a value a test can assert on. The
/// verdict alone being right is worthless if the branch that consumes it is
/// inverted, and that inversion is invisible to a test of the classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum UrgentProbeAction {
    /// Wake corroborated: retire the probe and stamp transport delivery.
    ConsumeRow,
    /// Wake missed: retire the probe, stamp a truthful pending reason, and
    /// leave the row pending for a cadence-gated retry.
    HoldRowPending,
    /// No verdict yet: keep the probe and re-check on the next poll.
    KeepProbing,
}

/// cas-ac7e (GH #130): the only mapping from verdict to action.
pub(in super::super) fn urgent_probe_action(outcome: UrgentWakeOutcome) -> UrgentProbeAction {
    match outcome {
        UrgentWakeOutcome::Observed => UrgentProbeAction::ConsumeRow,
        UrgentWakeOutcome::Unobserved => UrgentProbeAction::HoldRowPending,
        UrgentWakeOutcome::Pending => UrgentProbeAction::KeepProbing,
    }
}

/// cas-ac7e (GH #130): is this row under the cadence contract because its
/// urgent wake is still unresolved?
///
/// Named rather than inlined at the call site so the storm guard's actual
/// condition is a thing a test can call. Inline, it was three tokens inside a
/// three-`bool` argument list — the one shape where a transposition compiles
/// and every existing test still passes.
pub(in super::super) fn urgent_wake_is_unresolved(urgent: bool, has_recorded_attempt: bool) -> bool {
    urgent && has_recorded_attempt
}

pub(in super::super) fn classify_urgent_wake(
    bytes_at_inject: u64,
    bytes_now: Option<u64>,
    elapsed: std::time::Duration,
    window: std::time::Duration,
) -> UrgentWakeOutcome {
    match bytes_now {
        // Pane vanished mid-probe (worker died/was shut down). There is no
        // evidence a turn was granted and none is coming.
        None => UrgentWakeOutcome::Unobserved,
        Some(now) if now > bytes_at_inject => UrgentWakeOutcome::Observed,
        Some(_) if elapsed >= window => UrgentWakeOutcome::Unobserved,
        Some(_) => UrgentWakeOutcome::Pending,
    }
}

/// cas-ceae (GH #124/#123): what to do with a queue row whose payload this
/// daemon already wrote into the recipient's Agent-Teams inbox on an earlier
/// poll and then deliberately left pending (`wake_deferred`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum DeferredInboxOutcome {
    /// Nothing was written for this row yet (or the recipient is not an inbox
    /// recipient at all) — take the normal delivery path.
    Deliver,
    /// The copy we wrote is still sitting unread in the recipient's inbox. The
    /// message is not lost, so this poll must not manufacture another copy;
    /// the row stays pending and the write is content-deduped as before.
    StillPending,
    /// The copy we wrote is GONE from the inbox AND the recipient's pane
    /// produced output afterwards: the harness drained it *and* took a turn.
    /// Consume the row.
    HarnessConsumed,
    /// cas-ef14 (GH #139): the copy is gone but the pane has not yet said
    /// anything, and the observation window has not elapsed. Hold the row —
    /// re-writing now would append a fresh copy (the GH #124 storm) and
    /// consuming now would repeat the GH #139 silent stall.
    DrainedProbing,
    /// cas-ef14 (GH #139): the copy is gone, the observation window elapsed and
    /// the pane never produced a byte — the harness ingested the message into
    /// its own pending-message store without surfacing it as a turn. Do NOT
    /// re-write the inbox (no storm) and do NOT consume the row; attempt a
    /// PTY-nudge-only wake instead, on the existing re-nudge cadence.
    DrainedAwaitingWake,
}

/// cas-ceae (GH #124): decide the fate of a wake-deferred Agent-Teams inbox row.
///
/// Root cause this encodes (worker-side 385x storm, and the supervisor-side
/// 2x-per-batch duplicate that is the same defect under a 60s throttle): a
/// wake-eligible row is intentionally not consumed until it wakes the pane
/// (cas-f02b/cas-45c4), and the only guard against duplicate copies was
/// `TeamsManager`'s content dedup — "is an identical (from, text) row STILL
/// PRESENT in the inbox file?". That file is owned by the harness, which
/// *removes* rows when it takes them into context. Once drained, the dedup
/// check misses and the next ~100ms poll appends a brand-new copy: one fresh
/// injected copy per harness drain, forever.
///
/// The drain is the right signal for the WRITE half — once our copy is gone,
/// writing again manufactures a duplicate, so the write must stop. cas-ceae
/// also used it for the CONSUME half, and that is the cas-ef14 (GH #139) bug:
/// Claude Code's teammate layer drains the inbox FILE into its own
/// pending-message store within ~a second of the write, on a file watcher,
/// independently of any turn. Draining therefore proves the harness INGESTED
/// the message, never that the recipient SURFACED it. Every row that reaches
/// here is by construction one whose wake was deferred (`inbox_deferred_writes`
/// is populated only on the `wake_deferred` arm), so consuming on the drain
/// cancelled the cas-f02b/cas-45c4 retry-until-woken contract for exactly the
/// rows that depend on it — the four overnight incidents where a message sat
/// unread for hours and only an urgent interrupt woke the recipient.
///
/// So the two facts are now decided by two different signals:
/// - `copy_still_unread` governs whether to write again (never, once drained);
/// - `pane_turn` — pane output observed after our write, the same corroboration
///   cas-ac7e's urgent probe uses — governs whether to consume.
///
/// `pane_turn` is [`UrgentWakeOutcome`] so both wake probes share one
/// classifier: `Observed` = the pane spoke after our write (a turn happened),
/// `Pending` = silent but still inside the observation window, `Unobserved` =
/// silent past the window (ingested, never surfaced).
///
/// Pure so the storm shape is testable without a daemon, a harness or a clock.
pub(in super::super) fn deferred_inbox_outcome(
    written_earlier: bool,
    copy_still_unread: bool,
    pane_turn: UrgentWakeOutcome,
) -> DeferredInboxOutcome {
    if !written_earlier {
        return DeferredInboxOutcome::Deliver;
    }
    if copy_still_unread {
        return DeferredInboxOutcome::StillPending;
    }
    match pane_turn {
        UrgentWakeOutcome::Observed => DeferredInboxOutcome::HarnessConsumed,
        UrgentWakeOutcome::Pending => DeferredInboxOutcome::DrainedProbing,
        UrgentWakeOutcome::Unobserved => DeferredInboxOutcome::DrainedAwaitingWake,
    }
}

/// cas-913c: the drain phase of a wake-deferred inbox row, deliberately blind
/// to pane output. The row was written because its wake was declined, mostly
/// for a pane still rendering its current turn, so output after the write is
/// that turn's, not evidence the message surfaced. Never `Observed`: the row
/// is held inside the window, then handed to the nudge path, whose wake gate
/// waits for the turn to end. A vanished pane is `Unobserved` at once.
pub(in super::super) fn deferred_inbox_drain_phase(
    pane_present: bool,
    elapsed: std::time::Duration,
    window: std::time::Duration,
) -> UrgentWakeOutcome {
    if !pane_present || elapsed >= window {
        UrgentWakeOutcome::Unobserved
    } else {
        UrgentWakeOutcome::Pending
    }
}

/// A transcript reaction is a message-specific consumption signal. Keep the
/// predicate separate from inbox-file and pane-byte heuristics so the GH #751
/// path cannot accidentally consume on transport alone.
pub(in super::super) fn deferred_inbox_reaction_consumes(
    written_earlier: bool,
    reaction_observed: bool,
) -> bool {
    written_earlier && reaction_observed
}

/// cas-ef14 (GH #139): how long the daemon waits for a recipient's pane to show
/// ANY output after its inbox copy was drained before concluding the harness
/// ingested the message without surfacing it as a turn.
///
/// Deliberately longer than [`URGENT_WAKE_OBSERVE_WINDOW`]: an urgent inject
/// breaks the turn itself and must render immediately, whereas a teammate inbox
/// drain may legitimately be followed by the harness finishing a render it had
/// already started. 15s is still far below the 60s re-nudge cadence, so a
/// wrongly-silent pane loses at most one cadence tick.
pub(super) const INBOX_DRAIN_TURN_WINDOW: std::time::Duration = std::time::Duration::from_secs(15);

/// cas-ef14 (GH #139): a queue row whose payload was written into the
/// recipient's Agent-Teams inbox and left pending because the wake was
/// deferred.
///
/// Carries the pane's output byte count at write time so a later poll can ask
/// the only question that distinguishes "the recipient read it" from "the
/// harness filed it": did the pane say anything afterwards?
#[derive(Debug, Clone)]
pub struct InboxDeferredWrite {
    /// Pane the copy was written for (already name-normalised).
    pub pane: String,
    /// `Mux::pane_bytes_received` at the moment the copy was written.
    pub bytes_at_write: u64,
    /// When the copy was written, for the observation window.
    pub written_at: std::time::Instant,
    /// Wall-clock timestamp used to correlate the queued prompt with a
    /// Claude transcript after a daemon restart.
    pub delivered_at: chrono::DateTime<chrono::Utc>,
}

impl FactoryDaemon {
    /// cas-ceae: drop every per-row delivery clock/marker for a row that is no
    /// longer pending. Both maps are keyed by `prompt_queue.id`, so leaving an
    /// entry behind leaks one record per terminalized row.
    /// Start a row's re-nudge interval at a real (re)delivery. cas-7787:
    /// only that burns budget; a cooldown tick is policy, not an attempt.
    pub(super) fn reserve_renudge_attempt(&mut self, row_id: i64) {
        self.lifecycle_redelivery_attempts
            .insert(row_id, std::time::Instant::now());
        *self.lifecycle_redelivery_counts.entry(row_id).or_insert(0) += 1;
    }

    pub(super) fn forget_row_delivery_state(&mut self, row_id: i64) {
        self.queue_jobs.inline_parked.remove(&row_id);
        self.stall_nudge_gate_checks.remove(&row_id);
        self.lifecycle_redelivery_attempts.remove(&row_id);
        self.lifecycle_redelivery_counts.remove(&row_id);
        self.inbox_deferred_writes.remove(&row_id);
        self.urgent_wake_probes.remove(&row_id);
        self.normal_delivery_probes.remove(&row_id);
        self.queue_jobs.normal_probe_jobs.forget_row(row_id);
    }

    /// Startup can outpace Claude's first paste/submit boundary. Observe the
    /// native turn off-loop, then retry only Enter against our own unsent input.
    /// Echo, dispatch and a successful CR write are never turn evidence.
    async fn resolve_startup_delivery_probe(
        &mut self,
        row_id: i64,
        probe: NormalDeliveryProbe,
        evidence: NormalDeliveryTurnEvidence,
        now: Instant,
    ) {
        let current = self.app.mux.get(&probe.pane).filter(|pane|
            Some(pane.spawned_at()) == probe.startup_pane && !pane.has_exited());
        if current.is_none() || evidence == NormalDeliveryTurnEvidence::TurnStarted {
            self.record_injection_event(
                row_id, SUPERVISOR_STARTUP_SOURCE, &probe.target, &probe.pane,
                if current.is_some() { "ok" } else { "failed" },
                current.is_none().then(|| "startup pane exited or was replaced before a native turn was observed".into()),
            );
            self.normal_delivery_probes.remove(&row_id);
            self.queue_jobs.normal_probe_jobs.forget_row(row_id);
            return;
        }
        let pane = current.unwrap();
        if now.saturating_duration_since(probe.delivered_at) >= CLAUDE_STARTUP_TURN_TIMEOUT {
            self.record_injection_event(row_id, SUPERVISOR_STARTUP_SOURCE, &probe.target, &probe.pane,
                "unconfirmed", Some("startup submit has no observed native turn; observation ended without resending the body".into()));
            self.normal_delivery_probes.remove(&row_id);
            self.queue_jobs.normal_probe_jobs.forget_row(row_id);
            return;
        }
        let rows: Vec<_> = (0..pane.rows()).map(|row| pane.dump_live_row(row).unwrap_or_default()).collect();
        if probe.nudges == 0 && evidence != NormalDeliveryTurnEvidence::RecipientBusy
            && !pane.is_composer_dirty() && !self.app.mux.pane_inject_busy(&probe.pane)
            && startup_composer_unsent(&rows, row_id)
        {
            let result = pane.write(b"\r").await;
            if let Some(current) = self.normal_delivery_probes.get_mut(&row_id) {
                current.nudges = 1;
                current.nudge_sent_at = Some(now);
            }
            self.queue_jobs.stamp(self.app.cas_dir(), row_id, &probe.target,
                super::super::prompt_queue_jobs::QueueStamp::WakeAttempt {
                    attempt: if result.is_ok() { cas_store::WakeAttempt::Fired } else { cas_store::WakeAttempt::Failed },
                    detail: Some(match result {
                        Ok(()) => "startup input still unsent; retried submit once, native turn unconfirmed".into(),
                        Err(error) => format!("startup submit retry failed; native turn unconfirmed: {error}"),
                    }),
                });
        }
        if let Some(current) = self.normal_delivery_probes.get_mut(&row_id) {
            current.next_check_at = Some(now + Duration::from_secs(1));
        }
    }

    /// Retry a normal message whose PTY write never yielded any pane output,
    /// then surface the residual failure to the supervisor.  The retry uses
    /// `Mux::inject`, never `interrupt_and_inject`: this watchdog is evidence
    /// and visibility, not permission to auto-escalate a normal message.
    pub async fn resolve_normal_delivery_probes(&mut self, _queue: &dyn cas_store::PromptQueueStore) {
        use super::super::relay_jobs::{Relay, RelayOutput};
        let now = Instant::now();
        self.queue_jobs
            .normal_probe_jobs
            .sync_current(&self.normal_delivery_probes);
        self.drain_relay_jobs();
        let due: Vec<_> = self
            .normal_delivery_probes
            .iter()
            .filter(|(id, probe)| {
                normal_delivery_probe_due(probe.delivered_at, probe.next_check_at, now)
                    && !self.queue_jobs.normal_probe_jobs.ready.contains_key(id)
                    && !self.relay_jobs.writing(&format!("normal-flag:{id}"))
                    && !self.relay_jobs.writing(&format!("normal-flag-validate:{id}"))
            })
            .take(50)
            .map(|(id, probe)| (*id, probe.clone()))
            .collect();
        if !due.is_empty() && !self.relay_jobs.reading(Relay::NormalProbes) {
            let requests: Vec<_> = due
                .into_iter()
                .map(|(id, probe)| {
                    let live = self.queue_jobs.normal_probe_jobs.track(id, &probe);
                    let supervisor_cli = (probe.pane == self.app.supervisor_name())
                        .then(|| self.app.harness_for(&probe.pane));
                    let agent_id = self
                        .app
                        .director_data()
                        .agents
                        .iter()
                        .filter(|agent| agent.name == probe.pane)
                        .max_by_key(|agent| agent.registered_at)
                        .map(|agent| agent.id.clone());
                    (id, probe, agent_id, supervisor_cli, live)
                })
                .collect();
            let cas_dir = self.app.cas_dir().to_path_buf();
            let session = self.session_name.clone();
            self.relay_jobs
                .submit_read(&mut self.queue_jobs, Relay::NormalProbes, move || {
                    RelayOutput::NormalProbeRead(
                        requests
                            .into_iter()
                            .map(|(row_id, probe, agent_id, supervisor_cli, live)| {
                                super::super::delivery_probe_jobs::read_normal_probe(
                                    &cas_dir, &session, row_id, probe, agent_id, supervisor_cli, live,
                                )
                            })
                            .collect(),
                    )
                });
            self.drain_relay_jobs();
        }
        let mut actions = Vec::new();
        for (row_id, prepared) in std::mem::take(&mut self.queue_jobs.normal_probe_jobs.ready) {
            if self.normal_delivery_probes.get(&row_id) != Some(&prepared.probe)
                || !prepared.live.load(Ordering::Acquire)
            {
                continue;
            }
            let probe = prepared.probe;
            if probe.startup_pane.is_some() {
                self.resolve_startup_delivery_probe(row_id, probe, prepared.evidence, now).await;
                continue;
            }
            match prepared.activity {
                RecipientActivity::Found => {
                    self.normal_delivery_probes.remove(&row_id);
                    self.queue_jobs.normal_probe_jobs.forget_row(row_id);
                    continue;
                }
                RecipientActivity::Unknown => continue,
                RecipientActivity::Absent => {}
            }
            let evidence = match prepared.evidence {
                NormalDeliveryTurnEvidence::Unavailable { .. } => {
                    NormalDeliveryTurnEvidence::Unavailable {
                        pane_output_grew: self
                            .app
                            .mux
                            .pane_bytes_received(&probe.pane)
                            .is_some_and(|bytes| bytes > probe.bytes_at_delivery),
                    }
                }
                evidence => evidence,
            };
            let action = normal_delivery_probe_action(evidence, probe.nudges);
            tracing::debug!(target: "cas::coordination", stage = "normal_delivery_watchdog_evidence",
                message_id = row_id, target_agent = %probe.pane, ?evidence, ?action,
                "cas-ac97: normal delivery watchdog read harness turn evidence");
            actions.push((row_id, probe, evidence, action, prepared.live));
        }
        for (row_id, probe, evidence, action, live) in actions {
            let pane = probe.pane.clone();
            match action {
                NormalDeliveryProbeAction::Observed => {
                    self.normal_delivery_probes.remove(&row_id);
                    self.queue_jobs.normal_probe_jobs.forget_row(row_id);
                }
                NormalDeliveryProbeAction::WaitForTurnBoundary => {
                    if let Some(probe) = self.normal_delivery_probes.get_mut(&row_id) {
                        probe.next_check_at = Some(now + NORMAL_DELIVERY_BUSY_RECHECK);
                    }
                }
                NormalDeliveryProbeAction::RetryNormalNudge if probe.nudge_sent_at.is_some() => {
                    let cas_dir = self.app.cas_dir().to_path_buf();
                    let session = self.session_name.clone();
                    let (source, target) = (probe.source.clone(), probe.target.clone());
                    self.relay_jobs.submit_write(&mut self.queue_jobs, &format!("normal-nudge-state:{row_id}"), None, move || {
                        let text = format!("Delivery watchdog: message {row_id} from {source} is still unread and nothing has changed since the last nudge, so no second nudge is typed. Read it with inbox_poll notification_id={row_id}.");
                        if let Err(error) = crate::store::open_prompt_queue_store(&cas_dir).and_then(|queue| {
                            Ok(queue.enqueue_idempotent(
                                "delivery-watchdog-unchanged", &target, &text, Some(session.as_str()), None, None,
                                &format!("delivery-watchdog-unchanged:{row_id}"), Some(&cas_store::QueueOrigin::Daemon),
                            )?)
                        }) {
                            tracing::warn!(row_id, %error, "failed to record unchanged delivery watchdog state");
                        }
                        RelayOutput::ProbeWritten
                    });
                    if let Some(probe) = self.normal_delivery_probes.get_mut(&row_id) {
                        probe.nudges += 1;
                        probe.next_check_at = Some(now + LIFECYCLE_RENUDGE_INTERVAL);
                    }
                }
                NormalDeliveryProbeAction::RetryNormalNudge => {
                    let source = "lifecycle-wake:delivery-watchdog";
                    let nudge = format!("{DELIVERY_WATCHDOG_NUDGE}\n{}",
                        super::super::delivery::pointer_wake_payload(&probe.source, Some(row_id)));
                    let payload = super::super::delivery::prepare_pty_machine_delivery(
                        self.app.cas_dir(),
                        &pane,
                        self.app.harness_for(&pane),
                        source,
                        &nudge,
                        Some(row_id),
                    );
                    let nudge = self.app.mux.inject(&pane, &payload).await;
                    let (attempt, detail) = normal_delivery_watchdog_nudge_record(&nudge, evidence, probe.typed);
                    tracing::warn!(
                        target: "cas::coordination",
                        stage = "normal_delivery_watchdog_nudge",
                        message_id = row_id,
                        target_agent = %pane,
                        ?evidence,
                        wake_attempt = attempt.as_str(),
                        "{detail}"
                    );
                    let cas_dir = self.app.cas_dir().to_path_buf();
                    self.relay_jobs.submit_write(&mut self.queue_jobs, &format!("normal-nudge:{row_id}"), None, move || {
                        if let Err(error) = crate::store::open_prompt_queue_store(&cas_dir)
                            .and_then(|queue| Ok(queue.record_wake_attempt(row_id, attempt, Some(&detail))?)) {
                            tracing::warn!(row_id, %error, "failed to record delivery watchdog nudge");
                        }
                        RelayOutput::ProbeWritten
                    });
                    if let Some(probe) = self.normal_delivery_probes.get_mut(&row_id) {
                        if attempt == cas_store::WakeAttempt::Fired {
                            probe.nudge_sent_at = Some(now);
                        }
                        probe.nudges += 1;
                        probe.next_check_at = Some(now + LIFECYCLE_RENUDGE_INTERVAL);
                    }
                }
                NormalDeliveryProbeAction::FlagSupervisor => {
                    let supervisor_cli = (pane == self.app.supervisor_name())
                        .then(|| self.app.harness_for(&pane));
                    let cas_dir = self.app.cas_dir().to_path_buf();
                    let session = self.session_name.clone();
                    self.relay_jobs.submit_blocking_write(
                        &mut self.queue_jobs, &format!("normal-flag-validate:{row_id}"), move || {
                            let fresh = super::super::delivery_probe_jobs::read_normal_probe(&cas_dir, &session, row_id, probe, None, supervisor_cli, live);
                            RelayOutput::NormalFlagValidated { fresh, evidence }
                        },
                    );
                }
            }
        }
        self.drain_relay_jobs();
    }

    /// cas-ac7e (GH #130): settle every outstanding urgent wake probe against
    /// the pane's current output counter.
    ///
    /// Runs at the top of each queue poll, before any delivery decision, so a
    /// row whose wake has now been corroborated is consumed rather than
    /// re-interrupted, and a row whose pane never reacted stays pending with a
    /// truthful reason instead of being stamped Delivered on the strength of a
    /// `write()` that returned Ok (notification 7206).
    pub(super) fn resolve_urgent_wake_probes(&mut self) {
        if self.urgent_wake_probes.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        let verdicts: Vec<(i64, UrgentWakeOutcome, String, String)> = self
            .urgent_wake_probes
            .iter()
            .map(|(row_id, probe)| {
                (
                    *row_id,
                    classify_urgent_wake(
                        probe.bytes_at_inject,
                        self.app.mux.pane_bytes_received(&probe.pane),
                        now.saturating_duration_since(probe.injected_at),
                        URGENT_WAKE_OBSERVE_WINDOW,
                    ),
                    probe.pane.clone(),
                    probe.target.clone(),
                )
            })
            .collect();

        for (row_id, outcome, pane, target) in verdicts {
            match urgent_probe_action(outcome) {
                UrgentProbeAction::KeepProbing => {}
                UrgentProbeAction::ConsumeRow => {
                    self.forget_row_delivery_state(row_id);
                    // cas-1a54 pairing; cas-786a6: QueueStamps in order on
                    // the row's key.
                    for stamp in Self::urgent_wake_consumed_stamps() {
                        self.queue_jobs.stamp(self.app.cas_dir(), row_id, &target, stamp);
                    }
                    {
                        tracing::info!(
                            target: "cas::coordination",
                            stage = "urgent_wake_observed",
                            channel = "prompt_queue",
                            message_id = row_id,
                            target_agent = %pane,
                            "cas-ac7e: pane reacted to the interrupt — urgent row consumed"
                        );
                    }
                }
                UrgentProbeAction::HoldRowPending => {
                    // Keep the row pending. The cadence gate in the delivery
                    // loop makes the next re-interrupt at most one per
                    // LIFECYCLE_RENUDGE_INTERVAL, and the row's undelivered
                    // clock keeps counting for the supervisor's escalation.
                    self.urgent_wake_probes.remove(&row_id);
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        row_id,
                        &target,
                        super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                            reason: cas_store::PendingReason::GatedNotReady,
                            detail: Some(
                                "urgent interrupt did not grant a turn — pane produced no output \
                                 within the wake observation window"
                                    .to_string(),
                            ),
                        },
                    );
                    tracing::warn!(
                        target: "cas::coordination",
                        stage = "urgent_wake_unobserved",
                        channel = "prompt_queue",
                        message_id = row_id,
                        target_agent = %pane,
                        "cas-ac7e: urgent redirect produced no pane reaction — row stays pending"
                    );
                }
            }
        }
    }

    /// cas-ceae: resolve the queue `source` to the team member name the inbox
    /// write will actually use, so a presence check compares like with like.
    pub(super) fn inbox_source_name(
        &self,
        source: &str,
        worker_names: &[String],
        supervisor_name: &str,
    ) -> String {
        if self.teams.is_none() {
            return source.to_string();
        }
        if source == "supervisor"
            || worker_names.iter().any(|worker| worker == source)
            || source == super::super::teams::DIRECTOR_AGENT_NAME
        {
            source.to_string()
        } else if source == supervisor_name {
            "supervisor".to_string()
        } else {
            super::super::teams::DIRECTOR_AGENT_NAME.to_string()
        }
    }

    /// cas-ceae (GH #124): has the harness taken the inbox copy this daemon
    /// wrote for `row_id`? See [`deferred_inbox_outcome`] for the reasoning.
    ///
    /// Only rows this daemon has actually written-and-left-pending are checked,
    /// so the common path costs nothing.
    pub(super) fn deferred_inbox_outcome_for(
        &self,
        durable: Option<(chrono::DateTime<chrono::Utc>, u64)>,
        row_id: i64,
        target: &str,
        from: &str,
        text: &str,
    ) -> DeferredInboxOutcome {
        let Some(teams) = self.teams.as_ref() else {
            return DeferredInboxOutcome::Deliver;
        };
        let pane_target = if target == "supervisor" {
            self.app.supervisor_name()
        } else {
            target
        };
        // Only the inbox transport can strand a written row; a PTY recipient's
        // delivery is a turn and the row is consumed at once.
        if super::super::delivery::choose_channel(self.app.harness_for(pane_target), true)
            != super::super::delivery::DeliveryChannel::TeamsInbox
        {
            return DeferredInboxOutcome::Deliver;
        }
        let written = if let Some(written) = self.inbox_deferred_writes.get(&row_id) {
            written.clone()
        } else {
            // GH #751: reconstruct the daemon-local probe from the durable
            // handoff marker. Without this branch a restarted daemon sees a
            // drained row as a first delivery and appends another Claude
            // inbox copy.
            let Some((delivered_at, bytes_at_write)) = durable else {
                return DeferredInboxOutcome::Deliver;
            };
            let elapsed = (chrono::Utc::now() - delivered_at)
                .to_std()
                .unwrap_or_default();
            InboxDeferredWrite {
                pane: pane_target.to_string(),
                bytes_at_write,
                written_at: std::time::Instant::now()
                    .checked_sub(elapsed)
                    .unwrap_or_else(std::time::Instant::now),
                delivered_at,
            }
        };
        // A Claude assistant record after the exact queued message is the
        // harness reaction. It is stronger than inbox-file state or pane byte
        // growth, and consumes the row even when the worker never calls
        // message_ack (the GH #751 failure mode).
        if deferred_inbox_reaction_consumes(
            true,
            self.claude_reaction_observed(pane_target, written.delivered_at, text),
        ) {
            return DeferredInboxOutcome::HarnessConsumed;
        }
        let inbox_target = if pane_target == self.app.supervisor_name() {
            "supervisor"
        } else {
            pane_target
        };
        // cas-913c: every row on this path was written because its wake was
        // DECLINED — usually for a busy pane, which keeps printing its own
        // turn. Pane output after the write therefore proves nothing about
        // this message (3539008 was consumed 0.86s after the write and its
        // recipient never saw it). Only the transcript match above, or the
        // delivered nudge the drained-awaiting-wake path sends once the wake
        // gate allows it, may consume the row.
        let pane_turn = deferred_inbox_drain_phase(
            self.app.mux.pane_bytes_received(&written.pane).is_some(),
            written.written_at.elapsed(),
            INBOX_DRAIN_TURN_WINDOW,
        );
        // cas-c73d: the presence check must read the SAME tree the write went
        // to. For a `config_dir`-spawned worker that is the recipient's own
        // config dir; checking the daemon's tree there would report "no unread
        // copy" for a row the recipient has not seen and consume it.
        let recipient_view = self.recipient_teams_view(pane_target);
        let teams = recipient_view.as_ref().unwrap_or(teams);
        deferred_inbox_outcome(
            true,
            teams.inbox_has_unread_copy(inbox_target, from, text),
            pane_turn,
        )
    }

    fn claude_reaction_observed(
        &self,
        pane_target: &str,
        delivered_at: chrono::DateTime<chrono::Utc>,
        prompt: &str,
    ) -> bool {
        let Ok(store) = open_agent_store(self.app.cas_dir()) else {
            return false;
        };
        let Ok(agents) = store.list(None) else {
            return false;
        };
        let Some(agent) = agents.into_iter().find(|agent| agent.name == pane_target) else {
            return false;
        };
        let cli = cas_factory_ops::worker_cli::worker_cli_from_agent(&agent);
        if cli != cas_mux::SupervisorCli::Claude {
            return false;
        }
        let Some(path) = cas_observe::transcripts::worker_transcript_path_for_agent(
            self.app.cas_dir(),
            &agent,
        ) else {
            return false;
        };
        // cas-913c: the matched user record is the message surfacing into a
        // turn; with the reaction, the only evidence that consumes a deferred
        // inbox row.
        let observed = cas_observe::harness_observation::observations_after_delivery(
            &path,
            cli,
            delivered_at,
            prompt,
        );
        observed.reaction.is_some() || observed.wake.is_some()
    }

    /// The daemon transport-handoff receipt (tests; the delivery path uses
    /// `QueueStamp::TransportReceipt`, cas-786a6).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn record_transport_receipt(
        queue: &dyn cas_store::PromptQueueStore,
        prompt_id: i64,
        recipient: &str,
    ) {
        Self::record_surfacing_receipt(
            None,
            queue,
            prompt_id,
            recipient,
            cas_store::SurfacingSource::TransportClaimed,
        );
    }

    /// With `cas_dir`, a failed write is deferred to the store worker so a
    /// busy store never drops the receipt (GH #1165).
    #[cfg(any(test, feature = "test-support"))]
    fn record_surfacing_receipt(
        cas_dir: Option<&std::path::Path>,
        queue: &dyn cas_store::PromptQueueStore,
        prompt_id: i64,
        recipient: &str,
        source: cas_store::SurfacingSource,
    ) {
        if let Err(error) = queue.record_recipient_surfaced(
            prompt_id,
            recipient,
            source,
        ) {
            if let Some(cas_dir) = cas_dir {
                let cas_dir = cas_dir.to_path_buf();
                let deferred_recipient = recipient.to_string();
                let deferred = super::super::store_worker::defer(
                    "record surfacing receipt",
                    &error.to_string(),
                    move || {
                        crate::store::open_prompt_queue_store(&cas_dir)
                            .map_err(|error| error.to_string())?
                            .record_recipient_surfaced(prompt_id, &deferred_recipient, source)
                            .map_err(|error| error.to_string())
                    },
                );
                if deferred != super::super::store_worker::Persisted::Dropped {
                    return;
                }
            }
            tracing::debug!(
                target: "cas::coordination",
                message_id = prompt_id,
                %recipient,
                %error,
                "cas-b8ce: could not persist the surfacing receipt — \
                 the row may be re-served by the recipient's next inbox_poll"
            );
        }
    }

    /// Tell the supervisor when a Claude inbox row exhausted its bounded
    /// wake/redelivery budget. Keep the notice short: forwarding the original
    /// dispatch is exactly how a prompt-overflow failure becomes another
    /// prompt-overflow failure (GH #751).
    /// cas-d1659: the wake budget for `queued` is spent. Stop offering wakes
    /// but keep the row pending and surfaceable, so the recipient's next turn
    /// start or tool call injects it instead of the row being abandoned. The
    /// supervisor is told only when `escalate` is set and the recipient's
    /// transcript has been silent for [`CLAUDE_ACTIVE_TRANSCRIPT_WINDOW`].
    /// Returns whether the supervisor was (or already had been) told.
    pub(super) fn park_wake_starved_row(
        &mut self,
        queued: &cas_store::QueuedPrompt,
        pane_target: &str,
        attempts: u32,
        escalate: bool,
    ) -> bool {
        let self_reminder = self_addressed_reminder(queued);
        // cas-757f: the supervisor and director aliases are not workers.
        let supervisor_recipient = [self.app.supervisor_name(), "supervisor", super::super::teams::DIRECTOR_AGENT_NAME]
            .iter()
            .any(|name| pane_target.eq_ignore_ascii_case(name));
        let silent = !self_reminder
            && !supervisor_recipient
            && escalate
            && wake_starved_needs_supervisor(self.prepared_wake_evidence(pane_target));
        let detail = if self_reminder {
            "self reminder waiting for the next turn or wake recheck; no inter-agent alarm".to_string()
        } else if supervisor_recipient {
            crate::prompt_revalidation::exhausted_wake_notice(
                queued.id,
                &queued.prompt,
                queued.summary.as_deref(),
                attempts,
            )
        } else if silent {
            format!(
                "wake budget spent after {attempts} attempts and the recipient's transcript has been \
                 silent for {}+ minutes; escalated to the supervisor. Wake retries stopped; the message \
                 stays queued and surfaces at the recipient's next turn start or tool call",
                CLAUDE_ACTIVE_TRANSCRIPT_WINDOW.as_secs() / 60
            )
        } else {
            format!(
                "recipient busy: wake budget spent after {attempts} attempts, so wake retries \
                 stopped. The message stays queued and surfaces at the recipient's next turn \
                 start or tool call"
            )
        };
        // cas-02e81c1a: a directed Claude worker row has no Teams copy to open
        // a turn, so it keeps the short recheck for the turn end.
        let interval = if escalate && !supervisor_recipient && !queued.urgent {
            DECLINED_WAKE_RECHECK_MAX
        } else {
            BUSY_RECIPIENT_RECHECK_INTERVAL
        };
        let recheck_at = chrono::Utc::now()
            + chrono::Duration::from_std(interval)
                .unwrap_or_else(|_| chrono::Duration::minutes(2));
        // cas-786a6 (L4): a QueueStamp on the writer.
        self.queue_jobs.stamp(
            self.app.cas_dir(),
            queued.id,
            &queued.target,
            super::super::prompt_queue_jobs::QueueStamp::ParkBusy { detail, recheck_at },
        );
        if self_reminder {
            // Retry only after ParkBusy's durable recheck. No body was handed
            // off, and an eventual idle pane must still get its one wake.
            self.lifecycle_redelivery_counts.remove(&queued.id);
            self.lifecycle_redelivery_attempts.remove(&queued.id);
        }
        // Live probes would keep acting on a row Cassy decided to stop
        // waking. Ordinary relay counters stay, so their recheck lands on
        // the same exhausted budget instead of starting a fresh one.
        self.urgent_wake_probes.remove(&queued.id);
        self.normal_delivery_probes.remove(&queued.id);
        self.queue_jobs.normal_probe_jobs.forget_row(queued.id);
        // gate[W-29 watchdog]: Claude worker wake budget exhausted
        if silent {
            self.notify_wake_starved_supervisor(queued, pane_target, attempts);
        }
        tracing::info!(
            target: "cas::coordination",
            stage = "wake_starved_parked",
            message_id = queued.id,
            target_agent = %pane_target,
            attempts,
            escalated = silent,
            "cas-d1659: wake budget spent; row parked for the recipient's next turn"
        );
        silent
    }

    fn notify_wake_starved_supervisor(
        &self,
        queued: &cas_store::QueuedPrompt,
        pane_target: &str,
        attempts: u32,
    ) {
        let summary: String = queued
            .summary
            .as_deref()
            .unwrap_or("(no summary)")
            .chars()
            .take(240)
            .collect();
        let notice = format!(
            "<system-notice>Claude worker wake failed: notification_id={}; target='{}'; attempts={}; summary='{}'. The bounded redelivery budget was exhausted and the worker's transcript has been silent for {}+ minutes. Reassign or recycle the worker; Cassy stopped retrying wakes to protect its context. The message stays queued and surfaces if the worker takes another turn.</system-notice>",
            queued.id,
            pane_target,
            attempts,
            summary,
            CLAUDE_ACTIVE_TRANSCRIPT_WINDOW.as_secs() / 60
        );
        let summary_line = format!("Claude wake budget exhausted: {}", pane_target);
        // cas-d1659: the starved row now stays pending and is rechecked, so
        // the notice is keyed to it: one escalation per message, however many
        // rechecks find the recipient still silent.
        let dedupe_key = format!("{WAKE_STARVED_DEDUPE_PREFIX}{}", queued.id);
        // cas-786a6: enqueued by the store worker, off the loop.
        let cas_dir = self.app.cas_dir().to_path_buf();
        let supervisor = self.app.supervisor_name().to_string();
        let session = self.session_name.clone();
        let (row, pane) = (queued.id, pane_target.to_string());
        super::super::store_worker::submit_write("wake-budget escalation", move || {
            let queue = crate::store::open_prompt_queue_store(&cas_dir).map_err(|error| error.to_string())?;
            match queue.enqueue_idempotent(
                "daemon",
                &supervisor,
                &notice,
                Some(session.as_str()),
                Some(&summary_line),
                None,
                &dedupe_key,
                None,
            ) {
                Ok(cas_store::EnqueueIdempotentResult::AlreadyExists(_)) => Ok(()),
                Ok(cas_store::EnqueueIdempotentResult::Created(id)) => {
                    super::super::delivery::wake_daemon_after_enqueue(&cas_dir);
                    tracing::warn!(
                        target: "cas::coordination",
                        stage = "wake_starved_escalated",
                        message_id = row,
                        escalation_id = id,
                        target_agent = %pane,
                        attempts,
                        "GH #751: exhausted Claude redelivery budget and escalated a bounded notice"
                    );
                    Ok(())
                }
                Err(error) => Err(error.to_string()),
            }
        });
    }

    /// cas-1a54: terminalize an urgent row whose wake the pane corroborated —
    /// strong observed-wake receipt first, then the transport stamp.
    ///
    /// This is the whole pairing the `ConsumeRow` arm of
    /// [`Self::resolve_urgent_wake_probes`] performs, extracted so a test can
    /// drive the ACTUAL code path instead of a hand-rolled copy of it. That
    /// distinction matters here: the defect was a success arm that stamped
    /// `mark_transport_delivered` and nothing else, and a test that re-writes
    /// the intended pair itself cannot catch that — it would pass while the
    /// arm stayed broken (exactly how this survived cas-b8ce).
    ///
    /// `recipient` must be the ROW's target, the name the recipient polls
    /// under; see [`UrgentWakeProbe::target`]. The receipt is best-effort and
    /// never propagates; only the stamp's failure is returned, preserving the
    /// arm's original error behaviour.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn consume_urgent_wake_row(
        queue: &dyn cas_store::PromptQueueStore,
        row_id: i64,
        recipient: &str,
    ) -> anyhow::Result<()> {
        for stamp in Self::urgent_wake_consumed_stamps() {
            stamp.apply(queue, row_id, recipient)?;
        }
        Ok(())
    }

    /// cas-1a54: the stamps that consume an urgent row whose wake the pane
    /// corroborated, in order: the strong observed-wake receipt, then the
    /// transport stamp. cas-786a6: the ConsumeRow arm queues exactly these.
    fn urgent_wake_consumed_stamps() -> [super::super::prompt_queue_jobs::QueueStamp; 2] {
        [
            super::super::prompt_queue_jobs::QueueStamp::ObservedWakeReceipt,
            super::super::prompt_queue_jobs::QueueStamp::TransportDelivered,
        ]
    }

    pub(in super::super) fn forget_probe_pane(&mut self, pane: &str) {
        self.queue_jobs.prompt_preparation.forget_pane(pane);
        self.normal_delivery_probes
            .retain(|_, probe| probe.pane != pane && probe.target != pane);
        self.queue_jobs.normal_probe_jobs.forget_pane(pane);
        self.queue_jobs.poison_jobs.forget_pane(pane);
    }
}
