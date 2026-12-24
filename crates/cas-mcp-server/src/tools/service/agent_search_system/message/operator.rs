use super::{
    COMMANDER_REPLY_CONTRACT_POINTER, COMMANDER_SOURCE_PREFIX, commander_reply_framing,
    operator_turn_waiting_for_commander,
};
use crate::tools::service::imports::*;
use cas_delivery::factory_wire::protocol::{OperatorReplyPayload, OperatorTurnKind, valid_secret_name};

/// The wire kind of a message `kind` a supervisor may send. `Progress` is
/// written by the daemon only, so it is not one of them.
fn operator_turn_kind(kind: &str) -> Option<OperatorTurnKind> {
    Some(match kind {
        "answer" => OperatorTurnKind::Answer,
        "status" => OperatorTurnKind::Status,
        "receipt" => OperatorTurnKind::Receipt,
        "ask" => OperatorTurnKind::Ask,
        "blocker" => OperatorTurnKind::Blocker,
        "secret" => OperatorTurnKind::Secret,
        _ => return None,
    })
}

/// cas-e06d: every operator kind the coordination schema publishes maps to a
/// Commander wire kind.
#[test]
fn every_published_operator_kind_has_a_wire_kind() {
    for kind in super::OPERATOR_MESSAGE_KINDS {
        assert!(operator_turn_kind(kind).is_some(), "{kind}");
    }
}

fn commander_alias_reply_hint() -> String {
    format!("Follow the reply instructions on the verified message.\n{COMMANDER_REPLY_CONTRACT_POINTER}")
}

/// Call only from inbox branches that actually include the full body.
pub(super) fn inbox_body_framing(
    root: &std::path::Path,
    queue: &dyn cas_store::PromptQueueStore,
    message: &cas_store::QueuedPrompt,
) -> String {
    let route = match queue.record_supervisor_body(message) {
        Ok(()) => Some(root),
        Err(error) => {
            tracing::warn!(%error, id = message.id, "could not record Commander inbox render");
            None
        }
    };
    commander_reply_framing(route, message).unwrap_or_default()
}

pub(super) struct OperatorRoute<'a> {
    pub(super) factory_session: Option<&'a str>,
    pub(super) commander_selector: Option<&'a str>,
    pub(super) display_name: &'a str,
    pub(super) environment_name: Option<&'a str>,
    pub(super) registered_name: Option<&'a str>,
}

impl CasService {
    /// cas-207e: the deadline of a Commander ask is a time reminder owned by
    /// the supervisor; `fire_reminder` delivers it as a blocker-class wake.
    fn schedule_ask_deadline(
        &self,
        ask_id: i64,
        secs: i64,
        default: &str,
        factory_session: &str,
    ) -> Result<i64, McpError> {
        let internal = |what: &str, error: String| {
            Self::error(ErrorCode::INTERNAL_ERROR, format!("{what}: {error}"))
        };
        let owner_id = self
            .inner
            .get_agent_id()
            .map_err(|e| internal("Failed to get agent ID", e.to_string()))?;
        let origin_session = std::env::var("CAS_SESSION_ID")
            .ok()
            .filter(|session| !session.trim().is_empty())
            .unwrap_or_else(|| owner_id.clone());
        crate::store::open_reminder_store(&self.inner.cas_root)
            .map_err(|e| internal("Failed to open reminder store", e.to_string()))?
            .create_with_scope(
                &owner_id,
                None,
                &format!(
                    "Operator ask #{ask_id} reached its deadline unanswered. Proceed now with the default: {default}. Then report what you did to the operator."
                ),
                cas_store::ReminderTriggerType::Time,
                Some(chrono::Utc::now() + chrono::Duration::seconds(secs)),
                None,
                Some(&serde_json::json!({ "operator_ask": ask_id })),
                0,
                Some(factory_session),
                Some(&origin_session),
                false,
                None,
            )
            .map_err(|e| internal("Failed to schedule the ask deadline", e.to_string()))
    }

