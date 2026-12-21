//! Recipient-aware message delivery (cas-b68a).
//!
//! Every supervisor→worker (and worker→supervisor / director→agent) message must
//! reach the recipient over a channel the recipient can actually read:
//!
//! - A **Claude** agent in a native Agent-Teams factory reads its inbox files, so
//!   delivery goes through [`TeamsManager::write_to_inbox`].
//! - A **Codex** agent is *not* a member of the Claude team and never polls an
//!   inbox; the only channel it can receive is a direct PTY write
//!   ([`Mux::inject`]) performed by the daemon that holds its PTY master.
//!
//! The historical bug was that every delivery site branched on whether the
//! **supervisor** was in teams mode (`self.teams.is_some()`), not on the
//! **recipient's** harness. A Codex worker under a Claude supervisor therefore had
//! its messages written to an inbox it could never read, and the PTY path — its
//! only viable channel — was never taken. This module centralises the routing
//! decision so it can no longer drift per call site.

use crate::factory::daemon::mcp_hooks::mcp;
use crate::factory::MessageAttribution;
use cas_mux::{InjectOutcome, SupervisorCli};
use cas_store::{PromptQueueStore, WakeAttempt};
use std::path::Path;
use std::time::{Duration, Instant};

use super::super::FactoryDaemon;

mod provenance;

pub use provenance::{prepare_pty_machine_delivery, register_pty_machine_payload};

/// Wake the daemon after a producer appends to `prompt_queue`.
///
/// The MCP message path has always sent this best-effort datagram, but daemon
/// lifecycle producers used to rely on the timer poll. That left a spawn brief
/// and other internally generated prompts at the mercy of the next unrelated
/// wake. The queue remains durable when no daemon is listening; this helper is
/// only the low-latency handoff signal.
pub fn wake_daemon_after_enqueue(cas_dir: &Path) {
    if let Err(error) = cas_factory::notify_daemon(cas_dir) {
        tracing::debug!(
            target: "cas::coordination",
            %error,
            "prompt_queue enqueue wake signal could not reach the daemon"
        );
    }
}

/// cas-ac97 (GH #1153): wake detail for a PTY-channel delivery. The typed
/// payload is the only wake this channel has, and it is not a turn until the
/// recipient's harness records one.
pub const PTY_DELIVERY_WAKE_DETAIL: &str = "recipient delivered via PTY: the typed payload is the wake; \
     turn start unconfirmed until the delivery watchdog reads harness evidence";

/// The result of a delivery that may carry a wake nudge (cas-7a01, GH #155).
///
/// `outcome` is the transport answer the caller has always acted on. `wake` is
/// the answer the caller could never get: whether Cassy actually woke the
/// recipient, tried and failed, or never tried. Keeping them in one value makes
/// it impossible for a delivery site to record transport state while silently
/// dropping the wake state, which is precisely how three GH incidents produced
/// a `wake: unobserved` with no way to tell what had happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NudgeReport {
    /// Transport outcome for the primary delivery.
    pub outcome: InjectOutcome,
    /// Actual primary transport, including Teams-to-PTY fallback. A PTY
    /// wake after a Teams write does not change the primary channel.
    pub channel: DeliveryChannel,
    /// What the wake nudge did.
    pub wake: WakeAttempt,
    /// Why a wake failed, or which gate declined it.
    pub wake_detail: Option<String>,
}

impl NudgeReport {
    /// A PTY-channel delivery: the typed payload is the wake, so a completed
    /// write is a fired wake (GH #2185). Whether a turn started is still the
    /// recipient's evidence (`MessageDeliveryReport::wake`), never this.
    pub fn pty_delivered(outcome: InjectOutcome) -> Self {
        Self {
            outcome,
            channel: DeliveryChannel::Pty,
            wake: if outcome == InjectOutcome::Delivered { WakeAttempt::Fired } else { WakeAttempt::NotAttempted },
            wake_detail: Some(PTY_DELIVERY_WAKE_DETAIL.to_string()),
        }
    }

    /// A delivery where no wake was attempted, with the reason stated.
    pub fn not_attempted(
        outcome: InjectOutcome,
        channel: DeliveryChannel,
        detail: &str,
    ) -> Self {
        Self {
            outcome,
            channel,
            wake: WakeAttempt::NotAttempted,
            wake_detail: Some(detail.to_string()),
        }
    }
}

/// Outcome of executing a context-reset control command (cas-dffe, GH #145).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextResetDelivery {
    /// The harness's reset command was typed into the pane.
    Injected,
    /// The turn break went out; the command follows once the pane settles,
    /// reported by `Mux::advance_injects` under this ticket (cas-786a6).
    Started(cas_mux::InjectTicket),
    /// The pane is not ready for injection yet — retry on a later tick.
    NotReady,
    /// The recipient's harness has no verified in-place reset command. This is
    /// terminal: no amount of retrying makes a reset possible.
    Unsupported { detail: String },
    /// The PTY write failed — retryable.
    Failed { detail: String },
}

/// The channel a message should be delivered over, decided by the recipient's
/// harness and whether the factory is running native Agent Teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryChannel {
    /// Direct PTY write via `Mux::inject`.
    Pty,
    /// Claude Agent-Teams inbox file via `TeamsManager::write_to_inbox`.
    TeamsInbox,
}

/// Native I/O already performed beside the final containment check.
struct NativeInboxWrite {
    result: anyhow::Result<()>,
    missing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MergeAlertPhase {
    Native,
    PtyFallback,
}

/// Finish delivery (including PTY fallback) through the ordinary dispatcher.
pub struct CompletedMergeAlert {
    prompt: crate::factory::director::Prompt,
    native: NativeInboxWrite,
    inject_ms: f64,
    refresh_to_deliver_ms: f64,
    refresh_started: Instant,
    phase: MergeAlertPhase,
}

fn teams_path_missing(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Durable, once-per-session incident: desktop notification alone disappears
/// when the operator is away. Commander must carry the missing path too.
fn queue_team_tree_incident(
    cas_dir: &Path,
    session: &str,
    team_dir: &Path,
) -> anyhow::Result<bool> {
    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let summary = "Claude team delivery files disappeared";
    let payload = serde_json::to_string(&crate::factory::OperatorReplyPayload {
        answered_ids: Vec::new(),
        schema_version: 2,
        reply_to: None,
        message: format!(
            "Claude team delivery lost {} or {}. Cassy is restoring the live roster and inboxes; if a path is still missing, the relay uses the supervisor/worker pane immediately. Check the supervisor pane if work remains parked.",
            team_dir.join("config.json").display(),
            team_dir.join("inboxes").display()
        ),
        summary: summary.to_string(),
        device_id: "*".to_string(),
        operator_label: None,
        kind: crate::factory::OperatorTurnKind::Blocker,
        options: Vec::new(),
        attachments: Vec::new(),
        reply_to_session: None,
        task_id: None,
    })?;
    let result = queue.enqueue_idempotent(
        "teams-recovery",
        "operator",
        &payload,
        Some(session),
        Some(summary),
        Some(cas_store::NotificationPriority::High),
        &format!("teams-tree-incident:{session}:{}", team_dir.display()),
        Some(&cas_store::QueueOrigin::Daemon),
    )?;
    wake_daemon_after_enqueue(cas_dir);
    Ok(matches!(
        result,
        cas_store::EnqueueIdempotentResult::Created(_)
    ))
}

/// Pure routing decision — the single source of truth for *recipient-aware*
/// delivery. Kept free of `self` so it is exhaustively unit-testable.
///
/// - **Codex** recipients are *always* PTY-delivered: they cannot read a Claude
///   team inbox, so this holds even when the supervisor is in teams mode. This is
///   the load-bearing fix for cas-b68a.
/// - **Claude** recipients use the team inbox when teams are active, and fall back
///   to PTY when they are not (codex-only / non-teams factories).
/// - **Grok** recipients are *always* PTY-delivered, same as Codex: EPIC
///   cas-8888 delta #4 — Grok has no CC Agent-Teams membership
///   (`--team-name`/`--agent-id`/`--teammate-mode` don't exist for it), so
///   it can never read a Claude team inbox regardless of the supervisor's
///   teams mode.
pub fn choose_channel(harness: SupervisorCli, teams_active: bool) -> DeliveryChannel {
    match harness {
        SupervisorCli::Codex | SupervisorCli::Grok => DeliveryChannel::Pty,
        // cas-a5da owns OpenCode factory delivery; it has no Teams transport.
        SupervisorCli::OpenCode => DeliveryChannel::Pty,
        // agy has no Claude Teams inbox either: PTY injection only.
        SupervisorCli::Agy => DeliveryChannel::Pty,
        SupervisorCli::Claude => {
            if teams_active {
                DeliveryChannel::TeamsInbox
            } else {
                DeliveryChannel::Pty
            }
        }
    }
}

/// The queue-bookkeeping decision for a single queued message after one
/// delivery attempt (cas-6257). Centralises the "record transport delivery only
/// after the inbox handoff succeeds" invariant so it is unit-testable and cannot
/// drift between call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedDeliveryOutcome {
    /// Handoff to the recipient's channel succeeded (inbox write / PTY inject) —
    /// the queue row may be marked processed.
    MarkProcessed,
    /// Handoff failed but the target is a live/known member of this session —
    /// leave the row **pending** (do not advance `processed_at`) so the next
    /// tick retries. This is the load-bearing retryable state.
    Retry,
    /// Handoff failed and the target is not a pane in this session and not a
    /// current worker/supervisor — the message can never be delivered as
    /// addressed, so the row is consumed (marked processed) and its content is
    /// re-routed to the supervisor rather than blocking the queue forever.
    Abandon,
}

/// Decide the queue bookkeeping for one single-target delivery attempt
/// (cas-6257).
///
/// - A successful handoff always marks the row processed.
/// - A failed handoff to a **known pane** (`pane_known`) is retryable — the pane
///   exists, the write just didn't land this tick (e.g. a transient inbox lock
///   or a not-yet-ready PTY), so the row stays pending.
/// - A failed handoff to an **unknown pane** is retryable *only* while the target
///   is still a current worker/supervisor (it may still be spawning); otherwise
///   it is abandoned so a stale cross-session row cannot wedge the queue.
///
/// Crucially, failure never yields `MarkProcessed`: a dropped inbox write leaves
/// the message deliverable on the next tick, matching the durable director-events
/// lane. `process_prompt_queue`'s single-target branch calls this directly, so
/// the contract is exercised by the production path (not a hand-written mirror).
pub fn classify_queued_delivery(
    delivered_ok: bool,
    pane_known: bool,
    target_is_current: bool,
) -> QueuedDeliveryOutcome {
    if delivered_ok {
        return QueuedDeliveryOutcome::MarkProcessed;
    }
    if pane_known {
        // Pane exists — the failure is transient; retry next tick.
        return QueuedDeliveryOutcome::Retry;
    }
    // Pane not found: retry while the target is still a live session member
    // (it may be mid-spawn); otherwise abandon so the queue can't wedge.
    if target_is_current {
        QueuedDeliveryOutcome::Retry
    } else {
        QueuedDeliveryOutcome::Abandon
    }
}

/// Whether a message to `harness` must clear the PTY pane-readiness gate before
/// injection. True exactly when the message is PTY-delivered — i.e. for every
/// Codex recipient (even under teams) and for everyone in a non-teams factory.
///
/// Claude inbox writes are plain file writes with no readline race, so they never
/// need the gate.
pub fn requires_pty_readiness_gate(harness: SupervisorCli, teams_active: bool) -> bool {
    matches!(choose_channel(harness, teams_active), DeliveryChannel::Pty)
}

/// Whether a PTY-delivered payload must carry the literal `Message from <sender>: `
/// framing. True iff the recipient is **Codex**, independent of teams mode.
///
/// The Codex worker/supervisor prompts (sibling task cas-83c8) key on EXACTLY this
/// prefix to recognise an injected turn as an actionable instruction, and they do
/// so in *every* codex factory — including a codex-only factory (teams=None) where
/// a codex-supervisor→codex-worker message is still PTY-injected. So framing is a
/// property of the recipient's harness, not of teams mode. A Claude recipient
/// reached via the PTY fallback (codex-supervised factory, teams=None) must NOT be
/// framed — it isn't a codex prompt and stays byte-for-byte bare.
///
/// EPIC cas-8888 (cas-9a31, Phase 1) SILENT SITE — audited: Grok is NOT
/// included here (revised from an earlier version of this comment that did
/// include it — see the task's coordination history). Checked the actual
/// mechanism first: `CODEX_WORKER_INSTRUCTIONS`/`CODEX_SUPERVISOR_INSTRUCTIONS`
/// (crates/cas-pty/src/pty.rs) EXPLICITLY tell Codex to "treat any injected
/// turn framed 'Message from <sender>: …' as an instruction to act on" — the
/// marker exists because it's baked into Codex's own prompt text, not because
/// of any inherent PTY-delivery or hooks property. No such prompt convention
/// exists for Grok yet (that's Phase 2/3's job to author), and Grok's design
/// otherwise mirrors Claude's (native hooks incl. UserPromptSubmit, a real
/// TUI textbox) — so absent a reason to invent an unbacked marker
/// requirement, Grok should behave like Claude's PTY-fallback case: bare,
/// unframed. Revisit once Phase 2/3 actually authors Grok's coordination
/// prompt, if it turns out to need its own recognition convention.
pub fn pty_payload_needs_framing(harness: SupervisorCli) -> bool {
    matches!(harness, SupervisorCli::Codex)
}

/// Pure decision (cas-893c): given the recipient's *primary* delivery
/// channel, should an idle nudge additionally run?
///
/// Only `TeamsInbox` qualifies — a `Pty`-delivered recipient (Codex, Grok, or
/// a Claude recipient in a non-teams factory) already received the message
/// over the one channel it can read; nudging again would type the same text
/// a second time into its pane.
pub fn idle_nudge_applies(channel: DeliveryChannel) -> bool {
    channel == DeliveryChannel::TeamsInbox
}

/// How a director-generated prompt should reach its recipient this tick
/// (cas-ae6d / GH #100).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectorPromptRoute {
    /// Hand the payload straight to the recipient's channel now.
    InjectNow,
    /// Park it in the durable `prompt_queue` instead, so the queue lane
    /// (readiness-gated + retrying, see [`classify_queued_delivery`]) delivers
    /// it on a later tick.
    DurableQueue,
}

