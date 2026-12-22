use crate::tools::core::imports::*;

fn public_registration_hints(
    agent_type: Option<&str>,
) -> Result<
    (
        Option<crate::types::AgentType>,
        Option<crate::types::AgentRole>,
    ),
    McpError,
> {
    let requested_role = agent_type.and_then(|value| value.parse().ok());
    let environment_role = crate::harness_policy::role_from_env();
    if matches!(
        requested_role,
        Some(crate::types::AgentRole::Supervisor | crate::types::AgentRole::Director)
    ) && requested_role != environment_role
    {
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(
                "Public agent registration cannot request supervisor or director authority.",
            ),
            data: None,
        });
    }
    let requested_type = agent_type.and_then(|value| value.parse().ok());
    // An explicit role/type in the registration request wins over ambient
    // bootstrap state. The environment remains a fallback for callers that
    // omit a role, preserving factory-launched primary registrations.
    let safe_role = requested_role.or_else(|| {
        environment_role.or_else(|| {
            (requested_type == Some(crate::types::AgentType::Worker))
                .then_some(crate::types::AgentRole::Worker)
        })
    });
    Ok((requested_type, safe_role))
}

#[cfg(test)]
mod tests {
    use super::public_registration_hints;
    use crate::tools::AgentRegisterRequest;
    use crate::test_env_guard::TestEnvGuard;
    use crate::types::AgentRole;
    use rmcp::handler::server::wrapper::Parameters;

    #[test]
    fn explicit_worker_registration_role_wins_over_ambient_supervisor() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_AGENT_ROLE", "supervisor");

        let (_, role) = public_registration_hints(Some("worker")).unwrap();

        assert_eq!(role, Some(AgentRole::Worker));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn public_registration_persists_explicit_worker_role_over_ambient_supervisor() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_AGENT_ROLE", "supervisor");
        let temp = tempfile::tempdir().unwrap();
        let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = crate::server::CasCore::with_daemon(cas_root, None, None);

        core.cas_agent_register(Parameters(AgentRegisterRequest {
            name: "worker".to_string(),
            agent_type: "worker".to_string(),
            session_id: Some("explicit-worker".to_string()),
            parent_id: None,
        }))
        .await
        .unwrap();

        let agent = core.open_agent_store().unwrap().get("explicit-worker").unwrap();
        assert_eq!(agent.role, AgentRole::Worker);
    }
}

impl CasCore {
    pub async fn cas_agent_register(
        &self,
        Parameters(req): Parameters<AgentRegisterRequest>,
    ) -> Result<CallToolResult, McpError> {
        // Session ID is required - it becomes the agent's unique identifier
        let session_id = req.session_id.ok_or_else(|| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(
                "session_id is required. Use the session ID from your SessionStart context.",
            ),
            data: None,
        })?;

        let (requested_agent_type, requested_role) =
            public_registration_hints(Some(&req.agent_type))?;
        let agent_name = req.name.clone();

        // Use explicit type/role hints when provided.
        let id = self.register_agent_with_hints(
            session_id,
            req.name,
            req.parent_id,
            requested_agent_type,
            requested_role,
            crate::server::AgentIdentitySource::PublicRegistration,
        )?;

        // cas-6913: surface any prompt_queue messages that were queued to
        // this agent's name before it existed in the agent store — see
        // `pending_mail_for_registration` for the full rationale.
        let pending_mail = self.pending_mail_for_registration(&agent_name);

