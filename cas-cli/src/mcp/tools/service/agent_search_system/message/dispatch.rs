use super::operator::OperatorRoute;
use super::receipts::{
    daemon_accepts_notify, deferral_reason, interrupt_held_for_tool_call,
    wait_for_claude_interrupt_delivery, wait_for_send_outcome,
};
use super::routing::{ReplyReference, classify_reply_reference, row_factory_session, row_source};
use super::{COMMANDER_SOURCE_PREFIX, operator_clock_at, peer_copy_text, target_is_reserved_source};
use crate::mcp::tools::service::imports::*;
use crate::prompt_revalidation::{
    assignment_solicited_task_id, assignment_stale_task, urgent_assignment_task_id,
};

fn collapse_message_summary(summary: &str) -> String {
    let mut collapsed = String::with_capacity(summary.len());
    let mut pending_space = false;
    for character in summary.chars() {
        if character.is_control() {
            pending_space |= character.is_whitespace() && !collapsed.is_empty();
            continue;
        }
        if character.is_whitespace() {
            pending_space |= !collapsed.is_empty();
            continue;
        }
        if pending_space {
            collapsed.push(' ');
            pending_space = false;
        }
        collapsed.push(character);
    }
    collapsed
}

pub(super) fn extract_pull_request_number(text: &str) -> Option<u64> {
    for marker in ["pull/", "PR #", "pr #", "Pull Request #"] {
        let mut offset = 0;
        while let Some(relative) = text[offset..].find(marker) {
            let start = offset + relative + marker.len();
            let digits = text[start..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>();
            if !digits.is_empty()
                && let Ok(number) = digits.parse()
            {
                return Some(number);
            }
            offset = start;
        }
    }
    None
}

/// cas-fc42: record a worker's typed ready message on its own task as a
/// progress note, so the director's pre-park readiness check (which reads
/// task notes) sees the claim. Only a message whose first line is the
/// `status: ready` return contract counts; the reader binds its `tip:` to
/// the pushed lane tip, accepting an unambiguous short SHA.
fn record_worker_ready_contract(
    cas_root: &std::path::Path,
    sender: &cas_types::Agent,
    task_id: &str,
    message: &str,
) {
    let body = message.trim_start();
    let body = match body.split_once('\n') {
        Some((first, rest)) if first.starts_with("[CAS reply:") => rest.trim_start(),
        _ => body,
    };
    if body.lines().next().map(str::trim_end) != Some("status: ready") {
        return;
    }
    let Ok(store) = crate::store::open_task_store_local(cas_root) else {
        return;
    };
    let Ok(task) = store.get(task_id) else {
        return;
    };
    if !task
        .assignee
        .as_deref()
        .is_some_and(|assignee| assignee == sender.name || assignee == sender.id)
    {
        return;
    }
    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    let note = format!("[{timestamp}] 📝 PROGRESS {}", body.trim_end());
    if let Err(error) = store.append_note(task_id, &note) {
        tracing::warn!(task_id, %error, "could not record the worker's ready contract");
    }
}

impl CasService {
    /// A worker can request only its own recycle, after the message handler
    /// authenticates both same-session endpoints. Keep the cooldown outside
    /// the registration so it survives replacement and daemon restarts.
    async fn request_worker_respawn(
        &self,
        worker: &cas_types::Agent,
        session: &str,
    ) -> Result<bool, McpError> {
        use std::io::{Read, Seek, Write};
        use sha2::Digest;

        let failure = |error: std::io::Error| {
            Self::error(ErrorCode::INTERNAL_ERROR, format!("Worker respawn admission failed: {error}"))
        };
        let directory = self.inner.cas_root.join("worker-respawns");
        std::fs::create_dir_all(&directory).map_err(failure)?;
        let key = sha2::Sha256::digest(format!("{session}\0{}", worker.name).as_bytes());
        let mut stamp = std::fs::OpenOptions::new().create(true).truncate(false)
            .read(true).write(true).open(directory.join(format!("{key:x}"))).map_err(failure)?;
        match fs2::FileExt::try_lock_exclusive(&stamp) {
            Ok(()) => {},
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(failure(error)),
        }
        let mut previous = String::new();
        stamp.read_to_string(&mut previous).map_err(failure)?;
        let now = chrono::Utc::now().timestamp();
        if !previous.is_empty() {
            let last: i64 = previous.parse().map_err(|error| {
                Self::error(ErrorCode::INTERNAL_ERROR, format!("Invalid worker respawn stamp: {error}"))
            })?;
            if now.saturating_sub(last) < 600 {
                return Ok(false);
            }
        }
        // This is the ordinary recycle safety/recipe admission, scoped to
        // the authenticated worker. No caller-controlled target is forwarded.
        let context = crate::ops::fleet::FleetContext {
            factory_session: Some(session.to_string()),
            owned_workers: Some(std::collections::HashSet::from([worker.name.clone()])),
            supervisor_authorized: true,
            requester_from_env: false,
        };
        let request = serde_json::from_value(serde_json::json!({
            "action": "recycle_worker", "target": worker.name,
        })).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        self.factory_recycle_worker_in(&context, request).await?;
        stamp.rewind().map_err(failure)?;
        stamp.set_len(0).map_err(failure)?;
        stamp.write_all(now.to_string().as_bytes()).map_err(failure)?;
        stamp.sync_all().map_err(failure)?;
        Ok(true)
    }

    pub(in crate::mcp::tools::service) async fn message_send(
        &self,
        req: AgentRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::open_prompt_queue_store;

        let mut req = req;
        let mut respawn_queued = None;
        if req.kind.as_deref() == Some("respawn") {
            // The lifecycle action is automatic; its supervisor copy is
            // always a quiet receipt, including duplicate requests.
            req.wake = Some(false);
            req.urgent = Some(false);
        }
        if req.merge_request.unwrap_or(false)
            && let Some(hold) = cas_store::project_hold::notice(&self.inner.cas_root)
        {
            return Ok(Self::success(hold));
        }

        // cas-6853: broadcast audience policy applies to all_workers only.
        let broadcast_supersede_key = req
            .supersede_key
            .take()
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty());
        let broadcast_sticky = req.sticky.take().unwrap_or(false);
        if (broadcast_supersede_key.is_some() || broadcast_sticky)
            && !req
                .target
                .as_deref()
                .is_some_and(|target| target.trim().eq_ignore_ascii_case("all_workers"))
        {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "supersede_key and sticky apply only to target='all_workers' broadcasts",
            ));
        }

        let target = req.target.take().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                "target required (agent name, 'supervisor', or 'all_workers')",
            )
        })?;
        let options: Vec<String> = req.options.take().unwrap_or_default()
            .into_iter()
            .map(|option| option.trim().to_owned())
            .collect();
        if !options.is_empty() && (target != "operator" || req.kind.as_deref() != Some("ask")) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "options require target='operator' kind=ask",
            ));
        }
        if options.iter().any(String::is_empty) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "ask options must be non-empty labels",
            ));
        }
        let mut message = req.message.take().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "message required — full message body goes in `message`. \
                 Example: {}coordination action=message target=supervisor \
                 summary=\"task blocked\" message=\"cas-abc1 needs ...\"",
                    self.inner.guidance_prefix()
                ),
            )
        })?;
        message = crate::prompt_revalidation::strip_assignment_envelopes(&message).to_owned();
        // Reply IDs and CAS envelopes are transport metadata, not a new ask.
        let blocker_question = req.blocker.unwrap_or(false).then(|| message.trim().to_owned());
        let summary = req
            .summary
            .take()
            .map(|summary| collapse_message_summary(&summary))
            .filter(|summary| !summary.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "summary required — a short one-line preview shown in the UI. \
                 Example: summary=\"task blocked on verification\" (required alongside `message`).",
                )
            })?;

        let commander_target = target.starts_with(COMMANDER_SOURCE_PREFIX);
        let commander_selector = target
            .strip_prefix(COMMANDER_SOURCE_PREFIX)
            .map(str::trim)
            .filter(|selector| !selector.is_empty())
            .map(str::to_owned);
        if commander_target && commander_selector.is_none() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "target='commander:<label>' requires a non-empty Commander label or device",
            ));
        }

        let source = self
            .inner
            .get_agent_id()
            .unwrap_or_else(|_| "unknown".to_string());
        let config = self.inner.load_config();
        // cas-6ee6 (GH #1006 item 1): an over-cap body is refused below unless
        // a supervisor sends it to a factory agent, in which case it spills
        // to an artifact. Identity resolution in between is read-only.
        let over_cap_refusal = crate::mcp::tools::traffic_limits::validate_message_body(
            &source,
            &message,
            &config,
            req.blocker.unwrap_or(false),
            req.merge_request.unwrap_or(false),
            req.task_id.as_deref().unwrap_or("<task-id>"),
        )
        .err();
        // When agent ID lookup fails but CAS_AGENT_NAME is set (factory mode),
        // resolve display_name from the env var so messages show the correct sender.
        let env_agent_name = std::env::var("CAS_AGENT_NAME").ok();
        let agent_from_store = {
            use crate::store::open_agent_store;
            open_agent_store(&self.inner.cas_root).ok().and_then(|store| {
                store.get(&source).ok().or_else(|| {
                    let name = env_agent_name.as_deref()?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    store
                        .list(None)
                        .ok()?
                        .into_iter()
                        .find(|agent| agent.name.eq_ignore_ascii_case(name))
                })
            })
        };
        // The registered row is the explicit identity for this MCP caller.
        // CAS_AGENT_ROLE is only a bootstrap fallback when no row can be
        // resolved; letting it win here can relabel a registered worker as a
        // supervisor when a supervisor-launched test or server shares a
        // process environment.
        let role = agent_from_store
            .as_ref()
            .map(|a| a.role.to_string())
            .or_else(|| std::env::var("CAS_AGENT_ROLE").ok())
            .unwrap_or_else(|| "primary".to_string());
        if req.kind.as_deref() == Some("respawn") && role != "worker" {
            return Err(Self::error(ErrorCode::INVALID_REQUEST,
                "kind=respawn requires a registered worker messaging its same-session supervisor"));
        }
        // Persist this message's classification before folding adds labels
        // and other bodies that no longer look like a pure acknowledgement.
        let quiet_message = req.wake == Some(false)
            || req.kind.as_deref() == Some("receipt")
            || crate::supervisor_message_wakes::pure_ack(&message);
        if quiet_message && role != "worker" {
            message = format!("{}\n{message}", crate::supervisor_message_wakes::QUIET);
        }
        // Resolve cross-machine peers before applying the local inbox cap.
        // Their Cloud body must be readable on the receiving machine: spilling
        // first sent a path on the sender's disk instead of the full text
        // (communication contract P3.6, cas-5c2c). Local messages retain their
        // existing cap/spill policy; peer urgency and identity checks still run.
        if role == "supervisor"
            && let Some(sender) = agent_from_store.as_ref()
            && let Some(sent) = self
                .peer_message_send(
                    sender,
                    &target,
                    &summary,
                    &message,
                    req.in_reply_to,
                    req.urgent.unwrap_or(false),
                    req.kind.as_deref(),
                    req.blocker.unwrap_or(false),
                    req.attachment.as_deref(),
                )
                .await?
        {
            if req.merge_request.unwrap_or(false) && let Some(task) = req.task_id.as_deref() {
                crate::factory_delivery_wake::arm_task_id(&self.inner.cas_root, task, &source);
            }
            return Ok(sent);
        }

        if let Some(refusal) = over_cap_refusal {
            let to_operator = target.eq_ignore_ascii_case("operator") || commander_target;
            if role != "supervisor" || to_operator {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, refusal));
            }
            let sender = agent_from_store
                .as_ref()
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| source.clone());
            message = crate::mcp::tools::traffic_limits::spill_message_to_artifact(
                crate::mcp::tools::traffic_limits::message_spill_root(&self.inner.cas_root, &config).as_deref(),
                req.task_id.as_deref(),
                &sender,
                &target,
                &summary,
                &message,
                crate::mcp::tools::traffic_limits::message_body_limit(
                    &config,
                    req.blocker.unwrap_or(false),
                    req.merge_request.unwrap_or(false),
                ),
                chrono::Utc::now(),
            )
            .map_err(|refusal| Self::error(ErrorCode::INVALID_PARAMS, refusal))?;
        }
        // Wake envelopes are message types, not content. Workers can request
        // a typed status/ready, blocker, or merge action through the fields
        // below; literal tags in their message body must not impersonate the
        // server's suffix when the supervisor wake gate parses the row.
        if role == "worker" {
            message = crate::prompt_revalidation::
                neutralize_worker_authored_envelope_tags(&message);
            // Add CAS's quiet marker only after neutralizing caller tags,
            // so it remains a type marker rather than escaped body text.
            if quiet_message {
                message = format!("{}\n{message}", crate::supervisor_message_wakes::QUIET);
            }
        }
        if role == "worker" && let Some(sender) = agent_from_store.as_ref()
            && let Some(sent) = self.owned_message_send(sender, &target, &summary, &message,
                req.in_reply_to, req.urgent.unwrap_or(false), req.kind.as_deref(),
                req.blocker.unwrap_or(false), req.attachment.as_deref()).await?
        { return Ok(sent); }
        // Same-epic remote workers use project-scope mail only, after local
        // caps and worker-authored authority tags have been neutralized.
        if role == "worker"
            && let Some(sender) = agent_from_store.as_ref()
            && let Some(sent) = self.worker_peer_message_send(
                sender, &target, &summary, &message, req.in_reply_to,
                req.urgent.unwrap_or(false) || req.blocker.unwrap_or(false)
                    || req.merge_request.unwrap_or(false) || req.sticky.unwrap_or(false),
                req.kind.as_deref(), req.attachment.as_deref(),
            ).await?
        {
            return Ok(sent);
        }

        // A shared clone can have two live supervisors and a worker process
        // whose ambient environment was inherited from the wrong harness.
        // The registered caller row is the authoritative owner; the
        // environment remains a compatibility fallback for legacy callers.
        let adopted_supervisor = agent_from_store.as_ref().and_then(|worker| {
            crate::factory_session_scope::adopted_worker_supervisor(&self.inner.cas_root, worker)
        });
        let factory_session = adopted_supervisor
            .as_ref()
            .or(agent_from_store.as_ref())
            .and_then(|agent| agent.factory_session.clone())
            .filter(|session| !session.trim().is_empty())
            .or_else(|| {
                std::env::var("CAS_FACTORY_SESSION")
                    .ok()
                    .filter(|session| !session.trim().is_empty())
            });

        let addressed_logical_supervisor = target.eq_ignore_ascii_case("supervisor");
        let addressed_operator = target.eq_ignore_ascii_case("operator") || commander_target;
        if addressed_operator && role != "supervisor" {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                "Only a registered supervisor may message target='operator'",
            ));
        }
        let (resolved_target, peer_supervisor_copy) = if addressed_operator {
            ("operator".to_string(), None)
        } else if role == "worker" {
            self.route_worker_message(
                target,
                factory_session.as_deref(),
                agent_from_store.as_ref(),
            )?
        } else {
            (target, None)
        };

        if role != "worker" && (resolved_target == "owner" || resolved_target.starts_with("inbox:"))
        {
            use crate::store::{
                NotificationPriority, open_agent_store, open_supervisor_queue_store,
            };
            use cas_types::AgentRole;
            use rusqlite::Connection;
            use std::collections::HashSet;

            let display_name = open_agent_store(&self.inner.cas_root)
                .ok()
                .and_then(|store| store.get(&source).ok())
                .map(|agent| {
                    if agent.role == AgentRole::Supervisor {
                        "supervisor".to_string()
                    } else {
                        agent.name
                    }
                })
                .unwrap_or_else(|| source.clone());

            let inbox_id = if resolved_target == "owner" {
                "owner".to_string()
            } else {
                resolved_target
                    .strip_prefix("inbox:")
                    .unwrap_or("owner")
                    .to_string()
            };

            let engaged = (|| -> std::result::Result<bool, rusqlite::Error> {
                let agent_name = std::env::var("CAS_AGENT_NAME").unwrap_or_default();
                if agent_name.is_empty() {
                    return Ok(false);
                }

                let manager = crate::ui::factory::SessionManager::new();
                let sessions = manager
                    .list_sessions()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;

                let session = sessions
                    .into_iter()
                    .find(|session| session.metadata.supervisor.name == agent_name);

                let Some(session) = session else {
                    return Ok(false);
                };

                let mut targets: HashSet<String> = HashSet::new();
                targets.insert(session.metadata.supervisor.name.clone());
                targets.insert("all_workers".to_string());
                for worker in &session.metadata.workers {
                    targets.insert(worker.name.clone());
                }

                if targets.is_empty() {
                    return Ok(false);
                }

                let db_path = self.inner.cas_root.join("cas.db");
                let conn = Connection::open(&db_path)?;

                let mut target_vec: Vec<String> = targets.into_iter().collect();
                target_vec.sort();
                let placeholders = std::iter::repeat_n("?", target_vec.len())
                    .collect::<Vec<_>>()
                    .join(", ");

                let sql = format!(
                    "SELECT 1 FROM prompt_queue WHERE source = ? AND target IN ({placeholders}) LIMIT 1"
                );
                let mut stmt = conn.prepare(&sql)?;

                let mut params: Vec<Box<dyn rusqlite::ToSql>> =
                    Vec::with_capacity(1 + target_vec.len());
                params.push(Box::new("openclaw".to_string()));
                for target in target_vec {
                    params.push(Box::new(target));
                }

                let mut rows = stmt.query(rusqlite::params_from_iter(
                    params.iter().map(|param| param.as_ref()),
                ))?;
                Ok(rows.next()?.is_some())
            })()
            .unwrap_or(false);

            if !engaged {
                return Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    "External inbox is not engaged for this session yet. Owner must message this factory session first (via OpenClaw) before agents can reply to 'owner'.",
                ));
            }

            let queue = open_supervisor_queue_store(&self.inner.cas_root).map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to open supervisor queue: {error}"),
                )
            })?;

            let payload = serde_json::json!({
                "schema_version": 1,
                "type": "message",
                "from": display_name,
                "message": message,
            })
            .to_string();

            let notification_id = queue
                .notify(&inbox_id, "message", &payload, NotificationPriority::Normal)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to queue external message: {error}"),
                    )
                })?;
            crate::mcp::tools::service::mutation_receipt::message_ref_committed(
                &format!("external-inbox notification {notification_id}"),
            );

            return Ok(Self::success(format!(
                "External message queued\n\nID: {}\nInbox: {}\nFrom: {} ({})\nMessage: {}",
                notification_id,
                inbox_id,
                display_name,
                role,
                truncate_str(&message, 100)
            )));
        }

        let queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open message queue: {error}"),
            )
        })?;

        let display_name = {
            use crate::store::open_agent_store;
            use cas_types::AgentRole;
            let agent_store = open_agent_store(&self.inner.cas_root).ok();
            agent_store
                .and_then(|store| store.get(&source).ok())
                .map(|agent| {
                    if agent.role == AgentRole::Supervisor {
                        "supervisor".to_string()
                    } else {
                        agent.name
                    }
                })
                .or_else(|| env_agent_name.clone())
                .unwrap_or_else(|| source.clone())
        };

        if addressed_operator {
            return self.send_operator_message(
                queue.as_ref(),
                req,
                message,
                summary,
                options,
                OperatorRoute {
                    factory_session: factory_session.as_deref(),
                    commander_selector: commander_selector.as_deref(),
                    display_name: &display_name,
                    environment_name: env_agent_name.as_deref(),
                    registered_name: agent_from_store.as_ref().map(|agent| agent.name.as_str()),
                },
            );
        }

        // Refuse CAS-generated row-source labels before any queue write.
        // Unregistered names may wait only for a matching pending local spawn.
        let resolved_target_agent = {
            use crate::store::open_agent_store;
            open_agent_store(&self.inner.cas_root)
                .ok()
                .and_then(|store| store.list(None).ok())
                .and_then(|agents| {
                    agents
                        .into_iter()
                        .find(|agent| agent.name.eq_ignore_ascii_case(&resolved_target))
                })
        };
        let target_is_registered = resolved_target.eq_ignore_ascii_case("all_workers")
            || resolved_target.eq_ignore_ascii_case("supervisor")
            || resolved_target.eq_ignore_ascii_case("director")
            || resolved_target_agent.is_some();
        if role != "worker" && target_is_reserved_source(&resolved_target) {
            let mut valid_targets = vec![
                "operator".to_string(),
                "supervisor".to_string(),
                "all_workers".to_string(),
                "director".to_string(),
            ];
            if let Ok(store) = crate::store::open_agent_store(&self.inner.cas_root)
                && let Ok(agents) = store.list(None)
            {
                valid_targets.extend(agents.into_iter().map(|agent| agent.name));
            }
            valid_targets.sort_unstable_by_key(|target| target.to_ascii_lowercase());
            valid_targets.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                format!(
                    "Unknown message target '{resolved_target}'. Valid targets: {}. \
                     Nothing was enqueued.",
                    valid_targets
                        .into_iter()
                        .map(|target| format!("'{target}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }

        if !target_is_registered
            && !self.message_target_has_pending_spawn(&resolved_target, factory_session.as_deref())?
        {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                format!("no supervisor or worker named {resolved_target} in this project or its peers. Nothing was enqueued."),
            ));
        }

        // cas-4a27 (GH #334): reply inference intentionally requires a
        // recipient-surfacing receipt, so it cannot turn an unrelated later
        // message into proof that an escalation was read. A supervisor that
        // DID read an escalation needs a precise way to say so. Link this
        // reply to the durable notification explicitly, validate the two
        // endpoints, and render the reference on the worker-facing message.
        // This is strong evidence for exactly one row; the conservative
        // generic reply-inference rule below remains unchanged.
        let explicit_reply_to = req.in_reply_to;
        // Direct replies settle their addressed copy; a broadcast answer
        // settles only this recipient, never the shared row (cas-009c).
        let mut explicit_reply_settles = false;
        let mut explicit_reply_answers_ask = false;
        let mut replied_blocker = None;
        if let Some(notification_id) = explicit_reply_to {
            let prior = queue
                .message_delivery_report(notification_id)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to inspect in_reply_to message {notification_id}: {error}"),
                    )
                })?
                .ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!("in_reply_to notification {notification_id} does not exist"),
                    )
                })?;
            // cas-009c: both parties under every name a row may carry. A
            // supervisor's rows are stored as the logical `supervisor`
            // (display_name above), whatever name the other side typed.
            let counterparty_is_supervisor = addressed_logical_supervisor
                || resolved_target_agent
                    .as_ref()
                    .is_some_and(|agent| agent.role == cas_types::AgentRole::Supervisor);
            let counterparty = [
                resolved_target.as_str(),
                if counterparty_is_supervisor { "supervisor" } else { "" },
            ];
            let me = [
                display_name.as_str(),
                env_agent_name.as_deref().unwrap_or_default(),
                if role == "supervisor" { "supervisor" } else { "" },
            ];
            let reference =
                classify_reply_reference(&prior.source, &prior.target, &counterparty, &me);
            explicit_reply_answers_ask = reference == Some(ReplyReference::DirectReply)
                && prior.factory_session == factory_session
                && crate::supervisor_message_wakes::is_ask(&prior.prompt);
            explicit_reply_settles = reference == Some(ReplyReference::DirectReply)
                || (reference == Some(ReplyReference::Thread)
                    && prior.target.eq_ignore_ascii_case("all_workers")
                    && counterparty.iter().any(|name| !name.is_empty() && name.eq_ignore_ascii_case(&prior.source))
                    && !me.iter().any(|name| !name.is_empty() && name.eq_ignore_ascii_case(&prior.source)));
            match reference {
                Some(ReplyReference::DirectReply) => {
                    replied_blocker = crate::prompt_revalidation::parse_blocker_envelope(&prior.prompt)
                        .filter(|blocker| req.task_id.as_deref().is_none_or(|task_id| {
                            blocker.task_id.as_deref().is_none_or(|id| id == task_id)
                        }));
                    message = format!(
                        "[CAS reply: explicitly acknowledges notification_id={notification_id}]\n{message}"
                    );
                }
                Some(ReplyReference::Thread) => {
                    message = format!(
                        "[CAS reply: in thread with notification_id={notification_id}]\n{message}"
                    );
                }
                None => {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "in_reply_to notification {notification_id} is {} -> {}, which is not in a thread between {resolved_target} and this sender",
                            prior.source, prior.target
                        ),
                    ));
                }
            }
        }

        // P3.8: a worker may explicitly type a status/ready message to its
        // own supervisor as an action wake. Ordinary worker messages remain
        // inbox-only, and the registered same-session endpoints are required
        // before CAS attaches the marker consumed by the wake gate.
        let worker_action_kind = if role == "worker" {
            match req.kind.as_deref() {
                Some("status" | "ready" | "respawn") => {
                    let session = factory_session
                        .as_deref()
                        .filter(|session| !session.trim().is_empty())
                        .ok_or_else(|| {
                            Self::error(
                                ErrorCode::INVALID_REQUEST,
                                "kind=status|ready|respawn requires a registered worker and its same-session supervisor",
                            )
                        })?;
                    let registered_worker = agent_from_store.as_ref().is_some_and(|agent| {
                        agent.role == cas_types::AgentRole::Worker
                            && (agent.factory_session.as_deref() == Some(session)
                                || adopted_supervisor.as_ref().is_some_and(|owner| {
                                    owner.factory_session.as_deref() == Some(session)
                                }))
                    });
                    let same_session_supervisor =
                        resolved_target_agent.as_ref().is_some_and(|agent| {
                            agent.role == cas_types::AgentRole::Supervisor
                                && agent.factory_session.as_deref() == Some(session)
                                && matches!(
                                    agent.status,
                                    cas_types::AgentStatus::Active | cas_types::AgentStatus::Idle
                                )
                        });
                    if !registered_worker || !same_session_supervisor {
                        return Err(Self::error(
                            ErrorCode::INVALID_REQUEST,
                            "kind=status|ready|respawn is only for a registered worker messaging its same-session supervisor",
                        ));
                    }
                    if req.merge_request.unwrap_or(false) || req.blocker.unwrap_or(false) {
                        return Err(Self::error(
                            ErrorCode::INVALID_PARAMS,
                            "kind=status|ready|respawn cannot be combined with merge_request=true or blocker=true",
                        ));
                    }
                    match req.kind.as_deref() {
                        Some("status") => Some(crate::prompt_revalidation::WorkerActionKind::Status),
                        Some("ready") => Some(crate::prompt_revalidation::WorkerActionKind::Ready),
                        _ => {
                            let queued = self.request_worker_respawn(
                                agent_from_store.as_ref().expect("registered worker checked above"),
                                session,
                            ).await?;
                            respawn_queued = Some(queued);
                            let outcome = if queued { "queued" } else { "held by the ten-minute cooldown or an in-flight request" };
                            message = format!("Context respawn for {display_name}: {outcome}. The daemon uses the recorded recipe and preserves task bindings.\n\n{message}");
                            None
                        },
                    }
                }
                Some("receipt" | "answer" | "ask") => None,
                Some(other) => {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "worker messages support status, ready, respawn, receipt, answer or ask; status/ready/respawn require the same-session supervisor, not '{other}'"
                        ),
                    ));
                }
                None => None,
            }
        } else {
            None
        };
        // cas-fc42: the worker's own words, before the wake envelope, so a
        // ready return contract can be recorded on its task below.
        let ready_contract = (worker_action_kind
            == Some(crate::prompt_revalidation::WorkerActionKind::Ready))
        .then(|| message.clone());
        let worker_to_own_supervisor = role == "worker"
            && factory_session.as_deref().is_some_and(|session| !session.trim().is_empty())
            && agent_from_store.as_ref().is_some_and(|agent| agent.role == cas_types::AgentRole::Worker)
            && resolved_target_agent.as_ref().is_some_and(|agent| {
                agent.role == cas_types::AgentRole::Supervisor
                    && agent.factory_session.as_deref() == factory_session.as_deref()
            });
        if worker_to_own_supervisor {
            // Untyped startup readiness needs the same ownership facts as
            // status/ready. This footer grants no extra wake authority.
            // Read current ownership independently of a report's task_id: the
            // report can concern a parked predecessor while its successor runs.
            let tasks = crate::store::open_task_store_local(&self.inner.cas_root)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            let mut identities = vec![display_name.as_str()];
            if let Some(agent) = agent_from_store.as_ref() {
                identities.push(agent.id.as_str());
            }
            let active = tasks.ids_by_assignees_and_statuses(
                &identities, &[cas_types::TaskStatus::InProgress],
            ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            if !active.is_empty() {
                message.push_str(&format!(
                    "\n\n[CAS current assignment: {} is InProgress for {display_name}; the worker is not unassigned.]",
                    active.join(", "),
                ));
            }
        }
        if let Some(kind) = worker_action_kind {
            message = crate::prompt_revalidation::attach_worker_action_envelope(
                &message,
                kind,
                &display_name,
                req.task_id.as_deref(),
            );
        }
        // cas-922d: a worker's ask or answer is the conversation; keep its
        // kind on the row so the supervisor's wake cap and debounce skip it.
        // cas-6c32 (GH #1780 part 1): a linked worker answer gets authority
        // only when its first settlement of a supervisor ask commits below.
        // Persist supervisor ask intent so instructions cannot mint exemptions.
        if role == "supervisor" && req.kind.as_deref() == Some("ask") {
            message = crate::supervisor_message_wakes::attach_waking_kind(&message, "ask");
        }
        let supervisor_answer = role == "supervisor"
            && matches!(req.kind.as_deref(), None | Some("answer"))
            && resolved_target_agent
                .as_ref()
                .is_some_and(|agent| agent.role == cas_types::AgentRole::Worker);
        let linked_worker_reply = worker_to_own_supervisor && explicit_reply_to.is_some();
        if role == "worker"
            && let Some(kind @ ("ask" | "answer")) = req.kind.as_deref()
            && !(kind == "answer" && linked_worker_reply)
        {
            message = crate::supervisor_message_wakes::attach_waking_kind(&message, kind);
        }

        // cas-bc8c: a genuine merge request receives an immutable envelope so
        // transport can suppress it once its requested tip has landed. That
        // envelope is a message type, not a property of the sender's task
        // state: workers must still be able to report a blocker or rejected
        // close after their only parked branch lands (cas-89e1 / GH #328).
        // Therefore an unmarked worker message remains free-form even if it
        // names the one AwaitingMerge task; only an explicit merge request is
        // eligible for revalidation and suppression.
        if role == "worker" && req.merge_request.unwrap_or(false) {
            use crate::mcp::tools::core::task::repo_context::{
                resolve_repo_context, resolve_repo_context_from_local_root,
            };
            use crate::prompt_revalidation::{
                MergeRequestDecision, MergeRequestEnvelope, attach_merge_request_envelope,
                merge_landed_guidance, merge_request_anchor_advanced_note,
                merge_request_request_changes_guidance, revalidate_merge_request,
                select_merge_request_task,
            };
            use crate::store::open_task_store_local;

            let requested_pr_number = extract_pull_request_number(&message)
                .or_else(|| extract_pull_request_number(&summary));

            let merge_context =
                open_task_store_local(&self.inner.cas_root)
                    .ok()
                    .and_then(|store| {
                        let tasks = store
                            .ids_by_assignees_and_statuses(
                                &[&display_name],
                                &[
                                    cas_types::TaskStatus::Open,
                                    cas_types::TaskStatus::InProgress,
                                    cas_types::TaskStatus::Blocked,
                                    cas_types::TaskStatus::AwaitingMerge,
                                ],
                            )
                            .ok()?
                            .into_iter()
                            .map(|id| store.get(&id))
                            .collect::<std::result::Result<Vec<_>, _>>()
                            .ok()?;
                        let active_task = tasks
                            .iter()
                            .find(|task| {
                                task.status == cas_types::TaskStatus::InProgress
                                    && task.assignee.as_deref().is_some_and(|name| {
                                        name.eq_ignore_ascii_case(&display_name)
                                    })
                            })
                            .map(|task| task.id.clone());
                        Some((
                            select_merge_request_task(
                                &tasks,
                                &display_name,
                                req.task_id.as_deref(),
                            )
                            .cloned(),
                        active_task,
                    ))
                });
            let (merge_task, active_task) = merge_context.unwrap_or((None, None));
            if req.task_id.is_none()
                && let Some(active_task) = active_task.as_deref()
            {
                return Ok(Self::success(format!(
                    "Task {active_task} is in progress. Close it before requesting its merge, or supply task_id for an earlier parked delivery. No merge request was queued."
                )));
            }

            if let Some(task) = merge_task
                && let Some(work_target) = task.deliverables.work_target.as_ref()
                && let Ok(repo) = {
                    match resolve_repo_context_from_local_root(&self.inner.cas_root, work_target) {
                        Ok(repo) => {
                            tracing::debug!(
                                task_id = %task.id,
                                resolution = "local_checkout",
                                repo_root = %repo.repo_root.display(),
                                git_common_dir = %repo.git_common_dir.display(),
                                "merge request revalidation selected explicit local checkout"
                            );
                            Ok(repo)
                        }
                        Err(local_error) => {
                            tracing::debug!(
                                task_id = %task.id,
                                resolution = "local_checkout_miss",
                                error = %local_error,
                                "merge request revalidation falling back to host registry"
                            );
                            match resolve_repo_context(&self.inner.cas_root, work_target) {
                                Ok(repo) => {
                                    tracing::debug!(
                                        task_id = %task.id,
                                        resolution = "host_registry_fallback",
                                        repo_root = %repo.repo_root.display(),
                                        git_common_dir = %repo.git_common_dir.display(),
                                        "merge request revalidation selected host registry checkout"
                                    );
                                    Ok(repo)
                                }
                                Err(error) => {
                                    tracing::debug!(
                                        task_id = %task.id,
                                        resolution = "host_registry_miss",
                                        error = %error,
                                        "merge request revalidation could not resolve checkout"
                                    );
                                    Err(error)
                                }
                            }
                        }
                    }
                }
            {
                // GH #986: the envelope's target tip must describe origin,
                // not whatever this shared repository last saw. Refresh the
                // remote-tracking ref first (bounded, best effort; a repo with
                // no origin just keeps its local ref).
                crate::mcp::tools::core::task::lifecycle::close_ops::fetch_parent_branch_best_effort(
                    &repo.repo_root,
                    &repo.target_branch,
                );
                let branch = crate::prompt_revalidation::merge_request_branch(
                    Some(&task),
                    Some(&repo.repo_root),
                );
                let source_is_fresh = if let Some(branch) = branch.as_deref() {
                    match crate::prompt_revalidation::refresh_merge_request_source(
                        &repo.repo_root,
                        branch,
                        task.delivery_mode,
                    ) {
                        Ok(fresh) => fresh,
                        Err(message) => return Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
                    }
                } else { true };
                let branch = if !source_is_fresh {
                    let note = "source freshness unavailable; not checked for already-landed";
                    message = attach_merge_request_envelope(
                        &format!("{message}\n\n{note}"),
                        &MergeRequestEnvelope {
                            task_id: task.id.clone(),
                            branch_tip: task.deliverables.factory_branch_anchor.clone()
                                .or_else(|| branch.as_deref().and_then(|branch| {
                                    crate::prompt_revalidation::resolve_live_branch_tip(&repo.repo_root, branch, None)
                                })).unwrap_or_default(),
                            target_branch: repo.target_branch.clone(),
                            target_branch_tip: crate::prompt_revalidation::resolve_target_branch_tip(
                                &repo.repo_root, &repo.target_branch,
                            ).unwrap_or_default(),
                            anchor_tip: task.deliverables.factory_branch_anchor.clone(),
                            commits_not_on_target_base: 0,
                            pr_number: requested_pr_number,
                            source_freshness_unavailable: Some(note.into()),
                        },
                    );
                    // Preserve the typed wake, but skip cached source/anchor
                    // suppression and automatic anchor advancement below.
                    None
                } else { branch };
                // GH #703: use the live branch tip for a continued unmerged
                // delivery. A parked task's anchor is immutable once its
                // delivery lands or the worker starts another task on this
                // mutable branch; revalidating the live tip then would claim
                // the other task's commits for this one.
                let recorded_anchor = task.deliverables.factory_branch_anchor.clone();
                let other_task_active = active_task
                    .as_deref()
                    .is_some_and(|active_id| active_id != task.id);
                if task.status == cas_types::TaskStatus::AwaitingMerge
                    && source_is_fresh
                    && other_task_active
                    && recorded_anchor.is_none()
                {
                    return Ok(Self::success(format!(
                        "Task {} is parked without an immutable delivery anchor while another task is in progress. No merge request was queued; ask the supervisor to reconcile its delivery.",
                        task.id
                    )));
                }
                let anchor_integrated = source_is_fresh && recorded_anchor.as_deref().is_some_and(|anchor| {
                    matches!(
                        revalidate_merge_request(
                            &repo.repo_root,
                            anchor,
                            &repo.target_branch,
                        ),
                        MergeRequestDecision::AlreadyIntegrated { .. }
                    )
                });
                // A rebase rewrites the old delivery's commit IDs, so its
                // pushed head cannot descend from the recorded anchor. On a
                // fresh, dedicated per-task push branch, with no active
                // sibling task and an unmerged anchor, the branch itself is
                // the delivery identity; report its live origin head instead
                // of freezing the now-retired SHA. Keep the stricter
                // attribution rule for shared worker branches.
                let rebased_task_scoped_branch = task.status
                    == cas_types::TaskStatus::AwaitingMerge
                    && task.delivery_mode == cas_types::DeliveryMode::PushBranch
                    && source_is_fresh
                    && recorded_anchor.is_some()
                    && !other_task_active
                    && !anchor_integrated
                    && task.assignee.as_deref().is_some_and(|assignee| {
                        let expected = format!("factory/{assignee}-{}", task.id);
                        branch.as_deref() == Some(expected.as_str())
                    });
                // cas-ba4a: on shared worker branches, the live tip replaces
                // a parked anchor only when it descends from it with this
                // task's commits alone. A sibling task that is Open or Blocked
                // (no active lease) could otherwise be requested as this delivery.
                let live_tip_continues_delivery = task.status
                    == cas_types::TaskStatus::AwaitingMerge
                    && recorded_anchor.is_some()
                    && branch
                        .as_deref()
                        .and_then(|branch| {
                            crate::prompt_revalidation::resolve_live_branch_tip(
                                &repo.repo_root,
                                branch,
                                recorded_anchor.as_deref(),
                            )
                        })
                        .and_then(|live_tip| {
                            self.inner.eligible_awaiting_merge_advance(
                                &task,
                                &repo.repo_root,
                                Some(&live_tip),
                            )
                        })
                        .is_some();
                let frozen_anchor = (task.status == cas_types::TaskStatus::AwaitingMerge
                    && (other_task_active
                        || anchor_integrated
                        || (!live_tip_continues_delivery && !rebased_task_scoped_branch)))
                    .then(|| recorded_anchor.clone())
                    .flatten();
                // GH #1022: only a landed anchor with no other active task can
                // hide same-task commits pushed after the merge.
                let frozen_on_landed_anchor =
                    frozen_anchor.is_some() && anchor_integrated && !other_task_active;
                if let Some(branch) = branch
                    && let Some(branch_tip) = frozen_anchor.or_else(|| {
                        let live = crate::prompt_revalidation::resolve_live_branch_tip(
                            &repo.repo_root,
                            &branch,
                            recorded_anchor.as_deref(),
                        )?;
                        // cas-afa9: a parked delivery is judged by a live tip
                        // only when that tip contains it; a recorded branch
                        // from an earlier cycle is not this delivery.
                        Some(match recorded_anchor.as_deref() {
                            Some(anchor)
                                if task.status == cas_types::TaskStatus::AwaitingMerge
                                    && !rebased_task_scoped_branch =>
                            {
                                crate::prompt_revalidation::merge_request_judged_tip(
                                    &repo.repo_root,
                                    Some(live),
                                    anchor,
                                )
                            }
                            _ => live,
                        })
                    })
                {
                    if task.status != cas_types::TaskStatus::AwaitingMerge
                        && task
                            .deliverables
                            .declined_factory_anchors()
                            .iter()
                            .any(|anchor| anchor == &branch_tip)
                    {
                        return Ok(Self::success(merge_request_request_changes_guidance(
                            &task.id,
                            &branch_tip,
                            task.status,
                        )));
                    }
                    match revalidate_merge_request(
                        &repo.repo_root,
                        &branch_tip,
                        &repo.target_branch,
                    ) {
                        MergeRequestDecision::AlreadyIntegrated { target_tip } => {
                            if frozen_on_landed_anchor
                                && let Some(live_tip) =
                                    crate::prompt_revalidation::resolve_live_branch_tip(
                                        &repo.repo_root,
                                        &branch,
                                        recorded_anchor.as_deref(),
                                    )
                                    .filter(|live_tip| *live_tip != branch_tip)
                                && matches!(
                                    revalidate_merge_request(
                                        &repo.repo_root,
                                        &live_tip,
                                        &repo.target_branch,
                                    ),
                                    MergeRequestDecision::Pending { .. }
                                )
                            {
                                return Ok(Self::success(
                                    crate::prompt_revalidation::merge_request_beyond_landed_anchor_guidance(
                                        &task.id,
                                        &branch_tip,
                                        &live_tip,
                                        &repo.target_branch,
                                    ),
                                ));
                            }
                            return Ok(Self::success(merge_landed_guidance(
                                &task.id,
                                &branch_tip,
                                &repo.target_branch,
                                &target_tip,
                            )));
                        }
                        MergeRequestDecision::Pending { target_tip } => {
                            // cas-749f: composing an envelope does not advance
                            // the durable park or prove the new tip's checks.
                            // The merge gate reads the persisted anchor, so
                            // require close to reconcile it before queueing.
                            if task.status == cas_types::TaskStatus::AwaitingMerge
                                && let Some(anchor) = recorded_anchor.as_deref()
                                && anchor != branch_tip
                            {
                                return Ok(Self::success(format!(
                                    "MERGE REQUEST REQUIRES RE-PARK: {} is parked at {anchor}, but its pushed source is {branch_tip}. No merge request was queued and no anchor was advanced. Re-run `{}task action=close id={}` at {branch_tip} with checks for that tip, then send the merge request again.",
                                    task.id,
                                    crate::mcp::tools::core::guidance::caller_prefix(),
                                    task.id,
                                )));
                            }
                            let anchor_tip = recorded_anchor
                                .as_deref()
                                .filter(|anchor| *anchor != branch_tip)
                                .map(str::to_string);
                            if let Some(previous_anchor) = anchor_tip.as_deref() {
                                message = format!(
                                    "{message}\n\n{}",
                                    merge_request_anchor_advanced_note(
                                        previous_anchor,
                                        &branch_tip,
                                    )
                                );
                            }
                            let commits_not_on_target_base =
                                crate::mcp::tools::core::task::lifecycle::close_ops::count_unmerged_factory_commits(
                                    &repo.repo_root,
                                    &branch_tip,
                                    &target_tip,
                                );
                            if let Some(pr_number) = requested_pr_number {
                                let mut task_with_pr = task.clone();
                                if task_with_pr.deliverables.delivery_pr_number != Some(pr_number) {
                                    task_with_pr.deliverables.delivery_pr_number = Some(pr_number);
                                    if let Ok(store) = open_task_store_local(&self.inner.cas_root) {
                                        if let Err(error) = store.update(&task_with_pr) {
                                            tracing::warn!(
                                                task_id = %task.id,
                                                pr_number,
                                                %error,
                                                "could not record merge-request PR number"
                                            );
                                        }
                                    }
                                }
                            }
                            // cas-8b0e: the in-band review shows the worker's
                            // proof:/ci: lines and renders unsupplied fields
                            // neutrally; a missing merge base keeps the task
                            // metadata with the comparison error.
                            let review = crate::review_body::merge_request_review(
                                &repo.repo_root,
                                &task,
                                &target_tip,
                                &branch_tip,
                                &message,
                            );
                            let full = format!("{message}\n\n{review}");
                            let relay = match crate::review_body::relay_evidence_manifest(
                                &self.inner.cas_root, &task.id, &full,
                            ) {
                                Ok(reference) => format!("{message}\n\n{reference}\n\n**Risk:** {}\n**Door:** {}",
                                    crate::review_body::task_risk(&task),
                                    task.door.map(|door| door.to_string()).unwrap_or_else(|| "—".into())),
                                Err(error) => {
                                    tracing::warn!(task_id=%task.id, %error, "relay manifest unavailable; retaining full review");
                                    full
                                },
                            };
                            message = attach_merge_request_envelope(
                                &relay,
                                &MergeRequestEnvelope {
                                    task_id: task.id,
                                    // Live tip; the anchor rides along only
                                    // when it disagrees, so the supervisor
                                    // sees the drift instead of inferring it.
                                    anchor_tip,
                                    branch_tip,
                                    target_branch: repo.target_branch,
                                    target_branch_tip: target_tip,
                                    commits_not_on_target_base,
                                    pr_number: requested_pr_number,
                                    source_freshness_unavailable: None,
                                },
                            );
                        }
                        MergeRequestDecision::Unverifiable => {
                            tracing::warn!(
                                task_id = %task.id,
                                "cas-bc8c: merge request tips could not be verified; delivering free-form message unchanged"
                            );
                        }
                    }
                }
            }
        }

        // cas-8725: a blocker is the other message whose whole purpose is to
        // unblock the supervisor, and it was free text — so it stayed
        // inbox-only and was found by polling. CAS frames it here, on the same
        // terms as the merge request above: the envelope is attached by the
        // SERVER for an explicit message type, so the wake gate never has to
        // read the sender's words. Sending the word "BLOCKER" without the flag
        // still reaches the inbox and still does not wake a pane.
        if req.blocker.unwrap_or(false) {
            message = crate::prompt_revalidation::attach_blocker_envelope(
                &message,
                &display_name,
                req.task_id.as_deref(),
            );
        }

        // Bind supervisor assignments before any halt or enqueue mutation.
        // Prose may open with the receipt for the worker's previous task.
        // Preserve explicit task_id first, otherwise the live assignment;
        // every delivery path reads the same immutable binding.
        if matches!(role.as_str(), "supervisor" | "director")
            && !resolved_target.eq_ignore_ascii_case("all_workers")
            && resolved_target_agent
                .as_ref()
                .is_none_or(|agent| agent.role == cas_types::AgentRole::Worker)
            && crate::prompt_revalidation::is_assignment_prompt(&message)
        {
            let tasks = crate::store::open_task_store_local(&self.inner.cas_root).ok();
            let binding = req
                .task_id
                .clone()
                .filter(|id| !id.trim().is_empty())
                .or_else(|| {
                    let mut assignees = vec![resolved_target.as_str()];
                    if let Some(agent) = resolved_target_agent.as_ref() {
                        assignees.push(&agent.id);
                    }
                    let current = tasks
                        .as_ref()
                        .and_then(|store| {
                            store
                                .ids_by_assignees_and_statuses(
                                    &assignees,
                                    &[
                                        cas_types::TaskStatus::Open,
                                        cas_types::TaskStatus::InProgress,
                                        cas_types::TaskStatus::Blocked,
                                    ],
                                )
                                .ok()
                        })
                        .unwrap_or_default();
                    match current.as_slice() {
                        [id] => {
                            let started = tasks
                                .as_ref()
                                .and_then(|store| store.get(id).ok())
                                .is_some_and(|task| task.status != cas_types::TaskStatus::Open);
                            if started {
                                assignment_solicited_task_id(&message).or_else(|| Some(id.clone()))
                            } else {
                                Some(id.clone())
                            }
                        }
                        [] => assignment_solicited_task_id(&message),
                        // Multiple live assignments cannot prove which task this
                        // message solicits. Do not let incidental prose suppress it.
                        _ => None,
                    }
                });
            let bound_task = binding
                .as_deref()
                .and_then(|id| tasks.as_ref()?.get(id).ok());
            let owns_task = bound_task.as_ref().is_some_and(|task| {
                task.assignee.as_deref().is_some_and(|owner| {
                    owner.eq_ignore_ascii_case(&resolved_target)
                        || resolved_target_agent.as_ref().is_some_and(|agent| {
                            owner.eq_ignore_ascii_case(&agent.id)
                                || owner.eq_ignore_ascii_case(&agent.name)
                        })
                })
            });
            if let Some(task) = bound_task.as_ref()
                && !owns_task
                && task.assignee.is_some()
                && !task.is_terminal()
            {
                return Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    format!("Assignment refused for {}: task belongs to another worker. Update its assignment before sending a new assignment.", task.id),
                ));
            }
            message = match bound_task.as_ref() {
                Some(task)
                    if owns_task
                        && matches!(task.status,
                            cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Blocked) =>
                {
                    crate::prompt_revalidation::attach_assignment_followup(&message, &task.id)
                }
                _ => crate::prompt_revalidation::attach_assignment_envelope(
                    &message, binding.as_deref(),
                ),
            };
            if let Some((task_id, status)) = bound_task.and_then(|task| {
                assignment_stale_task(
                    &message,
                    task.status,
                    task.assignee.as_deref(),
                    &resolved_target,
                )
            })
            {
                return Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    format!(
                        "Assignment refused for {task_id}: task is {status}. No message was queued. To bind the intended assignment, pass task_id=<id>."
                    ),
                ));
            }
        }

        // cas-6913: a message addressed to a not-yet-registered worker name
        // (the common spawn-then-immediately-assign sequence) sits in the
        // queue until that name shows up in the agent store. Check
        // registration state so the compact receipt can add this exception.
        // `all_workers` is a broadcast, not a single-target claim.
        //
        // cas-73c8: `director` is a permanent team member (TeamsManager
        // init_team_config) and the source of inbound teammate messages, but
        // is not an agent_store registration. Treat it as always registered
        // so outbound replies after an inbound director message are not
        // reported as "not yet registered".
        let urgent = req.urgent.unwrap_or(false);
        // Urgent messages break the target's in-flight turn, so they must jump
        // the queue ahead of any backlog: force Critical priority when urgent
        // and no explicit priority was given.
        let priority = req.priority.as_deref().map(|p| match p {
            "critical" | "0" => cas_store::NotificationPriority::Critical,
            "high" | "1" => cas_store::NotificationPriority::High,
            _ => cas_store::NotificationPriority::Normal,
        });
        let priority = if urgent && priority.is_none() {
            Some(cas_store::NotificationPriority::Critical)
        } else {
            priority
        };

        if urgent && !target_is_registered {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                format!(
                    "Could not interrupt '{resolved_target}': target is not registered, so no live pane can be interrupted"
                ),
            ));
        }

        // cas-b269 review 2: halt fan-out is session-scoped, authorized by
        // AgentRole::Supervisor|Director (and display fallback), fail-closed
        // on store errors, generation-stamped, and all-or-none with enqueue
        // (compensate halt writes if enqueue fails).
        let mut halt_compensation: Vec<(String, std::collections::HashMap<String, String>)> =
            Vec::new();
        let mut halt_bindings: Vec<(String, u64)> = Vec::new();
        {
            use crate::mcp::tools::core::task::lifecycle::stale_close_guard::{
                HaltWorkerCandidate, apply_halt_metadata, bind_halt_to_task_if_generation,
                halt_targets_for_urgent, is_merge_reclose_exempt_urgent, may_source_role_set_halt,
                may_source_set_halt, next_halt_generation, session_scoped_worker_names,
                should_persist_urgent_halt,
            };
            use crate::store::{open_agent_store, open_task_store};
            use cas_types::{AgentRole, TaskStatus};

            // Prefer typed role from agent store when available.
            let source_role_for_halt = agent_from_store
                .as_ref()
                .map(|a| a.role.to_string())
                .unwrap_or_else(|| role.clone());
            let source_authorized = agent_from_store
                .as_ref()
                .map(|a| may_source_role_set_halt(a.role))
                .unwrap_or_else(|| may_source_set_halt(&display_name, &source_role_for_halt));

            if urgent
                && (source_authorized || may_source_set_halt(&display_name, &source_role_for_halt))
            {
                let agent_store = open_agent_store(&self.inner.cas_root).map_err(|e| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Failed to open agent store for urgent halt (cas-b269, fail closed): {e}"
                        ),
                    )
                })?;
                let agents = agent_store.list(None).map_err(|e| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Failed to list agents for urgent halt (cas-b269, fail closed): {e}"
                        ),
                    )
                })?;

                let worker_candidates: Vec<HaltWorkerCandidate> = agents
                    .iter()
                    .filter(|a| a.role == AgentRole::Worker)
                    .map(|a| HaltWorkerCandidate {
                        name: a.name.clone(),
                        factory_session: a.factory_session.clone(),
                    })
                    .collect();
                let session_workers =
                    session_scoped_worker_names(&worker_candidates, factory_session.as_deref());

                // cas-1145: an urgent assignment/recovery message is also a
                // halt request, so its named task must be real and owned by
                // the addressed worker before either metadata or queue state
                // is touched. This closes the reserved-but-never-created id
                // race while preserving ordinary urgent stop messages.
                // The caller's task_id argument is the binding when the target
                // is a single worker; prose is only the fallback.
                let explicit_task_id = req
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|_| {
                        resolved_target_agent.as_ref().is_some_and(|agent| {
                            agent.role == AgentRole::Worker
                                && agent.name.eq_ignore_ascii_case(&resolved_target)
                        })
                    });
                let assignment_task_id = explicit_task_id
                    .map(str::to_owned)
                    .or_else(|| urgent_assignment_task_id(&message));
                if let Some(task_id) = assignment_task_id.as_deref() {
                    let Some(target_agent) = resolved_target_agent.as_ref().filter(|agent| {
                        agent.role == AgentRole::Worker
                            && agent.name.eq_ignore_ascii_case(&resolved_target)
                    }) else {
                        return Err(Self::error(
                            ErrorCode::INVALID_PARAMS,
                            format!(
                                "Urgent assignment rejected for task {task_id}: target '{resolved_target}' is not a single registered worker"
                            ),
                        ));
                    };
                    let task_store = open_task_store(&self.inner.cas_root).map_err(|error| {
                        Self::error(
                            ErrorCode::INTERNAL_ERROR,
                            format!(
                                "Urgent assignment rejected for task {task_id}: task store unavailable: {error}"
                            ),
                        )
                    })?;
                    let task = task_store.get(task_id).map_err(|error| {
                        tracing::warn!(
                            task_id = %task_id,
                            target = %resolved_target,
                            error = %error,
                            "cas-1145: urgent assignment named a task that does not exist"
                        );
                        Self::error(
                            ErrorCode::INVALID_PARAMS,
                            format!(
                                "Urgent assignment rejected: task {task_id} does not exist; no halt or queue row was emitted"
                            ),
                        )
                    })?;
                    let owns_task = task.assignee.as_deref().is_some_and(|owner| {
                        owner.eq_ignore_ascii_case(&target_agent.name)
                            || owner.eq_ignore_ascii_case(&target_agent.id)
                    });
                    if !owns_task {
                        tracing::warn!(
                            task_id = %task_id,
                            target = %target_agent.name,
                            assignee = ?task.assignee,
                            "cas-1145: urgent assignment named a task not owned by its target"
                        );
                        return Err(Self::error(
                            ErrorCode::INVALID_PARAMS,
                            format!(
                                "Urgent assignment rejected: task {task_id} is not assigned to worker {}",
                                target_agent.name
                            ),
                        ));
                    }
                }

                // cas-126b: an urgent "MERGE DONE → re-close now" hand-off both
                // wakes the parked worker AND (before this guard) armed
                // halt_task_work — deadlocking the very re-close it asks for.
                // Skip the halt fan-out when this urgent send is close/verify
                // guidance that references, as a bounded token, a task that is
                // (a) currently AwaitingMerge AND (b) assigned to THIS urgent's
                // target worker. The assignee binding is a scope/authorization
                // gate: an urgent to worker B must not skip halt because its
                // text happens to name worker A's parked task. The exemption
                // only skips the halt flag — the message is still
                // enqueued+injected, and the factory-branch merge gate in
                // close_ops remains the sole authority on close success, so a
                // re-close sent before the merge is visible still rejects with
                // MERGE REQUIRED (never a false success). Fail closed — if the
                // task store can't be read, keep the original halt behavior.
                let reclose_exempt = match open_task_store(&self.inner.cas_root)
                    .ok()
                    .and_then(|ts| ts.list(Some(TaskStatus::AwaitingMerge)).ok())
                {
                    Some(tasks) => {
                        let target_awaiting_ids: Vec<String> = tasks
                            .into_iter()
                            .filter(|t| {
                                t.assignee
                                    .as_deref()
                                    .map(|a| a.eq_ignore_ascii_case(&resolved_target))
                                    .unwrap_or(false)
                            })
                            .map(|t| t.id)
                            .collect();
                        is_merge_reclose_exempt_urgent(&message, &target_awaiting_ids)
                    }
                    None => false,
                };

                if reclose_exempt {
                    tracing::debug!(
                        target = %resolved_target,
                        "cas-126b: skipping halt_task_work for merge-complete re-close urgent"
                    );
                } else if should_persist_urgent_halt(
                    urgent,
                    &display_name,
                    &source_role_for_halt,
                    &resolved_target,
                    &session_workers,
                ) {
                    let targets = halt_targets_for_urgent(&resolved_target, &session_workers);
                    let halt_generation = next_halt_generation();
                    for target_name in &targets {
                        // Match by name + session so same-name cross-session
                        // peers are not halted.
                        let Some(mut agent) = agents
                            .iter()
                            .find(|a| {
                                a.role == AgentRole::Worker
                                    && a.name.eq_ignore_ascii_case(target_name)
                                    && a.visible_to_factory_session(factory_session.as_deref())
                            })
                            .cloned()
                        else {
                            continue;
                        };
                        halt_compensation.push((agent.id.clone(), agent.metadata.clone()));
                        apply_halt_metadata(&mut agent.metadata, halt_generation);
                        if let Some(task_id) = assignment_task_id.as_deref() {
                            let _ = bind_halt_to_task_if_generation(
                                &mut agent.metadata,
                                halt_generation,
                                task_id,
                            );
                        }
                        if let Err(e) = agent_store.update(&agent) {
                            // Compensate any prior successful writes.
                            for (id, prev) in halt_compensation.drain(..) {
                                if let Ok(mut a) = agent_store.get(&id) {
                                    a.metadata = prev;
                                    let _ = agent_store.update(&a);
                                }
                            }
                            return Err(Self::error(
                                ErrorCode::INTERNAL_ERROR,
                                format!(
                                    "Failed to persist halt_task_work for {target_name} \
                                     before urgent enqueue (cas-b269): {e}"
                                ),
                            ));
                        }
                        halt_bindings.push((agent.id.clone(), halt_generation));
                    }
                }
            } else if urgent
                && !source_authorized
                && !may_source_set_halt(&display_name, &source_role_for_halt)
            {
                tracing::debug!(
                    source = %display_name,
                    role = %source_role_for_halt,
                    "cas-b269: ignoring halt for unauthorized source"
                );
            }
        }

        // cas-f9e8 telemetry: measure the wall-clock spent inside the DB
        // insert and log it alongside the caller-visible message id, so a
        // future investigator can bisect whether stalls live in send-side
        // persistence, daemon wake, daemon poll, or downstream inject. Logged
        // at debug so normal sessions stay quiet; enable via
        // `RUST_LOG=cas::coordination=debug`.
        // cas-d9a8: the server-stamped sender. This is the REGISTRY ID of the
        // agent CAS resolved from this MCP session — deliberately not
        // `display_name`, not `row_source`, and not `source`'s "unknown"
        // fallback, all of which are labels a caller can influence or a failed
        // lookup can invent. When no registered row resolves, the row goes out
        // unstamped and keeps today's inbox-only behaviour: failing to
        // identify a sender must never be worth a pane wake.
        let queue_origin =
            agent_from_store
                .as_ref()
                .map(|agent| cas_store::QueueOrigin::RegisteredAgent {
                    agent_id: agent.id.clone(),
                });
        // Local cap/spill and reply framing must not discard the sender's opt-out.
        // cas-7dd1d: an untyped message to a peer supervisor on this machine
        // wakes it like a Cloud peer ask; only an explicit opt-out is quiet.
        if quiet_message
            && !crate::supervisor_message_wakes::quiet(&message) {
            message=format!("{}\n{message}",crate::supervisor_message_wakes::QUIET);
        }
        let enqueue_started = std::time::Instant::now();
        let peer_copy_message = peer_supervisor_copy
            .as_ref()
            .map(|_| peer_copy_text(&display_name, &resolved_target, &message));
        let (message_id, duplicate_suppressed, supervisor_copy_id) =
            if let Some(supervisor) = peer_supervisor_copy.as_deref() {
                let session = factory_session
                    .as_deref()
                    .expect("peer scope requires a factory session");
                match queue.enqueue_worker_peer_with_supervisor_copy(
                    &display_name,
                    &resolved_target,
                    supervisor,
                    &message,
                    peer_copy_message.as_deref().expect("peer copy text"),
                    session,
                    Some(summary.as_str()),
                    priority,
                    urgent,
                    queue_origin.as_ref(),
                ) {
                    Ok(ids) => (ids.recipient_id, false, Some(ids.supervisor_copy_id)),
                    Err(error) => {
                        return Err(Self::error(
                            ErrorCode::INVALID_REQUEST,
                            format!("Could not queue scoped peer message: {error}"),
                        ));
                    }
                }
            } else {
                // cas-15f2: stamp the row with the RECIPIENT's session, not the
                // sender's, so the recipient's daemon and inbox can select it.
                let row_session = row_factory_session(
                    &resolved_target,
                    resolved_target_agent.as_ref(),
                    factory_session.as_deref(),
                );
                // cas-5087: and stamp it with a source the recipient's wake
                // gate can resolve — see `row_source`.
                let row_source = row_source(
                    &display_name,
                    agent_from_store.as_ref(),
                    resolved_target_agent.as_ref(),
                );
                // An ask's reply must retain its row identity until the first
                // settlement grants wake authority; coalescing could otherwise
                // supersede the winning row between enqueue and settlement.
                let enqueue_result = if worker_action_kind.is_some() && !explicit_reply_answers_ask {
                    let action_session = row_session
                        .as_deref()
                        .expect("validated worker action has a same-session supervisor");
                    let action_origin = queue_origin
                        .as_ref()
                        .expect("validated worker action has a registered origin");
                    queue.enqueue_worker_action_with_outcome(
                        &row_source,
                        &resolved_target,
                        &message,
                        &display_name,
                        action_session,
                        Some(summary.as_str()),
                        priority,
                        urgent,
                        action_origin,
                    )
                } else {
                    let answered = match (supervisor_answer, explicit_reply_to, row_session.as_deref()) {
                        (false, _, _) => None,
                        (true, Some(linked), _) => Some(linked),
                        (true, None, Some(session)) => {
                            let mut names = vec!["supervisor"];
                            names.extend(agent_from_store.as_ref().map(|agent| agent.name.as_str()));
                            queue.latest_open_request(session, &resolved_target, &names)
                                .unwrap_or_else(|error| {
                                    tracing::warn!(%error, "could not bind supervisor answer to a request; its alarm stays armed");
                                    None
                                })
                        }
                        (true, None, None) => None,
                    };
                    let attribution = answered.map(|request| {
                        serde_json::json!({"message_kind": "answer", "in_reply_to": request})
                    });
                    queue.enqueue_attributed_urgent_with_outcome(
                        &row_source,
                        &resolved_target,
                        &message,
                        row_session.as_deref(),
                        Some(summary.as_str()),
                        priority,
                        urgent,
                        attribution.as_ref(),
                        queue_origin.as_ref(),
                    )
                };
                let enqueue_outcome = match enqueue_result {
                    Ok(id) => id,
                    Err(error) => {
                        // Compensate halt fan-out so we never leave halt without the
                        // corresponding urgent message (all-or-none).
                        if !halt_compensation.is_empty() {
                            use crate::store::open_agent_store;
                            if let Ok(agent_store) = open_agent_store(&self.inner.cas_root) {
                                for (id, prev) in halt_compensation.drain(..) {
                                    if let Ok(mut a) = agent_store.get(&id) {
                                        a.metadata = prev;
                                        let _ = agent_store.update(&a);
                                    }
                                }
                            }
                        }
                        return Err(Self::error(
                            ErrorCode::INTERNAL_ERROR,
                            format!("Failed to queue message: {error}"),
                        ));
                    }
                };
                let duplicate_suppressed = matches!(
                    enqueue_outcome,
                    cas_store::EnqueueOutcome::SuppressedDuplicate(_)
                );
                (enqueue_outcome.id(), duplicate_suppressed, None)
            };

        crate::mcp::tools::service::mutation_receipt::message_committed(message_id);
        if req.merge_request.unwrap_or(false) && let Some(task) = req.task_id.as_deref() {
            crate::factory_delivery_wake::arm_task_id(&self.inner.cas_root, task, &source);
        }
        // cas-fc42: a worker's typed ready message is its completion claim;
        // record it on its own task, where the director reads readiness.
        if let (false, Some(contract), Some(task_id), Some(sender)) = (
            duplicate_suppressed,
            ready_contract.as_deref(),
            req.task_id.as_deref(),
            agent_from_store.as_ref(),
        ) {
            record_worker_ready_contract(&self.inner.cas_root, sender, task_id, contract);
        }
        // Legacy direct replies also own a blocked worker's wait. Typed status
        // pings and replies elsewhere in the thread do not answer it. An
        // unbound reply must identify a single blocked task for that worker.
        // Automatic verdict/merge notices bypass this path.
        let wait_receipt = if duplicate_suppressed { Ok(()) } else if let (Some(sender), Some(recipient)) =
            (agent_from_store.as_ref(), resolved_target_agent.as_ref())
        {
            if req.blocker.unwrap_or(false) && sender.role == cas_types::AgentRole::Worker {
                req.task_id.as_deref().map(|task| {
                    crate::mcp::tools::core::task::block_hold::record_blocker_ask(
                        &self.inner.cas_root, sender, task, blocker_question.as_deref().unwrap_or(&message),
                    )
                }).transpose().map(|_| ())
            } else if req.kind.as_deref() == Some("answer") || replied_blocker.is_some()
                || (req.kind.is_none() && req.in_reply_to.is_none())
            {
                let task_id = req.task_id.as_deref().or_else(|| {
                    replied_blocker.as_ref().and_then(|blocker| blocker.task_id.as_deref())
                });
                crate::mcp::tools::core::task::block_hold::record_supervisor_answer(
                    &self.inner.cas_root, sender, recipient, task_id, message_id,
                )
            } else { Ok(()) }
        } else { Ok(()) };
        if let Err(error) = wait_receipt {
            tracing::warn!(message_id, %error, "message committed but answered-blocker receipt unavailable; retain alerts");
        }
        // cas-6853 (communication contract v2, P2.4/P3.7): a broadcast's
        // audience policy. Stamped on the committed row; older same-key
        // broadcasts still awaiting transport are withdrawn.
        if broadcast_supersede_key.is_some() || broadcast_sticky {
            queue
                .stamp_broadcast_policy(
                    message_id,
                    broadcast_supersede_key.as_deref(),
                    broadcast_sticky,
                )
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Broadcast {message_id} queued but its supersede_key/sticky policy failed: {error}"
                        ),
                    )
                })?;
        }
        if let Some(notification_id) = explicit_reply_to.filter(|_| explicit_reply_settles) {
            let sender_name = agent_from_store.as_ref().map(|a| a.name.as_str())
                .unwrap_or(display_name.as_str());
            let sender_aliases = crate::harness_policy::inbox_aliases(sender_name, role == "supervisor");
            let settled = if worker_to_own_supervisor && explicit_reply_answers_ask && !quiet_message {
                queue.acknowledge_reply_with_wake(
                    notification_id, &sender_aliases, message_id,
                    &crate::supervisor_message_wakes::attach_waking_kind("", "answer"),
                )
            } else {
                queue.acknowledge_for_recipients(notification_id, &sender_aliases, Some(message_id))
            };
            settled.map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!(
                        "Reply {message_id} queued but failed to confirm in_reply_to notification {notification_id}: {error}"
                    ),
                )
            })?;
        }

        // cas-85fd: an urgent halt is a course-correction exchange, not a
        // permanent worker state. Once the row exists, bind every halt this
        // send armed to its exact prompt id. A later urgent has a newer
        // generation and is deliberately left untouched by this write.
        if !halt_bindings.is_empty() {
            use crate::mcp::tools::core::task::lifecycle::stale_close_guard::bind_halt_to_prompt_if_generation;
            use crate::store::open_agent_store;
            if let Ok(agent_store) = open_agent_store(&self.inner.cas_root) {
                for (agent_id, generation) in &halt_bindings {
                    let Ok(mut agent) = agent_store.get(agent_id) else {
                        continue;
                    };
                    if bind_halt_to_prompt_if_generation(
                        &mut agent.metadata,
                        *generation,
                        message_id,
                    ) {
                        if let Err(error) = agent_store.update(&agent) {
                            tracing::warn!(
                                agent_id,
                                message_id,
                                error = %error,
                                "could not bind urgent halt to its prompt; task start remains the recovery path"
                            );
                        }
                    }
                }
            }
        }

        if let (Some(sender), Some(worker)) =
            (agent_from_store.as_ref(), resolved_target_agent.as_ref())
            && sender.role == cas_types::AgentRole::Supervisor
            && crate::factory_session_scope::adopted_worker_supervisor(&self.inner.cas_root, worker)
                .is_some_and(|owner| owner.id == sender.id)
            && crate::mcp::tools::service::factory_ops::worker_cli_from_agent(worker)
                == cas_mux::SupervisorCli::Claude
            && queue
                .recipient_receipt(message_id, &worker.name)
                .ok()
                .flatten()
                .is_none()
        {
            // The original PTY master died with its daemon. Deliver to the
            // surviving Claude team's actual inbox; the next hook/turn renders
            // and receipts the body. This does not claim an idle model wake.
            let teams = crate::ui::factory::daemon::runtime::teams::TeamsManager::new(
                worker.factory_session.as_deref().ok_or_else(|| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        "Adopted worker has no original factory session",
                    )
                })?,
            );
            let view = teams.view_for_config_dir(
                worker
                    .metadata
                    .get("worker_account_dir")
                    .map(String::as_str),
            );
            let inbox = view.as_ref().unwrap_or(&teams);
            let row = queue
                .queued_prompt(message_id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                .ok_or_else(|| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        "queued recovery message disappeared",
                    )
                })?;
            if let Some(token) = queue
                .claim_recipient_transport_token(message_id, &worker.name)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            {
                let delivery = queue.recipient_delivery(row.id, &worker.name)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                    .ok_or_else(|| Self::error(ErrorCode::INTERNAL_ERROR, "recovery row unavailable"))?;
                let row = delivery.into_prompt();
                let body = crate::ui::factory::daemon::runtime::queue_and_events::teams_body_fallback_text(&row);
                if let Err(error) = inbox.write_to_inbox(
                    &worker.name,
                    &row.source,
                    &body,
                    row.summary.as_deref(),
                    None,
                ) {
                    let _ =
                        queue.release_recipient_transport_claim(message_id, &worker.name, token);
                    return Err(Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Recovery message #{message_id} remains queued; original Claude inbox write failed: {error}"
                        ),
                    ));
                }
                queue
                    .record_deferred_inbox(message_id, 0)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                queue.record_pending_reason(message_id, cas_store::PendingReason::GatedNotReady,
                    Some("Original daemon is dead; recovery body waits for the worker's next turn or tool boundary (no idle wake)"))
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            }
        }

        // cas-6ad2: sending a response is a recipient-side consumption signal
        // for prior messages from that counterparty. The old explicit
        // message_ack API was never invoked by factory prompts, leaving every
        // acted-on message stuck at Delivered/AwaitingAck.
        //
        // cas-99d2 (GH #126): "a reply happened" is NOT on its own evidence
        // that any particular earlier message was consumed. The store now
        // requires the reply to post-date the message's transport handoff AND a
        // surfacing receipt to exist for it — so this call needs the reply's
        // own enqueue instant, read back from the row just written rather than
        // sampled as "now" (which would drift past the true enqueue time by
        // however long the surrounding bookkeeping takes and could sweep in a
        // message delivered in that window).
        //
        // Supervisors have two queue identities: outbound source
        // `"supervisor"` and their generated pane/display name as an inbound
        // target. Workers use their display name both ways. Include both alias
        // shapes and advance only already transport-delivered rows.
        let mut recipient_aliases = vec![display_name.as_str()];
        if let Some(name) = env_agent_name.as_deref()
            && !recipient_aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(name))
        {
            recipient_aliases.push(name);
        }
        let resolved_target_role = resolved_target_agent.as_ref().map(|agent| agent.role);
        let resolved_target_cli = resolved_target_agent
            .as_ref()
            .map(|agent| crate::mcp::tools::service::factory_ops::worker_cli_from_agent(agent));
        let target_is_supervisor = addressed_logical_supervisor
            || resolved_target_role == Some(cas_types::AgentRole::Supervisor);
        let mut counterparty_aliases = vec![resolved_target.as_str()];
        if role == "worker"
            && target_is_supervisor
            && !counterparty_aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case("supervisor"))
        {
            counterparty_aliases.push("supervisor");
        }
        let reply_enqueued_at = queue
            .message_delivery_report(message_id)
            .ok()
            .flatten()
            .map(|report| report.enqueued_at)
            .unwrap_or_else(chrono::Utc::now);
        if let Err(error) = queue.ack_delivered_for_recipient(
            &recipient_aliases,
            &counterparty_aliases,
            factory_session.as_deref(),
            reply_enqueued_at,
        ) {
            tracing::warn!(
                message_id,
                source = %display_name,
                target_agent = %resolved_target,
                error = %error,
                "failed to confirm prior delivered messages after recipient response"
            );
        }

        // cas-85fd: release only the halt bound to the urgent this reply
        // answers. cas-4a8e1 (GH #1064): any reply to the supervisor written
        // after that urgent reached the worker discharges it — an interrupt
        // is usually answered with an ordinary message, not message_ack, and
        // requiring `Confirmed` left the halt to veto an unrelated close long
        // after the exchange ended. Do not clear a legacy/unbound halt, a
        // newer halt that replaced this exchange, or one whose urgent the
        // worker could not yet have seen.
        if role == "worker" && target_is_supervisor {
            use crate::mcp::tools::core::task::lifecycle::stale_close_guard::{
                clear_halt_metadata, halt_prompt_id, reply_discharges_halt,
            };
            use crate::store::open_agent_store;
            if let Ok(agent_store) = open_agent_store(&self.inner.cas_root)
                && let Ok(mut agent) = agent_store.get(&source)
                && let Some(prompt_id) = halt_prompt_id(&agent.metadata)
                && queue
                    .message_delivery_report(prompt_id)
                    .ok()
                    .flatten()
                    .is_some_and(|report| reply_discharges_halt(&report, reply_enqueued_at))
            {
                clear_halt_metadata(&mut agent.metadata);
                if let Err(error) = agent_store.update(&agent) {
                    tracing::warn!(
                        agent_id = %source,
                        prompt_id,
                        error = %error,
                        "could not release answered urgent halt"
                    );
                }
            }
        }

        let persist_latency_ms = enqueue_started.elapsed().as_secs_f64() * 1000.0;
        tracing::debug!(
            target: "cas::coordination",
            stage = "enqueue",
            channel = "prompt_queue",
            message_id,
            source = %display_name,
            target_agent = %resolved_target,
            priority = ?priority,
            duplicate_suppressed,
            persist_ms = persist_latency_ms,
            "prompt_queue enqueue resolved"
        );

        // Notify daemon that prompt queue has new data (best-effort)
        if !duplicate_suppressed {
            let notify_started = std::time::Instant::now();
            let notify_outcome = cas_factory::notify_daemon(&self.inner.cas_root);
            let notify_latency_ms = notify_started.elapsed().as_secs_f64() * 1000.0;
            match notify_outcome {
                Ok(()) => {
                    tracing::debug!(
                        target: "cas::coordination",
                        stage = "notify",
                        channel = "prompt_queue",
                        message_id,
                        notify_ms = notify_latency_ms,
                        "daemon wakeup signal sent"
                    );
                }
                Err(ref e) => {
                    // Kept as debug because this is expected when the daemon is
                    // not running (e.g. `cas serve` standalone sessions).
                    tracing::debug!(
                        target: "cas::coordination",
                        stage = "notify",
                        channel = "prompt_queue",
                        message_id,
                        notify_ms = notify_latency_ms,
                        error = %e,
                        "daemon wakeup signal failed (daemon may not be running)"
                    );
                }
            }
        }

        // cas-71d9 (GH #269): an urgent write to a Claude teammate is not a
        // successful interrupt until the daemon's pane-output probe records a
        // recipient-side transport receipt. Wait through that bounded probe
        // window and fail explicitly when no observation arrives. The queue
        // row remains durable, so a late retry is still possible, but the
        // caller can no longer mistake enqueue success for a broken wait state.
        if urgent && resolved_target_cli == Some(cas_mux::SupervisorCli::Claude) {
            wait_for_claude_interrupt_delivery(&*queue, message_id)
                .await
                .map_err(|message| Self::error(ErrorCode::INTERNAL_ERROR, message))?;
        }

        // P1.6: the send result is a compact current-stage receipt. The
        // detailed delivery report stays available through message_status;
        // only actionable exceptions expand the send result.
        // cas-d5ab: with a daemon listening, give it its first pass so a busy
        // recipient's deferral is named at send time, not 50 ms later. A
        // native-extension recipient's row is never decided by the daemon,
        // so it is not waited on. A backlog is not a reason to skip: the wait
        // is bounded and says "no decision yet" when it runs out (review N1:
        // a project-wide pending count skipped every real send).
        let native_recipient = resolved_target_agent.as_ref().is_some_and(|agent| {
            agent.metadata.get("native_extension").is_some_and(|value| value == "true")
        });
        let awaits_decision = target_is_registered
            && !urgent
            && !duplicate_suppressed
            && !native_recipient
            && daemon_accepts_notify(&self.inner.cas_root);
        let (send_report, no_decision_yet) = if awaits_decision {
            wait_for_send_outcome(&*queue, message_id).await
        } else {
            (queue.message_delivery_report(message_id).ok().flatten(), false)
        };
        let delivery_stage = send_report
            .as_ref()
            .map(|report| report.stage)
            .unwrap_or(cas_store::DeliveryStage::Enqueued);
        let stage_text = delivery_stage.to_string();
        let report_detail = send_report
            .as_ref()
            .and_then(|report| {
                report.pending_detail.as_deref().or_else(|| {
                    report.pending_reason.map(|reason| reason.as_str())
                })
            })
            .unwrap_or("inspect message_status for the current delivery detail");
        // The task can move on between preflight and the daemon's first pass.
        // A withdrawal is a refused send, never a successful queue receipt.
        if delivery_stage == cas_store::DeliveryStage::Suppressed
            && send_report.as_ref().is_some_and(|report| {
                report.pending_reason == Some(cas_store::PendingReason::SupersededStale)
            })
            && let Some(task_id) = assignment_solicited_task_id(&message)
        {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                format!(
                    "Assignment refused for {task_id}: {report_detail}. Message #{message_id} was withdrawn before delivery. To bind the intended assignment, pass task_id=<id>."
                ),
            ));
        }
        let supervisor_copy_suffix = supervisor_copy_id
            .map(|id| format!("; supervisor copy #{id}"))
            .unwrap_or_default();
        let receipt = if duplicate_suppressed {
            format!(
                "suppressed #{message_id} → {resolved_target} (duplicate; no new row)\
                 {supervisor_copy_suffix}"
            )
        } else if !target_is_registered {
            format!(
                "queued #{message_id} → {resolved_target} ({stage_text})\n\
                 Target is not registered yet; the row will deliver when it registers. \
                 Check message_status notification_id={message_id} for its latest stage. \
                 {supervisor_copy_suffix}"
            )
        } else if urgent && let Some(report) = send_report.as_ref().filter(|report| interrupt_held_for_tool_call(report)) {
            let interrupt_at = report.enqueued_at
                + chrono::Duration::from_std(crate::ui::factory::daemon::runtime::queue_and_events::URGENT_TOOL_CALL_HOLD)
                    .unwrap_or_default();
            format!(
                "held #{message_id} → {resolved_target}: recipient has a tool call in flight; \
                 surfaces when the call ends, or Cassy interrupts at {}{supervisor_copy_suffix}",
                operator_clock_at(interrupt_at)
            )
        } else if urgent {
            format!(
                "queued #{message_id} → {resolved_target} (interrupt-and-redirect)\
                 {supervisor_copy_suffix}"
            )
        } else {
            match delivery_stage {
                // cas-d5ab (P1.6): name the deferral and where it surfaces.
                cas_store::DeliveryStage::Gated => format!(
                    "deferred #{message_id} → {resolved_target}: {}{supervisor_copy_suffix}",
                    deferral_reason(
                        send_report.as_ref().and_then(|report| report.wake_attempt_detail.as_deref()),
                        send_report.as_ref().and_then(|report| report.pending_detail.as_deref()),
                        resolved_target_cli == Some(cas_mux::SupervisorCli::Claude),
                    )
                ),
                cas_store::DeliveryStage::Delivered
                | cas_store::DeliveryStage::AssumedSeen
                | cas_store::DeliveryStage::Confirmed => format!(
                    "delivered #{message_id} → {resolved_target} ({stage_text}){supervisor_copy_suffix}"
                ),
                cas_store::DeliveryStage::Dropped | cas_store::DeliveryStage::Abandoned => {
                    format!(
                        "failed #{message_id} → {resolved_target} ({stage_text}: {report_detail}).\
                         Check message_status notification_id={message_id} for details.\
                         {supervisor_copy_suffix}"
                    )
                }
                cas_store::DeliveryStage::Suppressed => format!(
                    "suppressed #{message_id} → {resolved_target} ({report_detail}).\
                     Check message_status notification_id={message_id} for details.\
                     {supervisor_copy_suffix}"
                ),
                cas_store::DeliveryStage::PartiallyDelivered => format!(
                    "partial #{message_id} → {resolved_target} ({report_detail}).\
                     Check message_status notification_id={message_id} for details.\
                     {supervisor_copy_suffix}"
                ),
                // Review L6: the settle window ended before the daemon decided.
                _ if no_decision_yet => format!(
                    "queued #{message_id} → {resolved_target} (no decision yet)\
                     {supervisor_copy_suffix}"
                ),
                _ => format!(
                    "queued #{message_id} → {resolved_target} ({stage_text})\
                     {supervisor_copy_suffix}"
                ),
            }
        };

        let message_id_text = message_id.to_string();
        let enqueue_result = if duplicate_suppressed {
            "suppressed_duplicate"
        } else {
            "created"
        };
        let _ = crate::hooks::handlers::session_hygiene::append_factory_session_event(
            &self.inner.cas_root,
            "coordination_message",
            &[
                ("message_id", &message_id_text),
                ("source", &display_name),
                ("target", &resolved_target),
                ("summary", &summary),
                ("urgent", if urgent { "true" } else { "false" }),
                ("enqueue_result", enqueue_result),
            ],
        );

        let mut result = Self::success(receipt);
        if let Some(queued) = respawn_queued {
            result.structured_content = Some(serde_json::json!({
                "respawn_queued": queued, "cooldown_seconds": 600, "notification_id": message_id,
            }));
            result.content.push(rmcp::model::ContentBlock::text(if queued {
                "Context respawn queued with the recorded recipe and task bindings."
            } else {
                "No additional recycle queued: the ten-minute cooldown or another request is active."
            }));
        }
        Ok(result)
    }
}
