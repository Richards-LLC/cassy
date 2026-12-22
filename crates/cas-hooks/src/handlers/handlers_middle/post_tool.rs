use crate::handlers::handlers_middle::tmpfs_guardrail::maybe_tmpfs_guardrail_warning;
use crate::handlers::handlers_events::{CommitOutcome, commit_outcome};
use crate::handlers::*;
use crate::integration;
use crate::HookSpecificOutput;
use std::borrow::Cow;

pub fn handle_post_tool_use(
    input: &HookInput,
    cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    let output =
        handle_post_tool_use_with_guardrail(input, cas_root, |cas_root, input, stores| {
            maybe_tmpfs_guardrail_warning(cas_root, input, stores.config())
        })?;
    // cas-9734: a tool call that starts a tagged operation (release cut,
    // spawn, report, epic close, merge) surfaces that operation's lessons.
    // gate[N-93 notice]: Operation lessons
    let lessons =cas_root.and_then(|root| {
        crate::operation_lessons::context_for_tool(root, &normalize_post_tool_input(input))
    });
    // cas-1f0c: the lessons and the guardrail warning share this output with
    // the mail, so they are reserved inside Claude Code's hook cap.
    let reserved = lessons.as_deref().map_or(0, |lessons| lessons.chars().count() + 1)
        + post_tool_context(&output).map_or(0, |warning| warning.chars().count() + 1);
    // agy renders no PostToolUse context, so its mail waits for the turn-start hook.
    let fallback = cas_root.filter(|_| !crate::is_agy_hook()).and_then(|root| {
        crate::turn_context::fallback_context_within(root, input, reserved)
    });
    let context = match (lessons, fallback) {
        (Some(lessons), Some(fallback)) => format!("{lessons}\n{fallback}"),
        (Some(context), None) | (None, Some(context)) => context,
        (None, None) => return Ok(output),
    };
    Ok(HookOutput::with_post_tool_context(
        merge_post_tool_contexts(Some(&output), context),
    ))
}

/// `handle_post_tool_use` with a caller-chosen guardrail in place of the tmpfs
/// guardrail. A test seam for the `cas` application's hook tests.
#[cfg(any(test, feature = "test-support"))]
pub fn handle_post_tool_use_with_test_guardrail(
    input: &HookInput,
    cas_root: Option<&Path>,
    guardrail: impl FnOnce(&Path, &HookInput) -> Option<HookOutput>,
) -> Result<HookOutput, MemError> {
    handle_post_tool_use_with_guardrail(input, cas_root, |cas_root, input, _stores| guardrail(cas_root, input))
}