/// Pure routing decision for a director prompt (cas-ae6d, GH #100).
///
/// The director prompt lane in `lifecycle.rs` is a **one-shot** `Mux::inject`
/// with no readiness gate and no retry, unlike the durable `prompt_queue` lane
/// which has both. For a Claude recipient under teams that costs nothing: the
/// prompt is a file write into an inbox that survives until the worker's next
/// turn boundary. For a **Codex** (or Grok) recipient the same lane is a raw
/// PTY write — if the pane isn't ready for injection yet, or the write fails,
/// the wake-up is gone forever, because the event detector's
/// `task_assigned_announced` guard never re-emits that (task, assignee) pair.
/// That asymmetry is exactly the reported failure: assignment silently fails to
/// wake codex workers while an identical assignment wakes a claude worker.
///
/// `durable` marks prompts whose loss is a stuck worker rather than a missed
/// FYI (today: `TaskAssigned`). Such a prompt bound for a PTY pane that isn't
/// ready goes to the durable queue rather than being written into the void.
/// Everything else keeps its historical behavior byte-for-byte.
pub fn route_director_prompt(
    channel: DeliveryChannel,
    pane_ready: bool,
    durable: bool,
) -> DirectorPromptRoute {
    if durable && channel == DeliveryChannel::Pty && !pane_ready {
        DirectorPromptRoute::DurableQueue
    } else {
        DirectorPromptRoute::InjectNow
    }
}

/// Whether a direct inject counts as a landed durable delivery (cas-ae6d).
///
/// `Mux::inject` reports `Delivered` the moment the write syscall returns — it
/// cannot observe whether the harness's readline was up yet. So a write into a
/// pane we already determined was NOT ready for injection (reached only when
/// the durable enqueue itself failed) must not be treated as delivery, or the
/// enqueue-failure path silently reinstates the very loss this fixes.
pub fn durable_delivery_landed(inject_delivered: bool, pane_was_unready: bool) -> bool {
    inject_delivered && !pane_was_unready
}

/// Whether a director prompt that already attempted direct delivery must be
/// re-queued on the durable lane (cas-ae6d).
///
/// True exactly when the prompt is loss-intolerant (`durable`) and the direct
/// attempt did not land — a transport error, or a
/// [`InjectOutcome::DeferredComposerDirty`] deferral that the director lane has
/// no way to retry on its own.
pub fn needs_durable_followup(delivered: bool, durable: bool) -> bool {
    durable && !delivered
}

/// Read the task state immediately before an assignment-like prompt crosses a
/// transport boundary. Event revalidation happens earlier in the lifecycle
/// tick, so the task may close in the gap before a direct Teams-inbox/PTY
/// write or a durable queue wake-time flush. Missing or unreadable state is
/// uncertainty and deliberately delivers; only positive terminal evidence
/// suppresses the stale `task start` imperative.
#[cfg(any(test, feature = "test-support"))]
pub fn assignment_terminal_status(
    cas_dir: &Path,
    prompt: &str,
) -> Option<(String, cas_types::TaskStatus)> {
    assignment_stale_status(cas_dir, prompt, "")
}

/// Read assignment state immediately before a prompt crosses a transport
/// boundary. A worker must not receive registration/start boilerplate once it
/// has already moved its assigned task beyond `Open`; terminal tasks are stale
/// for every recipient, while in-progress/blocked/parked tasks are stale only
/// for their current assignee. Missing or unreadable state fails open.
pub fn assignment_stale_status(
    cas_dir: &Path,
    prompt: &str,
    recipient: &str,
) -> Option<(String, cas_types::TaskStatus)> {
    let task_id = crate::prompt_revalidation::assignment_solicited_task_id(prompt)?;
    let store = crate::store::open_task_store_local(cas_dir).ok()?;
    let task = store.get(&task_id).ok()?;
    crate::prompt_revalidation::assignment_stale_task(
        prompt,
        task.status,
        task.assignee.as_deref(),
        recipient,
    )
}

/// cas-ae6d: hand a director prompt to the durable `prompt_queue` so the
/// readiness-gated, retrying queue lane delivers it instead of the one-shot
/// director lane. Returns the queue row id.
///
/// Uses the same `"director"` source as the spawn-time task brief (cas-28a4),
/// so `process_prompt_queue` applies identical recipient routing and Codex
/// framing — a queued wake-up reaches a Codex worker exactly the way a direct
/// one would have, only with retries behind it.
pub fn enqueue_director_prompt(
    cas_dir: &std::path::Path,
    factory_session: &str,
    target: &str,
    text: &str,
) -> anyhow::Result<i64> {
    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let id = queue.enqueue_with_summary(
        super::teams::DIRECTOR_AGENT_NAME,
        target,
        text,
        Some(factory_session),
        Some(if crate::supervisor_message_wakes::quiet(text) { "Verification wait receipt" } else { "Task assignment" }),
    )?;
    wake_daemon_after_enqueue(cas_dir);
    Ok(id)
}

/// Retraction identity must survive a queued director wake's wait for input.
#[derive(serde::Serialize, serde::Deserialize)]
struct DirectorPromptContext {
    // Preserve the released delivery tip across queue delays and worker reuse.
    #[serde(default)]
    merge_alert: Option<crate::factory::director::MergeAlertEvidence>,
    retract_worker: Option<String>,
    retract_task: Option<String>,
    retract_epic: Option<String>,
    drop_if_worker_assigned: Option<String>,
}

/// Persist director wakes with daemon provenance. The source is also the
/// stable channel used by per-turn ledger attribution; it grants no authority
/// without the daemon stamp. Keep these rows non-urgent so normal pane/tool
/// and activity gates apply.
fn enqueue_director_event(
    cas_dir: &Path,
    factory_session: &str,
    prompt: &crate::factory::director::Prompt,
) -> anyhow::Result<i64> {
    let context = DirectorPromptContext {
        merge_alert: prompt.merge_alert.clone(),
        retract_worker: prompt.retract_worker.clone(),
        retract_task: prompt.retract_task.clone(),
        retract_epic: prompt.retract_epic.clone(),
        drop_if_worker_assigned: prompt.drop_if_worker_assigned.clone(),
    };
    let text = format!("{}\n\n<cas-director-prompt>{}</cas-director-prompt>",
        prompt.text, serde_json::to_string(&context)?);
    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let id = queue.enqueue_urgent_with_outcome(
        super::teams::DIRECTOR_AGENT_NAME, &prompt.target, &text, Some(factory_session),
        Some("Director prompt"), None, false, Some(&cas_store::QueueOrigin::Daemon),
    )?.id();
    wake_daemon_after_enqueue(cas_dir);
    Ok(id)
}

/// Only a daemon-stamped queue row may use this context for wake authority.
pub fn parse_director_prompt(
    target: &str,
    text: &str,
) -> Option<crate::factory::director::Prompt> {
    let (body, json) = text.rsplit_once("\n\n<cas-director-prompt>")?;
    let context: DirectorPromptContext =
        serde_json::from_str(json.strip_suffix("</cas-director-prompt>")?).ok()?;
    Some(crate::factory::director::Prompt {
        target: target.into(), text: body.into(),
        retract_worker: context.retract_worker, retract_task: context.retract_task,
        retract_epic: context.retract_epic, drop_if_worker_assigned: context.drop_if_worker_assigned,
        merge_ready: false, merge_alert: context.merge_alert, stall_nudge_task: None, durable_retry: true,
    })
}

