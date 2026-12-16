use crate::factory::daemon::mcp_hooks::mcp;
use crate::factory::daemon::FactoryDaemon;
use crate::factory::director::AgentSummary;

/// cas-cd3f: the source CAS stamps on the startup brief it queues for a
/// freshly launched supervisor. Read only on a Daemon-stamped row.
pub const SUPERVISOR_STARTUP_SOURCE: &str = "cas-startup";

/// The daemon's own reminder to its owner is not an inter-agent relay.
/// Caller-written reminder text cannot use this exception.
pub(in super::super) fn self_addressed_reminder(row: &cas_store::QueuedPrompt) -> bool {
    row.origin == Some(cas_store::QueueOrigin::Daemon)
        && row.source.eq_ignore_ascii_case(&row.target)
        && cas_store::parse_reminder_delivery_id(&row.prompt).is_some()
}

/// Pane-level safety snapshot for the supervisor wake (cas-f02b / GH #101).
///
/// The agent-registry idle signals are calibrated for workers and are weak for
/// a supervisor: it is never a task assignee, and its git/merge/bash work emits
/// few of the worker-shaped activity events the director samples (and those it
/// does emit are evicted from the shared recent-events window by a busy fleet).
/// So the decision to type into a supervisor pane is anchored on the pane
/// itself, where the evidence actually is.
///
/// `turn_in_flight` is deliberately NOT used: `Pane::is_turn_in_flight` is
/// documented as non-authoritative for Claude/Codex — it stays true after
/// normal completion until an explicit cancel — so it would report a supervisor
/// permanently busy and silently re-disable the wake.
///
/// Exported (cas-5087) as an argument of the wake gate; see
/// [`super::super::FactoryDaemon::supervisor_wake_decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneWakeState {
    /// An attached operator has an unsubmitted draft. cas-dab2's reported
    /// symptom; the wake yields entirely rather than relying on
    /// `Mux::inject`'s bounded defer window.
    pub composer_dirty: bool,
    /// The harness has produced output and cleared its startup flush window.
    /// This path performs a PTY write on a channel (`TeamsInbox`) whose normal
    /// delivery skips the readiness gate, so it is checked here explicitly.
    pub ready_for_injection: bool,
    /// How long the pane has produced no PTY output at all. `None` when there
    /// is no baseline yet (first observation of this pane).
    pub silent_for: Option<std::time::Duration>,
    /// What the recipient's transcript says about an outstanding tool call.
    /// Read with the same helper `cas factory is-wedged` uses.
    pub tool_call: ToolCallEvidence,
}

/// cas-f84d (GH #1023 finding 8): durable evidence that a worker is parked
/// waiting on its supervisor, as opposed to merely looking quiet.
///
/// Both halves are states the worker cannot drift out of between two ticks
/// without doing something observable: the transcript records the end of its
/// last turn, and a `blocked` task stays blocked until someone changes it.
/// Pane silence is neither. A worker sitting at its prompt still repaints its
/// status line, so the 45-second bar for active-looking recipients was never
/// met, and each supervisor decision needed an urgent interrupt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerWaitState {
    /// The worker's harness transcript says its last turn ended
    /// (`Liveness::WaitingForInput`).
    pub harness_waiting_for_input: bool,
    /// The worker is the assignee of a task in `blocked` status.
    pub task_blocked: bool,
}

impl WorkerWaitState {
    fn is_waiting(self) -> bool {
        self.harness_waiting_for_input || self.task_blocked
    }
}

/// cas-9e81: what the transcript actually told us about an in-flight tool
/// call — three states, not two.
///
/// This used to be a plain `bool` where "we could not read a transcript at
/// all" was folded into `true` (in flight). That conflation is what made the
/// wake gate fail closed forever: `resolve_worker` returns
/// `transcript_path: None` for every pane whose session was written under a
/// non-default `CLAUDE_CONFIG_DIR`, so the daemon read "no telemetry" as
/// "busy" and declined 34 of 35 wakes on a live fleet — the entire fleet, on
/// every pass, with a message that named nothing.
///
/// Splitting `Unknown` out keeps the protective half honest (a transcript
/// that really does show a pending call still vetoes) while making the
/// no-evidence case *demotion* rather than *veto*: an unknown recipient is
/// held to the conservative sustained-silence bar instead of being treated as
/// permanently busy.
/// Exported (cas-5087) as part of [`PaneWakeState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallEvidence {
    /// The transcript shows a tool call that has not come back — mid-turn, or
    /// blocked on an approval dialog, whatever the pane's silence suggests.
    InFlight,
    /// The transcript was read and shows no outstanding call.
    Idle,
    /// No transcript could be read (unresolvable path, unknown agent, I/O
    /// error). We know nothing either way.
    Unknown,
}

impl ToolCallEvidence {
    pub(in super::super) fn from_transcript(has_in_flight_call: bool) -> Self {
        if has_in_flight_call {
            Self::InFlight
        } else {
            Self::Idle
        }
    }
}

impl PaneWakeState {
    /// Safe to type into for a recipient the registry already judged idle.
    ///
    /// The registry has already supplied the "not working" half, so the pane
    /// only has to corroborate it: a brief settle, no operator draft, and no
    /// outstanding tool call. That last check is new for this path (cas-45c4)
    /// and is a deliberate tightening of cas-893c: an idle-looking worker
    /// blocked on an approval dialog is silent too, and the injected payload
    /// ends in a submit CR that would answer it.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn is_safe_to_type_into(self) -> bool {
        self.veto_for_idle_recipient().is_none()
    }

    /// Why an idle-looking recipient's pane may not be typed into right now,
    /// or `None` when it may (cas-9e81).
    ///
    /// Returning the reason instead of a bare `false` is the point: every
    /// specimen on this task recorded the same contentless
    /// "idle gate declined the wake for this pass", which named neither the
    /// failing signal nor the recipient's state, so a fleet-wide 97% decline
    /// rate looked exactly like normal busy-recipient protection.
    pub(super) fn veto_for_idle_recipient(self) -> Option<&'static str> {
        if let Some(reason) = self.pane_typing_veto() {
            return Some(reason);
        }
        match self.tool_call {
            ToolCallEvidence::InFlight => Some("recipient has a tool call in flight"),
            // Known-idle: the registry already supplied the "not working"
            // half, so the pane only has to have settled.
            ToolCallEvidence::Idle => self.silence_veto(SILENCE_FOR_IDLE_RECIPIENT_WAKE),
            // No transcript evidence either way — hold this recipient to the
            // conservative sustained-silence bar rather than vetoing forever.
            ToolCallEvidence::Unknown => self
                .silence_veto(SILENCE_FOR_ACTIVE_RECIPIENT_WAKE)
                .map(|_| "no transcript evidence and the pane has not been silent long enough"),
        }
    }

    /// Pane-level vetoes shared by both wake paths.
    fn pane_typing_veto(self) -> Option<&'static str> {
        if self.composer_dirty {
            return Some("operator has an unsubmitted draft in the composer");
        }
        if !self.ready_for_injection {
            return Some("pane is not ready for injection yet");
        }
        None
    }

    fn silence_veto(self, required: std::time::Duration) -> Option<&'static str> {
        match self.silent_for {
            None => Some("pane has no silence baseline yet"),
            Some(silence) if silence < required => Some("pane has not been silent long enough"),
            Some(_) => None,
        }
    }

    /// cas-45c4 (GH #102): safe to type into the pane of a recipient the
    /// REGISTRY calls active, where that judgement is not trustworthy.
    ///
    /// Requires two independent things, because pane silence alone is not
    /// evidence of being parked:
    /// - sustained wall-clock silence (a harness rendering a turn emits
    ///   token/tool frames continuously);
    /// - no outstanding tool call in the transcript. This is the load-bearing
    ///   half: a worker blocked on an approval dialog, or sleeping on a long
    ///   backgrounded command, is silent indefinitely and would otherwise look
    ///   maximally wakeable — and the injected payload ends in a submit CR,
    ///   which would answer whatever that dialog has highlighted.
    fn is_safe_to_wake_an_active_looking_recipient(self) -> bool {
        self.veto_for_active_looking_recipient().is_none()
    }

    /// Reasoned form of [`Self::is_safe_to_wake_an_active_looking_recipient`]
    /// (cas-9e81).
    ///
    /// `Unknown` transcript evidence is NOT a veto here: this path already
    /// demands 45s of unbroken PTY silence, which is the same bar the unknown
    /// case is demoted to on the idle path. Only a transcript that positively
    /// shows a pending call vetoes.
    pub(super) fn veto_for_active_looking_recipient(self) -> Option<&'static str> {
        if let Some(reason) = self.pane_typing_veto() {
            return Some(reason);
        }
        if self.tool_call == ToolCallEvidence::InFlight {
            return Some("recipient has a tool call in flight");
        }
        self.silence_veto(SILENCE_FOR_ACTIVE_RECIPIENT_WAKE)
    }
}

/// Whether a queued row may PTY-wake its recipient right now, and — always —
/// why (cas-9e81).
///
/// Exported with [`super::super::FactoryDaemon::supervisor_wake_decision`]
/// (cas-5087) so tests and diagnostics can read the real gate's verdict and
/// stated reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WakeDecision {
    pub allowed: bool,
    /// Whether a denial means "this row was never a wake" or "this row could
    /// have woken and was refused" (cas-d9a8).
    pub kind: WakeOutcome,
    /// Operator-facing explanation, persisted as the row's
    /// `wake_attempt_detail` so `message_status` reports which signal
    /// actually decided, not just that "the gate" did.
    pub reason: &'static str,
}

