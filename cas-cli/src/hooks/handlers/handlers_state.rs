use crate::hooks::handlers::*;
use crate::hooks::integration;

pub(crate) fn detect_significant_activity(
    tool_name: &str,
    input: &HookInput,
) -> Option<(String, String)> {
    let tool_input = input.tool_input.as_ref()?;

    match tool_name {
        "Edit" | "Write" => {
            let path = tool_input.get("file_path")?.as_str()?;
            let filename = std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            Some((
                "worker_file_edited".to_string(),
                format!("Edited {filename}"),
            ))
        }
        "Bash" => {
            let cmd = tool_input.get("command")?.as_str()?;
            if cmd.contains("git commit") {
                Some((
                    "worker_git_commit".to_string(),
                    "Committed changes".to_string(),
                ))
            } else {
                None // Skip other bash commands
            }
        }
        "Task" => {
            let subagent = tool_input.get("subagent_type")?.as_str()?;
            Some((
                "worker_subagent_spawned".to_string(),
                format!("Running {subagent}"),
            ))
        }
        _ => None,
    }
}

/// Extract entity ID for activity tracking
#[allow(dead_code)]
pub(crate) fn extract_activity_entity_id(tool_name: &str, input: &HookInput) -> Option<String> {
    let tool_input = input.tool_input.as_ref()?;

    match tool_name {
        "Edit" | "Write" => tool_input.get("file_path")?.as_str().map(String::from),
        "Task" => tool_input.get("subagent_type")?.as_str().map(String::from),
        _ => None,
    }
}

