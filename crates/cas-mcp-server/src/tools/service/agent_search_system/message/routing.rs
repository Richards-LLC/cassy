use crate::mcp::tools::service::imports::*;

pub(crate) fn resolve_worker_supervisor_target(
    agent_store: &dyn cas_store::AgentStore,
    factory_session: Option<&str>,
) -> Option<crate::mcp::tools::core::task::lifecycle::supervisor_push::OwningSupervisor> {
    let session = factory_session.map(str::trim).filter(|session| !session.is_empty())?;
    crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_worker_supervisor(
        agent_store,
        Some(session),
    )
}

/// These values are CAS-generated queue-source labels, never agent names.
/// Plain names intentionally stay on the queue-before-register path: a
/// supervisor may send a worker assignment before its registration lands.
pub(crate) fn target_is_reserved_source(target: &str) -> bool {
    let target = target.trim().to_ascii_lowercase();
    target.is_empty()
        || target == "director-generated"
        || target.starts_with("director-generated:")
        || [
            "lifecycle:",
            "lifecycle-wake:",
            "verification-dispatch:",
        ]
        .iter()
        .any(|prefix| target.starts_with(prefix))
}

/// cas-009c: how a row named by `in_reply_to` relates to this send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplyReference {
    /// The counterparty's row to this sender: the reply answers it, and
    /// acknowledges it.
    DirectReply,
    /// A row in the same conversation that this reply cites without
    /// answering: the sender's own earlier row to the counterparty or to
    /// all workers, the counterparty's broadcast, or a row CAS itself wrote
    /// to the sender (lifecycle, verification dispatch, director, delivery
    /// watchdog).
    Thread,
}

/// Classify a prior row against the two parties' names. `counterparty` and
/// `me` list every name each side's rows may carry; empty entries are
/// ignored. `None` means the row belongs to someone else's conversation.
pub(super) fn classify_reply_reference(
    prior_source: &str,
    prior_target: &str,
    counterparty: &[&str],
    me: &[&str],
) -> Option<ReplyReference> {
    let is = |name: &str, names: &[&str]| {
        names
            .iter()
            .any(|candidate| !candidate.is_empty() && candidate.eq_ignore_ascii_case(name))
    };
    let broadcast = prior_target.eq_ignore_ascii_case("all_workers");
    let cas_generated = target_is_reserved_source(prior_source)
        || ["director", "delivery-watchdog"]
            .iter()
            .any(|source| prior_source.eq_ignore_ascii_case(source));
    if is(prior_source, counterparty) && is(prior_target, me) {
        Some(ReplyReference::DirectReply)
    } else if (is(prior_source, me) && (is(prior_target, counterparty) || broadcast))
        || (is(prior_source, counterparty) && broadcast)
        || (cas_generated && (is(prior_target, me) || broadcast))
    {
        Some(ReplyReference::Thread)
    } else {
        None
    }
}

/// Which `source` a queued row must carry (cas-5087).
///
/// A supervisor's outbound rows are stamped `source="supervisor"` — the right
/// answer for a worker, which has exactly one and reads "from supervisor" as
/// its chain of command. It is the WRONG answer for a supervisor recipient:
/// the peer-supervisor wake allowance (cas-15f2) resolves `source` against the
/// agent roster by name, and no live supervisor is *named* "supervisor"
/// (`noble-lynx-44`, `fast-kestrel-6`), so that lookup always failed and the
/// wake could never fire. Routing the row to the right session then delivered
/// it into an inbox nobody was woken to read — the polling-discovery failure
/// the wake slice exists to end.
///
/// So when both ends are supervisors, name the sender. It is also the only
/// legible answer on a clone with two of them, where "from supervisor" does
/// not say WHICH. Worker-facing rows are untouched.
pub(super) fn row_source(
    display_name: &str,
    sender: Option<&cas_types::Agent>,
    target_agent: Option<&cas_types::Agent>,
) -> String {
    use cas_types::AgentRole;
    let both_supervisors = sender.is_some_and(|agent| agent.role == AgentRole::Supervisor)
        && target_agent.is_some_and(|agent| agent.role == AgentRole::Supervisor);
    match sender.filter(|_| both_supervisors) {
        Some(sender) if !sender.name.trim().is_empty() => sender.name.clone(),
        _ => display_name.to_string(),
    }
}