/// Why a row did or did not wake a pane, at the granularity an operator needs
/// (cas-d9a8).
///
/// The measured complaint this splits apart: `message_status` reported
/// "wake gate declined this pass" for BOTH a normal chat message that was never
/// going to wake anything and a merge request that was eligible and refused.
/// Those are opposite facts — the first is working as designed, the second is
/// the thing worth investigating — and one string for both is how a real stall
/// hides in a wall of routine declines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeOutcome {
    /// The row woke, or is cleared to.
    Allowed,
    /// This row is not a wake signal at all: wrong pane, or an ordinary
    /// message carrying no unblock envelope. Nothing is wrong.
    NotApplicable,
    /// The row IS wake-shaped and from an established sender, but policy or
    /// the pane's current state refused it this pass. This is the one worth
    /// looking at.
    DeclinedByPolicy,
}

impl WakeOutcome {
    /// Stable token for `message_status` and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "wake_allowed",
            Self::NotApplicable => "wake_not_applicable",
            Self::DeclinedByPolicy => "wake_declined_by_policy",
        }
    }
}

impl WakeDecision {
    fn allow(reason: &'static str) -> Self {
        Self {
            allowed: true,
            kind: WakeOutcome::Allowed,
            reason,
        }
    }

    /// This row was never a wake signal. Routine.
    fn not_applicable(reason: &'static str) -> Self {
        Self {
            allowed: false,
            kind: WakeOutcome::NotApplicable,
            reason,
        }
    }

    /// What `message_status` prints for a row this decision refused
    /// (cas-d9a8).
    ///
    /// The old text was one fixed prefix, "wake gate declined this pass", for
    /// both a routine chat row and a stalled unblock request. Leading with the
    /// outcome token means an operator scanning wake details can find the
    /// second kind without reading every reason.
    pub fn status_detail(&self) -> String {
        format!("{}: {}", self.kind.as_str(), self.reason)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn deny_for_test(reason: &'static str) -> Self {
        Self::deny(reason)
    }

    /// An eligible row was refused. Diagnosable.
    pub(super) fn deny(reason: &'static str) -> Self {
        Self {
            allowed: false,
            kind: WakeOutcome::DeclinedByPolicy,
            reason,
        }
    }
}

/// The reason a row is allowed to wake the supervisor pane (cas-d9a8).
///
/// Named rather than boolean so a later reader can see WHICH allowance a row
/// used, and so adding a fourth class is a visible decision instead of one more
/// `||` in a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorWakeClass {
    /// A CAS-emitted `<task-lifecycle …>` / `<worker-died …>` / spawn / CI /
    /// worker-attention envelope (cas-f02b, cas-3dcb).
    Lifecycle,
    LifecycleProgress,
    /// Another registered supervisor on this clone (cas-15f2).
    PeerSupervisor,
    /// An authenticated ordinary directed message; debounce and cap run in QueueSelect.
    DirectedMessage,
    /// A peer supervisor of this repo on another machine, relayed by the
    /// Cassy Cloud peer mailbox: a Daemon-stamped row whose first line is a
    /// CAS-written `<cas-peer-message …/>` envelope carrying a direct reply,
    /// kind or reply metadata. A no-kind field report wakes too (cas-1e7e2).
    CloudPeerSupervisor,
    /// A registered worker's CAS-framed `<cas-merge-request>` (cas-d9a8).
    MergeRequest,
    /// A registered worker's typed `status` or `ready` action (cas-48e5).
    /// This is the `action` severity under communication-contract-v2 P2.7.
    WorkerAction,
    /// A registered worker's CAS-framed `<cas-blocker …>` (cas-8725). Attached
    /// by `coordination action=message blocker=true`, never by the sender's own
    /// words: the same sentence sent as free text stays inbox-only.
    Blocker,
    /// CAS's own `<cas-verification-dispatch …>` handoff, emitted by the close
    /// path at the moment it creates the dispatch (cas-8725). The row the
    /// factory cannot make progress without: until the supervisor records a
    /// verdict, the worker's close is refused.
    VerificationDispatch,
    /// cas-e753 (GH #1145): Slack activity for this project, claimed from the
    /// Violet relay by the daemon and framed as `<cas-violet-activity>`. Its
    /// own class so wake policy can treat it apart from lifecycle wakes; the
    /// daemon already coalesces it per channel. Daemon-stamped only: no
    /// registered sender can raise it.
    SlackActivity,
    /// cas-835e: a reminder the daemon fired (`Reminder #<id>:`), stamped
    /// with the daemon's origin. Daemon-stamped only: the same words from any
    /// other sender, or quoted inside another row, carry no wake authority.
    Reminder,
    /// cas-cd3f: the startup brief CAS queues when it launches a supervisor,
    /// which must begin that session's first turn. Daemon-stamped only.
    Startup,
    /// A director event persisted by the daemon, subject to normal wake gates.
    Director,
    /// cas-bf20: the operator's own message from a hub-verified paired device.
    /// Only the hub's device-session stamp can raise it.
    Operator,
}

impl SupervisorWakeClass {
    /// Map the wake signal to communication-contract-v2 severity. Only
    /// blocker and action signals are currently eligible to wake; informational
    /// events remain inbox/digest traffic.
    pub(super) fn alarm_class(self) -> cas_store::AlarmClass {
        match self {
            Self::Blocker => cas_store::AlarmClass::Blocker,
            _ => cas_store::AlarmClass::Action,
        }
    }

    pub(super) fn wakes_idle(self) -> bool {
        self.alarm_class().wakes_idle()
    }
}

/// Who CAS observed writing a queued row, resolved for the wake gate
/// (cas-d9a8). See [`SupervisorWakeClass`] for what each may wake with.
///
/// This replaces the `source_is_supervisor: bool` the gate used to take. That
/// flag was derived from `prompt_queue.source`, which `cas factory message
/// --from …` and bridge `POST /message` let a caller set to anything — so
/// "names a registered supervisor" authenticated the NAME's role, not the
/// sender, and any local enqueuer could spell a supervisor's name into `source`
/// and obtain a PTY write. The value here is derived only from the
/// server-stamped `prompt_queue.origin_*` columns, which no request field can
/// reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeSender {
    /// No stamp on the row: written before the columns existed, or by a route
    /// that cannot name its caller. Never wakes.
    Unstamped,
    /// A route that explicitly recorded "nobody was authenticated". Never
    /// wakes. Kept distinct from `Unstamped` so an operator can tell "we did
    /// not look" from "we looked and there was no one".
    Unattributed,
    /// CAS's own machinery — lifecycle push, worker-death relay, spawn and CI
    /// alerts.
    Daemon,
    /// An agent CAS authenticated at enqueue time, carrying the role and name
    /// from its registry row (not from anything the sender typed).
    Registered {
        role: cas_types::AgentRole,
        name: String,
    },
    /// cas-bf20: the hub verified this row against a paired device session
    /// (`QueueOrigin::PairedDevice`): the operator, not an agent.
    Operator,
    /// The row was stamped `registered_agent`, but the id no longer resolves
    /// to a registry row. Treated as unestablished: a sender that has been
    /// deregistered is not an authority, and silently promoting it to
    /// "probably fine" is how an authentication check becomes decoration.
    Unresolvable,
}

/// Wall-clock PTY silence required before waking a recipient the agent
/// registry currently calls active (cas-45c4).
///
/// Measured in SECONDS, not poll ticks: `process_prompt_queue` runs on a 100ms
/// poll, so a tick count here would have made "sustained silence" mean a third
/// of a second — no evidence at all about turn boundaries.
pub const SILENCE_FOR_ACTIVE_RECIPIENT_WAKE: std::time::Duration = std::time::Duration::from_secs(45);

/// Wall-clock PTY silence required before waking a recipient the registry
/// already judged idle (cas-45c4). Short: this is corroboration that the pane
/// has settled, not the primary evidence.
pub(super) const SILENCE_FOR_IDLE_RECIPIENT_WAKE: std::time::Duration = std::time::Duration::from_secs(2);

/// cas-d732 (GH #119): minimum wall-clock gap between two deliveries of the
/// SAME still-pending lifecycle row.
///
/// A wake-eligible lifecycle row is intentionally left pending until it wakes
/// the pane (cas-f02b), and `process_prompt_queue` polls every ~100ms, so
/// "still pending" previously meant "delivered ten times a second". One
/// transition then reached the supervisor as dozens of byte-identical blocks
/// in a single turn. The transition is still retried while it goes
/// unanswered — this only makes the retry a *nudge interval* instead of a
/// poll interval.
pub(super) const LIFECYCLE_RENUDGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// cas-dcf2 (GH #390): a normal message must not wait indefinitely for a
/// continuously-busy recipient to produce a silent pane. Three independently
/// observed gate declines are enough to surface the failure; this is separate
/// from the longer lifecycle re-nudge budget, which protects supervisor
/// lifecycle traffic from transient absence.
pub(super) const MAX_CONSECUTIVE_WAKE_GATE_DECLINES: u32 = 3;

/// cas-d732: what to do with a lifecycle row that is up for (re)delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum LifecycleRedelivery {
    /// Deliver now and stamp the attempt.
    Deliver,
    /// Already delivered inside the current nudge interval — hold it back
    /// without consuming it, so the transition is still retried later.
    Cooldown,
    /// The recipient acknowledged this notification; redelivery must stop
    /// permanently, not merely pause.
    StopAcknowledged,
    /// The row spent its wake budget without a recipient read. Stop active
    /// wakes and record the failure; current/unknown premises remain readable.
    StopUndelivered,
}

/// cas-7787 (GH #160): how many re-nudge intervals a supervisor lifecycle
/// wake relay may burn before the daemon concludes the supervisor is not
/// coming back for it.
///
/// At [`LIFECYCLE_RENUDGE_INTERVAL`] (60s) this is a 20-minute window — far
/// longer than any real turn boundary, so a merely-busy supervisor always wins
/// the race, while a supervisor that restarted, crashed or was shut down stops
/// accruing an unbounded backlog of relays it will never read.
///
/// The bound exists to make the two ends EXHAUSTIVE. Before it, a relay whose
/// task never left `awaiting_merge` had no terminal state at all: the
/// staleness suppressor only fires when the task moves on, so a lane parked
/// behind a supervisor who never returned would retry forever. Wake exhaustion
/// records a visible failure and stops active wakes. A current or unknown task
/// premise stays readable for the next hook or inbox poll.
pub(in super::super) const LIFECYCLE_MAX_RENUDGE_ATTEMPTS: u32 = 20;

