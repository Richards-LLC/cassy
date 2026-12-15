use super::{
    WorkerAttentionRelayOutcome, enqueue_worker_attention_relay_detail, worker_attention_relay_key,
};

/// A due-soon deadline of a progressing verifier is extended this close to it.
/// The sweep runs every 60 s; extend before the deadline can lapse.
pub(crate) const DISPATCH_EXTENSION_LEAD: chrono::Duration = chrono::Duration::minutes(2);
/// How far one extension moves the deadline from now.
pub(crate) const DISPATCH_EXTENSION: chrono::Duration = chrono::Duration::minutes(10);
/// The one hard ceiling after the request, shared with the daemon-owned
/// harness wait (cas-aeda). It is the verifier credential's lifetime: the
/// credential is issued at or after the request and refuses a verdict once it
/// expires, so a deadline extended past it only wastes the review.
pub(crate) const DISPATCH_CEILING: chrono::Duration =
    chrono::Duration::minutes(cas_store::VERIFIER_CAPABILITY_TTL_MINUTES);

/// cas-d4b7: a dispatch whose verifier is still alive and progressing keeps
/// its deadline instead of expiring at ten minutes behind build admission.
/// Progress is a verifier heartbeat or an active verifier-lane checkout at
/// the bound head. Each sweep moves a due-soon deadline ten minutes out,
/// never past [`DISPATCH_CEILING`]. Returns how many were extended.
/// Known cost: a verifier that dies just after an extension is reported up
/// to about twelve minutes late (the ten-minute extension plus the two-minute
/// lead), never later than the ceiling.
// gate[W-38 watchdog]: Verification dispatch deadline extension
fn extend_progressing_verification_dispatches(
    cas_dir: &std::path::Path,
    now: chrono::DateTime<chrono::Utc>,
) -> usize {
    let Ok(due) = cas_store::expired_verification_dispatches(
        cas_dir, now - DISPATCH_CEILING, now + DISPATCH_EXTENSION_LEAD, 1000,
    )
    else {
        return 0;
    };
    let agents = crate::store::open_agent_store(cas_dir).ok();
    due.into_iter()
        .filter(|dispatch| {
            matches!(
                dispatch.state,
                cas_types::VerificationDispatchState::Pending
                    | cas_types::VerificationDispatchState::Claimed
            )
        })
        .filter(|dispatch| {
            let child = dispatch.verifier_agent_id.as_deref()
                .and_then(|verifier| agents.as_ref().and_then(|agents| agents.get(verifier).ok()));
            crate::factory_review_scratch::verifier_progressing(cas_dir, dispatch, child.as_ref(), now)
        })
        .filter(|dispatch| {
            cas_store::extend_verification_dispatch_deadline(
                cas_dir,
                &dispatch.id,
                now,
                now + DISPATCH_EXTENSION,
                DISPATCH_CEILING,
            )
            .is_ok_and(|extended| extended.is_some())
        })
        .count()
}