/// Which `factory_session` a queued row must carry (cas-15f2).
///
/// The row is stamped with the **recipient's** session, never the sender's.
/// Every downstream filter — the daemon's `peek_for_targets`, `inbox_poll`'s
/// `drain_unseen_for_recipient`, turn-start surfacing, and the `worker_status`
/// unseen counter — selects on `factory_session = <observer's own session>`.
/// Stamping at enqueue with the target's session is therefore the single change
/// that makes all four see the row, and it keeps every cross-session isolation
/// test true: the row genuinely belongs to the recipient's session, so nothing
/// leaks into a session that was not addressed.
///
/// Before this, `message_send` stamped the sender's `CAS_FACTORY_SESSION` while
/// validating the target against a session-blind name lookup, so a supervisor
/// addressing a supervisor in another session got an optimistic "enqueued
/// (target is registered)" for a row no daemon could ever select: the sender's
/// daemon matched the session but not its roster, the recipient's daemon
/// matched its roster but not the session. The row sat at
/// `stage=enqueued / awaiting_delivery` until the sender-side 15-minute poison
/// sweep abandoned it as `abandoned_unknown_target`.
///
/// Logical fan-out names stay sender-scoped: `all_workers` is a broadcast to
/// *this* factory, and `supervisor` / `director` resolve within the caller's own
/// session. Only a concrete registered agent redirects the stamp.
pub(super) fn row_factory_session(
    resolved_target: &str,
    target_agent: Option<&cas_types::Agent>,
    sender_session: Option<&str>,
) -> Option<String> {
    if matches!(
        resolved_target.to_ascii_lowercase().as_str(),
        "all_workers" | "supervisor" | "director"
    ) {
        return sender_session.map(str::to_owned);
    }
    target_agent
        .and_then(|agent| agent.factory_session.clone())
        .filter(|session| !session.trim().is_empty())
        .or_else(|| sender_session.map(str::to_owned))
}