/// cas-d732 (GH #119): decide whether a pending lifecycle row may be
/// (re)delivered on this pass.
///
/// Pure so the storm shape is testable without a daemon, a PTY or a clock:
/// feed it the same row across many simulated poll ticks and assert exactly
/// one `Deliver` per interval.
///
/// `acked` is authoritative and checked first — an acknowledged transition has
/// been seen by definition, so continuing to re-nudge it is pure noise. That
/// is the half of the reported bug where the storm outlived an explicit
/// `message_ack`. The complementary half — the task leaving the state that
/// triggered the push — is handled upstream by the cas-bc8c staleness
/// revalidation, which suppresses the row outright.
/// cas-7787 (GH #160): `attempts` is how many times this row has already been
/// (re)delivered without arriving. Once it exceeds
/// [`LIFECYCLE_MAX_RENUDGE_ATTEMPTS`] the row stops retrying and is reported
/// as a failure. The body remains readable unless a separate premise check
/// proves it obsolete.
pub(in super::super) fn lifecycle_redelivery_decision(
    acked: bool,
    last_attempt: Option<std::time::Instant>,
    now: std::time::Instant,
    interval: std::time::Duration,
    attempts: u32,
) -> LifecycleRedelivery {
    if acked {
        return LifecycleRedelivery::StopAcknowledged;
    }
    if attempts >= LIFECYCLE_MAX_RENUDGE_ATTEMPTS {
        return LifecycleRedelivery::StopUndelivered;
    }
    match last_attempt {
        None => LifecycleRedelivery::Deliver,
        Some(previous) if now.saturating_duration_since(previous) >= interval => {
            LifecycleRedelivery::Deliver
        }
        Some(_) => LifecycleRedelivery::Cooldown,
    }
}

/// GH #751: Claude's Agent-Teams inbox path must not redeliver a pending row
/// on the daemon poll cadence. The budget is deliberately small because the
/// fallback after three unsuccessful wake attempts is supervisor escalation,
/// not an ever-growing Claude prompt.
pub(in super::super) const CLAUDE_REDELIVERY_MAX_ATTEMPTS: u32 = 3;

pub(in super::super) const CLAUDE_REDELIVERY_BASE_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum ClaudeRedelivery {
    Deliver,
    Cooldown,
    StopAcknowledged,
    StopUndelivered,
}

fn claude_redelivery_delay(attempts: u32) -> std::time::Duration {
    let exponent = attempts.saturating_sub(1).min(10);
    let multiplier = 1_u64 << exponent;
    std::time::Duration::from_secs(
        CLAUDE_REDELIVERY_BASE_INTERVAL
            .as_secs()
            .saturating_mul(multiplier),
    )
}

/// Decide whether a pending Claude inbox row may be re-offered.
///
/// Unlike [`lifecycle_redelivery_decision`], this consumes the durable
/// `wake_gate_declines` and `wake_attempt_at` values. A daemon restart therefore
/// cannot reset the budget and append the same supervisor dispatch again.
#[cfg(any(test, feature = "test-support"))]
pub(in super::super) fn claude_redelivery_decision(
    acked: bool,
    attempts: u32,
    last_attempt: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> ClaudeRedelivery {
    claude_redelivery_decision_after_turn(acked, attempts, last_attempt, now, false)
}

/// Decide whether a pending Claude inbox row may be re-offered after the
/// recipient completed a turn.
///
/// A turn completion is the wake gate's missing edge: the previous decline
/// correctly protected an in-flight turn, but waiting for the normal
/// exponential interval after that turn has already ended leaves the message
/// parked for minutes. The override still honours acknowledgement and the
/// bounded attempt budget; it only bypasses cooldown for the one retry that a
/// newly observed turn boundary authorizes.
pub(in super::super) fn claude_redelivery_decision_after_turn(
    acked: bool,
    attempts: u32,
    last_attempt: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
    turn_completed_since_attempt: bool,
) -> ClaudeRedelivery {
    if acked {
        return ClaudeRedelivery::StopAcknowledged;
    }
    if attempts >= CLAUDE_REDELIVERY_MAX_ATTEMPTS {
        return ClaudeRedelivery::StopUndelivered;
    }
    if turn_completed_since_attempt {
        return ClaudeRedelivery::Deliver;
    }
    let Some(last_attempt) = last_attempt else {
        return ClaudeRedelivery::Deliver;
    };
    let Ok(elapsed) = (now - last_attempt).to_std() else {
        return ClaudeRedelivery::Cooldown;
    };
    if elapsed >= claude_redelivery_delay(attempts) {
        ClaudeRedelivery::Deliver
    } else {
        ClaudeRedelivery::Cooldown
    }
}

/// cas-913c: the longest a declined Claude wake waits for the recipient's turn
/// to end before falling back to the bounded redelivery cadence (and, if that
/// is refused too, the wake-starved escalation). A turn this long is treated
/// as possibly wedged.
pub(in super::super) const CLAUDE_TURN_END_WAIT_MAX: std::time::Duration =
    std::time::Duration::from_secs(15 * 60);

/// cas-913c: how a declined Claude inbox wake is re-offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum TurnAwareRetry {
    /// The recipient is still in the turn that caused the decline, or its
    /// pane has not settled since: wait without spending the budget on a
    /// re-offer the wake gate is certain to refuse.
    Wait,
    /// The turn has ended and the pane has settled: re-offer now.
    OfferNow,
    /// No transcript to read turns from (or the wait outlived
    /// [`CLAUDE_TURN_END_WAIT_MAX`]): the bounded redelivery cadence decides.
    UseCadence,
}

/// cas-913c: turn-aware retry for a declined Claude inbox wake. Before this,
/// re-offers ran on a 30s/60s cadence regardless of the recipient's turn, so
/// a worker in a long turn refused three of them and the message was marked
/// undelivered; one that went idle had to wait out the cadence.
/// `recipient_mid_turn` is `None` when no transcript can be read.
pub(in super::super) fn claude_turn_aware_retry(
    attempts: u32,
    recipient_mid_turn: Option<bool>,
    pane_settled: bool,
    last_attempt: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> TurnAwareRetry {
    let Some(mid_turn) = recipient_mid_turn else {
        return TurnAwareRetry::UseCadence;
    };
    let waiting = last_attempt.is_some_and(|attempt| {
        (now - attempt)
            .to_std()
            .is_ok_and(|waited| waited < CLAUDE_TURN_END_WAIT_MAX)
    });
    if attempts == 0 || !waiting {
        TurnAwareRetry::UseCadence
    } else if mid_turn || !pane_settled {
        TurnAwareRetry::Wait
    } else {
        TurnAwareRetry::OfferNow
    }
}

/// cas-5129: how long a transcript write still counts as the recipient
/// working. A Claude turn writes on every tool call and result, so a turn
/// that is moving writes far more often than this; one long tool call is
/// covered by the in-flight-call evidence instead.
pub(in super::super) const CLAUDE_ACTIVE_TRANSCRIPT_WINDOW: std::time::Duration =
    std::time::Duration::from_secs(10 * 60);

/// cas-5129 (GH #1054): how long a freshly registered Claude worker with no
/// transcript yet is treated as still booting its TUI rather than unreachable.
pub(in super::super) const CLAUDE_FIRST_PROMPT_GRACE: std::time::Duration =
    std::time::Duration::from_secs(5 * 60);

/// cas-d1659: how long a row parked for a busy recipient stays out of daemon
/// selection before the daemon looks at it again. The recheck offers nothing
/// to a busy pane; it only re-parks the row, or escalates once the recipient
/// has gone silent for [`CLAUDE_ACTIVE_TRANSCRIPT_WINDOW`].
/// cas-062b: the hold recorded when an attached operator's draft protects
/// the pane, and how Commander names it on the held message.
pub const COMPOSER_HOLD_DETAIL: &str = "composer protected: operator draft is unsubmitted";

pub const COMMANDER_PANE_HOLD: &str = "Held: your pane draft is unsent";

pub(in super::super) const BUSY_RECIPIENT_RECHECK_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(2 * 60);

/// cas-73f7: how long an urgent row waits for the recipient's in-flight tool
/// call to end before it interrupts anyway, and what the hold and the late
/// interrupt say.
pub const URGENT_TOOL_CALL_HOLD: std::time::Duration = std::time::Duration::from_secs(60);

pub const URGENT_TOOL_CALL_DETAIL: &str =
    "urgent held: recipient has a tool call in flight; surfaces when the call ends";

pub(in super::super) const URGENT_TOOL_CALL_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// What an urgent row does about its recipient's in-flight tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum UrgentToolCallHold {
    /// Inside [`URGENT_TOOL_CALL_HOLD`]: no Esc; wait for the call's end.
    Wait,
    /// Past the hold: interrupt, opening with [`URGENT_TOOL_CALL_NOTICE`].
    Interrupt,
}

pub(in super::super) const URGENT_TOOL_CALL_NOTICE: &str =
    "Cassy interrupted your in-flight tool call to deliver this; this was not the operator.\n\n";

/// cas-73f7: first recheck of a declined supervisor wake. Doubles per
/// consecutive decline, capped at [`DECLINED_WAKE_RECHECK_MAX`] (cas-922d).
pub(in super::super) const DECLINED_WAKE_RECHECK_BASE: std::time::Duration = std::time::Duration::from_secs(10);

pub(in super::super) const DECLINED_WAKE_RECHECK_MAX: std::time::Duration = std::time::Duration::from_secs(30);

pub(in super::super) fn declined_wake_recheck(prior_declines: u32) -> std::time::Duration {
    DECLINED_WAKE_RECHECK_BASE
        .saturating_mul(1 << prior_declines.min(4))
        .min(DECLINED_WAKE_RECHECK_MAX)
}