    // Commander turns are a separate recipient lane. They remain
    // supervisor-only; answer turns must point at a live, hub-stamped
    // operator row, while status/receipt/ask/blocker turns may be sent
    // without a preceding operator prompt.
    pub(super) fn send_operator_message(
        &self,
        queue: &dyn cas_store::PromptQueueStore,
        mut req: AgentRequest,
        message: String,
        summary: String,
        options: Vec<String>,
        route: OperatorRoute<'_>,
    ) -> Result<CallToolResult, McpError> {
        // A commander:<label> target is a convenience alias for the verified
        // operator lane. Resolve the newest matching Commander row while it
        // is still available even if inbox polling already marked it seen.
        // The reply then follows the row's paired device, never the client
        // supplied label.
        if let Some(selector) = route.commander_selector {
            let session = route
                .factory_session
                .filter(|session| !session.trim().is_empty())
                .ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "target='commander:{selector}' requires an active factory session. \
                             Once a verified Commander message exists:\n{}",
                            commander_alias_reply_hint()
                        ),
                    )
                })?;
            let mut supervisor_targets = vec!["supervisor", route.display_name];
            if let Some(name) = route.environment_name
                && !supervisor_targets
                    .iter()
                    .any(|target| target.eq_ignore_ascii_case(name))
            {
                supervisor_targets.push(name);
            }
            if let Some(name) = route.registered_name
                && !supervisor_targets
                    .iter()
                    .any(|target| target.eq_ignore_ascii_case(name))
            {
                supervisor_targets.push(name);
            }
            let prior = queue
                .latest_verified_operator_message(session, selector, &supervisor_targets)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Failed to resolve verified Commander message for \
                             target='commander:{selector}': {error}"
                        ),
                    )
                })?
                .ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "No verified Commander message from '{selector}' is addressed to \
                             this supervisor. After a verified Commander row arrives:\n{}",
                            commander_alias_reply_hint()
                        ),
                    )
                })?;
            if let Some(explicit) = req.in_reply_to
                && explicit != prior.id
            {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "target='commander:{selector}' resolves to notification_id={} \
                         (not in_reply_to={explicit}).\n{}",
                        prior.id, commander_alias_reply_hint()
                    ),
                ));
            }
            req.in_reply_to = Some(prior.id);
        }

        let kind = req.kind.as_deref().unwrap_or("answer");
        let wire_kind = operator_turn_kind(kind).ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "invalid operator kind '{kind}'; expected {}",
                    super::OPERATOR_MESSAGE_KINDS.join("|"),
                ),
            )
        })?;
        // cas-1996: a secret request names the credential in `summary`,
        // which becomes its file name. Commander saves the pasted value
        // on this machine and replies with the path only.
        if kind == "secret" && !valid_secret_name(summary.trim()) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "kind=secret needs summary=<NAME>: 1-64 letters, digits, '_', '.' or '-', not starting with '.' (it becomes the file name); put what it is for and how to create it in message",
            ));
        }
        // cas-207e: an ask may carry a deadline (remind_delay_secs) and the
        // default action it proceeds with (remind_message). At the
        // deadline a blocker-class wake tells the supervisor to proceed.
        let ask_deadline = match (
            req.remind_delay_secs,
            req.remind_message.as_deref().map(str::trim),
        ) {
            (None, None) => None,
            (Some(secs), Some(default)) if kind == "ask" && secs > 0 && !default.is_empty() => {
                Some((secs, default.to_string()))
            }
            _ => {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "a Commander deadline needs kind=ask, remind_delay_secs > 0 (the deadline) and remind_message (the default action)",
                ));
            }
        };
        let prior = if kind == "answer" {
            let notification_id = req.in_reply_to.ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "target='operator' kind=answer requires in_reply_to=<Commander notification_id>",
                )
            })?;
            Some(
                queue
                    .queued_prompt(notification_id)
                    .map_err(|error| {
                        Self::error(
                            ErrorCode::INTERNAL_ERROR,
                            format!(
                                "Failed to inspect Commander notification {notification_id}: {error}"
                            ),
                        )
                    })?
                    .ok_or_else(|| {
                        Self::error(
                            ErrorCode::INVALID_PARAMS,
                            format!(
                                "in_reply_to notification {notification_id} does not exist"
                            ),
                        )
                    })?,
            )
        } else {
            None
        };
        // cas-e829: a turn belongs to the session it is sent from. The
        // answered row may come from another session, including one that
        // has ended; `in_reply_to` then only refers to it. Inheriting its
        // session would write into a thread nobody is viewing, or queue
        // to a dead session that can never deliver.
        let factory_session = route
            .factory_session
            .filter(|session| !session.trim().is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "target='operator' requires an active factory session",
                )
            })?;
        if let Some(prior) = prior.as_ref() {
            let notification_id = req.in_reply_to.expect("answer kind requires reply id");
            let inherited = self
                .inner
                .get_agent_id()
                .ok()
                .and_then(|agent_id| {
                    use cas_store::AgentStore as _;
                    let store = cas_store::SqliteAgentStore::open(&self.inner.cas_root).ok()?;
                    let agent = store.get(&agent_id).ok()?;
                    store.inherited_asks_for_supervisor(&agent).ok()
                })
                .unwrap_or_default();
            if prior.source.starts_with(COMMANDER_SOURCE_PREFIX) {
                if prior
                    .origin
                    .as_ref()
                    .and_then(cas_store::QueueOrigin::verified_device_id)
                    .filter(|device_id| !device_id.trim().is_empty())
                    .is_none()
                {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "in_reply_to notification {notification_id} has no verified paired-device origin"
                        ),
                    ));
                }
                let expected_targets = [
                    "supervisor",
                    route.environment_name.unwrap_or_default(),
                    route.registered_name.unwrap_or_default(),
                ];
                let direct_target = expected_targets
                    .iter()
                    .filter(|target| !target.is_empty())
                    .any(|target| prior.target.eq_ignore_ascii_case(target));
                let inherited_commander = inherited
                    .iter()
                    .any(|ask| ask.id == prior.id && ask.is_commander());
                if !direct_target && !inherited_commander {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "in_reply_to notification {notification_id} targets {}, not this supervisor",
                            prior.target
                        ),
                    ));
                }
            } else if prior.source == "terminal"
                && prior.target == "terminal-history"
                && prior.processed_at.is_some()
            {
                let same_session = prior.factory_session.as_deref() == Some(factory_session);
                let inherited_terminal = inherited
                    .iter()
                    .any(|ask| ask.id == prior.id && ask.is_terminal());
                if !same_session && !inherited_terminal {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "in_reply_to notification {notification_id} belongs to another session and was not inherited by this supervisor"
                        ),
                    ));
                }
            } else {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "in_reply_to notification {notification_id} is not a Commander or terminal operator message"
                    ),
                ));
            }
        }
        let reply_to_session = prior
            .as_ref()
            .and_then(|prior| prior.factory_session.as_deref())
            .map(str::trim)
            .filter(|session| !session.is_empty() && *session != factory_session)
            .map(str::to_owned);
        let device_id = if let Some(prior) = prior.as_ref() {
            prior
                .origin
                .as_ref()
                .and_then(cas_store::QueueOrigin::verified_device_id)
                .map(str::to_owned)
        } else {
            queue
                .latest_verified_operator_device(factory_session)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to resolve the latest Commander device: {error}"),
                    )
                })?
        };
        let operator_label = prior.as_ref().and_then(|prior| {
            prior
                .source
                .strip_prefix(COMMANDER_SOURCE_PREFIX)
                .and_then(|label| label.rsplit_once('@').map(|(operator, _)| operator.trim()))
                .filter(|operator| !operator.is_empty())
                .map(str::to_owned)
        });
        let attachments = if let Some(artifact_id) = req.attachment.as_deref() {
            let artifact_id = artifact_id.trim();
            if artifact_id.is_empty() {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "attachment must be a non-empty published artifact id",
                ));
            }
            let store = cas_store::SqliteArtifactStore::open(&self.inner.cas_root)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to open the artifact store: {error}"),
                    )
                })?;
            let stored = store.get(artifact_id).map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to inspect published artifact '{artifact_id}': {error}"),
                )
            })?.ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("published artifact '{artifact_id}' does not exist"),
                )
            })?;
            let artifact = cas_types::ArtifactRef {
                artifact_id: stored.id,
                name: stored.name,
                mime: stored.mime,
                size_bytes: stored.size_bytes,
                sha256: stored.sha256,
            };
            artifact.validate().map_err(|error| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("published artifact '{artifact_id}' is invalid: {error}"),
                )
            })?;
            vec![artifact]
        } else {
            Vec::new()
        };
        let reply_to = req.in_reply_to;
        let wire_device_id = device_id.clone().unwrap_or_else(|| "*".to_string());
        let payload = serde_json::to_string(&OperatorReplyPayload {
            answered_ids: Vec::new(),
            schema_version: 2,
            reply_to,
            message: message.clone(),
            summary: summary.clone(),
            device_id: wire_device_id.clone(),
            operator_label,
            kind: wire_kind,
            attachments: attachments.clone(),
            options,
            reply_to_session,
            task_id: req.task_id.clone(),
        })
        .map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to encode Commander reply: {error}"),
            )
        })?;
        // Presence is a sampled transport hint, not permission to save an
        // answer. The atomic thread/outbox write below survives daemon
        // replacement and is replayed with the same notification ID.
        let held = operator_turn_waiting_for_commander(
            &self.inner.cas_root, factory_session, chrono::Utc::now(),
        );
        // gate[N-31 notice]: Agent message to the operator
        let reply = queue
            .record_operator_turn(&cas_store::OperatorTurn {
                source: "supervisor",
                target: "operator",
                prompt: &payload,
                factory_session: Some(factory_session),
                metadata: cas_store::OperatorTurnMetadata {
                    summary: Some(summary.as_str()),
                    priority: Some(cas_store::NotificationPriority::Normal),
                    origin: Some(&cas_store::QueueOrigin::Daemon),
                    recipient_device_id: device_id.as_deref(),
                    kind: Some(kind),
                    attachments: &attachments,
                    acknowledge_prompt_id: req.in_reply_to,
                    ..Default::default()
                },
            })
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to atomically record Commander reply: {error}"),
                )
            })?;
        let reply_id = reply.id();
        crate::tools::service::mutation_receipt::message_committed(reply_id);
        // cas-2f55: replying to the hub's "saved" message confirms use of
        // a secret the operator chose to delete after use.
        let used = match req.in_reply_to.map(|answered| {
            crate::host::host().confirm_secret_use(&self.inner.cas_root, factory_session, answered)
        }) {
            Some(Ok(removed)) if !removed.is_empty() => {
                format!("\nSecret deleted after use: {}", removed.join(", "))
            }
            Some(Err(error)) => {
                tracing::warn!(%error, "cas-2f55: after-use secret deletion failed");
                "\nSecret deletion after use failed; tell the operator to delete the file".to_string()
            }
            _ => String::new(),
        };
        let deadline = match ask_deadline {
            Some((secs, default)) => {
                let id =
                    self.schedule_ask_deadline(reply_id, secs, &default, factory_session)?;
                format!(
                    "\nDeadline: reminder #{id} wakes you in {secs}s to proceed with the default; cancel it (remind_cancel remind_id={id}) if the operator answers first"
                )
            }
            None => String::new(),
        };
        let (verdict, detail, status) = if held {
            ("held for delivery", "Saved in the operator thread; delivery resumes on reattach.", "held for delivery to")
        } else {
            ("queued", "", "queued for")
        };
        Ok(Self::success(format!(
            "Commander {} {verdict}\n{detail}\nID: {reply_id}\nAnswered notification_id: {}\nDevice: {wire_device_id}\nStatus: {status} {wire_device_id}{deadline}{used}",
            kind,
            req.in_reply_to
                .map_or_else(|| "none".to_string(), |id| id.to_string())
        )))
    }
}