fn handle_post_tool_use_with_guardrail(
    input: &HookInput,
    cas_root: Option<&Path>,
    guardrail: impl FnOnce(&Path, &HookInput, &mut ToolHookStores<'_>) -> Option<HookOutput>,
) -> Result<HookOutput, MemError> {
    let input = normalize_post_tool_input(input);
    let input = input.as_ref();
    let tool_name = match &input.tool_name {
        Some(name) => name.as_str(),
        None => return Ok(HookOutput::empty()),
    };

    // Check if Cassy is initialized
    let cas_root = match cas_root {
        Some(root) => root,
        None => return Ok(HookOutput::empty()),
    };

    // A supervisor's PostToolUse hook is forward-motion evidence even when
    // the tool did not call Cassy MCP. Record it before the read-like hot path
    // returns so Bash/Read review activity resets actionable-idle detection.
    cas_sessions::session_metadata::record_supervisor_mcp_call();

    // If Agent/Task returned without a successful SubagentStart bind, remove
    // only its exact still-unbound sealed handoff. Bound/consumed audit rows
    // are immutable and this is therefore a no-op after a legitimate spawn.
    let _ = handle_verifier_spawn_cleanup(input, Some(cas_root));

    // Create shared store cache — Config and stores opened once, reused across checks
    let mut stores = ToolHookStores::new(cas_root);

    // === WORKER ACTIVITY TRACKING (for supervisor visibility) ===
    // Send activity events for significant tools to the daemon
    if let Some((event_type, description)) = detect_significant_activity(tool_name, input) {
        let event = integration::DaemonEvent::WorkerActivity {
            session_id: input.session_id.clone(),
            event_type,
            description,
            entity_id: extract_activity_entity_id(tool_name, input),
        };
        // Best-effort send - don't block hook on daemon availability
        let _ = integration::send_event(cas_root, event);
    }

    // === SKILL INVOCATION TELEMETRY (Seam B, before read-like early return) ===
    record_post_tool_skill_invocation(cas_root, &mut stores, input, tool_name);

    let guardrail_tool = should_run_tmpfs_guardrail(tool_name);

    // Read-like tools do not produce PostToolUse observations today. Return
    // before config/mount/state work so non-Write/Edit/Bash hot paths stay
    // free of guardrail I/O.
    if !guardrail_tool && !should_buffer_observation(input, tool_name) {
        return Ok(HookOutput::empty());
    }

    // === TMPFS/RAMFS LARGE-WRITE GUARDRAIL ===
    // Warning-only: never deny a tool. Gate before config and mount/state I/O
    // so unrelated PostToolUse calls do not pay the tmpfs guardrail cost.
    // gate[N-95 notice]: tmpfs and ramfs large-write guardrail
    let tmpfs_guardrail_warning = if guardrail_tool {
        guardrail(cas_root, input, &mut stores)
    } else {
        None
    };

    // === RIPPLE CHECK (file-to-task/spec consistency reminder) ===
    // When a file linked to a task or spec is modified, remind agent to check consistency
    if tool_name == "Write" || tool_name == "Edit" {
        // gate[N-94 notice]: Ripple check
        if let Some(reminder) = check_ripple_consistency(&mut stores, input) {
            return Ok(HookOutput::with_post_tool_context(
                merge_post_tool_contexts(tmpfs_guardrail_warning.as_ref(), reminder),
            ));
        }
    }

    // Check if this tool is worth capturing for observations
    if !CAPTURE_TOOLS.contains(&tool_name) {
        if let Some(output) = tmpfs_guardrail_warning {
            return Ok(output);
        }
        return Ok(HookOutput::empty());
    }

    // Initialize dev tracer for rich tool tracing
    let _ = DevTracer::init_global(cas_root);

    // Check config for capture settings (uses cached Config)
    let config = stores.config();
    if let Some(ref hooks_config) = config.hooks {
        if !hooks_config.capture_enabled {
            if let Some(output) = tmpfs_guardrail_warning {
                return Ok(output);
            }
            return Ok(HookOutput::empty());
        }

        // Check if this specific tool should be captured
        if !hooks_config.capture_tools.is_empty()
            && !hooks_config.capture_tools.iter().any(|t| t == tool_name)
        {
            if let Some(output) = tmpfs_guardrail_warning {
                return Ok(output);
            }
            return Ok(HookOutput::empty());
        }
    }

    // Record rich tool trace for learning loop detection (dev mode only)
    if config.dev.as_ref().map(|d| d.dev_mode).unwrap_or(false) {
        record_rich_tool_trace(input, tool_name);
    }

    // === ATTRIBUTION CAPTURE (must happen before smart filtering) ===
    // Attribution must be captured for ALL file changes, not just "significant" ones.
    // This enables git blame-style attribution for every line of AI-generated code.
    if tool_name == "Write" || tool_name == "Edit" {
        crate::handlers::handlers_events::capture_file_change_for_attribution(
            cas_root, input, tool_name,
        );
    }

    // Detect git commit and link file changes (Bash tool only)
    if tool_name == "Bash" {
        crate::handlers::handlers_events::detect_and_link_git_commit(cas_root, input);
        crate::handlers::handlers_events::detect_codemap_structural_changes(cas_root, input);

        // Project-overview pending-file update. Only fires on successful git commits
        // so detect_structural_changes sees a fresh commit, not the same previous
        // one on every Bash. A worker commits in its own worktree, so the commit
        // Claude made is passed along; the main checkout's HEAD is not it.
        //
        // Advisory flock on a sentinel file serializes concurrent hook processes
        // so the JSONL append in detect_structural_changes cannot interleave
        // bytes past PIPE_BUF — addresses the P1 append-race carry-forward from
        // cas-dcba review. Best-effort: if the lock fails (FS without lock
        // support, e.g. NTFS3 — see MEMORY.md), we fall through and accept the
        // pre-existing race rather than dropping the pending write entirely.
        if let Some(commit) = new_git_commit(input) {
            if let Some(repo_root) = cas_root.parent() {
                with_pending_file_lock(cas_root, || {
                    if let Err(e) = crate::handlers::handlers_events::project_overview::detect_structural_changes(
                        repo_root, commit,
                    ) {
                        eprintln!("cas: project-overview detect error: {e}");
                    }
                });
            }
        }
    }

    if tool_name == "Bash"
        && let Some(command) = input.tool_input.as_ref().and_then(|ti| ti.get("command")).and_then(|v| v.as_str())
        && let Some(note) = integration::observe_promotion_merge(
            cas_root,
            Path::new(&input.cwd),
            command,
            &input.session_id,
        )
    {
        let context = merge_post_tool_contexts(tmpfs_guardrail_warning.as_ref(), note);
        return Ok(HookOutput::with_post_tool_context(context));
    }

    if let Some(output) = tmpfs_guardrail_warning {
        return Ok(output);
    }

    // === SMART FILTERING ===
    // Only capture significant observations to reduce noise
    let should_buffer = should_buffer_observation(input, tool_name);

    if !should_buffer {
        return Ok(HookOutput::empty());
    }

    // Format observation content (use configurable skip lists)
    let skip_config = config.hooks.as_ref().map(|h| &h.post_tool_use.skip);
    let content = format_observation(input, skip_config);

    if content.is_empty() {
        return Ok(HookOutput::empty());
    }

    // Extract common fields for both storage paths
    let file_path = input
        .tool_input
        .as_ref()
        .and_then(|ti| ti.get("file_path").and_then(|v| v.as_str()));

    // Track file for session-aware context boosting
    // This enables "streaming observations" - context adapts to files being worked on
    if let Some(fp) = file_path {
        track_session_file(cas_root, fp);
    }

    let exit_code = input
        .tool_response
        .as_ref()
        .and_then(|tr| tr.get("exitCode").and_then(|v| v.as_i64()))
        .map(|v| v as i32);

    let is_error = exit_code.map(|c| c != 0).unwrap_or(false)
        || input
            .tool_response
            .as_ref()
            .and_then(|tr| tr.get("stderr").and_then(|v| v.as_str()))
            .map(|s| !s.is_empty())
            .unwrap_or(false);

    // Buffer for session-end synthesis (only when DevTracer is available)
    // Raw observations without synthesis are noise — skip if no tracer
    if let Some(tracer) = DevTracer::get() {
        let _ = tracer.buffer_observation_for_session(
            &input.session_id,
            tool_name,
            file_path,
            &content,
            exit_code,
            is_error,
        );
    }

    // Silent success - don't clutter Claude's output
    Ok(HookOutput::empty())
}

/// Normalize harness-specific tool names before any shared PostToolUse logic.
///
/// Grok sends the real terminal tool name (`run_terminal_command`) even
/// though its hook matcher calls that tool `Bash`. Reuse the established Bash
/// path for Grok hooks only. Factory-spawned hooks take the cheap env fast
/// path; standalone Grok sessions are recognized by fields unique to Grok's
/// camelCase hook envelope. An identically named tool from Claude or Codex
/// without those markers retains its original meaning.
fn normalize_post_tool_input(input: &HookInput) -> Cow<'_, HookInput> {
    if input.tool_name.as_deref() == Some("run_terminal_command")
        && (crate::harness_policy::own_harness_from_env() == cas_mux::SupervisorCli::Grok
            || input.workspace_root.is_some()
            || input.tool_input_truncated.is_some())
    {
        let mut normalized = input.clone();
        normalized.tool_name = Some("Bash".to_string());
        Cow::Owned(normalized)
    } else {
        Cow::Borrowed(input)
    }
}

fn should_run_tmpfs_guardrail(tool_name: &str) -> bool {
    matches!(tool_name, "Write" | "Edit" | "Bash")
}

fn post_tool_call_succeeded(input: &HookInput) -> bool {
    let Some(response) = input.tool_response.as_ref() else {
        return true;
    };
    if response
        .get("is_error")
        .or_else(|| response.get("isError"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return false;
    }
    if response
        .get("success")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        return false;
    }
    if response.get("error").is_some_and(|value| {
        !value.is_null() && value.as_str().map_or(true, |text| !text.trim().is_empty())
    }) {
        return false;
    }
    if response
        .get("exitCode")
        .or_else(|| response.get("exit_code"))
        .or_else(|| response.pointer("/metadata/exit_code"))
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|code| code != 0)
    {
        return false;
    }
    if let Some(raw) = response.as_str() {
        for prefix in ["Process exited with code ", "Command exited with code "] {
            if let Some(code) = raw.lines().find_map(|line| {
                line.trim()
                    .strip_prefix(prefix)?
                    .trim()
                    .trim_end_matches('.')
                    .parse::<i64>()
                    .ok()
            }) && code != 0
            {
                return false;
            }
        }
    }
    true
}