/// Track a file access for session-aware context boosting
///
/// Records files being worked on so they can influence context selection.
/// Uses a simple JSON file in the Cassy directory.
pub(crate) fn track_session_file(cas_root: &std::path::Path, file_path: &str) {
    let session_files_path = cas_root.join("session_files.json");

    // Read existing files
    let mut files: Vec<String> = std::fs::read_to_string(&session_files_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    // Add new file if not already present
    if !files.contains(&file_path.to_string()) {
        files.insert(0, file_path.to_string());
        // Keep only recent files
        files.truncate(MAX_RECENT_FILES);

        // Write back
        let _ = std::fs::write(
            &session_files_path,
            serde_json::to_string(&files).unwrap_or_default(),
        );
    }
}

/// Read recent files being worked on in this session
pub fn get_session_files(cas_root: &std::path::Path) -> Vec<String> {
    let session_files_path = cas_root.join("session_files.json");
    std::fs::read_to_string(&session_files_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Determine the current agent ID in hook context.
///
/// Prefer the session_id (canonical agent ID) and fall back to PPID-based
/// computation when the session_id is missing.
pub(crate) fn current_agent_id(input: &HookInput) -> String {
    // Codex's native hook `session_id` is its thread UUID, not Cassy's
    // registered factory-agent ID. Factory hook processes inherit the
    // canonical Cassy session ID from the worker environment.
    if cas_core::env_overlay::var("CAS_FACTORY_MODE").as_deref() == Ok("1") {
        if let Ok(session_id) = cas_core::env_overlay::var("CAS_SESSION_ID") {
            if !session_id.is_empty() {
                return session_id;
            }
        }
    }
    if !input.session_id.is_empty() {
        input.session_id.clone()
    } else {
        crate::agent_id::compute_agent_id_for_hook()
    }
}

/// Clear session files (called on Stop and session end)
///
/// The list is archived first. Stop fires after every assistant turn, so
/// without the archive `get_session_files` was empty at essentially every
/// SessionStart, and the file signal in the context query never existed
/// (cas-3b80).
pub(crate) fn clear_session_files(cas_root: &std::path::Path) {
    super::session_query::archive_session_files(cas_root);
    let session_files_path = cas_root.join("session_files.json");
    let _ = std::fs::remove_file(&session_files_path);
}

/// Add an interruption note to a task (instead of resetting status)
///
/// Preserves the InProgress status but adds a system note indicating the work was interrupted.
/// This allows the next agent to see that work was attempted and decide whether to resume or reset.
pub(crate) fn add_interruption_note(task: &mut crate::types::Task, agent_id: &str) {
    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    let note = format!(
        "[{}] ⚠️ INTERRUPTED Agent {} stopped/timed out while task was in progress",
        timestamp,
        agent_id.chars().take(12).collect::<String>()
    );

    if task.notes.is_empty() {
        task.notes = note;
    } else {
        task.notes = format!("{}\n\n{}", task.notes, note);
    }
    task.updated_at = chrono::Utc::now();
}

/// Clean up agent leases for a session
///
/// Called during Stop/SubagentStop/SessionEnd to:
/// 1. Release all leases held by the agent
/// 2. Clear working epics tracking
/// 3. Add interruption note to tasks that were in progress (preserves status)
///
/// Note: Agents are registered with their session_id, so we use session_id
/// as the agent_id for lookup and cleanup.
/// PID → session mapping is handled by the daemon via socket events.
/// The reasonless form, for callers with no harness SessionEnd payload.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn cleanup_agent_leases(
    cas_root: &std::path::Path,
    session_id: &str,
) -> Option<Vec<String>> {
    cleanup_agent_leases_for_end(cas_root, session_id, None)
}

/// Whether a harness SessionEnd only replaced the conversation: Claude Code
/// reports `reason: "clear"` for `/clear`, after which the same process
/// starts a new session and keeps running (cas-e9fc).
fn conversation_reset(end_reason: Option<&str>) -> bool {
    end_reason.is_some_and(|reason| reason.trim().eq_ignore_ascii_case("clear"))
}

/// Whether the row was pointed at a newer harness session after `ended`
/// was read: a SessionStart or clear_context rebind won the race.
fn rebound_since(
    agent_store: &dyn crate::store::AgentStore,
    agent_id: &str,
    ended: &str,
) -> bool {
    agent_store.get(agent_id).ok().is_some_and(|current| {
        current
            .cc_session_id
            .as_deref()
            .is_some_and(|session| session != ended)
    })
}

/// [`cleanup_agent_leases`] with the harness's SessionEnd reason.
///
/// cas-e9fc: `/clear` ends a Claude worker's conversation but not its process.
/// Claude emits the old SessionEnd and the new SessionStart together, usually
/// before clear_context has recorded the new session on the row; tearing the
/// worker down here released its task lease and deleted the row the new
/// SessionStart had just rebound, leaving a running, unregistered worker. A
/// worker's or supervisor's `/clear` SessionEnd therefore keeps its identity,
/// leases, epics and worktree; the next SessionStart rebinds the row by its
/// live PID and name (supervisors: cas-ec5f).
pub(crate) fn cleanup_agent_leases_for_end(
    cas_root: &std::path::Path,
    session_id: &str,
    end_reason: Option<&str>,
) -> Option<Vec<String>> {
    let agent_store = open_agent_store(cas_root).ok()?;

    // The row primary key normally equals the harness session id. After
    // clear_context, however, the old session emits SessionEnd after the
    // durable row has already been pointed at the new session. Resolve both
    // shapes, but never let the superseded SessionEnd tear down the rebound
    // worker and cascade-delete its task leases.
    let agent = agent_store
        .get(session_id)
        .ok()
        .or_else(|| agent_store.get_by_cc_session_id(session_id).ok().flatten());
    let Some(agent) = agent else {
        return Some(Vec::new());
    };
    if agent
        .cc_session_id
        .as_deref()
        .is_some_and(|current| current != session_id)
    {
        tracing::info!(
            ended_session = %session_id,
            current_session = %agent.cc_session_id.as_deref().unwrap_or_default(),
            agent_id = %agent.id,
            agent_name = %agent.name,
            "Preserving rebound agent during superseded SessionEnd"
        );
        return Some(Vec::new());
    }
    crate::quality_ledger::session_ended(cas_root, session_id, Some(&agent.name));
    // cas-ec5f (GH #1215): a supervisor's `/clear` keeps its identity too. Its
    // MCP server outlives the conversation and still caches this row's id;
    // tearing the row down made that server resurrect it as
    // "Primary (re-registered)" beside the SessionStart's fresh row.
    if conversation_reset(end_reason)
        && matches!(
            agent.role,
            crate::types::AgentRole::Worker | crate::types::AgentRole::Supervisor
        )
    {
        tracing::info!(
            ended_session = %session_id,
            agent_id = %agent.id,
            agent_name = %agent.name,
            role = %agent.role,
            "Preserving agent across /clear: its process keeps running and the next SessionStart rebinds this row"
        );
        return Some(Vec::new());
    }

    let end_reason = match end_reason.map(str::trim) {
        None | Some("" | "unknown") if agent.role == crate::types::AgentRole::Supervisor => {
            Some("session_end")
        }
        reason => reason,
    };
    if let Err(error) = crate::supervisor_continuity::record_end(cas_root, &agent.id, end_reason) {
        tracing::error!(agent_id = %agent.id, %error, "SessionEnd handoff failed; preserving identity");
        return None;
    }

    if let Err(error) = crate::supervisor_notices::orphan_epics(cas_root, &agent) {
        tracing::error!(agent_id = %agent.id, %error, "SessionEnd epic orphan notice failed; preserving identity for recovery");
        return None;
    }

    // Persist before deleting the local identity. Hooks never make cloud calls;
    // a daemon (including one started by the next session) owns bounded retry.
    if let Some(coordinator) = crate::cloud::presence::project_coordinator(cas_root)
        && let Err(error) = crate::cloud::shutdown::enqueue(
            cas_root,
            &agent,
            session_id,
            &coordinator.cloud_config().endpoint,
        )
    {
        tracing::error!(agent_id = %agent.id, %error, "could not persist cloud shutdown; preserving local identity");
        return None;
    }

    // A harness that reports no reason can still race a rebind: re-read the
    // row before releasing anything, and leave a rebound worker alone.
    if rebound_since(agent_store.as_ref(), &agent.id, session_id) {
        tracing::info!(ended_session = %session_id, agent_id = %agent.id,
            "Preserving agent rebound during SessionEnd; the queued cloud shutdown is superseded");
        return Some(Vec::new());
    }

    // Gracefully shutdown the agent and get list of released task IDs
    let interrupted_task_ids = agent_store
        .list_agent_leases(&agent.id)
        .unwrap_or_default()
        .into_iter()
        .map(|lease| lease.task_id)
        .collect::<Vec<_>>();
    let released_task_ids = agent_store
        .graceful_shutdown(&agent.id)
        .unwrap_or_else(|error| {
            tracing::error!(agent_id = %agent.id, %error, "SessionEnd graceful shutdown failed");
            interrupted_task_ids
        });

    // Clear working epics for this agent (session is ending)
    let _ = agent_store.clear_working_epics(&agent.id);

    // Unregister the agent (delete from database), unless a rebind landed
    // while its leases were being released.
    if rebound_since(agent_store.as_ref(), &agent.id, session_id) {
        tracing::warn!(ended_session = %session_id, agent_id = %agent.id,
            "Agent rebound during SessionEnd after its leases were released; keeping the row");
        return Some(released_task_ids);
    }
    let unregister = agent_store.unregister(&agent.id);
    if let Err(error) = &unregister {
        tracing::error!(agent_id = %agent.id, %error,
            "SessionEnd unregister failed; durable cloud cleanup retained");
    }

    // Add interruption note to tasks that were in progress (don't reset status)
    if let Ok(task_store) = open_task_store(cas_root) {
        for task_id in &released_task_ids {
            if let Ok(mut task) = task_store.get(task_id) {
                // Only add note if task was in progress
                if task.status == TaskStatus::InProgress {
                    add_interruption_note(&mut task, &agent.id);
                    let _ = task_store.update(&task);
                }
            }
        }
    }

    // Preserve interruption evidence even when unregister failed after lease
    // release. The failed cleanup still returns None for recovery callers.
    if unregister.is_err() {
        return None;
    }
    if !released_task_ids.is_empty() {
        eprintln!("cas: Released {} task lease(s)", released_task_ids.len());
    }
    Some(released_task_ids)
}

/// Cleanup orphaned tasks on session start
///
/// Reopen abandoned local work only when its lease history proves ownership.
/// Peer tasks have no local lease: absence alone cannot distinguish an orphan
/// from an active task pulled from another machine (GH #1896).
pub(crate) fn cleanup_orphaned_tasks(cas_root: &std::path::Path) -> usize {
    let task_store = match open_task_store(cas_root) {
        Ok(store) => store,
        Err(_) => return 0,
    };

    let agent_store = match open_agent_store(cas_root) {
        Ok(store) => store,
        Err(_) => return 0,
    };

    // Get all in_progress tasks
    let in_progress = match task_store.list(Some(TaskStatus::InProgress)) {
        Ok(tasks) => tasks,
        Err(_) => return 0,
    };

    if in_progress.is_empty() {
        return 0;
    }

    // Get all active leases
    let Ok(active_leases) = agent_store.list_active_leases() else {
        return 0;
    };
    let claimed_task_ids: std::collections::HashSet<_> =
        active_leases.iter().map(|l| l.task_id.as_str()).collect();
    let spawn_queue = crate::store::open_spawn_queue_store(cas_root).ok();
    let agents = agent_store.list(None).unwrap_or_default();

    let local_machine = Agent::get_or_generate_machine_id();
    let mut reopened = 0;
    for mut task in in_progress {
        if claimed_task_ids.contains(task.id.as_str()) {
            continue;
        }
        let Ok(history) = agent_store.get_lease_history(&task.id, Some(1)) else {
            continue;
        };
        let Some(previous) = history.first() else {
            continue;
        };
        let Ok(holder) = agent_store.get(&previous.agent_id) else {
            continue;
        };
        // A past local lease cannot authorize resetting a later peer binding.
        // Legacy local registrations may lack machine_id; foreign ones may not.
        if task.assignee.as_deref().is_none_or(|assignee| {
            assignee != holder.id && assignee != holder.name
        }) || holder.machine_id.as_deref().is_some_and(|machine| machine != local_machine)
        {
            continue;
        }
        // A recycle releases the predecessor's lease before the same-name
        // replacement can re-take it. SessionStart is part of that handoff,
        // not evidence that its preserved assignment was abandoned.
        if holder.role == crate::types::AgentRole::Worker
            && let Some(session) = holder.factory_session.as_deref()
            && (spawn_queue.as_ref().is_some_and(|queue| {
                queue.has_pending_spawn(&holder.name, Some(session)).unwrap_or(true)
            }) || integration::has_live_agent_named(
                agents.iter().filter(|agent| agent.factory_session.as_deref() == Some(session)),
                &holder.name,
            ))
        {
            continue;
        }
        let expected = task.clone();
        task.status = TaskStatus::Open;
        if task_store.update_if_current(&task, &expected).is_ok() {
            reopened += 1;
        }
    }

    reopened
}

/// Exit blockers preventing agent from stopping
#[derive(Debug, Default)]
pub struct ExitBlockers {
    /// Active child agents that must complete first
    pub active_children: Vec<Agent>,
    /// Tasks with active lease that must be closed
    pub claimed_tasks: Vec<Task>,
    /// Subtasks of claimed epics that must be closed
    pub epic_subtasks: Vec<Task>,
    /// Epic each entry of `epic_subtasks` belongs to, by task ID
    pub subtask_epics: std::collections::HashMap<String, String>,
    /// When this session's current lease on each claimed task was taken
    pub claimed_since: std::collections::HashMap<String, chrono::DateTime<chrono::Utc>>,
}

impl ExitBlockers {
    /// Drop the task blockers a handoff saved at `saved` names, by task ID
    /// or, for an epic subtask, by its epic's ID. A session whose handoff
    /// names its work in flight may end with those tasks still open for the
    /// next session (cas-c9ec). A handoff older than the current lease on a
    /// task, or on its epic, does not count: a re-claimed task needs a new
    /// one. Active children still block.
    pub fn retain_unhanded(&mut self, handoff: &str, saved: chrono::DateTime<chrono::Utc>) {
        let since = &self.claimed_since;
        let handed = |id: &str, lease: &str| {
            names_task_id(handoff, id) && since.get(lease).is_none_or(|taken| saved >= *taken)
        };
        self.claimed_tasks.retain(|task| !handed(&task.id, &task.id));
        let epics = &self.subtask_epics;
        self.epic_subtasks.retain(|task| {
            let epic = epics.get(&task.id).map_or("", String::as_str);
            !handed(&task.id, epic) && !handed(epic, epic)
        });
    }

    /// Check if there are any blockers preventing exit
    pub fn has_blockers(&self) -> bool {
        !self.active_children.is_empty()
            || !self.claimed_tasks.is_empty()
            || !self.epic_subtasks.is_empty()
    }

    /// Format a message describing the blockers
    // gate[N-97 notice]: Exit blockers notice
    pub fn format_message(&self) -> String {
        let mut lines = vec!["⚠️ Cannot exit - you have remaining work:".to_string()];

        if !self.active_children.is_empty() {
            lines.push(String::new());
            lines.push("Active Child Agents:".to_string());
            for agent in &self.active_children {
                let claimed_info = if agent.active_tasks > 0 {
                    format!(" ({} tasks)", agent.active_tasks)
                } else {
                    String::new()
                };
                lines.push(format!(
                    "  🤖 [{}] {}{}",
                    agent.id.chars().take(8).collect::<String>(),
                    agent.name,
                    claimed_info
                ));
            }
        }

        if !self.claimed_tasks.is_empty() {
            lines.push(String::new());
            lines.push("Claimed Tasks:".to_string());
            for task in &self.claimed_tasks {
                let type_str = if task.task_type == TaskType::Epic {
                    " (epic)"
                } else {
                    ""
                };
                lines.push(format!("  ○ [{}] {}{}", task.id, task.title, type_str));
            }
        }

        if !self.epic_subtasks.is_empty() {
            lines.push(String::new());
            lines.push("Epic Subtasks:".to_string());
            for task in &self.epic_subtasks {
                lines.push(format!(
                    "  ○ [{}] {} [{}]",
                    task.id, task.title, task.status
                ));
            }
        }

        lines.push(String::new());
        if !self.active_children.is_empty() {
            lines.push(
                "Wait for child agents to complete, then finish remaining tasks.".to_string(),
            );
        } else {
            // Count tasks by status
            let open_count = self
                .claimed_tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Open)
                .count()
                + self
                    .epic_subtasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Open)
                    .count();
            let in_progress_count = self
                .claimed_tasks
                .iter()
                .filter(|t| t.status == TaskStatus::InProgress)
                .count()
                + self
                    .epic_subtasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::InProgress)
                    .count();

            lines.push("To exit, complete all remaining tasks:".to_string());

            if open_count > 0 {
                // EPIC cas-8888 (cas-fd9f): own_tool_prefix() — reminder
                // text describing what THIS agent should call.
                let prefix = crate::harness_policy::own_tool_prefix();
                lines.push(format!("  {open_count} open task(s): Start with {prefix}task action: start, implement, then close"));
            }
            if in_progress_count > 0 {
                lines.push(format!("  {in_progress_count} in_progress task(s): Close when done; Cassy's daemon-owned verifier reviews the close dispatch"));
            }
        }

        if !self.claimed_tasks.is_empty() || !self.epic_subtasks.is_empty() {
            let prefix = crate::harness_policy::own_tool_prefix();
            lines.push(format!("  Or, when the operator asked you to finish, keep them open: name each task ID (or its epic's) in {prefix}memory action: remember entry_type: handoff, then stop."));
        }

        lines.join("\n")
    }
}