/// Green director readiness uses the same durable episode as park/manual mail.
/// Returns `Ok(None)` when a merge receipt or retry pipeline is already in flight.
pub fn enqueue_merge_ready_prompt(
    cas_dir: &Path,
    factory_session: &str,
    prompt: &crate::factory::director::Prompt,
) -> anyhow::Result<Option<i64>> {
    anyhow::ensure!(prompt.is_merge_ready(), "readiness requires typed green intent");
    let evidence = prompt.merge_alert.as_ref().ok_or_else(|| anyhow::anyhow!("readiness needs delivery evidence"))?;
    if cas_factory::task_id_merge_in_flight(cas_dir, &evidence.task_id) {
        tracing::info!(
            target: "cas::coordination",
            task_id = %evidence.task_id,
            factory_tip = %evidence.factory_tip,
            "suppressed director READY TO MERGE while merge is in flight"
        );
        return Ok(None);
    }
    let text = format!("{}\n\n<cas-director-ready>{}</cas-director-ready>",
        prompt.text, serde_json::to_string(evidence)?);
    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let id = queue.enqueue_urgent_with_outcome(
        super::teams::DIRECTOR_AGENT_NAME, &prompt.target, &text, Some(factory_session),
        Some("Ready to merge"), None, false, Some(&cas_store::QueueOrigin::Daemon),
    )?.id();
    wake_daemon_after_enqueue(cas_dir);
    Ok(Some(id))
}

/// Restore the immutable director identity for the queue's final live check.
/// Callers must require daemon provenance before granting it wake authority.
pub fn parse_merge_ready_prompt(
    target: &str, text: &str,
) -> Option<crate::factory::director::Prompt> {
    let (body, json) = text.rsplit_once("\n\n<cas-director-ready>")?;
    let evidence: crate::factory::director::MergeAlertEvidence =
        serde_json::from_str(json.strip_suffix("</cas-director-ready>")?).ok()?;
    Some(crate::factory::director::Prompt {
        retract_task: Some(evidence.task_id.clone()), merge_ready: true, merge_alert: Some(evidence),
        target: target.into(), text: body.into(), stall_nudge_task: None,
        retract_worker: None, retract_epic: None, drop_if_worker_assigned: None,
        durable_retry: true,
    })
}