fn response_text_bytes(response: Option<&serde_json::Value>) -> Option<usize> {
    let response = response?;
    if let Some(text) = response.as_str() {
        return Some(text.len());
    }
    for pointer in ["/file/content", "/content", "/stdout", "/output", "/text", "/result"] {
        if let Some(text) = response.pointer(pointer).and_then(serde_json::Value::as_str) {
            return Some(text.len());
        }
    }
    if let Some(parts) = response.get("content").and_then(serde_json::Value::as_array) {
        let total: usize = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
            .map(str::len)
            .sum();
        if total > 0 {
            return Some(total);
        }
    }
    None
}

fn file_read_bytes(path: &Path, tool_input: Option<&serde_json::Value>) -> Option<usize> {
    let content = std::fs::read_to_string(path).ok()?;
    let Some(ti) = tool_input else {
        return Some(content.len());
    };
    // Claude Read: 1-based offset + limit. Agy read_file/view_file: 1-based StartLine + EndLine.
    if let (Some(start), Some(end)) = (
        ti.get("StartLine").and_then(serde_json::Value::as_u64),
        ti.get("EndLine").and_then(serde_json::Value::as_u64),
    ) {
        let start_idx = start.saturating_sub(1) as usize;
        let end_idx = (end as usize).max(start_idx);
        let bytes: usize = content
            .lines()
            .skip(start_idx)
            .take(end_idx.saturating_sub(start_idx))
            .map(|line| line.len() + 1)
            .sum();
        return Some(bytes);
    }
    if ti.get("offset").is_some() || ti.get("limit").is_some() {
        let start_idx = ti
            .get("offset")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1)
            .saturating_sub(1) as usize;
        let lines = content.lines().skip(start_idx);
        let bytes: usize = match ti.get("limit").and_then(serde_json::Value::as_u64) {
            Some(limit) => lines.take(limit as usize).map(|line| line.len() + 1).sum(),
            None => lines.map(|line| line.len() + 1).sum(),
        };
        return Some(bytes);
    }
    Some(content.len())
}

fn expand_hook_path(raw: &str, cwd: &str) -> std::path::PathBuf {
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        cas_core::env_overlay::home_dir(dirs::home_dir)
            .map(|home| home.join(rest))
            .unwrap_or_else(|| std::path::PathBuf::from(raw))
    } else {
        std::path::PathBuf::from(raw)
    };
    if expanded.is_absolute() || cwd.trim().is_empty() {
        expanded
    } else {
        Path::new(cwd).join(expanded)
    }
}