/// cas-d1659: whether a wake-starved row is escalated to the supervisor. A
/// recipient still writing its transcript (or holding a tool call open, or
/// still booting) is busy, not failed: its next turn start or tool call
/// surfaces the row, so "reassign or recycle" would be false advice.
pub(in super::super) fn wake_starved_needs_supervisor(evidence: RecipientWakeEvidence) -> bool {
    !evidence.recently_active && !evidence.awaiting_first_prompt
}

/// cas-5129: evidence about a Claude recipient beyond its turn boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in super::super) struct RecipientWakeEvidence {
    /// The transcript was written within [`CLAUDE_ACTIVE_TRANSCRIPT_WINDOW`],
    /// or it shows a tool call still in flight: the turn is progressing.
    /// The registry heartbeat is deliberately not used: the MCP server beats
    /// on a timer while the harness process lives, wedged or not.
    pub recently_active: bool,
    /// No transcript exists yet and the worker registered within
    /// [`CLAUDE_FIRST_PROMPT_GRACE`]: its session has not started.
    pub awaiting_first_prompt: bool,
}

/// cas-5129: [`claude_turn_aware_retry`] that also refuses to spend the wake
/// budget on a recipient that is evidently busy or still booting.
///
/// - A turn that is still progressing (recent transcript writes or an
///   in-flight tool call) keeps waiting for its end past
///   [`CLAUDE_TURN_END_WAIT_MAX`]. Long builds and test runs are normal; only
///   a long *and silent* turn falls back to the cadence and its escalation.
/// - A worker that has not received its first prompt yet waits out
///   [`CLAUDE_FIRST_PROMPT_GRACE`] after the first offer instead of burning
///   the remaining attempts while its TUI starts (GH #1054).
///
/// The first offer (`attempts == 0`) is never held back, and an idle,
/// settled recipient is offered at once as before.
pub(in super::super) fn claude_turn_aware_retry_with_evidence(
    attempts: u32,
    recipient_mid_turn: Option<bool>,
    pane_settled: bool,
    last_attempt: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
    evidence: RecipientWakeEvidence,
) -> TurnAwareRetry {
    let base =
        claude_turn_aware_retry(attempts, recipient_mid_turn, pane_settled, last_attempt, now);
    if attempts == 0 || base != TurnAwareRetry::UseCadence {
        return base;
    }
    match recipient_mid_turn {
        None if evidence.awaiting_first_prompt => TurnAwareRetry::Wait,
        Some(mid_turn) if (mid_turn || !pane_settled) && evidence.recently_active => {
            TurnAwareRetry::Wait
        }
        _ => base,
    }
}

/// Whether a completed harness turn is newer than the wake attempt that
/// declined to interrupt it. Kept pure so timestamp ordering stays explicit
/// and testable at the queue boundary.
pub(in super::super) fn wake_retry_due_to_turn_end(
    last_wake_attempt: Option<chrono::DateTime<chrono::Utc>>,
    turn_completed_at: Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    last_wake_attempt
        .zip(turn_completed_at)
        .is_some_and(|(attempt, completed)| completed > attempt)
}

/// cas-ceae (GH #124): which pending rows are governed by the cas-d732
/// re-nudge cadence (one delivery per [`LIFECYCLE_RENUDGE_INTERVAL`], ack and
/// consume terminal).
///
/// cas-d732 gated this on "is this a supervisor lifecycle wake row?" alone.
/// That is precisely why the two reported storms differ by two orders of
/// magnitude: the supervisor's lifecycle pair was re-delivered once per 60s
/// (mild duplicate, GH #123) while a worker row — never covered — was eligible
/// on every ~100ms poll (385 injected copies, GH #124). Any row this daemon has
/// already written into a recipient's inbox and left pending carries the same
/// contract now, whoever the recipient is.
///
/// cas-ac7e (GH #130): an urgent row left pending by an unresolved/unobserved
/// wake probe joins the same contract. It is the storm shape the two previous
/// tasks fixed, aimed at the loudest transport there is — a re-interrupt
/// discards whatever the recipient is doing — so it must never be eligible on
/// every 100ms poll.
pub(in super::super) fn row_needs_renudge_cadence(
    is_supervisor_wake: bool,
    already_written_to_inbox: bool,
    urgent_wake_unresolved: bool,
) -> bool {
    is_supervisor_wake || already_written_to_inbox || urgent_wake_unresolved
}

pub(super) fn is_exact_agent_name_match(agent: &AgentSummary, worker_name: &str) -> bool {
    agent.name == worker_name
}

impl FactoryDaemon {
    /// Check if a message source is a dead (shutdown/crashed) worker.
    ///
    /// Returns true only for sources that were known factory workers but have
    /// since been removed. External sources (openclaw, bridge, etc.) pass through.
    ///
    /// Worker names are reusable: `dead_workers` is insert-only (a name enters it
    /// on shutdown/crash and is never cleared), but a *new, live* worker can be
    /// spawned into a retired worker's name — most commonly a Codex worker
    /// respawned into the name a Claude worker vacated (cas-5a5c). If we keyed the
    /// drop on the name alone, every message from that live worker would be
    /// silently discarded (marked processed with no delivery), which is exactly
    /// the bug that made Codex workers appear to "not communicate": the supervisor
    /// never saw their completion/blocker messages.
    ///
    /// So a source counts as dead only when its name is in `dead_workers` AND no
    /// currently-live worker owns that name. If a live worker holds the name, its
    /// messages must flow.
    pub(super) fn is_dead_worker_source(&self, source: &str) -> bool {
        Self::source_is_dead(&self.dead_workers, self.app.worker_names(), source)
    }

    /// Pure liveness rule behind [`Self::is_dead_worker_source`], split out so it
    /// is exhaustively unit-testable without constructing a full daemon (cas-5a5c).
    ///
    /// A source is dead iff its name is in the insert-only `dead` set AND no
    /// currently-`live` worker owns that name (name reuse — e.g. a Codex worker
    /// respawned into a retired Claude worker's name — must NOT be treated as dead).
    pub(super) fn source_is_dead(
        dead: &std::collections::HashSet<String>,
        live: &[String],
        source: &str,
    ) -> bool {
        dead.contains(source) && !live.iter().any(|w| w == source)
    }

    /// Detect idle-like messages that don't carry new information.
    ///
    /// The daemon rate-limits these (1 per 5 min per source) and silently
    /// marks the rest as processed, so any false positive here is a
    /// *dropped message*, not merely a noisy one.
    ///
    /// Matching rules (intentionally strict):
    ///   1. The message must be short (<= 300 chars). A long message with
    ///      "standing by" buried in it is almost certainly a real status
    ///      report, not an idle heartbeat.
    ///   2. The trimmed, lowercased message must **start with** one of the
    ///      stock idle phrases. Substring matches were dropping messages
    ///      like "Fix 1 for the WorkerIdle debounce race" or "the idle
    ///      detector emits …" — both of which contain the literal word
    ///      "idle" but are clearly not idle heartbeats.
    ///
    /// Previously this used unanchored substring matches including a bare
    /// `"idle"` and the phrase `"mcp tools unavailable"`, which produced
    /// false positives on legitimate status/debug messages. See cas-f9e8.
    pub(super) fn is_idle_message(text: &str) -> bool {
        const MAX_IDLE_LEN: usize = 300;

        // Stock idle heartbeats workers are instructed to send when they
        // have nothing to do. Must be lowercase and pre-trimmed for the
        // `starts_with` check below to be meaningful.
        const IDLE_PREFIXES: &[&str] = &[
            "standing by",
            "ready for task",
            "ready for tasks",
            "awaiting instructions",
            "awaiting task",
            "awaiting tasks",
            "waiting for work",
            "no task assigned",
            "no tasks assigned",
        ];

        if text.len() > MAX_IDLE_LEN {
            return false;
        }
        let lower = text.trim().to_lowercase();
        IDLE_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
    }

    /// cas-893c: whether `target` looks idle enough that a plain (non-
    /// cancelling) PTY nudge is safe right now.
    ///
    /// Deliberately independent of the director's `consecutive_idle_ticks`
    /// debounce (`director/events.rs`) — that machinery exists to avoid
    /// flooding the *supervisor* with repeated `WorkerIdle` notifications,
    /// and once a supervisor message lands during an idle streak it sets
    /// `idle_handled_by_supervisor`, which permanently short-circuits that
    /// debounce for the rest of the streak (see task notes on cas-893c).
    /// This is a different question — "is it safe to type into this pane
    /// right now" — answered fresh on every delivery attempt, using the same
    /// fresh-heartbeat + recent-activity signals the director uses
    /// (`FRESH_HEARTBEAT_SECS` / `RECENT_ACTIVITY_SECS`) so the two notions
    /// of "idle" in this codebase stay consistent without sharing mutable
    /// state.
    ///
    /// Conservative on missing data: an unknown agent (e.g. mid-spawn) is
    /// treated as NOT idle so delivery falls back to the plain inbox write
    /// rather than guessing.
    pub(super) fn worker_looks_idle(
        data: &crate::factory::director::DirectorData,
        target: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        let Some(agent) = data.agents.iter().find(|a| a.name == target) else {
            return false;
        };
        if agent.current_task.is_some() {
            return false;
        }
        Self::agent_signals_look_quiet(agent, now)
    }