/// Stall nudges always enter the durable lane, even for a ready pane.
/// The episode identity and its session scope survive daemon retries.
pub fn enqueue_worker_stall_nudge(
    cas_dir: &Path,
    factory_session: &str,
    worker: &str,
    task_id: &str,
    text: &str,
    episode_start: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<i64> {
    let subject = serde_json::json!([worker, task_id]).to_string();
    let episode =
        super::lifecycle::attention_episode_key("worker_stall_nudge", &subject, episode_start);
    let key = format!("worker-attention:{factory_session}:{episode}");
    let queue = crate::store::open_prompt_queue_store(cas_dir)?;
    let id = match queue.enqueue_worker_stall_nudge(worker, text, factory_session, task_id, &key)? {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    wake_daemon_after_enqueue(cas_dir);
    Ok(id)
}

/// Prefix PTY-delivered text with literal sender attribution.
///
/// Emits exactly `Message from <sender>: <text>` — no summary interpolation before
/// the colon — because the Codex prompt (cas-83c8) matches on that literal prefix.
/// `source` is the human-readable sender name ("supervisor" or a worker name).
pub fn attribute_for_pty(source: &str, text: &str) -> String {
    format!("Message from {source}: {text}")
}

/// cas-8cbe: the widest card line, so an 80-column pane (Codex keeps two
/// columns of gutter) never wraps one.
const ROUTINE_CARD_COLUMNS: usize = 76;

/// cas-8cbe: a compact card replacing the body of a routine row typed into a
/// supervisor's pane, or `None` to type the body whole.
///
/// A PTY supervisor (Codex) sees every typed byte, so CAS-written progress
/// relays and copies of worker-to-worker mail buried the operator's own turns
/// under XML and duplicated bodies. Only two classes are routine, each named
/// by server-stamped facts rather than by the text a sender chose: a
/// non-waking lifecycle relay (`lifecycle:` source, daemon origin: task
/// started, ready again or closed) and the supervisor's copy of a peer
/// message (the [`cas_store::PEER_COPY_KIND`] stamp the store writes in the
/// copy's own enqueue transaction; a worker's direct mail that spells the
/// copy's lead has no stamp). Operator, peer-supervisor, urgent, otherwise
/// typed and waking rows never match, and an unparseable row stays whole. The
/// card keeps the ids and ends with the command that reads the row in full: a
/// named `inbox_poll` serves it for as long as retention keeps it, acked or
/// not.
pub fn compact_routine_supervisor_body(queued: &cas_store::QueuedPrompt) -> Option<String> {
    let peer_copy = queued.kind.as_deref() == Some(cas_store::PEER_COPY_KIND);
    if queued.urgent || (queued.kind.is_some() && !peer_copy) || queued.operator.is_some() {
        return None;
    }
    let read = |what: &str| {
        format!("  no action · {what}: inbox_poll notification_id={}", queued.id)
    };
    let card = match queued.origin.as_ref()? {
        cas_store::QueueOrigin::Daemon if queued.source.starts_with(mcp().lifecycle_source_prefix()) => {
            let (task_id, verb, actor, headline) = routine_lifecycle_parts(&queued.prompt)?;
            format!(
                "◦ {task_id} {verb} by {actor}\n  {}\n{}",
                excerpt(headline, ROUTINE_CARD_COLUMNS - 2),
                read("full event")
            )
        }
        cas_store::QueueOrigin::RegisteredAgent { .. } if peer_copy => {
            let (from, to, body) =
                mcp().parse_peer_copy(
                    &queued.prompt,
                )?;
            if from != queued.source {
                return None;
            }
            let head = format!("⇄ {from} → {to}");
            let room = ROUTINE_CARD_COLUMNS.saturating_sub(head.chars().count() + 3);
            let summary = queued
                .summary
                .as_deref()
                .map(|summary| excerpt(summary, room))
                .filter(|summary| !summary.is_empty())
                .map(|summary| format!(" · {summary}"))
                .unwrap_or_default();
            format!(
                "{head}{summary}\n  \"{}\"\n{}",
                excerpt(body, ROUTINE_CARD_COLUMNS - 4),
                read("full text")
            )
        }
        _ => return None,
    };
    Some(card)
}

/// `(task_id, verb, actor, headline)` of a progress-only lifecycle relay.
fn routine_lifecycle_parts(prompt: &str) -> Option<(String, &'static str, &str, &str)> {
    let envelope = cas_types::parse_lifecycle_envelope(prompt)?;
    let verb = match envelope.transition.as_deref()? {
        "task_started" => "started",
        "task_ready" => "ready again",
        "task_closed" => "closed",
        _ => return None,
    };
    let tag = &prompt[..prompt.find('>')?];
    let actor = tag
        .split_once(" actor=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(actor, _)| actor)
        .filter(|actor| !actor.is_empty())?;
    let task_line = prompt[tag.len() + 1..]
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let headline = task_line
        .strip_prefix(&format!("Task {} — ", envelope.task_id))
        .unwrap_or(task_line);
    Some((envelope.task_id, verb, actor, headline))
}

/// One line of `text` in at most `max` characters: whitespace collapsed, cut
/// at a word with `…`.
fn excerpt(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{}…", cut.trim_end_matches([',', ';', ':', '.', ' ']))
}

/// The one line typed into a Claude+teams recipient's pane to WAKE it — never
/// the message body (cas-cdf9).
///
/// The body reaches the recipient once, through the CAS hook (cas-1f0c; see
/// [`claude_teams_inbox_text`]). Before cas-cdf9, the idle nudge typed the
/// very same body into the pane as well, so every factory message arrived
/// twice: once wrapped in
/// the harness's `<teammate-message>` envelope and once as a bare turn. Both
/// copies carried the identical `CAS provenance:` header, because that header
/// is composed once at `queue_and_events.rs` and handed to both writes — so the
/// recipient had no way to tell the repeat from a new instruction, and a worker
/// that had already acted on the first copy was invited to act again.
///
/// This is the sibling of the rule cas-5fff already enforces for Codex
/// (`codex_recipient_is_never_double_typed_by_the_idle_nudge`): exactly one
/// body-bearing write per message. Codex satisfies it structurally, because its
/// channel is the PTY and no nudge applies. Claude+teams now satisfies it
/// structurally too — [`FactoryDaemon::pty_nudge`] is not given the body at
/// all, so it cannot type it.
///
/// The line still NAMES the notification id rather than being an empty wake, so
/// the wake degrades safely: if the body never reaches the recipient, it still
/// learns a message exists and can `inbox_poll` it, instead of being woken to
/// silence.
///
/// cas-1f0c (contract v2 P1.4): the wording is what actually happens. A hook
/// expands the named id into an `[incoming messages]` block once (at turn
/// start, or at the first tool call of a turn no prompt hook served), or a
/// body too long for a hook, or re-sent by the time fallback, comes as its own
/// Teams message; a note in the block says which. A turn may end before any
/// block appears, so the wake makes no promise about "this turn" and names
/// the `inbox_poll` that always reads the body. The old "(body not repeated
/// here)" was false: the hook expanded the body and the Teams copy then
/// rendered it again.
pub fn pointer_wake_payload(source: &str, notification_id: Option<i64>) -> String {
    pointer_wake_payload_at(source, notification_id, chrono::Utc::now())
}

pub fn pointer_wake_payload_at(
    source: &str,
    notification_id: Option<i64>,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> String {
    let clock = mcp().operator_clock_at(observed_at);
    match notification_id {
        Some(id) => format!(
            "CAS wake: message {id} from {source}. CAS shows its body once, in an \
             [incoming messages] block or as its own message, or a note in that block says why \
             not. If neither is in front of you, run inbox_poll notification_id={id}. [{clock}]"
        ),
        None => format!(
            "CAS wake: a message from {source} is in your inbox; read it with inbox_poll. [{clock}]"
        ),
    }
}

/// cas-1f0c (contract v2 P1.4): what the daemon writes to a Claude Teams inbox
/// for queued message `notification_id`. A pointer, never the body.
///
/// Claude Code takes an inbox row into its own pending store as soon as it is
/// written and renders it as a `<teammate-message>` at the recipient's next
/// turn boundary; a written body cannot be withdrawn. Meanwhile the CAS hooks
/// surface the same row: the turn-start hook expands a pointer wake, and the
/// tool-boundary hook shows a row handed off mid-turn (cas-b5ad). With the body
/// in both places every pointer-woken message reached the recipient three
/// times. The hook is now the one body path: this pointer names the id, so the
/// turn the Teams copy starts expands it (or says it was already shown), and
/// `inbox_poll notification_id=<id>` reads it if no hook ran.
///
/// The `[cas #N …]` provenance line, when present, is kept so the teammate
/// block still shows the message's id, age and first-delivery stamp.
///
/// `body` is the row's own prompt. A body no hook can show whole
/// ([`cas_store::fits_hook_surface`], measured exactly as the hook measures
/// it) keeps its full `text` here: Claude Code caps hook context near 10,000
/// characters, and the hook leaves such a row unread with a note instead.
pub fn claude_teams_inbox_text(
    text: &str,
    body: &str,
    source: &str,
    notification_id: i64,
) -> String {
    if !cas_store::fits_hook_surface(body) {
        return text.to_string();
    }
    let pointer = pointer_wake_payload(source, Some(notification_id));
    match text.lines().next().filter(|line| line.starts_with("[cas #")) {
        Some(provenance) => format!("{provenance}\n\n{pointer}"),
        None => pointer,
    }
}

/// Apply the shared Codex sender framing when the recipient needs it.
///
/// Used by both normal `deliver_to_worker` PTY injection and the urgent
/// interrupt-and-inject paths (direct + `all_workers` + ClientMessage::Inject).
/// Urgent delivery previously skipped this helper, so Codex recipients saw bare
/// text that their prompt contract does not recognise as an actionable message
/// (cas-ab80). Claude/Grok payloads stay byte-for-byte unchanged.
pub fn frame_pty_payload(harness: SupervisorCli, source: &str, text: &str) -> String {
    if pty_payload_needs_framing(harness) {
        attribute_for_pty(source, text)
    } else {
        text.to_string()
    }
}

/// Commander controls that both daemon client transports route through the
/// same execution seam. Keeping this owned makes the GUI and WebSocket
/// dispatchers thin adapters: neither transport can grow a second interrupt or
/// semantic-message implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommanderControl {
    SupervisorCommand {
        request: crate::factory::supervisor_commands::SupervisorCommandRequest,
        client_ref: String,
        attribution: crate::factory::protocol::MessageAttribution,
    },
    InterruptPane {
        pane_id: String,
    },
    SendMessage {
        target: String,
        text: String,
        summary: Option<String>,
        urgent: bool,
        client_ref: Option<String>,
        /// The supervisor Commander turn this message answers (cas-a8ea8).
        in_reply_to: Option<i64>,
        attribution: crate::factory::protocol::MessageAttribution,
    },
}

impl CommanderControl {
    /// Preserve the reviewed per-verb daemon error wording across both
    /// transports while sharing the execution path itself.
    pub(super) fn error_prefix(&self) -> &'static str {
        match self {
            Self::InterruptPane { .. } => "targeted interrupt failed",
            Self::SupervisorCommand { .. } => "supervisor command failed",
            Self::SendMessage { .. } => "semantic message enqueue failed",
        }
    }

    pub(super) fn client_ref(&self) -> Option<&str> {
        match self {
            Self::SendMessage { client_ref, .. } => client_ref.as_deref(),
            Self::InterruptPane { .. } => None,
            Self::SupervisorCommand { client_ref, .. } => Some(client_ref),
        }
    }
}

/// Recognize the additive Commander controls without changing the legacy
/// `ClientMessage::Interrupt` path.
///
/// cas-ca22: `relay_trusted` is true only for the hub relay's WebSocket
/// connection, which presented this daemon's relay token. Every other
/// client's `operator_verified` claim is dropped here, before the message is
/// stamped and stored, so the queue column can be trusted by readers.
pub(super) fn commander_control_from_message(
    message: &crate::factory::protocol::ClientMessage,
    relay_trusted: bool,
) -> Option<CommanderControl> {
    use crate::factory::protocol::ClientMessage;

    match message {
        ClientMessage::SupervisorCommand { client_ref, attribution, .. }
        | ClientMessage::SupervisorCommandStatus { client_ref, attribution }
        | ClientMessage::SupervisorCommandCancel { client_ref, attribution }
        | ClientMessage::SupervisorCommandStep { client_ref, attribution, .. } => {
            use crate::factory::supervisor_commands::{SupervisorCommand, SupervisorCommandRequest as Request};
            let request = match message {
                ClientMessage::SupervisorCommand { command: SupervisorCommand::Shell, input: Some(input), .. } => Request::Shell { input: input.clone() },
                ClientMessage::SupervisorCommand { command: SupervisorCommand::Model, model: Some(pick), .. } => Request::Model { pick: pick.clone() },
                ClientMessage::SupervisorCommand { command, confirmed, .. } => Request::Run { command: *command, confirmed: *confirmed },
                ClientMessage::SupervisorCommandStep { key, .. } => Request::Step { key: *key },
                ClientMessage::SupervisorCommandCancel { .. } => Request::Cancel,
                _ => Request::Status,
            };
            let mut attribution = attribution.clone();
            attribution.operator_verified &= relay_trusted;
            Some(CommanderControl::SupervisorCommand { request, client_ref: client_ref.clone(), attribution })
        }
        ClientMessage::InterruptPane { pane_id } => Some(CommanderControl::InterruptPane {
            pane_id: pane_id.clone(),
        }),
        ClientMessage::SendMessage {
            target,
            text,
            summary,
            urgent,
            client_ref,
            in_reply_to,
            attribution,
        } => Some(CommanderControl::SendMessage {
            target: target.clone(),
            text: text.clone(),
            summary: summary.clone(),
            urgent: *urgent,
            client_ref: client_ref.clone(),
            in_reply_to: *in_reply_to,
            attribution: {
                let mut attribution = attribution.clone();
                attribution.operator_verified &= relay_trusted;
                attribution
            },
        }),
        _ => None,
    }
}

static HOST: crate::host_slot::Slot<dyn DeliveryHost> = std::sync::OnceLock::new();

pub fn install<H: DeliveryHost + 'static>(host: &'static H) {
    crate::host_slot::install(&HOST, host as &'static dyn DeliveryHost, std::any::TypeId::of::<H>());
}

pub fn delivery_host() -> &'static dyn DeliveryHost {
    crate::host_slot::get(&HOST).expect("Cassy delivery host is not installed")
}

pub trait DeliveryHost: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn enqueue_commander_message_with_client_ref(
        &self,
        cas_dir: &Path,
        factory_session: &str,
        target: &str,
        text: &str,
        summary: Option<&str>,
        urgent: bool,
        in_reply_to: Option<i64>,
        client_ref: Option<&str>,
        attribution: &MessageAttribution,
    ) -> anyhow::Result<cas_store::EnqueueOutcome>;

    fn operator_stamp(&self, attribution: &MessageAttribution) -> cas_store::OperatorStamp;

    /// Resume `session` from standby with operator authority. Only the
    /// Commander dispatch calls this, for the live send the hub relay just
    /// verified, so no stored row or notification id can authorize a resume.
    fn resume_standby_as_operator(
        &self,
        cas_dir: &Path,
        session: &str,
    ) -> crate::factory_standby::ResumeFuture<'static>;

    /// Whether `error` carries the marker of a reply whose row is queued but
    /// whose ask is unconfirmed.
    fn is_reply_queued_ask_unconfirmed(&self, error: &anyhow::Error) -> bool;

    /// `cause` with the reply-queued marker taken from `marked` as its context.
    #[cfg(any(test, feature = "test-support"))]
    fn with_reply_queued_marker(
        &self,
        _marked: anyhow::Error,
        _cause: anyhow::Error,
    ) -> Option<anyhow::Error> {
        unreachable!("installed by the cas test build")
    }

    #[cfg(any(test, feature = "test-support"))]
    fn build_bridge_status(
        &self,
        _session: &crate::factory::SessionInfo,
        _cas_dir: &Path,
        _activity_limit: usize,
    ) -> anyhow::Result<serde_json::Value> {
        unreachable!("installed by the cas test build")
    }
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn enqueue_commander_message(
    cas_dir: &Path,
    factory_session: &str,
    target: &str,
    text: &str,
    summary: Option<&str>,
    urgent: bool,
    in_reply_to: Option<i64>,
    attribution: &MessageAttribution,
) -> anyhow::Result<cas_store::EnqueueOutcome> {
    delivery_host().enqueue_commander_message_with_client_ref(
        cas_dir, factory_session, target, text, summary, urgent, in_reply_to, None, attribution,
    )
}

pub(super) fn operator_stamp(attribution: &MessageAttribution) -> cas_store::OperatorStamp {
    delivery_host().operator_stamp(attribution)
}

/// cas-c73d (GH #177): which Claude config dir does this worker's harness run
/// under, if not the daemon's?
///
/// Pure mirror of the resolution [`cas_mux::Mux::add_worker`] applies when it
/// builds the PTY env: an explicit `config_dir` wins, else the config dir of
/// the supervisor that requested the spawn, else no override at all. Keeping it
/// a separate function (rather than inlining the match) is what lets a test pin
/// the precedence against the spawn path without a live daemon — if the two
/// ever disagree, the daemon writes inbox rows into a tree the PTY was not
/// launched with, which is precisely the bug.
/// A RELATIVE value is deliberately rejected: the PTY passes it to the worker
/// verbatim (`push_claude_config_dir_env`, cas-pty), so Claude Code resolves it
/// against the worker's cwd — its worktree — while this daemon would resolve it
/// against `$HOME` (`claude_config_dir_from`, cas-5b96 semantics). Two
/// different trees is the bug, so we decline to guess and keep writing into the
/// daemon's own tree, which is no worse than the pre-fix behaviour and stays
/// visible to the retract sweeps.
pub fn recipient_config_dir(spec: &cas_mux::WorkerSpec) -> Option<String> {
    let raw = spec
        .config_dir
        .clone()
        .or_else(|| spec.requester_config_dir.clone())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.starts_with('~') && !std::path::Path::new(trimmed).is_absolute() {
        tracing::warn!(
            target: "cas::coordination",
            config_dir = %trimmed,
            "cas-c73d: relative CLAUDE_CONFIG_DIR resolves differently for the worker's \
             harness than for this daemon — not redirecting inbox delivery"
        );
        return None;
    }
    Some(trimmed.to_string())
}

/// A send refused only because another thread held the store (cas-bcf50).
/// Retrying it cannot queue it twice: nothing was written. A reply whose row
/// is queued but whose ask is unconfirmed is not one.
pub(super) fn lost_store_to_contention(error: &anyhow::Error) -> bool {
    !delivery_host().is_reply_queued_ask_unconfirmed(error)
        && error.chain().any(|cause| {
            let sqlite = match cause.downcast_ref::<cas_store::StoreError>() {
                Some(cas_store::StoreError::Database(sqlite)) => Some(sqlite),
                _ => cause.downcast_ref::<rusqlite::Error>(),
            };
            sqlite.is_some_and(cas_store::shared_db::is_busy_error)
        })
}

/// The frame a Commander control's result sends back to its client.
fn commander_reply_frame(
    error_prefix: &str,
    client_ref: Option<String>,
    result: anyhow::Result<Option<crate::factory::DaemonMessage>>,
) -> Option<crate::factory::DaemonMessage> {
    match result {
        Ok(reply) => reply,
        Err(error) => Some(crate::factory::DaemonMessage::Error {
            message: format!("{error_prefix}: {error}"),
            client_ref,
        }),
    }
}

impl FactoryDaemon {
    /// cas-bcf50: run a Commander control for `client`, answering with the
    /// frame to send back. A send that lost the store to another thread
    /// (the daemon's 2 s grant starved by other holders) waits, with the
    /// client's later sends behind it, and is retried on later passes by
    /// [`Self::retry_deferred_commander_sends`] until it is enqueued.
    pub(super) async fn commander_control_for_client(
        &mut self,
        client: usize,
        control: CommanderControl,
    ) -> Option<crate::factory::DaemonMessage> {
        let is_send = matches!(control, CommanderControl::SendMessage { .. });
        if is_send && self.deferred_commander_sends.iter().any(|(id, _)| *id == client) {
            self.deferred_commander_sends.push((client, control));
            return None;
        }
        let error_prefix = control.error_prefix();
        let client_ref = control.client_ref().map(str::to_owned);
        let retry = is_send.then(|| control.clone());
        match self.dispatch_commander_control(control).await {
            Err(error) if retry.is_some() && lost_store_to_contention(&error) => {
                tracing::warn!(target: "cas::commander", client_ref = client_ref.as_deref().unwrap_or_default(),
                    error = %format!("{error:#}"), "Commander send waits for the store; retrying on the next pass");
                self.deferred_commander_sends.extend(retry.map(|send| (client, send)));
                None
            }
            result => commander_reply_frame(error_prefix, client_ref, result),
        }
    }

    /// Retry each waiting client's oldest send once, in order. Returns the
    /// frames to send back; a send that loses the store again keeps waiting.
    pub(super) async fn retry_deferred_commander_sends(
        &mut self,
    ) -> Vec<(usize, crate::factory::DaemonMessage)> {
        let mut replies = Vec::new();
        let mut waiting = std::collections::HashSet::new();
        for (client, control) in std::mem::take(&mut self.deferred_commander_sends) {
            if waiting.contains(&client) {
                self.deferred_commander_sends.push((client, control));
                continue;
            }
            let error_prefix = control.error_prefix();
            let client_ref = control.client_ref().map(str::to_owned);
            match self.dispatch_commander_control(control.clone()).await {
                Err(error) if lost_store_to_contention(&error) => {
                    waiting.insert(client);
                    self.deferred_commander_sends.push((client, control));
                }
                result => replies.extend(
                    commander_reply_frame(error_prefix, client_ref, result).map(|frame| (client, frame)),
                ),
            }
        }
        replies
    }

    /// Execute a Commander control after either client transport recognizes it.
    /// Targeted interrupt reaches the same `Mux::break_turn` primitive used by
    /// urgent coordination delivery, and semantic messages reach the same
    /// durable queue consumed by `process_prompt_queue`.
    ///
    /// cas-bea6: a `SendMessage` repeated with the same `client_ref` (a client
    /// resending after a lost receipt) is answered with the first receipt and
    /// enqueues nothing (`send_dedupe`).
    pub(super) async fn dispatch_commander_control(
        &mut self,
        control: CommanderControl,
    ) -> anyhow::Result<Option<crate::factory::DaemonMessage>> {
        match control {
            CommanderControl::SupervisorCommand { request, client_ref, attribution } => self.dispatch_supervisor_command(request, client_ref, attribution).await.map(Some),
            CommanderControl::InterruptPane { pane_id } => {
                self.interrupt_pane_turn(&pane_id).await?;
                Ok(None)
            }
            CommanderControl::SendMessage {
                target,
                text,
                summary,
                urgent,
                client_ref,
                in_reply_to,
                attribution,
            } => {
                use super::send_dedupe::{
                    SendKey, SendOutcome, SendReceipt, dedupe_send, send_fingerprint,
                };

                let stamped = operator_stamp(&attribution).verified;
                let key = SendKey::new(attribution.device_id.as_deref(), client_ref.as_deref(), stamped);
                let fingerprint = send_fingerprint(&target, &text, in_reply_to, urgent);
                let mut receipts = std::mem::take(&mut self.send_receipts);
                // Loaded for live viewers inside the send's grant, so that a
                // saved row is not left unbroadcast because the reload ran
                // under the spent pass budget.
                let mut live_view = None;
                let outcome = dedupe_send(
                    &mut receipts,
                    key,
                    fingerprint,
                    std::time::Instant::now(),
                    || {
                        // cas-cd73: the send's own bounded grant, not the
                        // pass's leftovers; it ends with this closure.
                        let _send_budget = cas_store::wait_budget::grant_waits_for(
                            super::store_worker::COMMANDER_SEND_STORE_WAIT_BUDGET,
                        );
                        let outcome = self.enqueue_attributed_message(
                            &target,
                            &text,
                            summary.as_deref(),
                            urgent,
                            in_reply_to,
                            client_ref.as_deref(),
                            &attribution,
                        )?;
                        live_view = Some(self.live_operator_message(outcome.id()));
                        Ok(SendReceipt {
                            notification_id: outcome.id(),
                            stamped,
                        })
                    },
                );
                self.send_receipts = receipts;
                let outcome = match outcome {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        // cas-2109: the sender gets an error frame ("Not
                        // sent"); leave the reason in the daemon log too.
                        tracing::warn!(
                            target: "cas::commander",
                            client_ref = client_ref.as_deref().unwrap_or_default(),
                            recipient = %target,
                            error = %format!("{error:#}"),
                            "Commander send refused"
                        );
                        return Err(error);
                    }
                };
                if let SendOutcome::Duplicate(receipt) = outcome {
                    tracing::info!(
                        target: "cas::commander",
                        notification_id = receipt.notification_id,
                        client_ref = client_ref.as_deref().unwrap_or_default(),
                        "cas-bea6: repeated SendMessage answered with its first receipt; nothing enqueued"
                    );
                }
                let receipt = outcome.receipt();
                if receipt.stamped {
                    self.queue_jobs.watch_operator_receipt(receipt.notification_id);
                }
                // The Commander card sends this through the verified relay.
                // Resume even if the pane never starts an operator turn.
                if matches!(outcome, SendOutcome::Enqueued(_))
                    && receipt.stamped
                    && target == self.app.supervisor_name()
                    && text == "Resume from standby."
                    && !urgent
                    && in_reply_to.is_none()
                    && crate::factory_standby::active(self.app.cas_dir(), &self.session_name)
                {
                    match delivery_host().resume_standby_as_operator(self.app.cas_dir(), &self.session_name).await {
                        Ok(report) => tracing::info!(target: "cas::commander", %report),
                        Err(error) => tracing::warn!(target: "cas::commander", session = %self.session_name, %error, "Commander could not resume standby"),
                    }
                }
                if let Some(live_view) = live_view {
                    match live_view {
                        Ok(Some(message)) => self.broadcast_daemon_message(
                            &crate::factory::DaemonMessage::OperatorMessage(message),
                        ),
                        Ok(None) => tracing::warn!(notification_id = receipt.notification_id, "queued operator send could not be projected for live viewers"),
                        Err(error) => tracing::warn!(notification_id = receipt.notification_id, %error, "queued operator send could not be loaded for live viewers"),
                    }
                }
                Ok(Some(crate::factory::DaemonMessage::MessageQueued {
                    client_ref,
                    notification_id: receipt.notification_id,
                    target,
                    stamped: receipt.stamped,
                    device_label: attribution.device_label,
                    operator_label: attribution.operator_label,
                }))
            }
        }
    }

    /// Enqueue a Commander semantic message through the same durable prompt
    /// queue drained by MCP coordination messages. Delivery therefore reuses
    /// the existing inbox+wake and urgent interrupt-and-redirect machinery.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_attributed_message(
        &self,
        target: &str,
        text: &str,
        summary: Option<&str>,
        urgent: bool,
        in_reply_to: Option<i64>,
        client_ref: Option<&str>,
        attribution: &crate::factory::protocol::MessageAttribution,
    ) -> anyhow::Result<cas_store::EnqueueOutcome> {
        let outcome = delivery_host().enqueue_commander_message_with_client_ref(
            self.app.cas_dir(),
            &self.session_name,
            target,
            text,
            summary,
            urgent,
            in_reply_to,
            client_ref,
            attribution,
        )?;

        // Match coordination's best-effort wake signal. This daemon will also
        // observe the row on its next queue pass if signaling is unavailable.
        if matches!(outcome, cas_store::EnqueueOutcome::Created(_)) {
            wake_daemon_after_enqueue(self.app.cas_dir());
        }
        Ok(outcome)
    }

    /// Targeted Commander interrupt. Coordination urgent delivery enters the
    /// same canonical `Mux::break_turn` primitive before injecting its message.
    pub async fn interrupt_pane_turn(&self, pane_id: &str) -> anyhow::Result<()> {
        let actual = self.resolve_pane_name(pane_id);
        self.app.mux.break_turn(&actual).await.map_err(Into::into)
    }

    /// cas-c73d (GH #177): the Agent-Teams tree the RECIPIENT's harness really
    /// reads, when that is not the daemon's own.
    ///
    /// A worker spawned with `config_dir` (`spawn_queue.worker_spec.config_dir`
    /// — the two-account Slack route) runs `claude` with a different
    /// `CLAUDE_CONFIG_DIR`, and Claude Code only polls
    /// `$CLAUDE_CONFIG_DIR/teams/{team}/inboxes/{self}.json`. `self.teams` is
    /// rooted at the DAEMON's config dir, so every normal delivery to such a
    /// worker was written where nothing reads — the observed "worker boots
    /// deaf, only an urgent PTY interrupt lands" failure.
    ///
    /// The resolution order mirrors [`cas_mux::Mux::add_worker`] exactly
    /// (explicit `config_dir`, else the requesting supervisor's) so the tree we
    /// write to is the one the PTY was actually launched with. Returns `None`
    /// — meaning "use `self.teams` unchanged" — for the supervisor, for
    /// workers with no override, for a config dir that resolves to the daemon's
    /// own tree, and if provisioning the mirror fails (a write into the
    /// daemon's tree is no worse than today's behaviour and keeps the row's
    /// retract tags where the sweeps can see them).
    pub fn recipient_teams_view(
        &self,
        pane_target: &str,
    ) -> Option<super::teams::TeamsManager> {
        let primary = self.teams.as_ref()?;
        if pane_target == self.app.supervisor_name() {
            return None;
        }
        let spec = self.app.mux.effective_worker_spec(pane_target, None);
        let config_dir = recipient_config_dir(&spec)?;
        let view = primary.view_for_config_dir(Some(&config_dir))?;
        if let Err(error) = view.provision_mirror_from(primary, pane_target) {
            tracing::warn!(
                target: "cas::coordination",
                worker = %pane_target,
                config_dir = %config_dir,
                %error,
                "cas-c73d: could not provision the recipient's teams tree — \
                 falling back to the daemon's own tree for this write"
            );
            return None;
        }
        tracing::debug!(
            target: "cas::coordination",
            stage = "recipient_tree_resolved",
            channel = "teams_inbox",
            worker = %pane_target,
            config_dir = %config_dir,
            path = %view.teams_dir().display(),
            "cas-c73d: delivering into the recipient's own config-dir teams tree"
        );
        Some(view)
    }

    /// cas-ae6d (GH #100): should this director prompt be parked on the durable
    /// `prompt_queue` instead of injected directly this tick?
    ///
    /// Resolves the recipient's harness and pane readiness, then defers to the
    /// pure [`route_director_prompt`] decision.
    pub fn route_director_prompt_to_queue(
        &self,
        prompt: &crate::factory::director::Prompt,
    ) -> bool {
        if !prompt.durable_retry {
            return false;
        }
        let pane_target = if prompt.target == "supervisor" {
            self.app.supervisor_name()
        } else {
            prompt.target.as_str()
        };
        let channel = choose_channel(self.app.harness_for(pane_target), self.teams.is_some());
        let pane_ready = self.app.mux.pane_ready_for_injection(pane_target);
        route_director_prompt(channel, pane_ready, prompt.durable_retry)
            == DirectorPromptRoute::DurableQueue
    }

    /// Refresh the live target for both native inbox and PTY delivery.
    /// A batch verdict can reach the loop after the supervisor's merge/push;
    /// sending it through another loop turn would reopen that stale window.
    pub fn submit_merge_alert_inbox(
        &mut self,
        prompt: &crate::factory::director::Prompt,
        refresh_started: Instant,
    ) -> bool {
        let Some(task_id) = prompt.retract_task.as_deref() else {
            return false;
        };
        let pane_target = if prompt.target == "supervisor" {
            self.app.supervisor_name()
        } else {
            prompt.target.as_str()
        };
        if pane_target != self.app.supervisor_name() {
            return false;
        }
        let channel = choose_channel(self.app.harness_for(pane_target), self.teams.is_some());
        let teams = (channel == DeliveryChannel::TeamsInbox)
            .then(|| self.teams.as_ref().expect("Teams channel requires teams").snapshot());
        let request = self.app.deliverability_request();
        let spec = super::jobs::JobSpec {
            kind: super::factory_jobs::MERGE_ALERT_INBOX,
            key: format!("MergeAlertInbox:{task_id}"),
            lane: super::jobs::Lane::External,
            criticality: super::jobs::Criticality::Critical,
            generation: self.queue_jobs.generation(),
            budget: Duration::from_secs(10),
        };
        let mut prompt = prompt.clone();
        let submitted = self.queue_jobs.submit_external(spec, move || {
            let completed = if request.refresh_merge_prompt(&mut prompt) {
                let inject_started = Instant::now();
                let (native, phase) = match teams {
                    Some(teams) => {
                        let missing = teams.team_tree_missing();
                        let result = teams.write_to_inbox_for_merge_alert(
                            "supervisor", super::teams::DIRECTOR_AGENT_NAME, &prompt.text,
                            None, Some(super::teams::DIRECTOR_AGENT_COLOR),
                            prompt.retract_task.as_deref().expect("merge alert task"),
                        );
                        (NativeInboxWrite { result, missing }, MergeAlertPhase::Native)
                    }
                    None => (NativeInboxWrite { result: Ok(()), missing: false }, MergeAlertPhase::PtyFallback),
                };
                Some(CompletedMergeAlert {
                    prompt, native,
                    inject_ms: inject_started.elapsed().as_secs_f64() * 1000.0,
                    refresh_to_deliver_ms: refresh_started.elapsed().as_secs_f64() * 1000.0,
                    refresh_started, phase,
                })
            } else {
                tracing::info!(target: "cas::coordination", stage = "suppress_stale_merge_alert",
                    target_agent = %prompt.target, "merge alert no longer applies at native inbox write");
                None
            };
            Box::new(super::factory_jobs::FactoryJobOutput::MergeAlertInbox(completed))
        });
        if matches!(submitted, super::jobs::Submitted::Closed
            | super::jobs::Submitted::LaneMismatch { .. }
            | super::jobs::Submitted::DroppedRefresh)
        {
            tracing::warn!(?submitted, "final merge alert inbox job refused; withholding cached alert");
        }
        true
    }

    pub async fn finish_merge_alert_inbox(&mut self, mut completed: CompletedMergeAlert) {
        if completed.phase == MergeAlertPhase::Native
            && completed.native.result.as_ref().is_err_and(teams_path_missing)
        {
            // Report the outage even if the merge lands before fallback is needed.
            if let Some(teams) = self.teams.as_ref() {
                self.alert_missing_team_tree(teams);
            }
            let request = self.app.deliverability_request();
            let task = completed.prompt.retract_task.as_deref().expect("merge alert task");
            let spec = super::jobs::JobSpec {
                kind: super::factory_jobs::MERGE_ALERT_INBOX,
                key: format!("MergeAlertInbox:{task}:fallback"),
                lane: super::jobs::Lane::External,
                criticality: super::jobs::Criticality::Critical,
                generation: self.queue_jobs.generation(),
                budget: Duration::from_secs(10),
            };
            let submitted = self.queue_jobs.submit_external(spec, move || {
                let ready = if request.refresh_merge_prompt(&mut completed.prompt) {
                    completed.phase = MergeAlertPhase::PtyFallback;
                    Some(completed)
                } else {
                    tracing::info!(target: "cas::coordination",
                        stage = "suppress_stale_merge_alert_fallback", target_agent = %completed.prompt.target,
                        "merge landed before the PTY fallback containment check");
                    None
                };
                Box::new(super::factory_jobs::FactoryJobOutput::MergeAlertInbox(ready))
            });
            if matches!(submitted, super::jobs::Submitted::Closed
                | super::jobs::Submitted::LaneMismatch { .. }
                | super::jobs::Submitted::DroppedRefresh)
            {
                tracing::warn!(?submitted, "merge alert fallback check refused; withholding cached alert");
            }
            return;
        }
        let CompletedMergeAlert {
            prompt, native, inject_ms, refresh_to_deliver_ms, refresh_started, phase,
        } = completed;
        let fallback_started = Instant::now();
        let result = self.deliver_to_worker_via_channel(
            &prompt.target, super::teams::DIRECTOR_AGENT_NAME, &prompt.text,
            None, Some(super::teams::DIRECTOR_AGENT_COLOR),
            prompt.retract_worker.as_deref(), prompt.retract_task.as_deref(),
            prompt.retract_epic.as_deref(), None, Some(native),
        ).await.map(|(outcome, _)| outcome);
        if phase == MergeAlertPhase::PtyFallback {
            log_director_delivery(&prompt, &result, fallback_started, refresh_started);
        } else {
            log_director_delivery_metrics(&prompt, &result, inject_ms, refresh_to_deliver_ms);
        }
    }

    /// cas-ae6d: hand a director prompt to the durable queue, on the store
    /// worker (cas-4491f: never on the loop). `stage` names the log line:
    /// `director_prompt_queued` for an unready pane, `director_prompt_requeued`
    /// after a direct attempt that did not land.
    pub fn submit_director_prompt_enqueue(
        &self,
        store_worker: &super::store_worker::StoreWorker,
        prompt: &crate::factory::director::Prompt,
        stage: &'static str,
    ) {
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let target = prompt.target.clone();
        let prompt = prompt.clone();
        store_worker.submit("director prompt enqueue", move || {
            match enqueue_director_event(&cas_dir, &session, &prompt) {
                Ok(id) => tracing::info!(
                    target: "cas::coordination",
                    stage,
                    channel = "prompt_queue",
                    target_agent = %target,
                    prompt_id = id,
                    "director prompt handed to the durable queue"
                ),
                Err(error) => tracing::warn!(
                    target: "cas::coordination",
                    stage = "director_prompt_queue_failed",
                    target_agent = %target,
                    %error,
                    "durable enqueue failed; the director prompt may be lost"
                ),
            }
        });
    }

    /// Deliver `text` to `target` over the channel the recipient can actually
    /// read, decided by the recipient's harness (cas-b68a).
    ///
    /// `target` may be the logical name `"supervisor"`, the supervisor's pane
    /// name, or a worker name. `source` is the (already team-resolved) sender
    /// name; `summary` is the optional one-line preview carried to Claude inboxes
    /// and used for PTY attribution.
    ///
    /// `color` overrides the message bubble color when writing to a Claude
    /// Agent-Teams inbox. Pass `Some(DIRECTOR_AGENT_COLOR)` for director
    /// messages so the advertised color matches the config.json record (cas-405f
    /// D-4). Pass `None` for peer/supervisor messages — the team manager resolves
    /// each sender's configured color from the team record.
    ///
    /// `retract_worker` (cas-ed6c): `Some(worker)` when `text` is a
    /// `WorkerIdle`-class alert about `worker` — tags the queued
    /// `TeamsInbox` row so a later sweep (`prune_stale_idle_alerts`) can
    /// retract it if `worker` gains a real assignment before the recipient
    /// ever reads it. `None` for every other prompt kind. Ignored entirely
    /// on the `Pty` channel (no queued row exists there to tag).
    ///
    /// `retract_task` (cas-e48f): `Some(task_id)` when `text` is the
    /// actionable MERGE REQUIRED / `AwaitingMerge` idle alert — tags the
    /// queued row so a later sweep (`prune_stale_merge_alerts`) can retract
    /// it if the merge lands (or the task leaves `AwaitingMerge`) before the
    /// recipient ever reads it. Mutually exclusive with `retract_worker` in
    /// practice (callers pass at most one `Some`); both `None` for every
    /// other prompt kind. Ignored entirely on the `Pty` channel.
    ///
    /// `retract_epic` (cas-06ca): `Some(epic_id)` for the typed
    /// `EpicAllSubtasksClosed` occurrence. It tags a Teams inbox row for
    /// best-effort retraction if the epic closes or a subtask reopens before
    /// the recipient reads it. Already-consumed PTY/inbox messages cannot be
    /// recalled.
    ///
    /// Returns `Delivered` only after a successful write to the chosen
    /// channel. A composer-dirty PTY target returns `DeferredComposerDirty`
    /// so the durable prompt queue can leave its row pending.
    pub async fn deliver_to_worker(
        &self,
        target: &str,
        source: &str,
        text: &str,
        summary: Option<&str>,
        color: Option<&str>,
        retract_worker: Option<&str>,
        retract_task: Option<&str>,
        retract_epic: Option<&str>,
    ) -> anyhow::Result<InjectOutcome> {
        self.deliver_to_worker_via_channel(
            target,
            source,
            text,
            summary,
            color,
            retract_worker,
            retract_task,
            retract_epic,
            None,
            None,
        )
        .await
        .map(|(outcome, _)| outcome)
    }

    /// [`Self::deliver_to_worker`] for queued row `notification_id` with
    /// prompt `body`: a Claude Teams recipient's inbox gets a pointer to the
    /// row, and the CAS hook shows the body (cas-1f0c). Every other channel
    /// carries `text` as before.
    pub async fn deliver_queued_to_worker(
        &self,
        target: &str,
        source: &str,
        text: &str,
        summary: Option<&str>,
        notification_id: i64,
        body: &str,
    ) -> anyhow::Result<InjectOutcome> {
        self.deliver_to_worker_via_channel(
            target,
            source,
            text,
            summary,
            None,
            None,
            None,
            None,
            Some((notification_id, body)),
            None,
        )
        .await
        .map(|(outcome, _)| outcome)
    }

    /// cas-1f0c: write `text` to `recipient`'s Claude Teams inbox and
    /// nowhere else: no PTY fallback, so an error means the write itself
    /// failed and nothing reached the recipient.
    pub fn write_teams_inbox_only(
        &self,
        recipient: &str,
        source: &str,
        text: &str,
        summary: Option<&str>,
    ) -> anyhow::Result<()> {
        let primary = self
            .teams
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Claude Agent Teams is not active"))?;
        let pane_target = if recipient == "supervisor" {
            self.app.supervisor_name()
        } else {
            recipient
        };
        let inbox_target = if pane_target == self.app.supervisor_name() {
            "supervisor"
        } else {
            pane_target
        };
        let view = self.recipient_teams_view(pane_target);
        view.as_ref()
            .unwrap_or(primary)
            .write_to_inbox(inbox_target, source, text, summary, None)
    }

    fn alert_missing_team_tree(&self, teams: &super::teams::TeamsManager) {
        match queue_team_tree_incident(self.app.cas_dir(), teams.team_name(), teams.teams_dir()) {
            Ok(true) => self.app.notifier().notify(
                "Claude delivery interrupted",
                &format!(
                    "Missing team files at {}; restoring the roster or using pane delivery.",
                    teams.teams_dir().display()
                ),
            ),
            Ok(false) => {}
            Err(error) => tracing::error!(path = %teams.teams_dir().display(), %error,
                "Could not publish missing Claude team tree incident to Commander"),
        }
    }

    async fn deliver_to_worker_via_channel(
        &self,
        target: &str,
        source: &str,
        text: &str,
        summary: Option<&str>,
        color: Option<&str>,
        retract_worker: Option<&str>,
        retract_task: Option<&str>,
        retract_epic: Option<&str>,
        queued: Option<(i64, &str)>,
        completed_native: Option<NativeInboxWrite>,
    ) -> anyhow::Result<(InjectOutcome, DeliveryChannel)> {
        // Normalise the target into the two name forms the two channels expect:
        //   - `pane_target`  : the real pane id `Mux::inject` routes on
        //   - `inbox_target` : the logical team member name `write_to_inbox` expects
        let pane_target = if target == "supervisor" {
            self.app.supervisor_name()
        } else {
            target
        };
        let inbox_target = if pane_target == self.app.supervisor_name() {
            "supervisor"
        } else {
            pane_target
        };

        let teams_active = self.teams.is_some();
        let harness = self.app.harness_for(pane_target);

        match choose_channel(harness, teams_active) {
            DeliveryChannel::TeamsInbox => {
                // Safe: TeamsInbox is only chosen when teams_active, i.e. teams.is_some().
                let primary = self
                    .teams
                    .as_ref()
                    .expect("TeamsInbox channel requires active teams");
                if primary.team_tree_missing()
                    || completed_native.as_ref().is_some_and(|native| native.missing)
                {
                    self.alert_missing_team_tree(primary);
                }
                // cas-c73d: a `config_dir`-spawned worker polls a tree in ITS
                // config dir, not the daemon's. Write where the reader looks.
                let recipient_view = self.recipient_teams_view(pane_target);
                let teams = recipient_view.as_ref().unwrap_or(primary);
                if teams.team_tree_missing() {
                    self.alert_missing_team_tree(teams);
                }
                // cas-1f0c: a queued row's body reaches a Claude Teams
                // recipient through the CAS hook only; its inbox gets a pointer.
                let delivery = if let Some((id, _)) = queued {
                    let queue = cas_store::SqlitePromptQueueStore::open_read_only(self.app.cas_dir())?;
                    Some(queue.recipient_delivery(id, target)?
                        .ok_or_else(|| anyhow::anyhow!("queued recipient message unavailable"))?)
                } else { None };
                let reference = match &delivery {
                    Some(cas_store::RecipientDelivery::Reference(row)
                        | cas_store::RecipientDelivery::Settled(row)) => Some(row),
                    _ => None,
                };
                // Use the projection for every payload field and for a Teams
                // failure's PTY fallback, which otherwise resurrects the body.
                let text = reference.map_or(text, |row| row.prompt.as_str());
                let summary = reference.map_or(summary, |row| row.summary.as_deref());
                let inbox_text = queued.map(|(id, body)| {
                    if reference.is_some() { text.to_string() }
                    else { claude_teams_inbox_text(text, body, source, id) }
                });
                let inbox_text = inbox_text.as_deref().unwrap_or(text);
                let write = if let Some(native) = completed_native {
                    native.result
                } else {
                    match (retract_worker, retract_task, retract_epic) {
                        (Some(worker), _, _) => teams.write_to_inbox_for_worker_idle(
                            inbox_target,
                            source,
                            inbox_text,
                            summary,
                            color,
                            worker,
                        ),
                        (None, Some(task_id), _) => teams.write_to_inbox_for_merge_alert(
                            inbox_target,
                            source,
                            inbox_text,
                            summary,
                            color,
                            task_id,
                        ),
                        (None, None, Some(epic_id)) => teams.write_to_inbox_for_epic_completion(
                            inbox_target,
                            source,
                            inbox_text,
                            summary,
                            color,
                            epic_id,
                        ),
                        (None, None, None) => {
                            teams.write_to_inbox(inbox_target, source, inbox_text, summary, color)
                        }
                    }
                };
                match write {
                    Ok(()) => Ok((InjectOutcome::Delivered, DeliveryChannel::TeamsInbox)),
                    Err(error) if teams_path_missing(&error) => {
                        tracing::error!(path = %teams.teams_dir().display(), %error,
                            target_agent = %pane_target,
                            "Claude inbox ENOENT; falling back to PTY on the first attempt");
                        self.alert_missing_team_tree(teams);
                        let payload = prepare_pty_machine_delivery(
                            self.app.cas_dir(),
                            pane_target,
                            harness,
                            source,
                            text,
                            None,
                        );
                        self.app
                            .mux
                            .inject(pane_target, &payload)
                            .await
                            .map(|outcome| (outcome, DeliveryChannel::Pty))
                            .map_err(Into::into)
                    }
                    Err(error) => Err(error),
                }
            }
            DeliveryChannel::Pty => {
                // Frame based on the RECIPIENT's harness, not teams mode: a Codex
                // recipient always gets the literal `Message from <sender>: ` prefix
                // its prompt keys on (even codex-only, teams=None); a Claude
                // recipient reached via the PTY fallback stays byte-for-byte bare.
                // Shared helper also used by urgent interrupt-and-inject (cas-ab80).
                let payload = prepare_pty_machine_delivery(
                    self.app.cas_dir(),
                    pane_target,
                    harness,
                    source,
                    text,
                    None,
                );
                self.app
                    .mux
                    .inject(pane_target, &payload)
                    .await
                    .map(|outcome| (outcome, DeliveryChannel::Pty))
                    .map_err(Into::into)
            }
        }
    }

    /// Like [`Self::deliver_to_worker`], but when the recipient's channel is
    /// the Claude Agent-Teams inbox AND the caller has established the
    /// recipient is genuinely idle, also PTY-nudge the same payload directly
    /// into the pane (cas-893c).
    ///
    /// Root cause this addresses: `TeamsInbox` delivery is a plain file
    /// write (`TeamsManager::write_to_inbox`). Claude Code polls its inbox at
    /// turn boundaries; a worker parked idle awaiting input has no upcoming
    /// turn boundary, so the write can sit unread indefinitely — the daemon
    /// marks the queue row transport-delivered the moment the write
    /// succeeds, but "transport delivered" is not "received" (cas can't
    /// observe Claude Code's internal read-tracking; see the `read` field
    /// comment on `InboxMessage`). Idle is the one moment a plain (non-
    /// cancelling) PTY inject is safe: there is no in-flight turn to
    /// disturb, so typing the message directly creates a genuine new turn
    /// the same way a human pressing Enter would.
    ///
    /// No-op (beyond the primary delivery) when:
    /// - `worker_is_idle` is false — normal inbox write only, matching prior
    ///   behavior exactly.
    /// - The chosen channel is already `Pty` (Codex, Grok, or a Claude
    ///   recipient in a non-teams factory) — that recipient already got the
    ///   message over the only channel it reads; nudging again would
    ///   double-submit the same text.
    ///
    /// The nudge is best-effort: a failure is logged, not propagated,
    /// because the primary inbox write already succeeded by the time this
    /// runs — the message is not lost, only the idle fast-path failed and
    /// the worker will still see it whenever it next reaches a turn
    /// boundary on its own.
    /// `retract_task` (cas-6eab): `Some(task_id)` when `text` is a worker's
    /// merge request that was still live at transport time — tags the queued
    /// `TeamsInbox` row so `prune_stale_merge_alerts` can retract it if the
    /// merge lands before the supervisor ever reads it. `None` for every other
    /// message. Ignored on the `Pty` channel (no queued row exists to tag).
    ///
    /// `queued_body` (cas-1f0c): the row's own prompt, which decides whether
    /// a Claude Teams copy is a pointer or must carry the full `text`.
    #[allow(clippy::too_many_arguments)]
    pub async fn deliver_to_worker_with_idle_nudge(
        &self,
        target: &str,
        source: &str,
        text: &str,
        summary: Option<&str>,
        color: Option<&str>,
        wake: super::queue_and_events::WakeDecision,
        retract_task: Option<&str>,
        notification_id: Option<i64>,
        queued_body: Option<&str>,
    ) -> anyhow::Result<NudgeReport> {
        let (primary_outcome, channel) = self
            .deliver_to_worker_via_channel(
                target,
                source,
                text,
                summary,
                color,
                None,
                retract_task,
                None,
                notification_id.zip(queued_body),
                None,
            )
            .await?;

        if primary_outcome != InjectOutcome::Delivered {
            return Ok(NudgeReport::not_attempted(
                primary_outcome,
                channel,
                "primary delivery did not complete; no wake attempted",
            ));
        }
        if channel == DeliveryChannel::Pty {
            // cas-ac97 (GH #1153): the PTY write is the wake, but a write is
            // not a turn. The old wording ("the delivery itself is the turn")
            // asserted a turn nobody had observed; the delivery watchdog reads
            // the recipient's transcript and records a nudge or failure on
            // this row when no turn starts.
            return Ok(NudgeReport::pty_delivered(primary_outcome));
        }
        if !wake.allowed {
            return Ok(NudgeReport::not_attempted(
                primary_outcome,
                channel,
                // cas-9e81: name the signal that decided. The old fixed
                // string ("idle gate declined the wake for this pass") was on
                // 34 of 35 rows during the reported incident and told an
                // operator nothing about which of six conditions vetoed.
                &wake.status_detail(),
            ));
        }

        self.pty_nudge(target, source, notification_id).await
    }

    /// cas-ef14 (GH #139): the pane-nudge half of
    /// [`Self::deliver_to_worker_with_idle_nudge`], WITHOUT the inbox write.
    ///
    /// Used when the recipient's harness has already drained our inbox copy
    /// into its own pending-message store but never surfaced it as a turn. The
    /// message is not lost and must not be written again (that is the GH #124
    /// storm) — the only thing still owed is the turn, and on this transport a
    /// PTY inject is the only way to create one for a Claude teammate parked at
    /// its prompt.
    ///
    /// A denied `wake` means the wake decision vetoed this pass: the row stays
    /// pending (the caller's `wake_deferred` bookkeeping is unchanged) and a
    /// later poll retries on the re-nudge cadence. Its `reason` is recorded so
    /// the veto is diagnosable (cas-9e81).
    pub async fn nudge_pane_only(
        &self,
        target: &str,
        source: &str,
        notification_id: Option<i64>,
        wake: super::queue_and_events::WakeDecision,
    ) -> anyhow::Result<NudgeReport> {
        if !wake.allowed {
            return Ok(NudgeReport::not_attempted(
                InjectOutcome::Delivered,
                DeliveryChannel::TeamsInbox,
                &wake.status_detail(),
            ));
        }
        self.pty_nudge(target, source, notification_id).await
    }

    pub fn context_reset_preflight(
        &self,
        target: &str,
    ) -> Result<(String, &'static str), ContextResetDelivery> {
        use crate::factory_context_reset::context_reset_command;

        let pane_target = if target == "supervisor" {
            self.app.supervisor_name().to_string()
        } else {
            target.to_string()
        };
        let harness = self.app.harness_for(&pane_target);
        let Some(command) = context_reset_command(harness) else {
            return Err(ContextResetDelivery::Unsupported {
                detail: crate::factory_context_reset::unsupported_reason(harness),
            });
        };

        if !self.app.mux.pane_ready_for_injection(&pane_target)
            || self.app.mux.pane_composer_dirty(&pane_target)
            || self.app.mux.pane_inject_busy(&pane_target)
            || (pane_target == self.app.supervisor_name()
                && super::supervisor_commands::command_turn_idle(self.app.cas_dir(), &self.session_name, &pane_target, harness) != Some(true))
        {
            return Err(ContextResetDelivery::NotReady);
        }
        Ok((pane_target, command))
    }

    /// cas-dffe (GH #145): execute a queued context-reset control command.
    ///
    /// This is deliberately NOT part of the message-delivery path. A context
    /// reset is a command for the harness itself, so it is typed into the pane
    /// as the harness's own command
    /// ([`crate::factory_context_reset::context_reset_command`]) over the same
    /// interrupt-and-inject channel urgent messages use — never written to a
    /// team inbox, never framed with sender attribution, and never rendered as
    /// readable content. Routing it as a message is exactly the reported bug:
    /// the worker read the four characters "/clear" as a teammate note,
    /// acknowledged them, and kept its whole conversation loaded.
    ///
    /// Returns the queue bookkeeping the caller should apply, so the decision
    /// stays in one place and can't drift from the log lines that explain it.
    pub async fn deliver_context_reset(&mut self, target: &str) -> ContextResetDelivery {
        let (pane_target, command) = match self.context_reset_preflight(target) {
            Ok(ready) => ready,
            Err(outcome) => return outcome,
        };
        let harness = self.app.harness_for(&pane_target);

        let settle = self.urgent_settle_duration(&pane_target);
        tracing::info!(
            target: "cas::coordination",
            stage = "context_reset_inject",
            target_agent = %pane_target,
            harness = harness.backend().name(),
            command = %command,
            settle_ms = settle.as_millis() as u64,
            "cas-dffe: typing the harness's own context-reset command into the pane"
        );
        register_pty_machine_payload(
            self.app.cas_dir(),
            &pane_target,
            command,
            "lifecycle-wake:context-reset",
            None,
        );
        match self
            .app
            .mux
            .begin_interrupt_and_inject(&pane_target, command, settle, true)
            .await
        {
            Ok(cas_mux::InjectStart::Started(ticket)) => ContextResetDelivery::Started(ticket),
            // Another urgent inject is settling on this pane.
            Ok(cas_mux::InjectStart::Deferred) => ContextResetDelivery::NotReady,
            Err(error) => ContextResetDelivery::Failed {
                detail: format!("pane inject failed: {error}"),
            },
        }
    }

    /// Shared PTY-nudge tail: frame the payload for the recipient's harness and
    /// type it into the pane. Best-effort — every failure mode is logged and the
    /// `InjectOutcome` half stays `Delivered`, because by construction the
    /// recipient already holds an inbox copy by the time this runs.
    ///
    /// cas-7a01 (GH #155): the `WakeAttempt` half is the part that used to be
    /// thrown away. All three arms below returned a bare
    /// `InjectOutcome::Delivered`, so a nudge that fired, a nudge the channel
    /// vetoed and a nudge that errored were indistinguishable to every caller —
    /// and `message_status` had nothing to report but the constant
    /// `wake: unobserved`. The states were always computed here; they are now
    /// carried out instead of discarded.
    async fn pty_nudge(
        &self,
        target: &str,
        source: &str,
        notification_id: Option<i64>,
    ) -> anyhow::Result<NudgeReport> {
        let pane_target = if target == "supervisor" {
            self.app.supervisor_name()
        } else {
            target
        };
        let teams_active = self.teams.is_some();
        let harness = self.app.harness_for(pane_target);
        if !idle_nudge_applies(choose_channel(harness, teams_active)) {
            // Already PTY-delivered by the primary call above.
            return Ok(NudgeReport::not_attempted(
                InjectOutcome::Delivered,
                DeliveryChannel::Pty,
                PTY_DELIVERY_WAKE_DETAIL,
            ));
        }

        // A pointer wake for a row the recipient already read (hook surfacing
        // or its own inbox_poll) opens a turn with nothing new to act on.
        if let Some(id) = notification_id
            && pointer_row_already_shown(self.app.cas_dir(), id, &[pane_target, target])
        {
            return Ok(NudgeReport::not_attempted(
                InjectOutcome::Delivered,
                DeliveryChannel::TeamsInbox,
                "row already shown to the recipient; no wake needed",
            ));
        }

        // cas-cdf9: a WAKE, not a second copy of the message. The body was
        // written to the inbox by the primary delivery and is rendered from
        // there; retyping it here is what surfaced every factory message twice.
        let payload = prepare_pty_machine_delivery(
            self.app.cas_dir(),
            pane_target,
            harness,
            source,
            &pointer_wake_payload(source, notification_id),
            notification_id,
        );
        let report = match self.app.mux.inject(pane_target, &payload).await {
            Ok(InjectOutcome::Delivered) => {
                tracing::info!(
                    target: "cas::coordination",
                    stage = "idle_nudge",
                    target_agent = %pane_target,
                    "cas-893c: nudged idle worker via PTY in addition to teams-inbox write"
                );
                NudgeReport {
                    outcome: InjectOutcome::Delivered,
                    channel: DeliveryChannel::TeamsInbox,
                    wake: WakeAttempt::Fired,
                    wake_detail: None,
                }
            }
            Ok(InjectOutcome::DeferredComposerDirty) => {
                tracing::info!(
                    target: "cas::coordination",
                    stage = "idle_nudge_deferred",
                    target_agent = %pane_target,
                    "cas-893c: skipped idle PTY nudge because the operator composer is dirty; inbox write already succeeded"
                );
                NudgeReport {
                    outcome: InjectOutcome::Delivered,
                    channel: DeliveryChannel::TeamsInbox,
                    wake: WakeAttempt::Failed,
                    wake_detail: Some("operator composer is dirty".to_string()),
                }
            }
            Err(e) => {
                tracing::warn!(
                    target: "cas::coordination",
                    stage = "idle_nudge",
                    target_agent = %pane_target,
                    error = %e,
                    "cas-893c: idle PTY nudge failed; inbox write already succeeded, worker will \
                     still see the message at its next natural turn boundary"
                );
                NudgeReport {
                    outcome: InjectOutcome::Delivered,
                    channel: DeliveryChannel::TeamsInbox,
                    wake: WakeAttempt::Failed,
                    wake_detail: Some(format!("pane inject failed: {e}")),
                }
            }
        };
        Ok(report)
    }
}