/// Whether `text` names task `id` as a whole token (`cas-ab12` is not named
/// by `cas-ab123`).
fn names_task_id(text: &str, id: &str) -> bool {
    let is_id_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    !id.is_empty()
        && text.match_indices(id).any(|(at, _)| {
            !text[..at].chars().next_back().is_some_and(is_id_char)
                && !text[at + id.len()..].chars().next().is_some_and(is_id_char)
        })
}

/// Content and save time of this session's current handoff memory, if any.
pub(crate) fn session_handoff(
    cas_root: &std::path::Path,
    session_id: &str,
) -> Option<(String, chrono::DateTime<chrono::Utc>)> {
    use cas_core::memory::handoff;
    let entries = open_store(cas_root).ok()?.list_by_session(session_id).ok()?;
    entries
        .into_iter()
        .filter(|entry| handoff::is_handoff(entry) && !handoff::is_superseded(entry))
        .max_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)))
        .map(|entry| (entry.content, entry.created))
}

/// Check for blockers that would prevent agent from exiting
///
/// Returns exit blockers if there are open tasks/children that must be handled first.
///
/// Exit blocker logic:
/// 1. Check for active child agents (subagents still running)
/// 2. Check for claimed tasks that aren't closed (active leases)
/// 3. Check working_epics for open subtasks (epics the agent is working on)
///
/// Note: `session_id` is the canonical agent ID; PPID-based ID is a fallback
/// when the session ID is missing.
pub(crate) fn get_exit_blockers(
    cas_root: &std::path::Path,
    session_id: &str,
) -> Result<ExitBlockers, MemError> {
    let agent_store = open_agent_store(cas_root)?;
    let task_store = open_task_store(cas_root)?;

    // Prefer session_id as canonical agent ID; fall back to PPID-based ID if missing.
    let agent_id = if !session_id.is_empty() {
        session_id.to_string()
    } else {
        crate::agent_id::compute_agent_id_for_hook()
    };
    let agent = agent_store.get(&agent_id).ok();

    let mut blockers = ExitBlockers::default();
    let mut epic_ids = std::collections::HashSet::new();

    if let Some(ref agent) = agent {
        // 1. Check for active child agents
        blockers
            .active_children
            .extend(agent_store.get_active_children(&agent.id)?);

        // 2. Get claimed tasks (active leases)
        if let Ok(leases) = agent_store.list_agent_leases(&agent.id) {
            for lease in &leases {
                if let Ok(task) = task_store.get(&lease.task_id) {
                    // Only include open tasks as blockers
                    if !task.is_terminal() {
                        // Track epics for subtask check (directly claimed epics)
                        if task.task_type == TaskType::Epic {
                            epic_ids.insert(task.id.clone());
                        }

                        blockers
                            .claimed_since
                            .insert(task.id.clone(), lease.acquired_at);
                        blockers.claimed_tasks.push(task);
                    }
                }
            }
        }

        // 3. Get working_epics - epics the agent is actively working on
        if let Ok(working_epics) = agent_store.get_working_epics(&agent.id) {
            for epic_id in working_epics {
                epic_ids.insert(epic_id);
            }
        }
    }

    // 4. NOTE: We only check working_epics for THIS agent (session_id).
    // The MCP server now fails early if no session ID exists, so the agent ID
    // used for working_epics will always match the session_id in Stop hook.
    // No need to check other agents' working_epics.

    // 5. Get subtasks of all relevant epics
    let claimed_ids: std::collections::HashSet<_> = blockers
        .claimed_tasks
        .iter()
        .map(|t| t.id.as_str())
        .collect();

    for epic_id in &epic_ids {
        // Skip epics that are already closed
        if let Ok(epic) = task_store.get(epic_id) {
            if epic.is_terminal() {
                // Clean up stale working_epics entry
                if let Some(ref agent) = agent {
                    let _ = agent_store.remove_working_epic(&agent.id, epic_id);
                }
                continue;
            }
        }

        if let Ok(subtasks) = task_store.get_subtasks(epic_id) {
            for subtask in subtasks {
                // Include all non-closed subtasks - agent must complete the entire epic
                if !subtask.is_terminal() && !claimed_ids.contains(subtask.id.as_str()) {
                    blockers
                        .subtask_epics
                        .insert(subtask.id.clone(), epic_id.clone());
                    blockers.epic_subtasks.push(subtask);
                }
            }
        }
    }

    Ok(blockers)
}