    /// The freshness half of [`Self::worker_looks_idle`] (cas-f02b): heartbeat
    /// and activity signals only, with no task-ownership gate.
    ///
    /// Split out because task ownership means different things for the two
    /// roles. A WORKER holding an `InProgress` task is strong evidence it is
    /// mid-work, so `worker_looks_idle` keeps that gate. A SUPERVISOR normally
    /// owns its epic for the entire session — that is its steady state while it
    /// waits on worker events, not evidence of an in-flight turn. Gating the
    /// supervisor wake on `current_task.is_none()` would have silently disabled
    /// it for every session where the supervisor started its epic, which is the
    /// usual case.
    ///
    /// Takes the registry row itself (cas-1125): a recipient with no row has
    /// no signals to judge, and each caller says what that absence means.
    fn agent_signals_look_quiet(agent: &AgentSummary, now: chrono::DateTime<chrono::Utc>) -> bool {
        use crate::factory::director::{FRESH_HEARTBEAT_SECS, RECENT_ACTIVITY_SECS};

        let has_fresh_heartbeat = agent
            .last_heartbeat
            .map(|hb| {
                let age_secs = (now - hb).num_seconds();
                age_secs >= 0 && age_secs < FRESH_HEARTBEAT_SECS
            })
            .unwrap_or(false);
        let has_recent_activity = agent
            .latest_activity
            .as_ref()
            .map(|(_, ts)| {
                let age_secs = (now - *ts).num_seconds();
                age_secs >= 0 && age_secs < RECENT_ACTIVITY_SECS
            })
            .unwrap_or(false);
        !(has_fresh_heartbeat && has_recent_activity)
    }

    pub(super) fn target_looks_like_idle_worker(
        data: &crate::factory::director::DirectorData,
        pane_target: &str,
        supervisor_name: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        pane_target != supervisor_name && Self::worker_looks_idle(data, pane_target, now)
    }

    /// Only authenticated directed messages and CAS action envelopes can wake
    /// a supervisor. Quiet acknowledgements/copies do not. QueueSelect debounces
    /// and caps directed messages; the existing pane gate protects busy turns,
    /// composers and drafts. A wake row remains pending until a handoff succeeds.
    /// cas-94a0: on standby only the operator and CAS lifecycle events wake the
    /// supervisor pane. Everything else stays queued in its inbox until resume.
    pub(super) fn standby_denies(&self, sender: &WakeSender, source: &str, prompt: &str) -> bool {
        crate::factory_standby::active(self.app.cas_dir(), &self.session_name)
            && Self::standby_wake_denied(sender, self.app.supervisor_name(), source, prompt)
    }

    /// The standby rule alone: every row except the operator's and CAS lifecycle events.
    fn standby_wake_denied(sender: &WakeSender, supervisor_name: &str, source: &str, prompt: &str) -> bool {
        !matches!(
            Self::supervisor_wake_class(sender, supervisor_name, source, prompt),
            Some(SupervisorWakeClass::Operator | SupervisorWakeClass::Lifecycle | SupervisorWakeClass::LifecycleProgress)
        )
    }

    pub(super) fn row_is_supervisor_wake(
        sender: &WakeSender,
        supervisor_name: &str,
        source: &str,
        prompt: &str,
    ) -> bool {
        Self::supervisor_wake_class(sender, supervisor_name, source, prompt)
            .is_some_and(SupervisorWakeClass::wakes_idle)
    }

    /// Classification is based on the immutable authenticated origin, never
    /// a caller's source label. Sender-selected quiet metadata can only remove
    /// wake eligibility; it cannot create authority or a typed action class.
    pub fn supervisor_wake_class(
        sender: &WakeSender,
        supervisor_name: &str,
        source: &str,
        prompt: &str,
    ) -> Option<SupervisorWakeClass> {
        // cas-bf20: checked before the acknowledgement filter because the
        // operator's "ok" is usually an approval, not a receipt.
        if *sender == WakeSender::Operator { return Some(SupervisorWakeClass::Operator); }
        if crate::supervisor_message_wakes::quiet(prompt) || mcp().parse_peer_copy(prompt).is_some() { return None; }
        match sender {
            // cas-f02b / cas-3dcb: a lifecycle transition, worker death, spawn
            // failure, CI red or worker-attention relay parks a lane behind
            // supervisor action. Unchanged in substance — but the authority is
            // now that CAS wrote the row, not that the row says so.
            WakeSender::Daemon => {
                if crate::cloud::peer_mailbox::train_parks::ready_wake(source, prompt) {
                    return Some(SupervisorWakeClass::Lifecycle);
                }
                if source == super::super::teams::DIRECTOR_AGENT_NAME
                    && super::super::delivery::parse_director_prompt(supervisor_name, prompt).is_some()
                {
                    return Some(SupervisorWakeClass::Director);
                }
                if super::super::delivery::parse_merge_ready_prompt(supervisor_name, prompt).is_some() {
                    return Some(SupervisorWakeClass::MergeRequest);
                }
                // cas-8725: the verification-dispatch handoff is composed and
                // enqueued by the close path itself, so it carries its own
                // envelope and its own source (`verification-dispatch:<id>`)
                // rather than borrowing the `lifecycle-wake:` marker it is not
                // a lifecycle transition of. Checked first, and on its envelope
                // alone: the source string is corroboration for the lifecycle
                // class, never authority for this one.
                if crate::prompt_revalidation::parse_verification_dispatch_envelope(prompt)
                    .is_some()
                {
                    return Some(SupervisorWakeClass::VerificationDispatch);
                }
                if super::super::violet_activity::parse_violet_activity_envelope(prompt).is_some() {
                    return Some(SupervisorWakeClass::SlackActivity);
                }
                // cas-f9c7: the peer mailbox puller writes this envelope; the
                // cloud stamped the sender from its agent registry.
                if let Some(peer) = crate::cloud::peer_mailbox::parse_envelope(prompt) {
                    // cas-1f25: receiving Cloud mail establishes identity, not
                    // action intent. Do not let an FYI borrow a daemon wake
                    // class by quoting an unrelated envelope in its body.
                    return peer.wakes_idle().then_some(SupervisorWakeClass::CloudPeerSupervisor);
                }
                if source.starts_with("supervisor-notice:")
                    && crate::supervisor_notices::is_action_envelope(prompt)
                {
                    return Some(SupervisorWakeClass::Blocker);
                }
                // cas-619f: CAS itself escalates a delivery whose independent
                // QA was rejected `qa.max_rounds` times with a blocker
                // envelope. Daemon-stamped, so the envelope is CAS's own.
                if crate::prompt_revalidation::parse_blocker_envelope(prompt).is_some() {
                    return Some(SupervisorWakeClass::Blocker);
                }
                // cas-835e: a reminder the daemon fired. The authority is the
                // daemon stamp, which no request field can set; the
                // `Reminder #<id>:` opening is the delivery fire_reminder
                // renders, read from the start of the row so a reminder quoted
                // inside other text is not one.
                if cas_store::parse_reminder_delivery_id(prompt).is_some() {
                    return Some(SupervisorWakeClass::Reminder);
                }
                if source == SUPERVISOR_STARTUP_SOURCE {
                    return Some(SupervisorWakeClass::Startup);
                }
                if source.starts_with(mcp().lifecycle_source_prefix())
                    && let Some(event) = cas_types::parse_lifecycle_envelope(prompt)
                    && matches!(event.transition.as_deref(), Some("task_started" | "task_closed"))
                {
                    return Some(SupervisorWakeClass::LifecycleProgress);
                }
                (mcp().is_lifecycle_wake_source(source)
                    && crate::prompt_revalidation::is_supervisor_wake_envelope(prompt))
                .then_some(SupervisorWakeClass::Lifecycle)
            }
            WakeSender::Registered { role, name } => match role {
                // cas-15f2: two supervisors sharing a clone have no other
                // channel to each other. Preserved, but the bypass it shipped
                // with is closed: eligibility now requires that the SENDER was
                // authenticated as a supervisor, where before it only required
                // that the caller-settable `source` spelled a registered
                // supervisor's name.
                //
                // Stated plainly, because it is the one class with no envelope
                // requirement: an authenticated peer supervisor can wake this
                // pane with arbitrary text. That is deliberate — there is no
                // CAS-emitted supervisor-to-supervisor envelope to corroborate
                // against, and the alternative is the polling-only silence
                // cas-15f2 exists to end. The trust placed in the class is the
                // registry's Supervisor role, which a client cannot grant
                // itself.
                cas_types::AgentRole::Supervisor => {
                    // Nothing wakes a pane with its own echo. Checked against
                    // the registry name, which is the authoritative one.
                    (!name.eq_ignore_ascii_case(supervisor_name))
                        .then_some(SupervisorWakeClass::PeerSupervisor)
                }
                // cas-d9a8: the case this task exists for. A worker's merge
                // request is the message whose entire purpose is to unblock
                // the supervisor, and it is the one piece of ordinary worker
                // traffic CAS itself frames: `merge_request=true` makes CAS
                // attach `<cas-merge-request>{…}</cas-merge-request>`
                // (prompt_revalidation::attach_merge_request_envelope). Free
                // text stays inbox-only, so cas-dab2's stolen-typing symptom
                // cannot return through ordinary chatter.
                //
                // cas-8725 widens the allowance to the two other rows a lane
                // cannot make progress without, on the same terms and not one
                // inch further: each is a CAS-ATTACHED envelope, so the words
                // "BLOCKER" or "dispatch 42" typed into an ordinary message
                // still stay inbox-only. Measured cost of not having them: a
                // dispatch-id handoff sat unread for the whole time it blocked
                // a close, and blockers were found by polling.
                _ => {
                    if matches!(role, cas_types::AgentRole::Worker)
                        && crate::prompt_revalidation::parse_worker_action_envelope(prompt)
                            .is_some_and(|envelope| envelope.worker.eq_ignore_ascii_case(name))
                    {
                        Some(SupervisorWakeClass::WorkerAction)
                    } else if crate::prompt_revalidation::parse_merge_request_envelope(prompt)
                        .is_some()
                    {
                        Some(SupervisorWakeClass::MergeRequest)
                    } else if crate::prompt_revalidation::parse_blocker_envelope(prompt).is_some() {
                        Some(SupervisorWakeClass::Blocker)
                    } else if crate::prompt_revalidation::parse_verification_dispatch_envelope(
                        prompt,
                    )
                    .is_some()
                    {
                        // Emitted Daemon-stamped today; accepted from the
                        // worker's own registered origin too, so a handoff
                        // written inside the worker's MCP session is not
                        // silently demoted to inbox-only.
                        Some(SupervisorWakeClass::VerificationDispatch)
                    } else if matches!(role, cas_types::AgentRole::Worker | cas_types::AgentRole::Director) {
                        Some(SupervisorWakeClass::DirectedMessage)
                    } else { None }
                }
            },
            // cas-bf20: returned before the acknowledgement filter above.
            WakeSender::Operator => Some(SupervisorWakeClass::Operator),
            // An unstamped, explicitly-unattributed or no-longer-resolvable
            // sender never wakes, whatever the payload says.
            WakeSender::Unstamped | WakeSender::Unattributed | WakeSender::Unresolvable => None,
        }
    }