fn detect_hook_harness(input: &HookInput, tool_name: &str) -> String {
    if let Ok(harness) = cas_core::env_overlay::var("CAS_HOOK_HARNESS") {
        let trimmed = harness.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    if input.workspace_root.is_some() || input.tool_input_truncated.is_some() {
        return "grok".to_string();
    }
    if matches!(tool_name, "read_file" | "view_file" | "run_command") {
        return "agy".to_string();
    }
    if cas_core::env_overlay::var("CAS_FACTORY_MODE").as_deref() == Ok("1") {
        return crate::harness_policy::own_harness_from_env()
            .backend()
            .name()
            .to_string();
    }
    if tool_name == "Skill" {
        return "claude".to_string();
    }
    "unknown".to_string()
}

fn classify_file_skill_source(
    resolved_path: &Path,
    skill_name: &str,
    harness: &str,
) -> cas_store::SkillSourceKind {
    let check_file = |path: &Path| -> Option<bool> {
        let content = std::fs::read_to_string(path).ok()?;
        Some(cas_runtime::builtins::is_managed_by_cas(&content))
    };
    if let Some(managed) = check_file(resolved_path) {
        if managed {
            return cas_store::SkillSourceKind::Builtin;
        }
        // For references/* files, inspect the sibling skill entrypoint SKILL.md.
        if resolved_path.file_name().and_then(|n| n.to_str()) != Some("SKILL.md") {
            let mut ancestor = resolved_path.parent();
            while let Some(dir) = ancestor {
                if dir.file_name().and_then(|n| n.to_str()) == Some(skill_name) {
                    if check_file(&dir.join("SKILL.md")) == Some(true) {
                        return cas_store::SkillSourceKind::Builtin;
                    }
                    break;
                }
                ancestor = dir.parent();
            }
        }
        return cas_store::SkillSourceKind::ProjectFile;
    }
    let cli = crate::harness_policy::parse_harness(harness)
        .unwrap_or(cas_mux::SupervisorCli::Claude);
    if cas_runtime::builtins::builtin_skill_file(cli, skill_name).is_some() {
        cas_store::SkillSourceKind::Builtin
    } else {
        cas_store::SkillSourceKind::ProjectFile
    }
}

fn active_task_for_hook(
    cas_root: &Path,
    stores: &mut ToolHookStores<'_>,
    session_id: &str,
) -> Option<String> {
    if let Ok(task_id) = cas_core::env_overlay::var("CAS_CURRENT_TASK_ID") {
        let trimmed = task_id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(agent_store) = cas_store::SqliteAgentStore::open(cas_root)
        && let Ok(leases) = agent_store.list_agent_leases(session_id)
        && leases.len() == 1
    {
        return Some(leases[0].task_id.clone());
    }
    if let Some(task_store) = stores.tasks() {
        let mut assignees: Vec<String> = vec![session_id.to_string()];
        if let Ok(name) = cas_core::env_overlay::var("CAS_AGENT_NAME") {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !assignees.iter().any(|a| a == trimmed) {
                assignees.push(trimmed.to_string());
            }
        }
        let refs: Vec<&str> = assignees.iter().map(String::as_str).collect();
        if let Ok(mut ids) =
            task_store.ids_by_assignees_and_statuses(&refs, &[TaskStatus::InProgress])
            && ids.len() == 1
        {
            return Some(ids.remove(0));
        }
    }
    None
}

fn record_post_tool_skill_invocation(
    cas_root: &Path,
    stores: &mut ToolHookStores<'_>,
    input: &HookInput,
    tool_name: &str,
) {
    if !matches!(
        tool_name,
        "Skill" | "Read" | "read_file" | "view_file" | "Bash" | "run_command"
    ) {
        return;
    }
    let session_id = input.session_id.trim();
    if session_id.is_empty() || !post_tool_call_succeeded(input) {
        return;
    }

    let harness = detect_hook_harness(input, tool_name);
    let harness_cli = crate::harness_policy::parse_harness(&harness)
        .unwrap_or(cas_mux::SupervisorCli::Claude);
    let turn_seq = input.prompt_id.as_deref().unwrap_or("0");

    struct PendingRecord {
        canonical_call_id: String,
        skill_name: String,
        skill_source: cas_store::SkillSourceKind,
        trigger_channel: cas_store::SkillTriggerChannel,
        resource_path: String,
        tokens_loaded: u64,
    }

    let mut records: Vec<PendingRecord> = Vec::new();
    match tool_name {
        "Skill" => {
            let Some(raw) = input
                .tool_input
                .as_ref()
                .and_then(|ti| ti.get("skill"))
                .and_then(serde_json::Value::as_str)
            else {
                return;
            };
            let skill_name = raw.rsplit(':').next().unwrap_or(raw).trim();
            if skill_name.is_empty() {
                return;
            }
            let builtin_file = cas_runtime::builtins::builtin_skill_file(harness_cli, skill_name);
            let skill_source = if builtin_file.is_some() {
                cas_store::SkillSourceKind::Builtin
            } else if crate::store::open_skill_store(cas_root)
                .ok()
                .and_then(|s| s.get(skill_name).ok())
                .is_some()
            {
                cas_store::SkillSourceKind::Db
            } else {
                cas_store::SkillSourceKind::ProjectFile
            };
            let bytes = response_text_bytes(input.tool_response.as_ref())
                .or_else(|| builtin_file.map(|f| f.content.len()))
                .unwrap_or(0);
            let call_id = cas_store::canonical_shell_call_id(
                input.tool_use_id.as_deref(),
                turn_seq,
                &format!("skill:{skill_name}"),
            );
            records.push(PendingRecord {
                canonical_call_id: call_id,
                skill_name: skill_name.to_string(),
                skill_source,
                trigger_channel: cas_store::SkillTriggerChannel::NativeSkillTool,
                resource_path: "SKILL.md".to_string(),
                tokens_loaded: cas_store::estimate_bytes_tokens(bytes),
            });
        }
        "Read" | "read_file" | "view_file" => {
            let Some(ti) = input.tool_input.as_ref() else {
                return;
            };
            let Some(raw_path) = ti
                .get("file_path")
                .or_else(|| ti.get("Path"))
                .or_else(|| ti.get("AbsolutePath"))
                .or_else(|| ti.get("path"))
                .and_then(serde_json::Value::as_str)
            else {
                return;
            };
            let resolved = expand_hook_path(raw_path, &input.cwd);
            let parsed = cas_store::parse_verified_skill_path(&resolved.to_string_lossy())
                .or_else(|| cas_store::parse_verified_skill_path(raw_path));
            let Some((skill_name, resource_path)) = parsed else {
                return;
            };
            let bytes = response_text_bytes(input.tool_response.as_ref())
                .or_else(|| file_read_bytes(&resolved, Some(ti)))
                .unwrap_or(0);
            let call_id = cas_store::canonical_shell_call_id(
                input.tool_use_id.as_deref(),
                turn_seq,
                &format!("read:{skill_name}:{resource_path}"),
            );
            records.push(PendingRecord {
                canonical_call_id: call_id,
                skill_source: classify_file_skill_source(&resolved, &skill_name, &harness),
                skill_name,
                trigger_channel: cas_store::SkillTriggerChannel::FileRead,
                resource_path,
                tokens_loaded: cas_store::estimate_bytes_tokens(bytes),
            });
        }
        "Bash" | "run_command" => {
            let Some(command) = input
                .tool_input
                .as_ref()
                .and_then(|ti| {
                    ti.get("command")
                        .or_else(|| ti.get("CommandLine"))
                        .or_else(|| ti.get("cmd"))
                })
                .and_then(serde_json::Value::as_str)
            else {
                return;
            };
            let cwd = (!input.cwd.trim().is_empty()).then(|| Path::new(input.cwd.as_str()));
            let reads = cas_store::extract_shell_skill_reads(command, cwd, true);
            if reads.is_empty() {
                return;
            }
            let call_id = if harness == "agy" || tool_name == "run_command" {
                cas_store::agy_shell_hook_call_id(input.tool_use_id.as_deref(), command)
            } else {
                cas_store::canonical_shell_call_id(
                    input.tool_use_id.as_deref(),
                    turn_seq,
                    command,
                )
            };
            let resp_bytes = response_text_bytes(input.tool_response.as_ref())
                .map(|total| total / reads.len().max(1));
            for read in reads {
                let resolved = read
                    .resolved_path
                    .unwrap_or_else(|| Path::new(&read.resource_path).to_path_buf());
                let bytes = resp_bytes
                    .or_else(|| std::fs::metadata(&resolved).ok().map(|m| m.len() as usize))
                    .unwrap_or(0);
                let skill_source =
                    classify_file_skill_source(&resolved, &read.skill_name, &harness);
                records.push(PendingRecord {
                    canonical_call_id: call_id.clone(),
                    skill_name: read.skill_name,
                    skill_source,
                    trigger_channel: cas_store::SkillTriggerChannel::ShellRead,
                    resource_path: read.resource_path,
                    tokens_loaded: cas_store::estimate_bytes_tokens(bytes),
                });
            }
        }
        _ => return,
    }

    if records.is_empty() {
        return;
    }

    let Ok(store) = cas_store::SqliteSurfacedArtifactStore::open(cas_root) else {
        return;
    };
    let project_id = crate::cloud::resolve_canonical_id(cas_root).unwrap_or_default();
    let task_id = active_task_for_hook(cas_root, stores, session_id);
    for rec in records {
        let event_key = cas_store::skill_invocation_event_key(
            session_id,
            &rec.canonical_call_id,
            &rec.skill_name,
            &rec.resource_path,
        );
        let _ = store.record_skill_invocation(&cas_store::NewSkillInvocation {
            event_key,
            project_id: project_id.clone(),
            session_id: session_id.to_string(),
            task_id: task_id.clone(),
            skill_name: rec.skill_name,
            skill_source: rec.skill_source,
            trigger_channel: rec.trigger_channel,
            resource_path: rec.resource_path,
            tokens_loaded: rec.tokens_loaded,
            harness: harness.clone(),
            model: input.model.clone(),
            invoked_at: None,
        });
    }
}

pub fn post_tool_context(output: &HookOutput) -> Option<&str> {
    match output.hook_specific_output.as_ref()? {
        HookSpecificOutput::PostToolUse { additional_context, .. } => additional_context.as_deref(),
        _ => None,
    }
}

fn merge_post_tool_contexts(warning: Option<&HookOutput>, reminder: String) -> String {
    match warning.and_then(post_tool_context) {
        Some(warning) if !warning.trim().is_empty() => format!("{warning}\n{reminder}"),
        _ => reminder,
    }
}

/// Determine if an observation is significant enough to buffer
///
/// We only buffer observations that are likely to yield useful learnings:
/// - Errors (always capture - failures are learning opportunities)
/// - New file creation (architectural decisions)
/// - Large edits (significant changes)
/// - Commands with interesting output
pub fn should_buffer_observation(input: &HookInput, tool_name: &str) -> bool {
    match tool_name {
        "Bash" => {
            // Always capture errors
            let exit_code = input
                .tool_response
                .as_ref()
                .and_then(|tr| tr.get("exitCode").and_then(|v| v.as_i64()))
                .unwrap_or(0);

            if exit_code != 0 {
                return true;
            }

            // Capture build/test commands (even successful ones - patterns matter)
            if let Some(ti) = &input.tool_input {
                if let Some(cmd) = ti.get("command").and_then(|v| v.as_str()) {
                    let cmd_lower = cmd.to_lowercase();
                    let significant_commands = [
                        "cargo build",
                        "cargo test",
                        "cargo check",
                        "mix compile",
                        "mix test",
                        "mix credo",
                        "npm build",
                        "npm test",
                        "bun test",
                        "git commit",
                        "git push",
                    ];
                    if significant_commands.iter().any(|sc| cmd_lower.contains(sc)) {
                        return true;
                    }
                }
            }

            false
        }
        "Write" => {
            // New file creation is always significant
            true
        }
        "Edit" => {
            // Only capture large edits (significant changes)
            if let Some(ti) = &input.tool_input {
                let old_string = ti.get("old_string").and_then(|v| v.as_str()).unwrap_or("");
                let new_string = ti.get("new_string").and_then(|v| v.as_str()).unwrap_or("");

                let old_lines = old_string.lines().count();
                let new_lines = new_string.lines().count();
                let line_diff = (new_lines as i32 - old_lines as i32).abs();

                // Capture edits that add/remove 10+ lines or involve 50+ line changes
                line_diff >= 10 || old_lines + new_lines >= 50
            } else {
                false
            }
        }
        "Read" => {
            // Don't buffer reads - they're just information gathering
            false
        }
        _ => false,
    }
}

pub fn record_rich_tool_trace(input: &HookInput, tool_name: &str) {
    let tracer = match DevTracer::get() {
        Some(t) => t,
        None => return,
    };

    // Get last trace to compute sequence info
    let last_trace = tracer.get_last_tool_trace(&input.session_id).ok().flatten();

    let sequence_pos = last_trace.as_ref().map(|t| t.sequence_pos + 1).unwrap_or(0);
    let prev_tool = last_trace.as_ref().map(|t| t.tool_name.clone());
    let prev_failed = last_trace.as_ref().map(|t| !t.success).unwrap_or(false);
    let time_since_prev_ms = last_trace.as_ref().map(|t| {
        let now = chrono::Utc::now();
        (now - t.timestamp).num_milliseconds().max(0) as u64
    });

    let mut trace = ToolTrace::new(
        input.session_id.clone(),
        tool_name.to_string(),
        sequence_pos,
    );

    trace.prev_tool = prev_tool;
    trace.prev_failed = prev_failed;
    trace.time_since_prev_ms = time_since_prev_ms;

    // Extract tool-specific information
    match tool_name {
        "Edit" => {
            if let Some(ref tool_input) = input.tool_input {
                if let Some(path) = tool_input.get("file_path").and_then(|v| v.as_str()) {
                    trace.file_path = Some(path.to_string());
                    trace.is_dependency = ToolTrace::is_dep_path(path);
                }
                // Capture edit content for semantic analysis
                if let Some(old) = tool_input.get("old_string").and_then(|v| v.as_str()) {
                    trace.old_content = Some(old.chars().take(1000).collect());
                    trace.old_content_hash = Some(ToolTrace::hash_content(old));
                }
                if let Some(new) = tool_input.get("new_string").and_then(|v| v.as_str()) {
                    trace.new_content = Some(new.chars().take(1000).collect());
                    trace.new_content_hash = Some(ToolTrace::hash_content(new));
                }
                // Compute line changes
                if let (Some(old), Some(new)) = (
                    tool_input.get("old_string").and_then(|v| v.as_str()),
                    tool_input.get("new_string").and_then(|v| v.as_str()),
                ) {
                    let old_lines = old.lines().count() as u32;
                    let new_lines = new.lines().count() as u32;
                    if new_lines > old_lines {
                        trace.lines_added = Some(new_lines - old_lines);
                    } else if old_lines > new_lines {
                        trace.lines_removed = Some(old_lines - new_lines);
                    }
                }
            }
            // Check tool response for success
            if let Some(ref response) = input.tool_response {
                trace.success = response.get("error").is_none();
                if let Some(err) = response.get("error").and_then(|v| v.as_str()) {
                    trace.error_snippet = Some(err.chars().take(500).collect());
                    trace.error_type = Some(ToolTrace::classify_error(err).to_string());
                }
            }
        }
        "Write" => {
            if let Some(ref tool_input) = input.tool_input {
                if let Some(path) = tool_input.get("file_path").and_then(|v| v.as_str()) {
                    trace.file_path = Some(path.to_string());
                    trace.is_dependency = ToolTrace::is_dep_path(path);
                }
                // Capture written content
                if let Some(content) = tool_input.get("content").and_then(|v| v.as_str()) {
                    trace.new_content = Some(content.chars().take(1000).collect());
                    trace.new_content_hash = Some(ToolTrace::hash_content(content));
                    trace.lines_added = Some(content.lines().count() as u32);
                }
            }
            if let Some(ref response) = input.tool_response {
                trace.success = response.get("error").is_none();
                if let Some(err) = response.get("error").and_then(|v| v.as_str()) {
                    trace.error_snippet = Some(err.chars().take(500).collect());
                    trace.error_type = Some(ToolTrace::classify_error(err).to_string());
                }
            }
        }
        "Bash" => {
            if let Some(ref tool_input) = input.tool_input {
                if let Some(cmd) = tool_input.get("command").and_then(|v| v.as_str()) {
                    trace.command = Some(cmd.chars().take(500).collect());
                    trace.command_type = Some(ToolTrace::classify_command(cmd).to_string());
                }
            }
            if let Some(ref response) = input.tool_response {
                // Try to get exit code from response
                if let Some(exit_code) = response.get("exit_code").and_then(|v| v.as_i64()) {
                    trace.exit_code = Some(exit_code as i32);
                    trace.success = exit_code == 0;
                }
                // Extract output/error snippets
                if let Some(output) = response.get("stdout").and_then(|v| v.as_str()) {
                    trace.output_snippet = Some(output.chars().take(500).collect());
                }
                if let Some(stderr) = response.get("stderr").and_then(|v| v.as_str()) {
                    if !stderr.is_empty() {
                        trace.error_snippet = Some(stderr.chars().take(500).collect());
                        trace.error_type = Some(ToolTrace::classify_error(stderr).to_string());
                    }
                }
                // Also check for error in result field
                if let Some(result) = response.get("result").and_then(|v| v.as_str()) {
                    if trace.output_snippet.is_none() && !result.is_empty() {
                        trace.output_snippet = Some(result.chars().take(500).collect());
                    }
                    // If still no error type, try to classify from result
                    if trace.error_type.is_none() && !trace.success {
                        trace.error_type = Some(ToolTrace::classify_error(result).to_string());
                    }
                }
            }
        }
        "Read" => {
            if let Some(ref tool_input) = input.tool_input {
                if let Some(path) = tool_input.get("file_path").and_then(|v| v.as_str()) {
                    trace.file_path = Some(path.to_string());
                    trace.is_dependency = ToolTrace::is_dep_path(path);
                }
            }
        }
        "Grep" => {
            if let Some(ref tool_input) = input.tool_input {
                if let Some(pattern) = tool_input.get("pattern").and_then(|v| v.as_str()) {
                    trace.search_pattern = Some(pattern.chars().take(200).collect());
                }
                if let Some(path) = tool_input.get("path").and_then(|v| v.as_str()) {
                    trace.file_path = Some(path.to_string());
                }
            }
            if let Some(ref response) = input.tool_response {
                // Try to count matches from response
                if let Some(matches) = response.get("matches").and_then(|v| v.as_array()) {
                    trace.search_results_count = Some(matches.len() as u32);
                }
                // Or count from files_with_matches
                if let Some(files) = response.get("files").and_then(|v| v.as_array()) {
                    trace.search_results_count = Some(files.len() as u32);
                }
            }
        }
        "Glob" => {
            if let Some(ref tool_input) = input.tool_input {
                if let Some(pattern) = tool_input.get("pattern").and_then(|v| v.as_str()) {
                    trace.search_pattern = Some(pattern.chars().take(200).collect());
                }
                if let Some(path) = tool_input.get("path").and_then(|v| v.as_str()) {
                    trace.file_path = Some(path.to_string());
                }
            }
            if let Some(ref response) = input.tool_response {
                if let Some(files) = response.get("files").and_then(|v| v.as_array()) {
                    trace.search_results_count = Some(files.len() as u32);
                }
            }
        }
        "WebFetch" => {
            if let Some(ref tool_input) = input.tool_input {
                if let Some(url) = tool_input.get("url").and_then(|v| v.as_str()) {
                    trace.url = Some(url.chars().take(500).collect());
                }
            }
            if let Some(ref response) = input.tool_response {
                trace.success = response.get("error").is_none();
                if let Some(err) = response.get("error").and_then(|v| v.as_str()) {
                    trace.error_snippet = Some(err.chars().take(500).collect());
                    trace.error_type = Some(ToolTrace::classify_error(err).to_string());
                }
            }
        }
        "Task" => {
            // Task tool is used for sub-agents, capture the prompt/description
            if let Some(ref tool_input) = input.tool_input {
                if let Some(prompt) = tool_input.get("prompt").and_then(|v| v.as_str()) {
                    // Store prompt snippet as search_pattern (repurposed for context)
                    trace.search_pattern = Some(prompt.chars().take(200).collect());
                }
            }
        }
        _ => {}
    }

    // Record the trace
    let _ = tracer.record_tool_trace(&trace);
}

/// Format an observation from tool usage
pub fn format_observation(
    input: &HookInput,
    skip_config: Option<&crate::config::PostToolUseSkipConfig>,
) -> String {
    let tool_name = input.tool_name.as_deref().unwrap_or("unknown");

    match tool_name {
        "Write" | "Edit" => format_file_change(input),
        "Bash" => format_bash_command(input, skip_config),
        "Read" => format_file_read(input, skip_config),
        _ => String::new(),
    }
}

/// Format a file write/edit observation
pub fn format_file_change(input: &HookInput) -> String {
    let tool_input = match &input.tool_input {
        Some(v) => v,
        None => return String::new(),
    };

    let file_path = tool_input
        .get("file_path")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    let tool_name = input.tool_name.as_deref().unwrap_or("Write");

    // Don't capture the full content, just the fact that it was modified
    format!("{tool_name}: {file_path}")
}

/// Format a bash command observation
pub fn format_bash_command(
    input: &HookInput,
    skip_config: Option<&crate::config::PostToolUseSkipConfig>,
) -> String {
    let tool_input = match &input.tool_input {
        Some(v) => v,
        None => return String::new(),
    };

    let command = tool_input
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    // Use config skip lists or defaults
    let default_skip = crate::config::PostToolUseSkipConfig::default();
    let skip = skip_config.unwrap_or(&default_skip);

    // Default commands to always skip (hardcoded for safety)
    let always_skip = [
        "which", "type", "command", "whereis", "file", "wc", "sort", "uniq", "tr", "cut", "awk",
        "sed", "grep", "rg", "find", "fd", "ag", "true", "false", "test", "[",
    ];

    // Cassy dev build prefixes (always skip, not configurable)
    let dev_prefixes = ["./target/release/cas ", "./target/debug/cas "];

    // Git readonly commands with extended set (always skip)
    let always_skip_git = [
        "git remote",
        "git tag",
        "git stash list",
        "git config --get",
        "git rev-parse",
        "git ls-files",
        "git describe",
    ];

    let first_word = command.split_whitespace().next().unwrap_or("");

    // Check configurable skip commands
    if skip.commands.iter().any(|c| c == first_word) {
        return String::new();
    }

    // Check always-skip commands
    if always_skip.contains(&first_word) {
        return String::new();
    }

    // Check configurable skip prefixes (cas commands)
    if skip.prefixes.iter().any(|p| command.starts_with(p)) {
        return String::new();
    }

    // Check dev build prefixes (always skip)
    if dev_prefixes.iter().any(|p| command.starts_with(p)) {
        return String::new();
    }

    // Check configurable read-only git commands
    if skip.git_readonly.iter().any(|gc| command.starts_with(gc)) {
        return String::new();
    }

    // Check always-skip git commands
    if always_skip_git.iter().any(|gc| command.starts_with(gc)) {
        return String::new();
    }

    // Truncate long commands
    let cmd = truncate_display(command, 200);

    format!("Bash: {cmd}")
}

/// Format a file read observation
pub fn format_file_read(
    input: &HookInput,
    skip_config: Option<&crate::config::PostToolUseSkipConfig>,
) -> String {
    let tool_input = match &input.tool_input {
        Some(v) => v,
        None => return String::new(),
    };

    let file_path = tool_input
        .get("file_path")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    // Use config skip extensions or defaults
    let default_skip = crate::config::PostToolUseSkipConfig::default();
    let skip = skip_config.unwrap_or(&default_skip);

    // Only note important file reads, skip common ones (configurable)
    if skip
        .read_extensions
        .iter()
        .any(|ext| file_path.ends_with(ext))
    {
        return String::new();
    }

    format!("Read: {file_path}")
}

/// Check if a modified file is referenced by any active task or spec.
/// Returns a reminder string if matches are found, None otherwise.
/// Designed to be lightweight (< 50ms) — fails silently on any error.
fn check_ripple_consistency(stores: &mut ToolHookStores, input: &HookInput) -> Option<String> {
    let file_path = input.tool_input.as_ref()?.get("file_path")?.as_str()?;

    let path = std::path::Path::new(file_path);

    // Scope ripple-check to the current project only.
    //
    // Cross-project edits (editing a file outside the project root) produce
    // false positives because common filenames like CLAUDE.md, README.md, or
    // Cargo.toml match task bodies across unrelated projects.  If the edited
    // file is not under the current project's root, suppress the check silently.
    //
    // The project root is cas_root.parent() (e.g. ~/Petrastella/cas-src when
    // cas_root = ~/Petrastella/cas-src/.cas).  Only absolute paths are checked
    // here; relative paths are assumed to live inside the current project.
    if path.is_absolute() {
        let project_root = stores.cas_root.parent()?;
        if !is_file_within_project(path, project_root) {
            return None;
        }
    }

    // Compute relative path from cwd for matching against task descriptions
    let cwd = std::env::current_dir().ok()?;
    let relative = path
        .strip_prefix(&cwd)
        .ok()
        .and_then(|p| p.to_str())
        .unwrap_or(file_path);

    // Build a short path (parent_dir/filename) for partial matching
    let short_path = path.file_name().and_then(|f| {
        path.parent()
            .and_then(|p| p.file_name())
            .map(|parent| format!("{}/{}", parent.to_string_lossy(), f.to_string_lossy()))
    });

    // Check tasks using cached store
    let mut matching_task_ids = Vec::new();

    if let Some(task_store) = stores.tasks().cloned() {
        for status in [TaskStatus::Open, TaskStatus::InProgress] {
            if let Ok(tasks) = task_store.list(Some(status)) {
                for task in &tasks {
                    if task_references_file(task, relative, short_path.as_deref()) {
                        matching_task_ids.push(task.id.clone());
                        if matching_task_ids.len() >= 5 {
                            break;
                        }
                    }
                }
            }
            if matching_task_ids.len() >= 5 {
                break;
            }
        }
    }

    // Also check active specs using cached store
    let mut matching_spec_ids = Vec::new();
    if let Some(spec_store) = stores.specs().cloned() {
        if let Ok(specs) = spec_store.list(None) {
            for spec in &specs {
                // Skip superseded/rejected specs
                if spec.status == crate::types::SpecStatus::Superseded
                    || spec.status == crate::types::SpecStatus::Rejected
                {
                    continue;
                }
                if spec_references_file(spec, relative, short_path.as_deref()) {
                    matching_spec_ids.push(spec.id.clone());
                    if matching_spec_ids.len() >= 3 {
                        break;
                    }
                }
            }
        }
    }

    if matching_task_ids.is_empty() && matching_spec_ids.is_empty() {
        return None;
    }

    // Build reminder with matched IDs
    let mut parts = Vec::new();
    if !matching_task_ids.is_empty() {
        let refs = matching_task_ids
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("task(s) {refs}"));
    }
    if !matching_spec_ids.is_empty() {
        let refs = matching_spec_ids
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("spec(s) {refs}"));
    }

    Some(format!(
        "<system-reminder>Ripple check: `{}` is referenced in {}. \
         Verify the parent epic/spec descriptions are still consistent with your changes.</system-reminder>",
        relative,
        parts.join(" and "),
    ))
}