fn native_subagent_marker(root: &Path, parent: &str, child: &str) -> Option<std::path::PathBuf> {
    if parent.trim().is_empty() || child.trim().is_empty() || parent == child {
        return None;
    }
    use sha2::Digest;
    Some(root.join("native-subagents").join(format!("{:x}-{:x}",
        sha2::Sha256::digest(parent.as_bytes()), sha2::Sha256::digest(child.as_bytes()))))
}

pub(crate) fn owns_native_subagent(root: &Path, parent: &str, child: &str) -> bool {
    native_subagent_marker(root, parent, child).is_some_and(|path| path.is_file())
}

/// Handle SubagentStop hook - minimal cleanup for subagent completion
///
/// Called when a Claude Code subagent (Task tool call) finishes.
///
/// Completion preserves the parent/child ownership recorded at SubagentStart:
/// native SendMessage can resume a completed child by its ID. These markers
/// grant no CAS identity or verifier authority. Never clean up the parent's
/// CAS identity here; only the parent's Stop hook owns that cleanup.
pub fn handle_subagent_stop(
    _input: &HookInput,
    _cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    // NOTE: Do NOT call cleanup_subagent_leases or any agent cleanup here!
    // The session_id is the parent's, not the subagent's.

    Ok(HookOutput::empty())
}