    /// Resolve a row's stamped origin into the value the wake gate reasons
    /// about (cas-d9a8).
    ///
    /// The registry lookup is by AGENT ID, not by name: the id is what CAS
    /// stamped, and resolving a name would reintroduce exactly the
    /// spoof-by-naming the stamp exists to remove.
    pub(super) fn wake_sender_for(&self, origin: Option<&cas_store::QueueOrigin>) -> WakeSender {
        let resolved = match origin {
            Some(cas_store::QueueOrigin::RegisteredAgent { agent_id }) => self
                .queue_jobs
                .prompt_preparation
                .agents()
                .iter()
                .find(|agent| agent.id == *agent_id),
            _ => None,
        };
        Self::wake_sender_from_origin(origin, resolved)
    }

    /// Pure classification half of [`Self::wake_sender_for`] (cas-d9a8).
    ///
    /// Split out so acceptance tests drive THIS mapping rather than a
    /// hand-rolled copy — the mistake cas-15f2 made, where the peer-wake rule
    /// was unit-tested with the flag passed in by hand and stayed green for
    /// the entire time production could never resolve it to true.
    ///
    /// `resolved` is the registry row for the stamped agent id, looked up by
    /// the caller. `Some(RegisteredAgent)` with `resolved = None` means the
    /// stamp names an agent that is no longer registered.
    pub fn wake_sender_from_origin(
        origin: Option<&cas_store::QueueOrigin>,
        resolved: Option<&cas_types::Agent>,
    ) -> WakeSender {
        match origin {
            None => WakeSender::Unstamped,
            Some(cas_store::QueueOrigin::Unattributed) => WakeSender::Unattributed,
            // cas-bf20: the hub stamps PairedDevice only for a verified
            // device session (cas-e8df), so it carries the operator's wake.
            Some(cas_store::QueueOrigin::PairedDevice { .. }) => WakeSender::Operator,
            Some(cas_store::QueueOrigin::Daemon) => WakeSender::Daemon,
            Some(cas_store::QueueOrigin::RegisteredAgent { .. }) => match resolved {
                Some(agent) => WakeSender::Registered {
                    role: agent.role,
                    name: agent.name.clone(),
                },
                None => WakeSender::Unresolvable,
            },
        }
    }

    fn supervisor_wake_is_eligible(
        data: &crate::factory::director::DirectorData,
        pane_target: &str,
        supervisor_name: &str,
        sender: &WakeSender,
        source: &str,
        prompt: &str,
        pane: PaneWakeState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        Self::supervisor_wake_decision(
            data,
            pane_target,
            supervisor_name,
            sender,
            source,
            prompt,
            pane,
            now,
        )
        .allowed
    }