        Ok(Self::success(format!(
            "Registered agent: {id}{pending_mail}"
        )))
    }

    /// Start a session without Claude hooks (Codex-friendly)
    pub async fn cas_agent_session_start(
        &self,
        Parameters(req): Parameters<SessionStartRequest>,
    ) -> Result<CallToolResult, McpError> {
        let agent_name = req
            .name
            .clone()
            .or_else(|| std::env::var("CAS_AGENT_NAME").ok())
            .unwrap_or_else(|| "Codex".to_string());
        let session_id = req.session_id.unwrap_or_else(|| {
            let name = agent_name.to_lowercase();
            let safe_name: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("codex-{}-{}", safe_name.trim_matches('-'), ts)
        });

        let (requested_agent_type, requested_role) =
            public_registration_hints(req.agent_type.as_deref())?;
        self.ensure_public_child_identity(
            &session_id, req.parent_id.as_deref(), requested_agent_type,
        )?;
        self.ensure_public_registration_target(&session_id)?;

        let cwd = req.cwd.unwrap_or_else(|| {
            self.cas_root
                .parent()
                .unwrap_or(&self.cas_root)
                .to_string_lossy()
                .to_string()
        });

        let input = HookInput {
            model: None,
            from_model: None,
            to_model: None,
            effort: None,
            prompt_id: None,
            session_id: session_id.clone(),
            cwd,
            workspace_root: None,
            hook_event_name: "SessionStart".to_string(),
            transcript_path: None,
            permission_mode: req.permission_mode,
            tool_name: None,
            tool_input: None,
            tool_response: None,
            tool_use_id: None,
            tool_input_truncated: None,
            user_prompt: None,
            machine_prompt_provenance: None,
            source: Some("codex".to_string()),
            reason: None,
            subagent_type: None,
            agent_id: None,
            agent_type: None,
            subagent_prompt: None,
            // Carry the role explicitly; process-global hints belong to the
            // launching parent, not a public session registration request.
            agent_role: requested_role.map(|r| r.to_string()),
            message: None,
            message_is_final: None,
            index: None,
            stop_hook_active: None,
            duration_ms: None,
        };

        // Use hook handler for session start side effects
        let output = handle_session_start(&input, Some(&self.cas_root)).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to start session: {e}")),
            data: None,
        })?;

        // SessionStart is the only variant handle_session_start can legitimately
        // produce on its context-injection path. Match exhaustively so the
        // compiler forces a decision if a new variant is ever added — a
        // wildcard `_` arm here would silently drop context on a future
        // mis-wire, which is exactly the class of bug cas-e55b was meant to
        // eliminate.
        use cas_core::hooks::HookSpecificOutput;
        let context = match output.hook_specific_output {
            Some(HookSpecificOutput::SessionStart {
                additional_context, ..
            }) => Some(additional_context),
            // None variants below are unreachable in practice (handle_session_start
            // never emits these shapes), but pattern-matching them explicitly
            // makes the invariant load-bearing on the type system rather than on
            // a comment.
            Some(HookSpecificOutput::PreToolUse { .. })
            | Some(HookSpecificOutput::UserPromptSubmit { .. })
            | Some(HookSpecificOutput::PostToolUse { .. })
            | Some(HookSpecificOutput::SubagentStart { .. })
            | Some(HookSpecificOutput::PermissionRequest { .. })
            | Some(HookSpecificOutput::MessageDisplay { .. })
            | None => None,
        }
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| {
            let limit = req.limit.unwrap_or_else(|| {
                crate::config::Config::load(&self.cas_root)
                    .unwrap_or_default()
                    .context_limit()
            });
            build_context(&input, limit, &self.cas_root).unwrap_or_else(|_| String::new())
        });

        // Write current_session for CLI parity (best effort)
        let _ = std::fs::write(self.cas_root.join("current_session"), &session_id);

        // Ensure the agent is registered immediately for subsequent MCP calls (whoami/task/...).
        // In Codex no-hooks mode, relying on PID/session mapping can race.
        let canonical_id = self.register_agent_with_hints(
            session_id.clone(),
            agent_name.clone(),
            req.parent_id,
            requested_agent_type,
            requested_role,
            crate::server::AgentIdentitySource::PublicRegistration,
        )?;
        let _ = self.ensure_agent_active(&canonical_id);

        let mut response = format!("Session: {session_id}");
        if !context.is_empty() {
            response.push_str("\n\n");
            response.push_str(&context);
        }

        // cas-6913: surface any prompt_queue messages queued to this agent's
        // name before it existed in the agent store (the "first-claim
        // stall" gap — see `pending_mail_for_registration`). This is the
        // codex-worker session_start path, the exact repro in the source
        // bug doc (BUG-worker-first-claim-stall-2026-07-07.md).
        response.push_str(&self.pending_mail_for_registration(&agent_name));

        Ok(Self::success(response))
    }

    /// cas-6913 AC1 (deliver-on-register): render any `prompt_queue`
    /// messages already addressed to `agent_name` (or `all_workers`) as
    /// text to append to the registration response.
    ///
    /// This closes the "first-claim stall" gap at its root: registration
    /// (`cas_agent_register` / `cas_agent_session_start`) previously had
    /// zero wiring to `prompt_queue` at all, so a message queued to a
    /// not-yet-registered worker name relied entirely on the daemon's
    /// PTY-injection poll noticing the name later — a poll whose target
    /// list is built from daemon-side bookkeeping that can lag behind
    /// what the supervisor already knows (see task notes for the traced
    /// mechanism). Returning the message text directly in the tool result
    /// the agent's own registration call receives delivers it into the
    /// agent's context immediately, with no PTY timing dependency.
    ///
    /// A direct message rendered here is consumed by the recipient through the
    /// registration tool result itself. Mark it transport-delivered and acked
    /// before returning so the daemon cannot inject the same row as a second
    /// fresh turn. `all_workers` is left to the daemon because one registering
    /// worker cannot confirm a multi-recipient broadcast on everyone else's
    /// behalf. Best-effort: any store error degrades to an empty string rather
    /// than failing registration itself.
    fn pending_mail_for_registration(&self, agent_name: &str) -> String {
        use crate::store::open_prompt_queue_store;

        if agent_name.is_empty() {
            return String::new();
        }

        let Ok(queue) = open_prompt_queue_store(&self.cas_root) else {
            return String::new();
        };
        let factory_session = std::env::var("CAS_FACTORY_SESSION")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let Ok(pending) =
            queue.peek_for_targets(&[agent_name, "all_workers"], factory_session.as_deref(), 20)
        else {
            return String::new();
        };

        if pending.is_empty() {
            return String::new();
        }

        let mut out = format!(
            "\n\n📬 {} message(s) were already waiting for you (queued before you registered):",
            pending.len()
        );
        for msg in &pending {
            let summary = msg
                .summary
                .as_deref()
                .map(|s| format!(" — {s}"))
                .unwrap_or_default();
            out.push_str(&format!(
                "\n\n**From {}**{summary}\n{}",
                msg.source, msg.prompt
            ));
            if msg.target.eq_ignore_ascii_case(agent_name)
                && queue.mark_transport_delivered(msg.id).is_ok()
            {
                let _ = queue.ack(msg.id);
            }
        }
        out
    }

    /// End a session without Claude hooks (Codex-friendly)
    pub async fn cas_agent_session_end(
        &self,
        Parameters(req): Parameters<SessionEndRequest>,
    ) -> Result<CallToolResult, McpError> {
        let session_id = match req.session_id {
            Some(id) => id,
            None => self.get_agent_id()?,
        };
        // Read before the end runs: the retry below deletes this row only.
        let own = self.agent_id.get().and_then(Option::as_deref) == Some(session_id.as_str());
        let ending = if own {
            self.registration()
        } else {
            self.open_agent_store()?.get(&session_id).ok()
        };

        let cwd = self
            .cas_root
            .parent()
            .unwrap_or(&self.cas_root)
            .to_string_lossy()
            .to_string();

        let input = HookInput {
            model: None,
            from_model: None,
            to_model: None,
            effort: None,
            prompt_id: None,
            session_id: session_id.clone(),
            cwd,
            workspace_root: None,
            hook_event_name: "SessionEnd".to_string(),
            transcript_path: None,
            permission_mode: None,
            tool_name: None,
            tool_input: None,
            tool_response: None,
            tool_use_id: None,
            tool_input_truncated: None,
            user_prompt: None,
            machine_prompt_provenance: None,
            source: Some("codex".to_string()),
            reason: req.reason,
            subagent_type: None,
            agent_id: None,
            agent_type: None,
            subagent_prompt: None,
            agent_role: crate::harness_policy::role_name_from_env(),
            message: None,
            message_is_final: None,
            index: None,
            stop_hook_active: None,
            duration_ms: None,
        };

        // Session-end hooks predate MCP dispatch and include synchronous AI
        // helpers such as `generate_session_title_sync`, which own a Tokio
        // runtime and call `block_on`. Calling that synchronous hook directly
        // from this async MCP handler therefore panics once there are session
        // observations to title. Keep the hook-compatible implementation, but
        // run it outside the dispatcher runtime.
        let hook_root = self.cas_root.clone();
        tokio::task::spawn_blocking(move || handle_session_end(&input, Some(&hook_root)))
            .await
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Session-end hook worker failed: {e}")),
                data: None,
            })?
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to end session: {e}")),
                data: None,
            })?;

        let _ = std::fs::remove_file(self.cas_root.join("current_session"));

        // The hook retires the registration it observed and keeps one that
        // was rebound or resumed. Retry only a delete it could not finish.
        if let Some(ending) = &ending {
            let _ = self.open_agent_store()?.unregister_registration(ending);
        }

        Ok(Self::success(format!("Session ended: {session_id}")))
    }
}