/// Remove only the exact still-unbound verifier handoff for a failed, denied,
/// or completed-without-SubagentStart Agent tool call.
///
/// The hook-local tool_use_id is hashed inside the store. Bound and consumed
/// audit rows are never eligible for cleanup.
pub fn handle_verifier_spawn_cleanup(
    input: &HookInput,
    cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    let Some(cas_root) = cas_root else {
        return Ok(HookOutput::empty());
    };
    if !matches!(input.tool_name.as_deref(), Some("Task" | "Agent"))
        || input
            .tool_input
            .as_ref()
            .and_then(|value| value.get("subagent_type"))
            .and_then(|value| value.as_str())
            != Some("task-verifier")
    {
        return Ok(HookOutput::empty());
    }
    let Some(tool_use_id) = input
        .tool_use_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(HookOutput::empty());
    };
    let parent_id = current_agent_id(input);
    let _ = cas_store::cancel_unbound_server_verifier_handoff(cas_root, &parent_id, tool_use_id);
    Ok(HookOutput::empty())
}

/// Handle SubagentStart hook - bind task-verifier authority; any other
/// subagent of a supervisor or worker gets the tool card's web line.
///
/// Called when a Claude Code subagent (Task tool call) is about to start.
/// A verifier spawn claims only the named task's durable dispatch. It never
/// clears `pending_verification`; only a legitimate verdict may resolve that
/// exact task transition.
// gate[N-102 notice]: Verifier binding failures
pub fn handle_subagent_start(
    input: &HookInput,
    cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    let cas_root = match cas_root {
        Some(root) => root,
        None => return Ok(HookOutput::empty()),
    };

    if let Some(child) = input.agent_id.as_deref()
        && let Some(path) = native_subagent_marker(cas_root, &input.session_id, child)
    {
        let _ = std::fs::create_dir_all(path.parent().expect("marker directory"))
            .and_then(|()| std::fs::write(path, b""));
    }

    // Official SubagentStart carries the parent session plus distinct child
    // agent_id/agent_type, but no Agent prompt or PreToolUse tool_use_id. Bind
    // only the sole durable sealed handoff for this exact registered parent.
    if input.agent_type.as_deref() != Some("task-verifier") {
        let path = std::env::var_os("PATH");
        return Ok(
            crate::hooks::tool_card::subagent_card(input.agent_role.as_deref(), path.as_deref())
                .map_or_else(HookOutput::empty, HookOutput::with_subagent_start_context),
        );
    }

    let parent_id = current_agent_id(input);
    let child_id = match input
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != parent_id)
    {
        Some(child_id) => child_id,
        None => {
            return Ok(HookOutput::with_system_context(
                "Cassy task-verifier authority binding failed: SubagentStart did not provide a distinct official child agent_id."
                    .to_string(),
            ));
        }
    };
    let agent_store = match open_agent_store(cas_root) {
        Ok(store) => store,
        Err(_) => {
            return Ok(HookOutput::with_system_context(
                "Cassy agent registry is unavailable; verification will fail closed.".to_string(),
            ));
        }
    };
    let issuer = match agent_store.get(&parent_id) {
        Ok(agent)
            if matches!(
                agent.status,
                crate::types::AgentStatus::Active | crate::types::AgentStatus::Idle
            ) =>
        {
            agent
        }
        _ => {
            return Ok(HookOutput::with_system_context(
                "Cassy verifier issuer is anonymous, orphaned, or inactive; verification will fail closed."
                    .to_string(),
            ));
        }
    };
    if let Ok(existing) = agent_store.get(child_id)
        && (existing.agent_type != crate::types::AgentType::SubAgent
            || existing.role != AgentRole::Standard
            || existing.parent_id.as_deref() != Some(parent_id.as_str()))
    {
        return Ok(HookOutput::with_system_context(
            "Cassy verifier child identity conflicts with an existing registered session; verification will fail closed."
                .to_string(),
        ));
    }

    let existing = agent_store.get(child_id).ok();
    let mut child = existing.clone().unwrap_or_else(|| {
        Agent::new_sub_agent(
            child_id.to_string(),
            "task-verifier".to_string(),
            parent_id.clone(),
        )
    });
    child.name = "task-verifier".to_string();
    child.agent_type = crate::types::AgentType::SubAgent;
    child.role = AgentRole::Standard;
    child.parent_id = Some(parent_id.clone());
    child.factory_session = issuer.factory_session.clone();
    child.status = crate::types::AgentStatus::Active;
    child.last_heartbeat = chrono::Utc::now();
    match cas_store::bind_server_verifier_handoff_and_register_child(cas_root, &parent_id, &child) {
        Ok(_) => {}
        Err(_) => {
            return Ok(HookOutput::with_system_context(
                    "Cassy could not atomically register the verifier child and bind its exact active handoff; verification will fail closed."
                        .to_string(),
            ));
        }
    }

    Ok(HookOutput::empty())
}