/// Returns `true` if `file_path` is located inside `project_root`.
///
/// Uses `std::fs::canonicalize` to resolve symlinks before comparison so that
/// symlinked project roots don't produce false negatives (and to avoid
/// accidental infinite loops through circular symlinks). When canonicalization
/// fails — e.g. the file does not exist yet — falls back to a lexical
/// `starts_with` check on the original paths.
///
/// Exported for unit testing; not part of the public Cassy API.
pub(crate) fn is_file_within_project(
    file_path: &std::path::Path,
    project_root: &std::path::Path,
) -> bool {
    let canon_root =
        std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let canon_file = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    canon_file.starts_with(&canon_root)
}

/// Check if a task's text fields reference a given file path.
fn task_references_file(task: &Task, relative: &str, short_path: Option<&str>) -> bool {
    let haystack = format!(
        "{}\n{}\n{}",
        task.description, task.acceptance_criteria, task.design
    );

    if haystack.contains(relative) {
        return true;
    }

    // Fall back to short path (parent/filename) for less specific references,
    // but only if the short path is distinctive enough (> 5 chars)
    if let Some(short) = short_path {
        if short.len() > 5 && haystack.contains(short) {
            return true;
        }
    }

    false
}

/// Run `f` while holding an exclusive advisory flock on
/// `<cas_root>/project-overview-pending.lock`.
///
/// Prevents two concurrent PostToolUse hook processes from interleaving appends
/// to `project-overview-pending.json`. Unlock is RAII — even if `f` panics the
/// guard's Drop releases the lock on scope exit. Lock acquisition failure
/// (filesystems without advisory-lock support, e.g. NTFS3 per MEMORY.md) falls
/// through and runs the closure unprotected; preserving the write is more
/// important than strict serialization on those platforms.
fn with_pending_file_lock(cas_root: &Path, f: impl FnOnce()) {
    use fs2::FileExt;

    struct LockGuard(std::fs::File, bool);
    impl Drop for LockGuard {
        fn drop(&mut self) {
            if self.1 {
                let _ = FileExt::unlock(&self.0);
            }
        }
    }

    let lock_path = cas_root.join("project-overview-pending.lock");
    let _guard = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok()
        .map(|file| {
            let locked = file.lock_exclusive().is_ok();
            LockGuard(file, locked)
        });
    f();
}

