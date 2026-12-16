use crate::mcp::tools::core::imports::*;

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
    let environment_role =
        crate::mcp::daemon::parse_agent_role_hint(std::env::var("CAS_AGENT_ROLE").ok().as_deref());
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
    use crate::mcp::tools::AgentRegisterRequest;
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
    async fn registration_rebinds_live_supervisor_for_both_entries_cas_1550() {
        use crate::mcp::tools::service::CasService;
        let mut env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        env.set("CAS_AGENT_NAME", "registration-owner");
        env.set("CAS_FACTORY_SESSION", "registration-pane");
        for action in ["register", "session_start"] {
            for (role, state) in [
                (AgentRole::Supervisor, "live"), (AgentRole::Supervisor, "fresh-core"),
                (AgentRole::Supervisor, "retired"),
                (AgentRole::Supervisor, "different-pane"), (AgentRole::Supervisor, "other-name"),
                (AgentRole::Worker, "live"), (AgentRole::Director, "live"), (AgentRole::Standard, "live"),
            ] {
                env.set("CAS_AGENT_ROLE", &role.to_string());
                let old_id = format!("durable-{action}-{role}");
                env.set("CAS_SESSION_ID", &old_id);
                let temp = tempfile::tempdir().unwrap();
                let root = crate::store::init_cas_dir(temp.path()).unwrap();
                let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
                core.register_agent(old_id.clone(), "registration-owner".into(), None).unwrap();
                let agents = core.open_agent_store().unwrap();
                let before = agents.get(&old_id).unwrap();
                if state == "retired" {
                    cas_store::SqliteAgentStore::open(&root).unwrap()
                        .record_session_end(&old_id, Some("exit")).unwrap();
                } else if state == "different-pane" {
                    let mut foreign = before.clone();
                    foreign.pid = Some(i32::MAX as u32);
                    foreign.ppid = None;
                    agents.update(&foreign).unwrap();
                }
                let core = if state == "fresh-core" {
                    crate::mcp::CasCore::with_daemon(root.clone(), None, None)
                } else { core };
                let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
                let new_id = format!("harness-{action}-{role}");
                let name = if state == "other-name" { "another-owner" } else { "registration-owner" };
                service.coordination(Parameters(serde_json::from_value(serde_json::json!({
                    "action": action, "name": name, "agent_type": role.to_string(),
                    "session_id": new_id,
                })).unwrap())).await.unwrap();
                let reuses = (role == AgentRole::Supervisor && matches!(state, "live" | "fresh-core"))
                    || (role == AgentRole::Worker && action == "session_start");
                assert_eq!(agents.list(None).unwrap().len(), if reuses { 1 } else { 2 }, "{action}/{role}/{state}");
                assert_eq!(service.inner.get_agent_id().unwrap(), old_id);
                let id = if reuses { &old_id } else { &new_id };
                let registered = agents.get(id).unwrap();
                assert_eq!(registered.cc_session_id.as_deref(), Some(new_id.as_str()));
                assert_eq!(registered.role, role);
                assert_eq!(registered.name, name);
                if reuses {
                    assert_eq!(registered.registered_at, before.registered_at);
                    assert_eq!(registered.factory_session, before.factory_session);
                    assert!(service.inner.has_server_internal_identity(&old_id));
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn public_registration_persists_explicit_worker_role_over_ambient_supervisor() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_AGENT_ROLE", "supervisor");
        let temp = tempfile::tempdir().unwrap();
        let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = crate::mcp::server::CasCore::with_daemon(cas_root, None, None);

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

    #[tokio::test(flavor = "current_thread")]
    async fn shared_mcp_child_registration_refuses_before_mutating_parent_gh1418() {
        use crate::mcp::tools::{SessionStartRequest, VerificationAddRequest};
        use crate::types::{Agent, Task, VerificationProvenance};
        use rmcp::model::ErrorCode;

        let mut env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        for role in [AgentRole::Supervisor, AgentRole::Director, AgentRole::Worker, AgentRole::Standard] {
            let parent_id = format!("parent-{role}");
            let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
            let agents = core.open_agent_store().unwrap();
            let parent = Agent::new_with_role(parent_id.clone(), "parent".into(), role);
            agents.register(&parent).unwrap();
            core.set_agent_id_for_testing(parent_id.clone());
            let before = serde_json::to_value(agents.get(&parent_id).unwrap()).unwrap();
            let whoami = core.cas_agent_whoami(Parameters(crate::mcp::tools::IdRequest {
                id: core.get_agent_id().unwrap(),
            })).await.unwrap();
            let whoami = serde_json::to_value(whoami).unwrap();
            assert!(whoami["content"][0]["text"].as_str().unwrap().contains(&parent_id));

            // Generic and typed native children use the parent's MCP connection.
            // Neither a new ID nor the inherited ID may change its identity.
            for name in ["default", "task-verifier"] {
                let native_type = if name == "default" { "primary" } else { "sub_agent" };
                for session_id in [format!("child-{role}-{name}"), parent_id.clone()] {
                    for entry in ["register", "session_start"] {
                        let result = if entry == "register" {
                            core.cas_agent_register(Parameters(AgentRegisterRequest {
                                name: name.into(), agent_type: native_type.into(),
                                session_id: Some(session_id.clone()), parent_id: Some(parent_id.clone()),
                            })).await
                        } else {
                            core.cas_agent_session_start(Parameters(SessionStartRequest {
                                session_id: Some(session_id.clone()), name: Some(name.into()),
                                agent_type: Some(native_type.into()), parent_id: Some(parent_id.clone()),
                                permission_mode: None, cwd: None, limit: None,
                            })).await
                        };
                        let error = result.expect_err("shared connection cannot authenticate a child");
                        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
                        assert_eq!(error.data.as_ref().unwrap()["rule_id"], "shared_mcp_child_identity");
                        assert_eq!(core.get_agent_id().unwrap(), parent_id);
                        assert_eq!(serde_json::to_value(agents.get(&parent_id).unwrap()).unwrap(), before);
                        if session_id != parent_id {
                            assert!(agents.get(&session_id).is_err());
                        }
                        assert!(!root.join("current_session").exists());
                    }
                }
            }

            let task = Task::new(format!("cas-parent-{role}"), "Parent authority".into());
            core.open_task_store().unwrap().add(&task).unwrap();
            let dispatch = cas_store::create_verification_dispatch(
                &root, &task.id, "worker", &parent_id,
                chrono::Utc::now() + chrono::Duration::minutes(10),
            ).unwrap();
            let verdict = core.cas_verification_add(Parameters(VerificationAddRequest {
                task_id: task.id.clone(), status: "error".into(), summary: "Parent-owned verdict".into(),
                confidence: Some(0.0), issues: None, files_reviewed: None, duration_ms: None,
                verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
            })).await;
            let record = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap();
            if role == AgentRole::Supervisor {
                verdict.expect("parent keeps direct supervisor authority");
                let record = record.unwrap();
                assert_eq!(record.agent_id.as_deref(), Some(parent_id.as_str()));
                assert_eq!(record.provenance, VerificationProvenance::SupervisorDirect);
            } else {
                assert_eq!(verdict.unwrap_err().code, ErrorCode::INVALID_PARAMS);
                assert!(record.is_none());
            }
        }

        // A child on its own authenticated connection can refresh its identity.
        let child = Agent::new_sub_agent("official-child".into(), "task-verifier".into(), "parent-supervisor".into());
        let child_core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
        child_core.open_agent_store().unwrap().register(&child).unwrap();
        child_core.set_agent_id_for_testing(child.id.clone());
        child_core.cas_agent_register(Parameters(AgentRegisterRequest {
            name: child.name, agent_type: "sub_agent".into(), session_id: Some(child.id.clone()),
            parent_id: child.parent_id,
        })).await.expect("separate child refresh");
        assert_eq!(child_core.get_agent_id().unwrap(), child.id);

        // A native child cannot capture an as-yet lazy factory connection.
        env.set("CAS_SESSION_ID", "lazy-parent");
        env.set("CAS_AGENT_NAME", "lazy-parent");
        env.set("CAS_AGENT_ROLE", "supervisor");
        let lazy = crate::mcp::CasCore::with_daemon(root, None, None);
        let error = lazy.cas_agent_register(Parameters(AgentRegisterRequest {
            name: "task-verifier".into(), agent_type: "sub_agent".into(),
            session_id: Some("lazy-child".into()), parent_id: Some("lazy-parent".into()),
        })).await.unwrap_err();
        assert_eq!(error.data.unwrap()["rule_id"], "shared_mcp_child_identity");
        assert_eq!(lazy.get_agent_id().unwrap(), "lazy-parent");
        assert!(lazy.open_agent_store().unwrap().get("lazy-child").is_err());

        // A supported independent session keeps its typed name without
        // replacing the shared process's parent launch hint.
        env.set("CAS_AGENT_ROLE", "standard");
        env.set("CAS_AGENT_NAME", "parent-launch-hint");
        let independent = crate::mcp::CasCore::with_daemon(lazy.cas_root.clone(), None, None);
        independent.cas_agent_session_start(Parameters(SessionStartRequest {
            session_id: Some("independent-session".into()), name: Some("independent-reviewer".into()),
            agent_type: Some("primary".into()), parent_id: None,
            permission_mode: None, cwd: None, limit: Some(1),
        })).await.expect("independent session start");
        assert_eq!(independent.open_agent_store().unwrap().get("independent-session").unwrap().name, "independent-reviewer");
        assert_eq!(std::env::var("CAS_AGENT_NAME").unwrap(), "parent-launch-hint");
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
            crate::mcp::server::AgentIdentitySource::PublicRegistration,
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
        use crate::hooks::HookSpecificOutput;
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
            crate::mcp::server::AgentIdentitySource::PublicRegistration,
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
            agent_role: std::env::var("CAS_AGENT_ROLE").ok(),
            message: None,
            message_is_final: None,
            index: None,
            stop_hook_active: None,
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