#[cfg(test)]
mod cas_85d9_lease_renewal_tests {
    use super::*;
    use crate::store::init_cas_dir;
    use std::path::PathBuf;
    use tempfile::TempDir;

    struct CasDir {
        _tmp: TempDir,
        pub root: PathBuf,
    }

    fn setup_cas() -> CasDir {
        let tmp = tempfile::tempdir().expect("TempDir");
        let root = init_cas_dir(tmp.path()).expect("init_cas_dir");
        CasDir { _tmp: tmp, root }
    }

    /// A pulled InProgress task has no lease on this machine. SessionStart
    /// must not turn that replica into a new Open write (GH #1896).
    #[test]
    fn session_start_preserves_peer_tasks_without_local_ownership_cas_0ff3() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        for case in ["no_local_lease", "reassigned_to_peer", "foreign_holder"] {
            let cas = setup_cas();
            let agents = open_agent_store(&cas.root).unwrap();
            let tasks = open_task_store(&cas.root).unwrap();
            let mut task = Task::new("cas-peer-task".into(), "peer work".into());
            task.status = TaskStatus::InProgress;
            task.assignee = Some("peer-worker".into());
            tasks.add(&task).unwrap();
            if case != "no_local_lease" {
                let mut holder = Agent::new("old-holder".into(), "peer-worker".into());
                holder.machine_id = Some(if case == "foreign_holder" {
                    format!("peer-{}", Agent::get_or_generate_machine_id())
                } else {
                    Agent::get_or_generate_machine_id()
                });
                if case == "reassigned_to_peer" {
                    holder.name = "previous-local-worker".into();
                }
                agents.register(&holder).unwrap();
                agents.try_claim(&task.id, &holder.id, 60, None).unwrap();
                agents.release_lease(&task.id, &holder.id).unwrap();
            }
            let before = tasks.get(&task.id).unwrap();
            assert_eq!(cleanup_orphaned_tasks(&cas.root), 0, "{case}");
            let after = tasks.get(&task.id).unwrap();
            assert_eq!(after.status, TaskStatus::InProgress, "{case}");
            assert_eq!(after.assignee, before.assignee, "{case}");
            assert_eq!(after.updated_at, before.updated_at, "{case}");
        }
    }

    /// cas-85d9 AC3: a task held by a live, heartbeating worker past the
    /// lease duration must still be observable as in-progress — proven at
    /// the level that actually bit us (docs/requests wave-2 report):
    /// `cleanup_orphaned_tasks`, which used to treat "no active lease" as
    /// unconditional proof of a crashed session and silently reopen the
    /// task to `Open`, corrupting ownership for a worker that was still
    /// actively working it.
    #[test]
    fn heartbeating_worker_past_original_lease_duration_is_not_reopened() {
        let cas = setup_cas();
        let agent_store = open_agent_store(&cas.root).expect("open_agent_store");
        let task_store = open_task_store(&cas.root).expect("open_task_store");

        let agent = Agent::new("agent-85d9".to_string(), "Lease Renewal Test".to_string());
        agent_store.register(&agent).expect("register");

        let mut task = Task::new("cas-85d9-t1".to_string(), "Long-running task".to_string());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("agent-85d9".to_string());
        task_store.add(&task).expect("task.add");

        // Claim with a very short duration — simulates a task claimed near
        // (or past) the default ~30min window.
        agent_store
            .try_claim("cas-85d9-t1", "agent-85d9", 1, None)
            .expect("try_claim");

        // The worker heartbeats normally while still working — this is
        // what production does every ~5-30s via the daemon tick.
        agent_store.heartbeat("agent-85d9").expect("heartbeat");

        // Wait past the ORIGINAL 1s claim duration. Before cas-85d9, the
        // lease would now be expired and `cleanup_orphaned_tasks` would
        // reopen the task on the next SessionStart despite the worker
        // being alive and having just heartbeated.
        std::thread::sleep(std::time::Duration::from_secs(2));

        // Model the same production reclaim-sweep timing as the sibling
        // no-heartbeat test below — must be a no-op here since the
        // heartbeat already pushed `expires_at` well into the future.
        agent_store
            .reclaim_expired_leases()
            .expect("reclaim_expired_leases");

        let reopened = cleanup_orphaned_tasks(&cas.root);
        assert_eq!(
            reopened, 0,
            "a heartbeat-renewed lease must not be treated as orphaned"
        );

        let after = task_store.get("cas-85d9-t1").expect("task.get");
        assert_eq!(
            after.status,
            TaskStatus::InProgress,
            "task held by a live, heartbeating worker past the original lease \
             duration must remain observable as in-progress, not silently reopened"
        );
    }

    /// Safety property: renewal only happens ON heartbeat. An agent that
    /// stops heartbeating (crashes, hangs before ever heartbeating again)
    /// must still let its lease expire and the orphaned task recover
    /// normally — auto-renewal must not create an unrecoverable lease.
    #[test]
    fn non_heartbeating_worker_past_lease_duration_is_still_reopened() {
        let cas = setup_cas();
        let agent_store = open_agent_store(&cas.root).expect("open_agent_store");
        let task_store = open_task_store(&cas.root).expect("open_task_store");

        let agent = Agent::new(
            "agent-85d9-dead".to_string(),
            "No Heartbeat Test".to_string(),
        );
        agent_store.register(&agent).expect("register");

        let mut task = Task::new("cas-85d9-t2".to_string(), "Abandoned task".to_string());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("agent-85d9-dead".to_string());
        task_store.add(&task).expect("task.add");

        agent_store
            .try_claim("cas-85d9-t2", "agent-85d9-dead", 1, None)
            .expect("try_claim");

        // No heartbeat call — the agent is presumed crashed/hung before
        // ever heartbeating on this lease.
        std::thread::sleep(std::time::Duration::from_secs(2));

        // `list_active_leases` (which `cleanup_orphaned_tasks` consults)
        // returns any row still `status='active'` regardless of whether
        // `expires_at` has passed — the flip to `status='expired'` only
        // happens via an explicit `reclaim_expired_leases()` sweep. In
        // production this runs continuously (daemon maintenance tick,
        // every `worker_status` poll, etc.), so an overdue lease is
        // reclaimed within moments; a standalone test has to trigger that
        // sweep explicitly to model the same production timing.
        agent_store
            .reclaim_expired_leases()
            .expect("reclaim_expired_leases");

        let reopened = cleanup_orphaned_tasks(&cas.root);
        assert_eq!(
            reopened, 1,
            "a lease with no heartbeat renewal must still expire and recover normally"
        );

        let after = task_store.get("cas-85d9-t2").expect("task.get");
        assert_eq!(
            after.status,
            TaskStatus::Open,
            "an orphaned task with no renewing heartbeat must still be recoverable"
        );
    }
}