impl CasService {
    pub(super) fn route_worker_message(
        &self,
        target: String,
        factory_session: Option<&str>,
        worker: Option<&cas_types::Agent>,
    ) -> Result<(String, Option<String>), McpError> {
        let resolve_supervisor_name = || -> Option<String> {
            use crate::store::open_agent_store;
            use cas_types::{AgentRole, AgentStatus};
            let store = open_agent_store(&self.inner.cas_root).ok();
            if let (Some(store), Some(session)) = (store.as_ref(), factory_session) {
                // Do not let CAS_SUPERVISOR_NAME or roster order override a
                // worker's registered factory owner.
                return resolve_worker_supervisor_target(store.as_ref(), Some(session))
                    .map(|supervisor| supervisor.name);
            }
            if let Ok(name) = std::env::var("CAS_SUPERVISOR_NAME") {
                if !name.trim().is_empty() {
                    return Some(name);
                }
            }
            store?.list(None).ok().and_then(|agents| {
                agents
                    .into_iter()
                    .find(|a| {
                        a.role == AgentRole::Supervisor
                            && (a.status == AgentStatus::Active || a.status == AgentStatus::Idle)
                    })
                    .map(|a| a.name)
            })
        };

        let mut peer_supervisor_copy = None;
        let resolved_target = if target.eq_ignore_ascii_case("supervisor") {
            let agents = self.inner.open_agent_store()?.list(None).map_err(|error|
                Self::error(ErrorCode::INTERNAL_ERROR, format!("Could not read supervisor registry: {error}")))?;
            crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_worker_supervisor_from_agents(
                &agents, factory_session,
            ).map_err(|reason| {
                let supervisors: Vec<_> = agents.iter()
                    .filter(|agent| agent.role == cas_types::AgentRole::Supervisor)
                    .map(|agent| serde_json::json!({
                        "id": agent.id, "name": agent.name, "factory_session": agent.factory_session,
                        "status": agent.status, "live": crate::supervisor_notices::is_live(agent),
                        "last_heartbeat": agent.last_heartbeat,
                    })).collect();
                let detail = match reason {
                    "owner_unavailable" => "the registered owner is unavailable or its heartbeat has expired; restore that supervisor or rebind the worker",
                    "ambiguous_owner" => "multiple live supervisor names could own this session; resolve the competing registrations",
                    _ => "no live owner is registered for this session; restore its supervisor or repair the session binding",
                };
                let mut error = Self::error(ErrorCode::INVALID_REQUEST, crate::gates::tag("H-45", format!(
                    "Cannot resolve 'supervisor' for factory session {}: {detail}.",
                    factory_session.unwrap_or("none"),
                )));
                error.data = Some(serde_json::json!({
                    "rule_id": "worker_supervisor_unresolved", "reason": reason,
                    "factory_session": factory_session, "supervisors": supervisors,
                }));
                error
            })?.name
        } else if target.eq_ignore_ascii_case("all_workers") {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                crate::gates::tag("H-45", "Workers cannot broadcast to all_workers"),
            ));
        } else {
            let supervisor_name = resolve_supervisor_name();
            // An explicit supervisor name is a valid same-clone recipient
            // whenever that supervisor is live. This is distinct from
            // the logical `supervisor` target, which resolves to the
            // worker's own factory session above.
            let named_supervisor_is_registered = crate::store::open_agent_store(
                &self.inner.cas_root,
            )
                    .ok()
                    .and_then(|store| store.list(None).ok())
                    .is_some_and(|agents| {
                        agents.iter().any(|agent| {
                            agent.role == cas_types::AgentRole::Supervisor
                                && (agent.status == cas_types::AgentStatus::Active
                                    || agent.status == cas_types::AgentStatus::Idle)
                                && agent.name.eq_ignore_ascii_case(&target)
                        })
                    });
            if named_supervisor_is_registered {
                target
            } else {
                // cas-5068 / GH #335: peer contact is a narrow,
                // supervisor-visible collision-warning lane, not general
                // worker chat. Environment names alone must not grant
                // cross-session access; both sides are typed store rows.
                use crate::store::open_agent_store;
                use cas_types::AgentRole;

                let session = factory_session.ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_REQUEST,
                        "Workers can only message their supervisor or a same-session registered peer; this caller has no named factory session. Use target='supervisor' instead",
                    )
                })?;
                let source_agent = worker.filter(|agent| {
                    agent.role == AgentRole::Worker
                        && agent.factory_session.as_deref() == Some(session)
                }).ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_REQUEST,
                        "Workers can only message their supervisor or a same-session registered peer; this caller is not a registered worker in the current factory session. Use target='supervisor' instead",
                    )
                })?;
                let agent_store = open_agent_store(&self.inner.cas_root).map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to resolve peer message scope: {error}"),
                    )
                })?;
                let agents = agent_store.list(None).map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to resolve peer message scope: {error}"),
                    )
                })?;
                let peer = agents.iter().find(|agent| {
                    agent.role == AgentRole::Worker
                        && agent.id != source_agent.id
                        && agent.name.eq_ignore_ascii_case(&target)
                        && agent.factory_session.as_deref() == Some(session)
                }).ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_REQUEST,
                        format!(
                            "Workers can only message their supervisor or another registered worker in factory session '{session}'. Use target='supervisor' for '{}'",
                            supervisor_name.unwrap_or_else(|| "<supervisor>".to_string())
                        ),
                    )
                })?;
                let supervisor = agents.iter().find(|agent| {
                    agent.role == AgentRole::Supervisor
                        && agent.factory_session.as_deref() == Some(session)
                }).ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_REQUEST,
                        "Peer messages require a registered supervisor in the same factory session; use target='supervisor' instead",
                    )
                })?;
                peer_supervisor_copy = Some(supervisor.name.clone());
                peer.name.clone()
            }
        };
        Ok((resolved_target, peer_supervisor_copy))
    }
}