/// `Some` when the PostToolUse input is a `git commit` Bash call that created a
/// new commit, holding its SHA when the harness reports one.
///
/// `--dry-run` is excluded (mirrors `attribution::is_git_commit_command`).
/// `--amend` is excluded because it rewrites HEAD in place — firing
/// `detect_structural_changes` on an amended commit would re-record the same
/// logical change set and inflate pending-file totals past threshold.
fn new_git_commit(input: &HookInput) -> Option<Option<String>> {
    let command = input.tool_input.as_ref()?.get("command")?.as_str()?;
    let cmd_lower = command.to_lowercase();
    if !cmd_lower.contains("git commit")
        || cmd_lower.contains("--dry-run")
        || cmd_lower.contains("--amend")
    {
        return None;
    }
    match commit_outcome(input) {
        CommitOutcome::Created(sha) => Some(Some(sha)),
        CommitOutcome::Succeeded => Some(None),
        CommitOutcome::NotCreated | CommitOutcome::Unreported => None,
    }
}

/// Check if a spec's text fields reference a given file path.
fn spec_references_file(
    spec: &crate::types::Spec,
    relative: &str,
    short_path: Option<&str>,
) -> bool {
    let haystack = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        spec.summary,
        spec.design_notes,
        spec.additional_notes,
        spec.goals.join(" "),
        spec.technical_requirements.join(" "),
        spec.in_scope.join(" "),
    );

    if haystack.contains(relative) {
        return true;
    }

    if let Some(short) = short_path {
        if short.len() > 5 && haystack.contains(short) {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod post_tool_wiring_tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;
    use serde_json::json;

    /// Grok reports an exit code; Claude and Codex do not.
    fn grok_bash_input(command: &str, exit_code: i64) -> HookInput {
        HookInput {
            session_id: "post-tool-test".to_string(),
            cwd: "/tmp".to_string(),
            tool_name: Some("Bash".to_string()),
            tool_input: Some(json!({ "command": command })),
            tool_response: Some(json!({ "exitCode": exit_code })),
            ..Default::default()
        }
    }

    fn warning_output() -> HookOutput {
        HookOutput::with_post_tool_context("TMPFS WARNING".to_string())
    }

    #[test]
    fn grok_terminal_tool_normalizes_to_bash() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_FACTORY_WORKER_CLI", Some("grok")),
        ]);
        let input = HookInput {
            tool_name: Some("run_terminal_command".to_string()),
            ..Default::default()
        };

        let normalized = normalize_post_tool_input(&input);

        assert_eq!(normalized.tool_name.as_deref(), Some("Bash"));
    }

    #[test]
    fn standalone_grok_payload_shape_normalizes_to_bash_without_factory_env() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", None),
            ("CAS_FACTORY_WORKER_CLI", None),
            ("CAS_FACTORY_SUPERVISOR_CLI", None),
            ("CAS_FACTORY_MODE", None),
            ("CAS_FACTORY_SESSION", None),
        ]);
        let input: HookInput = serde_json::from_value(json!({
            "hookEventName": "post_tool_use",
            "sessionId": "standalone-grok",
            "cwd": "/tmp/project",
            "workspaceRoot": "/tmp/project",
            "toolName": "run_terminal_command",
            "toolInput": {"command": "git status"},
            "toolResult": {"exitCode": 0},
            "toolInputTruncated": false
        }))
        .expect("standalone Grok fixture");

        let normalized = normalize_post_tool_input(&input);

        assert_eq!(normalized.tool_name.as_deref(), Some("Bash"));
        assert!(matches!(normalized, Cow::Owned(_)));
    }

    #[test]
    fn claude_and_codex_terminal_tool_name_is_unchanged() {
        let mut env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_FACTORY_WORKER_CLI", None),
        ]);
        let input = HookInput {
            tool_name: Some("run_terminal_command".to_string()),
            ..Default::default()
        };

        for harness in ["claude", "codex"] {
            env.set("CAS_FACTORY_WORKER_CLI", harness);
            let normalized = normalize_post_tool_input(&input);

            assert_eq!(
                normalized.tool_name.as_deref(),
                Some("run_terminal_command")
            );
            assert!(matches!(normalized, Cow::Borrowed(_)));
        }
    }

    #[test]
    fn ripple_context_merges_guardrail_warning() {
        let warning = warning_output();
        let merged = merge_post_tool_contexts(Some(&warning), "Ripple reminder".to_string());
        assert_eq!(merged, "TMPFS WARNING\nRipple reminder");
    }

    #[test]
    fn new_git_commit_matches_git_commit_exit_0() {
        assert!(new_git_commit(&grok_bash_input(
            "git commit -m 'test'",
            0
        )).is_some());
    }

    #[test]
    fn new_git_commit_rejects_non_zero_exit() {
        assert!(new_git_commit(&grok_bash_input(
            "git commit -m 'test'",
            1
        )).is_none());
    }

    #[test]
    fn new_git_commit_rejects_non_commit_commands() {
        assert!(new_git_commit(&grok_bash_input("git status", 0)).is_none());
        assert!(new_git_commit(&grok_bash_input("ls -la", 0)).is_none());
    }

    #[test]
    fn new_git_commit_rejects_missing_tool_response() {
        let input = HookInput {
            tool_name: Some("Bash".to_string()),
            tool_input: Some(json!({ "command": "git commit" })),
            tool_response: None,
            ..Default::default()
        };
        assert!(new_git_commit(&input).is_none());
    }

    #[test]
    fn new_git_commit_rejects_amend() {
        assert!(new_git_commit(&grok_bash_input(
            "git commit --amend -m x",
            0
        )).is_none());
    }

    #[test]
    fn new_git_commit_rejects_dry_run() {
        assert!(new_git_commit(&grok_bash_input(
            "git commit --dry-run",
            0
        )).is_none());
    }

    #[test]
    fn new_git_commit_rejects_missing_exitcode_key() {
        let input = HookInput {
            tool_name: Some("Bash".to_string()),
            tool_input: Some(json!({ "command": "git commit" })),
            tool_response: Some(json!({})),
            ..Default::default()
        };
        assert!(new_git_commit(&input).is_none());
    }

    #[test]
    fn with_pending_file_lock_runs_closure_and_creates_sentinel() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let tmp = std::env::temp_dir().join(format!(
            "po_lock_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let called = std::cell::Cell::new(false);
        with_pending_file_lock(&tmp, || called.set(true));

        assert!(called.get(), "closure must run");
        assert!(
            tmp.join("project-overview-pending.lock").exists(),
            "sentinel file must be created"
        );
        // Second call on same dir must not panic and must re-run closure.
        let called2 = std::cell::Cell::new(false);
        with_pending_file_lock(&tmp, || called2.set(true));
        assert!(called2.get());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn with_pending_file_lock_falls_through_when_cas_root_missing() {
        // Non-existent parent dir — OpenOptions::create will fail. Closure must
        // still run (fallthrough behavior), no panic.
        let tmp = std::env::temp_dir()
            .join(format!("po_missing_{}", std::process::id()))
            .join("does-not-exist");
        let called = std::cell::Cell::new(false);
        with_pending_file_lock(&tmp, || called.set(true));
        assert!(called.get(), "fallthrough closure must still run");
    }
}