#[cfg(test)]
mod supervisor_handoff_tests {
    use super::*;

    /// A session's injected context is measured when it ends, /clear included.
    /// A family that injects nothing, like explicit search, reports nothing.
    #[test]
    fn session_end_reports_measured_feature_evidence() {
        use cas_store::{FeedbackVerdict, QualityPayload, RetrievalHitIdentity, RetrievalStore};
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT", &root);
        let mut ending = Agent::new("session-1".into(), "ending".into());
        ending.role = AgentRole::Supervisor;
        open_agent_store(&root).unwrap().register(&ending).unwrap();
        let retrieval = cas_store::SqliteRetrievalStore::open(&root).unwrap();
        retrieval.init().unwrap();
        let hits: Vec<_> = (0..25)
            .map(|rank| RetrievalHitIdentity {
                result_id: format!("mem-{rank}"),
                document_type: "entry".into(),
                rank,
            })
            .collect();
        for (id, family) in [("q1", "ambient_transition"), ("q2", "search")] {
            retrieval
                .record_query(id, "query", family, "current-default-v1", Some("session-1"), &hits)
                .unwrap();
        }

        cleanup_agent_leases_for_end(&root, "session-1", Some("clear")).unwrap();

        let events = cas_store::quality_events_between(&root, None, None).unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        let QualityPayload::FeatureFeedback { feature, verdict, injected, used, .. } = &events[0].payload
        else {
            panic!("{:?}", events[0].payload);
        };
        assert_eq!(
            (feature.as_str(), *verdict, *injected, *used),
            ("ambient_recall", FeedbackVerdict::Noise, Some(25), Some(0))
        );
    }