/// cas-5f88: the requesting MCP process retries a verifier launch on its own
/// thread, so a requester that exits leaves its dispatch Pending. The daemon
/// is the durable owner: each sweep launches this session's dispatches that
/// were never launched and are past the requester's own first attempt. The
/// claim inside the launch admits one verifier per dispatch, so a requester
/// still retrying cannot double it. Returns how many reviews were started.
pub(in super::super) fn launch_unlaunched_verification_dispatches(
    cas_dir: &std::path::Path,
    session: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> usize {
    /// Leaves the requester's first attempt to land before the daemon steps in.
    const REQUESTER_GRACE_SECS: i64 = 30;
    let since = now - chrono::Duration::seconds(REQUESTER_GRACE_SECS);
    let dispatches = match cas_store::unlaunched_pending_verification_dispatches(cas_dir, since, now, 20) {
        Ok(dispatches) => dispatches,
        Err(error) => {
            tracing::warn!(%error, "cas-5f88: unlaunched verification dispatches unavailable");
            return 0;
        }
    };
    let Ok(agents) = crate::store::open_agent_store(cas_dir) else { return 0; };
    let mut launched = 0;
    for dispatch in dispatches {
        // Another daemon owns another session's reviews.
        let ours = agents.get(&dispatch.owner_agent_id)
            .is_ok_and(|owner| owner.factory_session.as_deref() == Some(session));
        if !ours {
            continue;
        }
        match crate::mcp::tools::core::workflow::premerge_verification::launch_factory_verifier(
            cas_dir, session, &dispatch.id,
        ) {
            Ok(started) => launched += usize::from(started.is_some()),
            Err(error) => tracing::warn!(
                dispatch_id = %dispatch.id, %error,
                "cas-5f88: verifier launch for an unlaunched dispatch refused; the next sweep retries"
            ),
        }
    }
    launched
}

/// cas-7456 (GH #1302 B): a verification dispatch whose deadline passed with
/// no verdict wakes the supervisor through a durable worker-attention relay,
/// one per dispatch (the relay is keyed on the dispatch id, so each sweep's
/// repeat is idempotent). Its lifecycle-wake source puts it under the GH #894
/// watchdog, which tells the operator if the supervisor never receives it.
///
/// cas-b080: dispatches already woken (their relay's prompt is delivered) are
/// skipped before the per-sweep cap, so a burst of expiries cannot keep the
/// same oldest rows in front of newer ones. Returns how many expired
/// dispatches have a persisted relay after this sweep.
// gate[W-39 watchdog]: Expired verification dispatch relay (verification_dispatch_expired)
pub(in super::super) fn escalate_expired_verification_dispatches(
    cas_dir: &std::path::Path,
    now: chrono::DateTime<chrono::Utc>,
) -> usize {
    /// New relays written per sweep; the sweep runs every 60 s.
    const RELAYS_PER_SWEEP: usize = 20;
    const KIND: &str = "verification_dispatch_expired";
    if let Err(error) = crate::mcp::tools::core::task::repeat_review::settle_repeated_rejections(cas_dir, now) {
        tracing::warn!(%error, "repeat-review notice sweep unsuccessful");
    }
    extend_progressing_verification_dispatches(cas_dir, now);
    let since = now - chrono::Duration::hours(
        crate::mcp::tools::core::task::lifecycle::supervisor_push::EXPIRED_DISPATCH_ESCALATION_WINDOW_HOURS,
    );
    let mut expired = match cas_store::expired_verification_dispatches(cas_dir, since, now, 1000) {
        Ok(expired) => expired,
        Err(error) => {
            tracing::warn!(%error, "cas-7456: expired verification dispatches unavailable");
            return 0;
        }
    };
    // A close retry may already have persisted TimedOut. That dispatch still
    // owns its one expiry relay, but a finished task no longer needs recovery.
    let tasks = crate::store::open_task_store_local(cas_dir).ok();
    expired.retain(|dispatch| {
        !tasks.as_ref().is_some_and(|tasks| {
            tasks.get(&dispatch.task_id).is_ok_and(|task| task.is_terminal())
        }) && !cas_store::get_verification_for_dispatch(cas_dir, &dispatch.id)
            .ok().flatten().as_ref().is_some_and(
                crate::mcp::tools::core::workflow::premerge_verification::waiting_on_exhausted_accounts,
            )
    });
    let session = std::env::var("CAS_FACTORY_SESSION").ok();
    let supervisor_queue = crate::store::open_supervisor_queue_store(cas_dir).ok();
    let woken = |dispatch: &&cas_types::VerificationDispatch| {
        let key = worker_attention_relay_key(session.as_deref(), KIND, "supervisor", &dispatch.id);
        supervisor_queue.as_ref().is_some_and(|queue| {
            queue
                .get_by_transition_key(&key)
                .ok()
                .flatten()
                .is_some_and(|notification| notification.prompt_delivered_at.is_some())
        })
    };
    let (already, pending): (Vec<_>, Vec<_>) = expired.iter().partition(woken);
    already.len()
        + pending
        .into_iter()
        .take(RELAYS_PER_SWEEP)
        .filter(|dispatch| {
            // GH #2405: a verifier that asked a question left a supervisor_call,
            // not silence; the retry reclaims its expired claim on this dispatch.
            let asked = cas_store::get_verification_for_dispatch(cas_dir, &dispatch.id)
                .ok().flatten().is_some_and(|verdict| verdict.status == cas_types::VerificationStatus::SupervisorCall);
            let detail = if asked {
                format!(
                    "Verification dispatch {} for {} passed its deadline {} with its verifier's question unanswered. Retry the close or merge that opened it to restart Cassy's daemon-owned verifier on this exact dispatch, or answer it directly. {}",
                    dispatch.id,
                    dispatch.task_id,
                    dispatch.deadline_at.to_rfc3339(),
                    crate::mcp::tools::core::workflow::premerge_verification::direct_verdict(dispatch),
                )
            } else {
                // cas-aeda: deadlines move only on observed progress, up to one
                // ceiling, so a held claim that expired names which stopped it.
                let why = if dispatch.deadline_at >= dispatch.requested_at + DISPATCH_CEILING {
                    format!(" (verifier_review_ceiling: its verifier reached the {}-minute review ceiling)", DISPATCH_CEILING.num_minutes())
                } else if dispatch.verifier_agent_id.is_some() {
                    " (verifier_no_progress: Cassy saw no transcript, heartbeat or lane progress from its verifier, so the deadline was not extended)".to_string()
                } else {
                    String::new()
                };
                format!(
                    "Verification dispatch {} for {} passed its deadline {} with no verdict{why}. Retry the close or merge that opened it to start Cassy's daemon-owned verifier, or record the verdict directly on mechanical evidence, then finish the close.",
                    dispatch.id,
                    dispatch.task_id,
                    dispatch.deadline_at.to_rfc3339()
                )
            };
            let overdue = (now - dispatch.deadline_at).num_seconds().max(0) as u64;
            matches!(
                enqueue_worker_attention_relay_detail(
                    cas_dir,
                    KIND,
                    "supervisor",
                    Some(&dispatch.task_id),
                    Some(overdue),
                    &detail,
                    &dispatch.id,
                ),
                WorkerAttentionRelayOutcome::Persisted { .. }
            )
        })
        .count()
}