    /// Reasoned form of [`Self::supervisor_wake_is_eligible`] (cas-9e81).
    ///
    /// Exported (cas-5087) so acceptance tests and diagnostics assert THIS
    /// gate rather than a hand-rolled copy of its rules. cas-15f2's wake
    /// allowance was unit-tested with `source_is_supervisor` passed in by
    /// hand, and stayed green for the whole time the production path could
    /// never resolve that flag to true — a copy of a gate proves nothing about
    /// the gate. Pure over its arguments: it reads no global state.
    pub fn supervisor_wake_decision(
        data: &crate::factory::director::DirectorData,
        pane_target: &str,
        supervisor_name: &str,
        sender: &WakeSender,
        source: &str,
        prompt: &str,
        pane: PaneWakeState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> WakeDecision {
        if pane_target != supervisor_name {
            return WakeDecision::not_applicable("not the supervisor pane");
        }
        // cas-d9a8: WHO wrote the row (server-stamped) and WHAT it carries (a
        // CAS-emitted envelope). `prompt_queue.source` is not consulted; it is
        // caller-settable via `cas factory message --from …` and bridge
        // POST /message, and turning a PTY write on it is what let a row that
        // merely NAMED a registered supervisor walk past cas-3dcb's
        // corroboration entirely.
        let Some(class) = Self::supervisor_wake_class(sender, supervisor_name, source, prompt)
        else {
            // cas-dab2: ordinary supervisor traffic stays inbox-only by
            // design. Say so, so it is not mistaken for a gate failure.
            return WakeDecision::not_applicable(match sender {
                WakeSender::Unstamped => {
                    "row carries no server-stamped sender, so it cannot wake a pane (cas-d9a8)"
                }
                WakeSender::Unattributed => {
                    "sender could not be authenticated by the route that queued this row (cas-d9a8)"
                }
                WakeSender::Unresolvable => {
                    "stamped sender no longer resolves to a registered agent (cas-d9a8)"
                }
                WakeSender::Daemon | WakeSender::Registered { .. } | WakeSender::Operator => {
                    "supervisor rows wake the pane only for lifecycle, peer-supervisor, merge-request, worker action, blocker, verification-dispatch, Slack-activity or fired-reminder envelopes (cas-dab2, cas-d9a8, cas-48e5, cas-8725, cas-e753, cas-835e)"
                }
            });
        };
        // From here the row IS a wake signal from an established sender, so
        // every remaining refusal is policy or pane state — the class an
        // operator should actually look at.
        if class == SupervisorWakeClass::Startup {
            return Self::startup_brief_wake(pane);
        }
        // Verified human text is terminal input, including while the harness
        // is working. Its own input queue handles mid-turn submission. Only
        // an unsubmitted human draft or an unfinished input boundary holds it.
        if matches!(class, SupervisorWakeClass::Operator | SupervisorWakeClass::LifecycleProgress) {
            if let Some(reason) = pane.pane_typing_veto() {
                return WakeDecision::deny(reason);
            }
            return WakeDecision::allow(match class {
                SupervisorWakeClass::Operator => "verified Commander text enters the supervisor's harness input",
                _ => "task progress enters the supervisor's harness input without interrupting the turn",
            });
        }
        if let Some(reason) = pane.veto_for_idle_recipient() {
            return WakeDecision::deny(reason);
        }
        let Some(agent) = data.agents.iter().find(|agent| agent.name == pane_target) else {
            return Self::unlisted_supervisor_wake(pane);
        };
        // cas-f265: a completed checkpoint and continuing heartbeats can
        // outlive the supervisor's turn. A fired reminder uses the pane/tool
        // veto above to judge current work; historical activity must not
        // postpone it. Other wake classes stay gated.
        if class != SupervisorWakeClass::Reminder && !Self::agent_signals_look_quiet(agent, now) {
            return WakeDecision::deny("supervisor heartbeat and activity both look live");
        }
        WakeDecision::allow(match class {
            SupervisorWakeClass::Lifecycle => {
                "supervisor pane is quiet and the row is a lifecycle wake from CAS"
            }
            SupervisorWakeClass::LifecycleProgress => unreachable!(),
            SupervisorWakeClass::DirectedMessage => "supervisor pane is quiet and the row is an authenticated directed message",
            SupervisorWakeClass::PeerSupervisor => {
                "supervisor pane is quiet and the row is from an authenticated peer supervisor"
            }
            SupervisorWakeClass::CloudPeerSupervisor => {
                "supervisor pane is quiet and the row is a peer supervisor's message relayed by the Cassy Cloud peer mailbox"
            }
            SupervisorWakeClass::MergeRequest => {
                "supervisor pane is quiet and the row is a registered worker's merge request"
            }
            SupervisorWakeClass::WorkerAction => {
                "supervisor pane is quiet and the row is a registered worker's typed status or ready action"
            }
            SupervisorWakeClass::Blocker => {
                "supervisor pane is quiet and the row is a registered worker's blocker escalation"
            }
            SupervisorWakeClass::VerificationDispatch => {
                "supervisor pane is quiet and the row is a CAS verification-dispatch handoff"
            }
            SupervisorWakeClass::SlackActivity => {
                "supervisor pane is quiet and the row is CAS-relayed Slack activity for this project"
            }
            SupervisorWakeClass::Reminder => {
                "supervisor pane is quiet and the row is a reminder the daemon fired"
            }
            SupervisorWakeClass::Startup => "startup brief for a newly launched supervisor",
            SupervisorWakeClass::Director => "supervisor pane is quiet and the row is a daemon director prompt",
            SupervisorWakeClass::Operator => {
                "supervisor pane is quiet and the row is the operator's verified Commander message"
            }
        })
    }

    /// cas-1125: the supervisor has no row in the director snapshot, so there
    /// is no heartbeat to call live. The snapshot drops a stale row unless its
    /// registered PID is provably running, which it never is off Linux, so a
    /// stale supervisor whose harness still runs looks the same here as one
    /// that exited or never registered. The transcript tells them apart: it is
    /// read only through an active or stale registration, so a read transcript
    /// with no call in flight is a registered session with no fresh heartbeat,
    /// the same quiet verdict a listed stale row gets. The caller has already
    /// applied the typing, tool-call and settle vetoes. Without that evidence
    /// the row stays queued under a reason that names the missing row.
    fn unlisted_supervisor_wake(pane: PaneWakeState) -> WakeDecision {
        if pane.tool_call == ToolCallEvidence::Idle {
            WakeDecision::allow(
                "supervisor has no live agent-registry row, but its registered session's transcript shows no call in flight and its pane has settled",
            )
        } else {
            WakeDecision::deny(
                "supervisor has no live agent-registry row (stale, exited or not registered) and no transcript shows its harness idle",
            )
        }
    }

    /// Whether this delivery should also PTY-nudge the recipient's pane
    /// (cas-893c for workers, cas-f02b for the supervisor wake).
    ///
    /// One seam so the two rules cannot drift: a worker target keeps the
    /// original cas-893c behavior byte-for-byte, and a supervisor target is
    /// eligible only under [`Self::supervisor_wake_is_eligible`].
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn delivery_should_nudge_pane(
        data: &crate::factory::director::DirectorData,
        pane_target: &str,
        supervisor_name: &str,
        sender: &WakeSender,
        source: &str,
        prompt: &str,
        pane: PaneWakeState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        Self::delivery_wake_decision(
            data,
            pane_target,
            supervisor_name,
            sender,
            source,
            prompt,
            pane,
            now,
        )
        .allowed
    }

    /// Reasoned form of [`Self::delivery_should_nudge_pane`] (cas-9e81) — the
    /// decision the delivery path actually records.
    pub(super) fn delivery_wake_decision(
        data: &crate::factory::director::DirectorData,
        pane_target: &str,
        supervisor_name: &str,
        sender: &WakeSender,
        source: &str,
        prompt: &str,
        pane: PaneWakeState,
        now: chrono::DateTime<chrono::Utc>,
    ) -> WakeDecision {
        if pane_target == supervisor_name {
            return Self::supervisor_wake_decision(
                data,
                pane_target,
                supervisor_name,
                sender,
                source,
                prompt,
                pane,
                now,
            );
        }
        // cas-45c4 (GH #102): the registry's idle judgement is not a turn
        // signal, so failing it must not end the enquiry.
        //
        // Traced from the live incident (prompt_queue row 6744): the recipient
        // had NO in-progress task — its own task had been parked
        // `awaiting_merge` almost three minutes earlier — and it was doing
        // nothing at all. What vetoed the nudge was `agent_signals_look_quiet`:
        // an AUTOMATED `worker_git_commit` checkpoint 112 seconds before
        // delivery still counted as "recent activity" (window: 120s), and the
        // heartbeat is stamped by the daemon from process liveness. Two signals
        // that track neither turns nor work therefore agreed the worker was
        // busy, and the message sat in a file until the worker next spoke for
        // its own reasons.
        //
        // So when the registry says "active", ask the pane and the transcript
        // instead — evidence that does track turns.
        if Self::target_looks_like_idle_worker(data, pane_target, supervisor_name, now) {
            return match pane.veto_for_idle_recipient() {
                Some(reason) => WakeDecision::deny(reason),
                None => WakeDecision::allow("recipient is idle and its pane has settled"),
            };
        }
        Self::active_looking_recipient_decision(data, pane_target, supervisor_name, pane)
    }

    /// cas-45c4: a recipient the agent registry currently calls active, but
    /// which the pane and its transcript agree is parked at its prompt.
    ///
    /// Applies to any known worker — NOT only to one holding a task. The
    /// registry's "active" verdict comes from heartbeat freshness (daemon
    /// process liveness) and a global recent-activity window that automated
    /// events like checkpoint commits land in, so it fires for workers doing
    /// nothing whatsoever.
    fn active_looking_recipient_is_parked(
        data: &crate::factory::director::DirectorData,
        pane_target: &str,
        supervisor_name: &str,
        pane: PaneWakeState,
    ) -> bool {
        Self::active_looking_recipient_decision(data, pane_target, supervisor_name, pane).allowed
    }

    /// Reasoned form of [`Self::active_looking_recipient_is_parked`] (cas-9e81).
    fn active_looking_recipient_decision(
        data: &crate::factory::director::DirectorData,
        pane_target: &str,
        supervisor_name: &str,
        pane: PaneWakeState,
    ) -> WakeDecision {
        if pane_target == supervisor_name {
            return WakeDecision::deny("supervisor pane is not an active-worker wake candidate");
        }
        // Unknown agents (mid-spawn) are not wake candidates: absence of a
        // registry row is not evidence the pane is parked.
        if !data.agents.iter().any(|a| a.name == pane_target) {
            return WakeDecision::deny("recipient has no agent-registry row (mid-spawn?)");
        }
        match pane.veto_for_active_looking_recipient() {
            Some(reason) => WakeDecision::deny(reason),
            None => {
                WakeDecision::allow("recipient looks active but its pane is parked at a prompt")
            }
        }
    }

    /// cas-f84d (GH #1023 finding 8): may a decision from this factory's own
    /// supervisor wake a worker that is durably waiting on it? `None` means
    /// the row is not in this class, and the ordinary worker policy
    /// ([`Self::delivery_wake_decision`]) decides as before.
    ///
    /// In the class only when every part holds:
    /// - WHO: the server-stamped sender resolves to a registered Supervisor
    ///   whose registry name is this factory's supervisor. An unstamped,
    ///   unattributed or deregistered sender, a worker, and a supervisor of
    ///   another session never qualify; nothing the sender typed is read.
    /// - WHOM: a worker, not the supervisor pane.
    /// - STATE: [`WorkerWaitState`] says the worker is parked: its transcript
    ///   shows the turn ended, or it holds a `blocked` task.
    ///
    /// Inside the class, pane silence is no longer required when the
    /// transcript shows the turn ended, because a parked harness repaints its
    /// pane and the silence bar was what kept declining these wakes. The hard
    /// vetoes stay: an operator draft, a pane not ready for injection, or a
    /// tool call in flight (an approval dialog the submit CR would answer).
    /// A `blocked` task without transcript evidence is held to the short
    /// idle-recipient settle instead of the 45-second bar.
    pub fn supervisor_decision_wake(
        pane_target: &str,
        supervisor_name: &str,
        sender: &WakeSender,
        wait: WorkerWaitState,
        pane: PaneWakeState,
    ) -> Option<WakeDecision> {
        if pane_target == supervisor_name || !wait.is_waiting() {
            return None;
        }
        let WakeSender::Registered {
            role: cas_types::AgentRole::Supervisor,
            name,
        } = sender
        else {
            return None;
        };
        if !name.eq_ignore_ascii_case(supervisor_name) {
            return None;
        }
        if let Some(veto) = Self::parked_worker_veto(pane) {
            return Some(veto);
        }
        if wait.harness_waiting_for_input {
            return Some(WakeDecision::allow(
                "supervisor decision to a worker whose turn has ended (waiting for input)",
            ));
        }
        Some(match pane.silence_veto(SILENCE_FOR_IDLE_RECIPIENT_WAKE) {
            Some(reason) => WakeDecision::deny(reason),
            None => WakeDecision::allow("supervisor decision to a worker holding a blocked task"),
        })
    }

    /// cas-901f: a reminder the daemon fired for a worker is that worker's
    /// own request to be woken. Once its harness waits for input, pane
    /// silence is not required: a parked harness repaints its pane, and the
    /// 45-second silence bar kept these wakes declined until an unrelated
    /// turn surfaced the row. `None` keeps the ordinary policy.
    pub fn self_reminder_wake(
        pane_target: &str,
        supervisor_name: &str,
        wait: WorkerWaitState,
        pane: PaneWakeState,
    ) -> Option<WakeDecision> {
        if pane_target == supervisor_name || !wait.harness_waiting_for_input {
            return None;
        }
        Some(Self::parked_worker_veto(pane).unwrap_or_else(|| {
            WakeDecision::allow("fired self-reminder to a worker whose turn has ended (waiting for input)")
        }))
    }

    /// cas-c0d0 (GH #1246): the supervisor's own fired reminder, once its
    /// transcript records that the last turn ended. A Claude supervisor with a
    /// running background task repaints its pane, so the 2-second silence bar
    /// held these wakes until an unrelated turn started (98.5 s in the live
    /// cas-ca26 probe). The typing, readiness and tool-call vetoes stay. Without that
    /// transcript evidence the ordinary policy decides. cas-e6d7: that
    /// evidence is a turn end seen after the last turn start; a read tail with
    /// no turn record (a turn longer than the read window) does not count.
    /// cas-73f7: the same evidence now decides every supervisor wake row.
    pub fn supervisor_self_reminder_wake(
        pane_target: &str,
        supervisor_name: &str,
        turn_completed: bool,
        pane: PaneWakeState,
    ) -> Option<WakeDecision> {
        if pane_target != supervisor_name || !turn_completed {
            return None;
        }
        Some(Self::parked_worker_veto(pane).unwrap_or_else(|| {
            WakeDecision::allow("supervisor transcript shows its turn ended; pane repaint is not work")
        }))
    }

    /// cas-cd3f: the startup brief begins a supervisor's first turn. A
    /// just-launched harness has a fresh heartbeat and repaints while it
    /// loads, so the quiet-pane bar would hold the brief until the operator
    /// typed. Until a transcript exists there is no turn to protect; after the
    /// operator has taken one, the brief waits for the ordinary short settle.
    /// The typing, readiness and tool-call vetoes stay.
    fn startup_brief_wake(pane: PaneWakeState) -> WakeDecision {
        if let Some(veto) = Self::parked_worker_veto(pane) {
            return veto;
        }
        if pane.tool_call == ToolCallEvidence::Unknown {
            return WakeDecision::allow("startup brief to a supervisor that has not taken a turn");
        }
        match pane.silence_veto(SILENCE_FOR_IDLE_RECIPIENT_WAKE) {
            Some(reason) => WakeDecision::deny(reason),
            None => WakeDecision::allow("startup brief to a supervisor whose pane has settled"),
        }
    }

    /// The hard vetoes for waking a parked worker: an operator draft, a pane
    /// not ready for injection, or a tool call the submit CR would answer.
    fn parked_worker_veto(pane: PaneWakeState) -> Option<WakeDecision> {
        if let Some(reason) = pane.pane_typing_veto() {
            return Some(WakeDecision::deny(reason));
        }
        (pane.tool_call == ToolCallEvidence::InFlight)
            .then(|| WakeDecision::deny("recipient has a tool call in flight"))
    }

    /// The durable wait evidence for [`Self::supervisor_decision_wake`], read
    /// only for rows from this factory's own supervisor, so no other traffic
    /// pays for the transcript and task reads.
    pub(super) fn worker_wait_state_for(&self, sender: &WakeSender, worker: &str) -> Option<WorkerWaitState> {
        let WakeSender::Registered {
            role: cas_types::AgentRole::Supervisor,
            name,
        } = sender
        else {
            return None;
        };
        if !name.eq_ignore_ascii_case(self.app.supervisor_name()) {
            return None;
        }
        self.queue_jobs
            .prompt_preparation
            .recipient(worker)
            .map(|inputs| inputs.wait)
    }

    /// Minimum settle floor between an urgent turn-break (Esc) and the
    /// follow-up inject (cas-c931 / cas-4208).
    ///
    /// This used to be treated as the *entire* wait — this function snapshot-
    /// logged `bytes_received` and then returned a flat constant that ignored
    /// it, so nothing ever detected whether the child had actually finished
    /// cancelling the turn before the daemon typed into it. A live repro
    /// against a real `codex` binary (task cas-4208 notes) proved that gap is
    /// real: Codex's TUI shows a transitional "Conversation interrupted"
    /// banner after Esc, and typing (especially the trailing submit CR) while
    /// that transition is still in flight gets silently swallowed, leaving
    /// the correction stuck as an unsent draft — every later message just
    /// types more text into the same stuck draft instead of delivering,
    /// matching the reported "turn_aborted then permanent silence" symptom.
    ///
    /// The real fix — actively polling `Mux::pane_bytes_received` for
    /// genuine output quiescence instead of guessing a constant — now lives
    /// in `Mux::interrupt_and_inject` (Codex only; Claude/Grok keep this flat
    /// floor verbatim per the cas-4208 control-group evidence that a flat
    /// sleep already works fine for them). This function's job has therefore
    /// narrowed to just returning that floor.
    ///
    /// 1200ms remains the starting value for CC's turn-cancel latency. We do
    /// NOT vary it per CLI here: `Pane::inject_prompt`'s Codex-vs-Claude split
    /// is an *input-buffer* settle, a different quantity from *turn-cancel*
    /// latency, so inferring a Codex-specific floor delta would be
    /// unvalidated — Codex's extra safety margin instead comes from the
    /// quiescence poll, not a bigger flat number.
    pub(in super::super) fn urgent_settle_duration(&self, pane_target: &str) -> std::time::Duration {
        let bytes_before = self.app.mux.pane_bytes_received(pane_target).unwrap_or(0);
        tracing::debug!(
            target: "cas::coordination",
            stage = "urgent_settle",
            target_agent = %pane_target,
            bytes_before,
            "urgent interrupt settle snapshot (diagnostic only — actual gating is Mux::interrupt_and_inject's quiescence poll)"
        );
        // 1200ms: comfortably above CC's turn-cancel latency while staying well
        // under the daemon's prompt poll interval so delivery stays prompt.
        std::time::Duration::from_millis(1200)
    }

    /// Sample the supervisor pane's safety state for a wake decision (cas-f02b).
    ///
    /// Output quiescence is judged against the previous sample: if the pane has
    /// emitted no bytes since the last time a wake was evaluated, it is not
    /// mid-render. The first evaluation for a pane has no baseline and is
    /// treated as NOT quiescent — the row stays pending and the next tick,
    /// which does have a baseline, decides. Skipping is cheap now that a
    /// skipped wake is retried instead of dropped.
    /// Advance every pane's quiet-tick streak exactly once per queue poll
    /// (cas-45c4 / GH #102).
    ///
    /// Sampling must be driven by the CLOCK, not by traffic. Sampling inside
    /// the delivery decision would make `quiet_ticks` count "consecutive
    /// messages to this pane", so a pane parked silently for an hour would
    /// still read as `0` when its first message arrived and could never be
    /// woken by it — the counter would not mean what its name says, and the
    /// fix would only work for the second and later messages.
    ///
    /// Cheap: two atomic-ish reads per pane per poll, no I/O.
    pub(super) fn refresh_pane_quiet_samples(&mut self) {
        let now = std::time::Instant::now();
        let panes: Vec<String> = self
            .app
            .mux
            .pane_ids()
            .into_iter()
            .map(str::to_string)
            .collect();
        for pane in panes {
            let Some(bytes) = self.app.mux.pane_bytes_received(&pane) else {
                continue;
            };
            match self.last_pane_output_bytes.get(&pane).copied() {
                // Output since the previous poll — the silence clock restarts.
                Some(previous) if previous != bytes => {
                    self.pane_silent_since.insert(pane.clone(), now);
                }
                // First observation: start the clock now rather than claiming
                // silence we did not witness.
                None => {
                    self.pane_silent_since.insert(pane.clone(), now);
                }
                _ => {}
            }
            self.last_pane_output_bytes.insert(pane, bytes);
        }
    }

    /// Setup and approval pages can outlive the startup grace. Claude's chooser
    /// is not a composer: require its ruled input. Codex can queue operator
    /// text mid-tool; other harnesses retain their tool-call veto. Inspect the live
    /// screen even when a viewer is scrolled into history.
    pub(super) fn native_input_ready(&self, pane_id: &str) -> bool {
        let cli = self.app.harness_for(pane_id);
        let Some(pane) = self.app.mux.get(pane_id) else { return false };
        let rows: Vec<_> = (0..pane.rows())
            .map(|row| pane.dump_live_row(row).unwrap_or_default())
            .collect();
        if cli != cas_mux::SupervisorCli::Claude {
            // cas-aa152: verified operator input can steer a running Codex
            // turn. Native confirmation footers below still protect approvals;
            // harnesses without that mid-tool input contract keep the veto.
            if cli != cas_mux::SupervisorCli::Codex
                && self.prepared_tool_call_evidence(pane_id) == ToolCallEvidence::InFlight {
                return false;
            }
            // Native dialog footers are complete rows below the composer.
            // Assistant prose above that row cannot hold the next send.
            let composer = rows.iter().rposition(|row| matches!(row.trim(), ">" | "›" | "❯"));
            let footer_rows = &rows[composer.map_or(0, |input| input + 1)..];
            return !footer_rows.iter().any(|row| matches!(row.trim().to_ascii_lowercase().as_str(),
                "enter to confirm · esc to cancel"
                | "press enter to confirm or esc to cancel"
                | "press enter to continue"));
        }
        let Some(input) = rows.iter().rposition(|row| row.trim_start().starts_with('❯')) else {
            return false;
        };
        input > 0 && input + 1 < rows.len()
            && rows[input - 1].contains("───")
            && rows[input + 1].trim_start().starts_with("───")
    }

    /// cas-73f7 / cas-922d: the one in-flight hold check for urgent rows,
    /// single-target and broadcast alike. `None`: no call in flight.
    pub(super) fn urgent_tool_call_hold(
        &self,
        queued: &cas_store::QueuedPrompt,
        pane: &str,
    ) -> Option<UrgentToolCallHold> {
        (queued.urgent && self.prepared_tool_call_evidence(pane) == ToolCallEvidence::InFlight).then(|| {
            if chrono::Utc::now() - queued.created_at
                < chrono::Duration::from_std(URGENT_TOOL_CALL_HOLD).unwrap()
            {
                UrgentToolCallHold::Wait
            } else {
                UrgentToolCallHold::Interrupt
            }
        })
    }

    /// A Codex worker whose Cassy MCP server has not listed its tools yet (GH #2128).
    /// The supervisor, broadcasts and other harnesses are unaffected.
    pub(super) fn worker_awaits_cassy_tools(&self, pane: &str) -> bool {
        self.app.mux.get(pane).is_some_and(|pane| {
            matches!(pane.kind(), cas_mux::PaneKind::Worker) && pane.harness() == cas_mux::SupervisorCli::Codex
        }) && !crate::factory_tools_ready::tools_listed(self.app.cas_dir(), &self.session_name, pane, cas_runtime::process_liveness::pid_alive)
    }

    /// Combine off-loop transcript inputs with the pane's current vetoes.
    pub(super) fn prepared_pane_wake_state(&self, pane: &str) -> PaneWakeState {
        PaneWakeState {
            composer_dirty: self.app.mux.pane_composer_dirty(pane),
            ready_for_injection: self.app.mux.pane_ready_for_injection(pane),
            silent_for: self
                .pane_silent_since
                .get(pane)
                .map(|since| since.elapsed()),
            tool_call: self.prepared_tool_call_evidence(pane),
        }
    }

    pub(super) fn prepared_tool_call_evidence(&self, pane: &str) -> ToolCallEvidence {
        self.queue_jobs
            .prompt_preparation
            .recipient(pane)
            .map(|inputs| inputs.tool_call)
            .unwrap_or(ToolCallEvidence::Unknown)
    }

    pub(super) fn prepared_turn_completion_after(
        &self,
        pane: &str,
        after: chrono::DateTime<chrono::Utc>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        self.queue_jobs
            .prompt_preparation
            .recipient(pane)?
            .latest
            .completion
            .as_ref()
            .filter(|completion| completion.at > after)
            .map(|completion| completion.at)
    }

    pub(super) fn prepared_turn_completed(&self, pane: &str) -> bool {
        self.queue_jobs
            .prompt_preparation
            .recipient(pane)
            .is_some_and(|inputs| inputs.turn_completed())
    }

    pub(super) fn prepared_mid_turn(&self, pane: &str) -> Option<bool> {
        self.queue_jobs
            .prompt_preparation
            .recipient(pane)?
            .mid_turn()
    }

    pub(super) fn prepared_wake_evidence(&self, pane: &str) -> RecipientWakeEvidence {
        self.queue_jobs.prompt_preparation.wake_evidence(pane)
    }
}