    /// Replay a busy supervisor exiting before it sees phone or Violet mail.
    /// A successor may keep its name but starts a new factory session.
    #[test]
    fn gated_operator_and_violet_messages_survive_supervisor_exit() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        let next_session = "new-session";
        for successor in ["successor", "ending"] {
            let temp = tempfile::TempDir::new().unwrap();
            let root = crate::store::init_cas_dir(temp.path()).unwrap();
            let agents = open_agent_store(&root).unwrap();
            let mut ending = Agent::new("ending-id".into(), "ending".into());
            ending.role = AgentRole::Supervisor;
            ending.machine_id = Some(Agent::get_or_generate_machine_id());
            ending.factory_session = Some("old-session".into());
            agents.register(&ending).unwrap();
            let queue = crate::store::open_prompt_queue_store(&root).unwrap();
            let stamp = cas_store::OperatorStamp {
                operator: "Fixture operator".into(), device_id: "phone-1".into(),
                device_label: "Phone".into(), scopes: vec!["message:send".into()], verified: true,
            };
            let phone = queue.enqueue_operator_message("commander:fixture@Phone", "ending",
                "Go", Some("old-session"), None, None, false, None, &stamp).unwrap().id();
            let mut carried = vec![(phone, "Go".to_string())];
            let mut retained = Vec::new();
            for (key, target, session, trusted, seen) in [
                ("named", "ending", "old-session", true, false),
                ("alias", "supervisor", "old-session", true, false),
                ("seen", "supervisor", "old-session", true, true),
                ("foreign", "supervisor", "other-session", true, false),
                ("spoofed", "supervisor", "old-session", false, false),
            ] {
                let body = format!("<cas-violet-activity v=\"1\" channel=\"C_TEST\" kind=\"mention\">\nSlack message {key}: read its original thread.\n</cas-violet-activity>");
                let id = match queue.enqueue_idempotent("violet-activity:C_TEST", target, &body,
                    Some(session), None, Some(cas_store::NotificationPriority::High), key,
                    trusted.then_some(&cas_store::QueueOrigin::Daemon)).unwrap()
                {
                    cas_store::EnqueueIdempotentResult::Created(id)
                    | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
                };
                if seen {
                    queue.record_recipient_surfaced(id, "ending", cas_store::SurfacingSource::HookSurfaced).unwrap();
                }
                if trusted && session == "old-session" && !seen {
                    carried.push((id, body));
                } else { retained.push((id, target.to_string(), session.to_string())); }
            }
            for (id, _) in &carried {
                queue.park_for_busy_recipient(*id, Some("wake_declined_by_policy: no transcript evidence"),
                    chrono::Utc::now() + chrono::Duration::hours(24)).unwrap();
                let report = queue.message_delivery_report(*id).unwrap().unwrap();
                assert_eq!(report.stage, cas_store::DeliveryStage::Gated);
            }
            handle_session_end(&HookInput { session_id: ending.id.clone(),
                reason: Some("prompt_input_exit".into()), ..Default::default() }, Some(&root)).unwrap();
            env.set("CAS_AGENT_ROLE", "supervisor");
            env.set("CAS_AGENT_NAME", successor);
            env.set("CAS_FACTORY_SESSION", next_session);
            let start = HookInput { session_id: "successor-id".into(), ..Default::default() };
            handle_session_start(&start, Some(&root)).unwrap();
            handle_session_start(&start, Some(&root)).unwrap();
            for (id, body) in &carried {
                let row = queue.queued_prompt(*id).unwrap().unwrap();
                assert_eq!((row.target.as_str(), row.factory_session.as_deref()),
                    (successor, Some(next_session)), "row {id} must survive the ended recipient");
                assert_eq!(&row.prompt, body);
                assert!(row.processed_at.is_none(), "retargeting is not delivery");
            }
            for (id, target, session) in retained {
                let row = queue.queued_prompt(id).unwrap().unwrap();
                assert_eq!((row.target, row.factory_session), (target, Some(session)),
                    "already-read, foreign-session or unstamped lookalike row {id} must not move");
            }
            let delivered = queue.poll_unseen_for_recipient(successor, Some(next_session), 100).unwrap();
            for (id, body) in &carried {
                assert!(delivered.iter().any(|row| row.id == *id && row.prompt == *body),
                    "the successor's normal inbox must surface gated row {id}");
            }
            let again = queue.poll_unseen_for_recipient(successor, Some(next_session), 100).unwrap();
            assert!(!again.iter().any(|row| carried.iter().any(|(id, _)| *id == row.id)),
                "a repeated succession or drain must never copy/redeliver a carried row");
        }
    }

    /// GH #2519: an older supervisor's receipt was never claimed when the live
    /// predecessor exits. The successor's SessionStart leads with the newest exit.
    #[test]
    fn successor_startup_leads_with_the_newest_supervisor_receipt() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let agents = open_agent_store(&root).unwrap();
        let machine = Agent::get_or_generate_machine_id();
        for id in ["crashed-id", "ending-id"] {
            let mut ending = Agent::new(id.into(), id.into());
            ending.role = AgentRole::Supervisor;
            ending.machine_id = Some(machine.clone());
            agents.register(&ending).unwrap();
            handle_session_end(&HookInput { session_id: id.into(),
                reason: Some("prompt_input_exit".into()), ..Default::default() }, Some(&root)).unwrap();
        }
        let ends = cas_store::SqliteAgentStore::open(&root).unwrap().recent_session_ends(&machine, 2).unwrap();
        assert_eq!(ends.iter().map(|end| end.agent_id.as_str()).collect::<Vec<_>>(), ["ending-id", "crashed-id"]);
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", "successor");
        let start = HookInput { session_id: "successor-id".into(), ..Default::default() };
        let output = serde_json::to_value(handle_session_start(&start, Some(&root)).unwrap()).unwrap();
        let context = output.pointer("/hookSpecificOutput/additionalContext").and_then(|v| v.as_str()).unwrap();
        let [newest, earlier] = [&ends[0], &ends[1]].map(|end| {
            let receipt = format!("{}.json", end.id);
            context.find(&receipt).unwrap_or_else(|| panic!("receipt {receipt} missing: {context}"))
        });
        assert!(newest < earlier, "the newest exit must lead: {context}");
        // An over-budget SessionStart compacts the handoff; the older unread
        // receipt's pointer must survive, or that handoff vanishes.
        let compact = crate::supervisor_continuity::compact_startup(context);
        for end in &ends {
            let receipt = format!("{}.json", end.id);
            assert!(compact.contains(&receipt), "compaction dropped {receipt}: {compact}");
        }
    }
}