/// Whether `id` was already surfaced to any of `names` by a hook or their own
/// inbox poll. Unreadable store means "not shown": a wake is never lost to an error.
pub fn pointer_row_already_shown(cas_dir: &Path, id: i64, names: &[&str]) -> bool {
    let Ok(queue) = crate::store::open_prompt_queue_store(cas_dir) else {
        return false;
    };
    names.iter().any(|name| {
        matches!(
            queue.recipient_receipt(id, name),
            Ok(Some(cas_store::SurfacingSource::HookSurfaced | cas_store::SurfacingSource::InboxPoll))
        )
    })
}

/// Shared cas-f9e8 delivery envelope for direct and external native writes.
pub(super) fn log_director_delivery(
    prompt: &crate::factory::director::Prompt,
    inject_result: &anyhow::Result<InjectOutcome>,
    inject_started: Instant,
    refresh_started: Instant,
) {
    log_director_delivery_metrics(
        prompt, inject_result, inject_started.elapsed().as_secs_f64() * 1000.0,
        refresh_started.elapsed().as_secs_f64() * 1000.0,
    );
}

fn log_director_delivery_metrics(
    prompt: &crate::factory::director::Prompt,
    inject_result: &anyhow::Result<InjectOutcome>,
    inject_ms: f64,
    total_ms: f64,
) {
    match inject_result {
        Ok(cas_mux::InjectOutcome::Delivered) => tracing::info!(
            target: "cas::coordination",
            stage = "delivered",
            channel = "director_events",
            target_agent = %prompt.target,
            inject_ms,
            refresh_to_deliver_ms = total_ms,
            "director prompt delivered to inbox"
        ),
        Ok(cas_mux::InjectOutcome::DeferredComposerDirty) => tracing::info!(
            target: "cas::coordination",
            stage = "composer_inject_deferred",
            channel = "director_events",
            target_agent = %prompt.target,
            inject_ms,
            "director prompt deferred before any PTY write because the operator composer is dirty"
        ),
        Err(e) => tracing::warn!(
            target: "cas::coordination",
            stage = "deliver_failed",
            channel = "director_events",
            target_agent = %prompt.target,
            inject_ms,
            error = %e,
            "director prompt inject failed"
        ),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

#[cfg(any(test, feature = "test-support"))]
// app-test #[test]
pub fn commander_reply_queued_before_ask_confirmation_failure_is_not_retried() {
    let project = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(project.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let ask_id = queue
        .enqueue_urgent_with_outcome(
            "supervisor",
            "operator",
            "Proceed?",
            Some("factory-1"),
            None,
            None,
            false,
            None,
        )
        .unwrap()
        .id();
    queue.stamp_operator_reply(ask_id, "ask", &[]).unwrap();
    queue.record_selected(ask_id).unwrap();
    queue.retry_operator_reply(ask_id, chrono::Utc::now() - chrono::Duration::seconds(1), true).unwrap();
    assert_eq!(queue.peek_operator_replies("factory-1", 10).unwrap().len(), 1);
    rusqlite::Connection::open(cas_dir.join("cas.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fixture_fail_ack BEFORE UPDATE OF acked_at ON prompt_queue
             BEGIN SELECT RAISE(ABORT, 'fixture rejects ask confirmation'); END;",
        )
        .unwrap();

    let error = enqueue_commander_message(
        &cas_dir,
        "factory-1",
        "supervisor",
        "Proceed",
        None,
        false,
        Some(ask_id),
        &MessageAttribution {
            operator_verified: true,
            device_id: Some("desktop".into()),
            credential_id: Some("fixture".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    let queued = queue.peek_all(10).unwrap();
    assert_eq!(queued.iter().filter(|row| row.target == "supervisor").count(), 1);
    assert!(
        queue.queued_prompt(ask_id).unwrap().unwrap().acked_at.is_none()
    );
    assert!(queue.peek_operator_replies("factory-1", 10).unwrap().is_empty());
    assert!(delivery_host().is_reply_queued_ask_unconfirmed(&error));

    // Exercise the same retry predicate with contention both before and after
    // a durable enqueue. The marker must take precedence over a busy cause.
    let busy = anyhow::Error::new(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        None,
    ));
    assert!(lost_store_to_contention(&busy));
    let marked = delivery_host().with_reply_queued_marker(error, busy).unwrap();
    assert!(!lost_store_to_contention(&marked));
}
