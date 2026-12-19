//! Context building wrappers for CLI
//!
//! This module provides CLI-specific wrappers around the core context building
//! functions from `cas-core::hooks::context`. These wrappers handle:
//!
//! - Opening stores from the filesystem
//! - Loading configuration
//! - DevTracer integration for tracing
//! - Feedback nudging
//! - AI-powered context selection (via claude CLI)
//! - Hybrid search scoring for semantic context selection
//!
//! The core logic lives in `cas-core::hooks::context`.

use crate::bounded_process::Command;
use std::sync::{Arc, Mutex};

use cas_code::{CodeSymbol, SymbolKind};
use cas_core::hooks::{
    ContextScorer, ContextStores, HookInput, HooksConfig, RuleMatchCache, SurfacedItemCallback,
    build_plan_context_with_stores, estimate_tokens, rule_matches_path, token_display, truncate,
};
use cas_store::{
    AgentStore, KnowledgeStore, RetrievalHitIdentity, RetrievalStore, RuleStore, SkillStore,
    SqliteKnowledgeStore, SqliteRetrievalStore, SqliteSurfacedArtifactStore, Store,
    SurfacedArtifact, TaskStore,
};
use cas_types::{Entry, Rule, RuleStatus, Scope, Skill, Task, TaskStatus};

use crate::scorer::HybridContextScorer;

use std::path::Path;

use crate::config::Config;
use crate::error::MemError;
use crate::store::{
    open_agent_store, open_code_store, open_rule_store, open_skill_store, open_store,
    open_store_local, open_task_store,
};

const HOST_CONSTRAINT_SECTION_BUDGET_BYTES: usize = 1200;
const HOST_CONSTRAINT_LINE_BUDGET_BYTES: usize = 220;
const CONTEXT_SESSION_START_RETRIEVAL_FAMILY: &str = "context_session_start";
const CONTEXT_SESSION_START_RETRIEVAL_POLICY: &str = "context-session-start-v1";

/// Record the Helpful Memories section as one retrieval query and one result
/// per injected entry. This is deliberately best-effort: SessionStart is on
/// the harness critical path, so a telemetry database error must never hide a
/// successfully built context prompt.
fn record_context_session_start_query(cas_root: &Path, input: &HookInput, memory_ids: &[String]) {
    // A pull-only SessionStart lists no memories; an empty query row would
    // still read as a session_context sample in the friction ledger (cas-71b2).
    if memory_ids.is_empty() {
        return;
    }
    let query_id = format!(
        "qry-context-session-start-{}",
        uuid::Uuid::new_v4().simple()
    );
    let hits = memory_ids
        .iter()
        .enumerate()
        .map(|(rank, result_id)| RetrievalHitIdentity {
            result_id: result_id.clone(),
            document_type: "entry".to_string(),
            rank,
        })
        .collect::<Vec<_>>();
    let session_id = (!input.session_id.trim().is_empty()).then_some(input.session_id.as_str());

    let store = match SqliteRetrievalStore::open(cas_root) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("cas: Warning: failed to open SessionStart retrieval telemetry: {error}");
            return;
        }
    };
    if let Err(error) = store.record_query(
        &query_id,
        "SessionStart Helpful Memories",
        CONTEXT_SESSION_START_RETRIEVAL_FAMILY,
        CONTEXT_SESSION_START_RETRIEVAL_POLICY,
        session_id,
        &hits,
    ) {
        eprintln!("cas: Warning: failed to record SessionStart retrieval telemetry: {error}");
    }
}

fn frontmatter_disables_model_invocation(content: &str) -> bool {
    let Some(rest) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return false;
    };
    let Some((frontmatter, _)) = rest
        .split_once("\n---")
        .or_else(|| rest.split_once("\r\n---"))
    else {
        return false;
    };
    frontmatter.lines().any(|line| {
        let Some(value) = line.trim().strip_prefix("disable-model-invocation:") else {
            return false;
        };
        let value = value
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches(['"', '\'']);
        value.eq_ignore_ascii_case("true")
    })
}

/// Record content-addressed installed vs. model-visible skill catalog presence
/// at SessionStart. Best-effort: never fails SessionStart.
fn record_session_skill_catalog(
    cas_root: &Path,
    input: &HookInput,
    project_skill_store: Option<&dyn SkillStore>,
) {
    let harness_cli = cas_core::env_overlay::var("CAS_HOOK_HARNESS")
        .ok()
        .and_then(|v| crate::harness_policy::parse_harness(&v))
        .unwrap_or_else(crate::harness_policy::own_harness_from_env);
    let harness_name = harness_cli.backend().name();
    // Codex ignores `disable-model-invocation: true`, so installed skills stay model-visible.
    let honors_dmi = harness_cli != cas_mux::SupervisorCli::Codex;

    let mut members: std::collections::BTreeMap<String, bool> = std::collections::BTreeMap::new();
    for file in cas_runtime::builtins::user_skill_catalog_for_harness(harness_cli) {
        let Some(skill_name) = file
            .path
            .strip_prefix("skills/")
            .and_then(|rest| rest.strip_suffix("/SKILL.md"))
        else {
            continue;
        };
        let model_visible = !honors_dmi || !frontmatter_disables_model_invocation(file.content);
        members.insert(skill_name.to_string(), model_visible);
    }

    let project_root = cas_root.parent().unwrap_or(cas_root);
    // Scan only the project skill directories each harness actually loads so
    // Claude-synced `.claude/skills` entries never leak into Agy/Codex catalogs
    // or overwrite Agy's `disable-model-invocation: true` builtin metadata.
    let skill_dirs: Vec<std::path::PathBuf> = match harness_cli {
        cas_mux::SupervisorCli::Claude => vec![project_root.join(".claude/skills")],
        cas_mux::SupervisorCli::Codex => vec![project_root.join(".codex/skills")],
        cas_mux::SupervisorCli::Agy => vec![project_root.join(".agents/skills")],
        cas_mux::SupervisorCli::Grok => vec![
            project_root.join(".claude/skills"),
            project_root.join(".grok/skills"),
        ],
        cas_mux::SupervisorCli::OpenCode => vec![
            project_root.join(".claude/skills"),
            project_root.join(".opencode/skills"),
        ],
    };
    for dir in skill_dirs {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let skill_md = entry.path().join("SKILL.md");
                if skill_md.is_file()
                    && let Some(name) = entry.file_name().to_str()
                    && let Ok(content) = std::fs::read_to_string(&skill_md)
                {
                    let model_visible =
                        !honors_dmi || !frontmatter_disables_model_invocation(&content);
                    members.insert(name.to_string(), model_visible);
                }
            }
        }
    }

    if let Some(skill_store) = project_skill_store
        && let Ok(db_skills) = skill_store.list_enabled()
    {
        for skill in db_skills {
            let model_visible = !honors_dmi || !skill.disable_model_invocation;
            members.insert(skill.id, model_visible);
        }
    }

    let catalog_members: Vec<cas_store::SkillCatalogMember> = members
        .into_iter()
        .map(|(skill_name, model_visible)| cas_store::SkillCatalogMember {
            skill_name,
            model_visible,
        })
        .collect();
    if let Ok(store) = SqliteSurfacedArtifactStore::open(cas_root) {
        let _ = store.record_session_skill_catalog(&input.session_id, harness_name, &catalog_members);
    }
}

/// Build context string for session start injection
///
/// This is the main entry point for CLI usage. It:
/// 1. Opens stores from project directory
/// 2. Loads configuration
/// 3. Calls the core context builder from cas-core
/// 4. Records tracing information
/// 5. Handles feedback nudging
pub fn build_context(input: &HookInput, limit: usize, cas_root: &Path) -> Result<String, MemError> {
    build_context_with_token_budget(input, limit, cas_root, None)
}

/// Build context with an optional per-request token budget.
///
/// MCP callers use this for task-focused ambient context so `max_tokens` is
/// honored without persisting a temporary hook configuration to disk.
pub fn build_context_with_token_budget(
    input: &HookInput,
    limit: usize,
    cas_root: &Path,
    token_budget: Option<usize>,
) -> Result<String, MemError> {
    build_context_with_scope(input, limit, cas_root, token_budget, None)
}

pub fn build_context_with_scope(
    input: &HookInput,
    limit: usize,
    cas_root: &Path,
    token_budget: Option<usize>,
    memory_scope: Option<Scope>,
) -> Result<String, MemError> {
    // Open stores
    let project_store: Option<Arc<dyn Store>> = open_store(cas_root).ok();
    let project_rule_store: Option<Arc<dyn RuleStore>> = open_rule_store(cas_root).ok();
    let task_store: Option<Arc<dyn TaskStore>> = open_task_store(cas_root).ok();
    let agent_store: Option<Arc<dyn AgentStore>> = open_agent_store(cas_root).ok();
    let project_skill_store: Option<Arc<dyn SkillStore>> = open_skill_store(cas_root).ok();
    // Distilled project knowledge (EPIC cas-7d31). An absent store just means
    // no knowledge section: SessionStart must still build on a repo that has
    // never been distilled.
    let knowledge_store: Option<Arc<dyn KnowledgeStore>> = SqliteKnowledgeStore::open(cas_root)
        .ok()
        .map(|s| Arc::new(s) as Arc<dyn KnowledgeStore>);

    let mut config = Config::load(cas_root).unwrap_or_default();
    if let Some(token_budget) = token_budget {
        config
            .hooks
            .get_or_insert_with(Default::default)
            .token_budget = token_budget;
    }

    // Try to initialize hybrid context scorer for semantic relevance
    // Falls back to basic scoring if search infrastructure isn't available.
    // A pull-only SessionStart ranks no memories, so it skips opening the
    // search index and entity graph (cas-71b2).
    let lists_memories = input.hook_event_name != "SessionStart"
        || cas_core::hooks::HooksConfig::session_start_memories(&config);
    let hybrid_scorer = lists_memories
        .then(|| HybridContextScorer::open_with_graph(cas_root).ok())
        .flatten();
    let scorer_ref: Option<&dyn ContextScorer> =
        hybrid_scorer.as_ref().map(|s| s as &dyn ContextScorer);

    // Build rule match cache for performance (avoids repeated glob parsing)
    let all_rules: Vec<Rule> = {
        let mut rules = Vec::new();
        if let Some(ref store) = project_rule_store {
            if let Ok(r) = store.list() {
                rules.extend(r);
            }
        }
        rules
    };
    let rule_cache = RuleMatchCache::build(&all_rules, &input.cwd);

    // What this session knows about itself: recent files (this session's, else
    // the previous one's), the last prompt the project saw, the checked-out
    // branch and the reading agent. Without these a SessionStart's
    // ContextQuery is empty and the Helpful-Memories ranking is the same list
    // for every session (cas-3b80).
    let session = crate::handlers::session_query::session_query_context(cas_root, input);

    // Create ContextStores with references to Arc contents
    let stores = ContextStores {
        global_store: None, // Global store removed
        project_store: project_store.as_ref().map(|s| s.as_ref()),
        global_rule_store: None, // Global store removed
        project_rule_store: project_rule_store.as_ref().map(|s| s.as_ref()),
        task_store: task_store.as_ref().map(|s| s.as_ref()),
        agent_store: agent_store.as_ref().map(|s| s.as_ref()),
        global_skill_store: None, // Global store removed
        project_skill_store: project_skill_store.as_ref().map(|s| s.as_ref()),
        knowledge_store: knowledge_store.as_ref().map(|s| s.as_ref()),
        entry_scorer: scorer_ref,
        rule_match_cache: Some(&rule_cache),
        recent_files: session.recent_files,
        carried_prompt: session.carried_prompt,
        git_branch: session.git_branch,
        agent_id: session.agent_id,
    };

    // Fail closed on a protected memory read while still building other context.
    let recall = crate::memory_recall::MemoryRecall::open(cas_root, None).ok();
    let mut memories = recall
        .as_ref()
        .and_then(|view| view.current_entries(project_store.as_deref()).ok())
        .unwrap_or_default();
    if let Some(scope) = memory_scope {
        memories.retain(|entry| entry.scope == scope);
    }

    let start_time = std::time::Instant::now();

    // Collect rule/skill surfaces in memory so the CLI can persist all rows
    // and rule counter increments in one transaction after context builds.
    // The existing DevTracer receives every surfaced item, including memory.
    let surfaced_artifacts = Arc::new(Mutex::new(Vec::<SurfacedArtifact>::new()));
    let surfaced_artifacts_for_callback = Arc::clone(&surfaced_artifacts);
    let injected_memory_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let injected_memory_ids_for_callback = Arc::clone(&injected_memory_ids);
    let access_store = project_store.clone();
    let promote_on_access = config.memory().decay.promote_on_access;
    let surfaced_callback: Option<SurfacedItemCallback> = Some(Box::new(
        move |id: &str, item_type: &str, preview: Option<&str>| {
            if let Some(tracer) = cas_runtime::tracing::DevTracer::get() {
                let _ = tracer.record_surfaced_item(id, item_type, preview);
            }
            if item_type.eq_ignore_ascii_case("memory")
                && let Ok(mut memory_ids) = injected_memory_ids_for_callback.lock()
            {
                memory_ids.push(id.to_string());
            }
            if matches!(item_type, "memory" | "related")
                && let Some(store) = access_store.as_ref()
                && let Ok(entry) = store.get(id)
                && recall
                    .as_ref()
                    .is_some_and(|view| view.legacy_eligible(&entry))
            {
                let _ = store.record_recall_access(id, promote_on_access);
            }
            if matches!(item_type, "rule" | "skill")
                && let Ok(mut artifacts) = surfaced_artifacts_for_callback.lock()
            {
                artifacts.push(SurfacedArtifact {
                    artifact_id: id.to_string(),
                    artifact_type: item_type.to_string(),
                    preview: preview.map(str::to_string),
                });
            }
        },
    ));

    // Build context using cas-core
    let (context, stats) = cas_core::hooks::context::build_context_with_recall(
        input,
        &stores,
        &config,
        limit,
        surfaced_callback.as_ref(),
        crate::harness_policy::own_tool_prefix(),
        Some(&memories),
    )
    .map_err(|e| MemError::Other(e.to_string()))?;

    let surfaced_artifacts = surfaced_artifacts
        .lock()
        .map(|mut artifacts| std::mem::take(&mut *artifacts))
        .unwrap_or_default();
    if !surfaced_artifacts.is_empty()
        && let Ok(store) = SqliteSurfacedArtifactStore::open(cas_root)
    {
        // Impact bookkeeping is observational and must never make the
        // context hook fail after successfully building the prompt.
        let _ = store.record_batch(&input.session_id, &surfaced_artifacts);
    }
    if input.hook_event_name == "SessionStart" && !input.session_id.trim().is_empty() {
        record_session_skill_catalog(cas_root, input, project_skill_store.as_deref());
    }

    let injected_memory_ids = injected_memory_ids
        .lock()
        .map(|mut memory_ids| std::mem::take(&mut *memory_ids))
        .unwrap_or_default();

    let context = {
        let mut ctx = context;
        let host_section = if memory_scope != Some(Scope::Project) {
            build_host_constraints_section(cas_root)
        } else {
            String::new()
        };
        if !host_section.is_empty() {
            if !ctx.is_empty() {
                ctx.push_str("\n\n");
            }
            ctx.push_str(&host_section);
        }
        ctx
    };

    // Inject connected MCP proxy tools (from cached catalog)
    let context = {
        let mut ctx = context;
        let tools_section = build_mcp_tools_section(cas_root);
        if !tools_section.is_empty() {
            ctx.push_str("\n\n");
            ctx.push_str(&tools_section);
        }
        ctx
    };

    // Inject personal patterns and team suggestions from cloud (if logged in)
    let context = {
        let mut ctx = context;
        if let Ok(patterns_section) = fetch_personal_patterns_for_context(cas_root) {
            if !patterns_section.is_empty() {
                ctx.push_str("\n\n");
                ctx.push_str(&patterns_section);
            }
        }
        if let Ok(suggestions_section) = fetch_team_suggestions_for_context(cas_root) {
            if !suggestions_section.is_empty() {
                ctx.push_str("\n\n");
                ctx.push_str(&suggestions_section);
            }
        }
        ctx
    };

    // Record trace if dev tracing is enabled
    if let Some(tracer) = cas_runtime::tracing::DevTracer::get() {
        let trace = cas_runtime::tracing::ContextInjectionTrace {
            cwd: input.cwd.clone(),
            tasks_included: stats.tasks_included,
            rules_included: stats.rules_included,
            skills_included: stats.skills_included,
            memories_included: stats.memories_included,
            pinned_included: stats.pinned_included,
            total_tokens: stats.total_tokens,
            token_budget: config.token_budget(),
            items_omitted: stats.items_omitted,
            memory_ids: injected_memory_ids.clone(),
        };
        let _ = tracer.record_context_injection(&trace, start_time.elapsed().as_millis() as u64);
    }

    if input.hook_event_name == "SessionStart" {
        record_context_session_start_query(cas_root, input, &injected_memory_ids);
    }

    Ok(context)
}

pub fn current_hostname_tag() -> Option<String> {
    let hostname = hostname::get().ok()?;
    normalize_hostname_tag(hostname.to_string_lossy().as_ref())
}

fn normalize_hostname_tag(hostname: &str) -> Option<String> {
    let normalized = hostname.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(format!("host:{normalized}"))
    }
}

fn user_cas_dir() -> Option<std::path::PathBuf> {
    cas_core::env_overlay::home_dir(dirs::home_dir).map(|home| home.join(".cas"))
}

fn entry_has_host_tag(entry: &Entry, expected_tag: &str) -> bool {
    entry
        .tags
        .iter()
        .any(|tag| tag.trim().eq_ignore_ascii_case(expected_tag))
}

fn render_host_constraint_line(entry: &Entry) -> String {
    let title = entry
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let summary = match title {
        Some(title) => format!("{} — {}", title, entry.content.trim()),
        None => entry.content.trim().to_string(),
    };
    format!(
        "- {} [{}] {}",
        entry.id,
        entry.entry_type,
        truncate(&summary, HOST_CONSTRAINT_LINE_BUDGET_BYTES)
    )
}

// gate[N-49 notice]: Host Constraints context section
fn build_host_constraints_section(cas_root: &Path) -> String {
    let Some(host_tag) = current_hostname_tag() else {
        return String::new();
    };
    build_host_constraints_section_for_tag(
        cas_root,
        &host_tag,
        HOST_CONSTRAINT_SECTION_BUDGET_BYTES,
    )
}

fn build_host_constraints_section_for_tag(
    cas_root: &Path,
    host_tag: &str,
    budget_bytes: usize,
) -> String {
    let Some(host_cas_dir) = user_cas_dir() else {
        return String::new();
    };
    if host_cas_dir == cas_root {
        return String::new();
    }
    let Ok(store) = open_store_local(&host_cas_dir) else {
        return String::new();
    };
    let Ok(recall) = crate::memory_recall::MemoryRecall::open(&host_cas_dir, None) else {
        return String::new();
    };
    let Ok(entries) = store.list_by_scope_and_tag(Scope::Global, host_tag) else {
        return String::new();
    };

    let mut host_entries: Vec<Entry> = entries
        .into_iter()
        .filter(|entry| entry_has_host_tag(entry, host_tag))
        .filter(|entry| recall.legacy_eligible(entry))
        .collect();
    host_entries.sort_by(|a, b| {
        b.importance
            .partial_cmp(&a.importance)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.created.cmp(&a.created))
            .then_with(|| a.id.cmp(&b.id))
    });

    if host_entries.is_empty() {
        return String::new();
    }

    let mut lines = vec![
        format!("## Host Constraints ({host_tag})"),
        "Global memories tagged for this machine; applies across projects on this host."
            .to_string(),
    ];
    let mut used = lines.iter().map(|line| line.len() + 1).sum::<usize>();
    let mut omitted = 0usize;

    for entry in &host_entries {
        let line = render_host_constraint_line(entry);
        let line_bytes = line.len() + 1;
        if used + line_bytes > budget_bytes {
            omitted += 1;
            continue;
        }
        used += line_bytes;
        lines.push(line);
    }

    if omitted > 0 {
        loop {
            let omitted_line =
                format!("- {omitted} additional host constraint(s) omitted by budget");
            if used + omitted_line.len() < budget_bytes {
                lines.push(omitted_line);
                break;
            }
            if lines.len() <= 2 {
                break;
            }
            let removed = lines.pop().unwrap_or_default();
            used = used.saturating_sub(removed.len() + 1);
            omitted += 1;
        }
    }

    if lines.len() <= 2 {
        return String::new();
    }

    lines.join("\n")
}

/// Build context with AI-powered prioritization
///
/// Uses Claude CLI to select the most relevant context items.
// gate[N-53 notice]: AI-selected context
pub fn build_context_ai(
    input: &HookInput,
    limit: usize,
    cas_root: &Path,
) -> Result<String, MemError> {
    let store = open_store(cas_root)?;
    let rule_store = open_rule_store(cas_root)?;
    let task_store = open_task_store(cas_root).ok();
    let skill_store = open_skill_store(cas_root).ok();
    let config = Config::load(cas_root).unwrap_or_default();
    let hooks_config = config.hooks.clone().unwrap_or_default();
    let token_budget = hooks_config.token_budget;
    let model = &hooks_config.ai_model;

    // Collect all candidate items
    let mut candidates: Vec<ContextCandidate> = Vec::new();

    // Add tasks
    if let Some(ref ts) = task_store {
        if let Ok(tasks) = ts.list_ready() {
            for task in tasks.iter().take(limit * 2) {
                candidates.push(ContextCandidate::from_task(task));
            }
        }
        if let Ok(in_progress) = ts.list(Some(TaskStatus::InProgress)) {
            for task in in_progress.iter().take(5) {
                candidates.push(ContextCandidate::from_task(task));
            }
        }
    }

    // Add proven rules
    let rules = rule_store.list()?;
    for rule in rules
        .iter()
        .filter(|r| r.status == RuleStatus::Proven || r.is_active_operator_hard_rule())
        .filter(|r| rule_matches_path(r, &input.cwd))
        .take(limit * 2)
    {
        candidates.push(ContextCandidate::from_rule(rule));
    }

    // Add enabled skills
    if let Some(ref ss) = skill_store {
        if let Ok(skills) = ss.list_enabled() {
            for skill in skills.iter().take(limit) {
                candidates.push(ContextCandidate::from_skill(skill));
            }
        }
    }

    // Add relevant code symbols (if code is indexed)
    if let Ok(code_store) = open_code_store(cas_root) {
        // Find symbols from files in the working directory
        let cwd_path = std::path::Path::new(&input.cwd);
        if let Ok(files) = code_store.list_files("", None) {
            for file in files.iter().take(limit * 2) {
                // Check if file is in or under the working directory
                let file_path = std::path::Path::new(&file.path);
                if file_path.starts_with(cwd_path)
                    || cwd_path.starts_with(file_path.parent().unwrap_or(file_path))
                {
                    if let Ok(symbols) = code_store.get_symbols_in_file(&file.id) {
                        for symbol in symbols.iter().take(5) {
                            candidates.push(ContextCandidate::from_code_symbol(symbol));
                        }
                    }
                }
            }
        }
    }

    // Add high-value memories
    let recall = crate::memory_recall::MemoryRecall::open(cas_root, None)?;
    let memories = recall.current_entries(Some(store.as_ref()))?;
    let mut helpful_entries: Vec<_> = memories
        .iter()
        .filter(|entry| entry.feedback_score() > 0)
        .collect();
    helpful_entries.sort_by(|a, b| {
        b.feedback_score()
            .cmp(&a.feedback_score())
            .then_with(|| b.last_accessed.cmp(&a.last_accessed))
    });
    for entry in helpful_entries.into_iter().take(limit) {
        candidates.push(ContextCandidate::from_entry(entry));
    }

    // Add pinned memories (always included)
    let pinned_entries: Vec<_> = memories.into_iter().filter(Entry::is_pinned).collect();
    let pinned_ids: std::collections::HashSet<_> =
        pinned_entries.iter().map(|e| e.id.clone()).collect();

    if candidates.is_empty() && pinned_entries.is_empty() {
        return Ok(String::new());
    }

    // Sort candidates by priority (highest first) before AI selection
    candidates.sort_by(|a, b| b.priority.cmp(&a.priority));

    // Build AI prompt
    let prompt = build_ai_prioritization_prompt(&candidates, &input.cwd, token_budget);

    // Call Claude for selection
    let response = call_claude_for_selection(&prompt, model)?;
    let selected_ids = parse_ai_selection(&response);

    // Build context from selected items
    let mut context_parts = Vec::new();
    let mut total_tokens: usize = 0;
    let mut injected_memory_ids: Vec<String> =
        pinned_entries.iter().map(|e| e.id.clone()).collect();

    // Always include pinned first
    if !pinned_entries.is_empty() {
        context_parts.push("## 📌 Pinned (Critical Context)".to_string());
        context_parts.push(String::new());
        for entry in &pinned_entries {
            context_parts.push(format!("### {} [{}]", entry.id, entry.entry_type));
            context_parts.push(entry.content.clone());
            context_parts.push(String::new());
            total_tokens += estimate_tokens(&entry.content);
        }
    }

    // Add AI-selected items
    if !selected_ids.is_empty() {
        context_parts.push("## 🤖 AI-Selected Context".to_string());
        context_parts.push(String::new());

        for candidate in candidates.iter().filter(|c| selected_ids.contains(&c.id)) {
            if pinned_ids.contains(&candidate.id) {
                continue; // Skip if already shown as pinned
            }
            if candidate.item_type == "memory" {
                injected_memory_ids.push(candidate.id.clone());
            }
            context_parts.push(format!(
                "- {} [{}] {}",
                candidate.id, candidate.item_type, candidate.summary
            ));
            total_tokens += estimate_tokens(&candidate.summary) + 20;
        }
    }

    // Add hints
    if !context_parts.is_empty() {
        context_parts.push(String::new());
        // EPIC cas-8888 (cas-fd9f): was a 2-way `input.source == "codex"`
        // guess (always wrong for Grok, and fragile even for Codex — see
        // `harness_policy::own_tool_prefix`'s doc comment). This process's
        // own env always correctly describes the actual reader.
        let prefix = crate::harness_policy::own_tool_prefix();
        let hints = format!("Fetch details: `{prefix}memory` | Search: `{prefix}search`");
        context_parts.push(format!(
            "**Context: {} (AI-selected)** | {}",
            token_display(total_tokens),
            hints
        ));
    }

    if input.hook_event_name == "SessionStart" {
        record_context_session_start_query(cas_root, input, &injected_memory_ids);
    }

    Ok(context_parts.join("\n"))
}

/// Build context optimized for plan mode
pub fn build_plan_context(
    input: &HookInput,
    _limit: usize,
    cas_root: &Path,
) -> Result<String, MemError> {
    // Open stores
    let project_store: Option<Arc<dyn Store>> = open_store(cas_root).ok();
    let project_rule_store: Option<Arc<dyn RuleStore>> = open_rule_store(cas_root).ok();
    let task_store: Option<Arc<dyn TaskStore>> = open_task_store(cas_root).ok();
    let project_skill_store: Option<Arc<dyn SkillStore>> = open_skill_store(cas_root).ok();
    // Distilled project knowledge (EPIC cas-7d31). An absent store just means
    // no knowledge section: SessionStart must still build on a repo that has
    // never been distilled.
    let knowledge_store: Option<Arc<dyn KnowledgeStore>> = SqliteKnowledgeStore::open(cas_root)
        .ok()
        .map(|s| Arc::new(s) as Arc<dyn KnowledgeStore>);

    let config = Config::load(cas_root).unwrap_or_default();

    // Try to initialize hybrid context scorer for semantic relevance
    let hybrid_scorer = HybridContextScorer::open_with_graph(cas_root).ok();
    let scorer_ref: Option<&dyn ContextScorer> =
        hybrid_scorer.as_ref().map(|s| s as &dyn ContextScorer);

    // Build rule match cache for performance (avoids repeated glob parsing)
    let all_rules: Vec<Rule> = {
        let mut rules = Vec::new();
        if let Some(ref store) = project_rule_store {
            if let Ok(r) = store.list() {
                rules.extend(r);
            }
        }
        rules
    };
    let rule_cache = RuleMatchCache::build(&all_rules, &input.cwd);

    // Same session facts the SessionStart path uses (cas-3b80).
    let session = crate::handlers::session_query::session_query_context(cas_root, input);

    let pinned_entries = crate::memory_recall::MemoryRecall::open(cas_root, None)
        .and_then(|recall| recall.current_pins(project_store.as_deref()))
        .unwrap_or_default();

    let stores = ContextStores {
        global_store: None, // Global store removed
        project_store: None,
        global_rule_store: None, // Global store removed
        project_rule_store: project_rule_store.as_ref().map(|s| s.as_ref()),
        task_store: task_store.as_ref().map(|s| s.as_ref()),
        agent_store: None,
        global_skill_store: None, // Global store removed
        project_skill_store: project_skill_store.as_ref().map(|s| s.as_ref()),
        knowledge_store: knowledge_store.as_ref().map(|s| s.as_ref()),
        entry_scorer: scorer_ref,
        rule_match_cache: Some(&rule_cache),
        recent_files: session.recent_files,
        carried_prompt: session.carried_prompt,
        git_branch: session.git_branch,
        agent_id: session.agent_id,
    };

    let (context, _stats) = build_plan_context_with_stores(
        input,
        &stores,
        &config,
        &pinned_entries,
        crate::harness_policy::own_tool_prefix(),
    )
    .map_err(|e| MemError::Other(e.to_string()))?;

    Ok(context)
}

/// Candidate item for AI prioritization
#[derive(Debug, Clone)]
pub struct ContextCandidate {
    pub id: String,
    pub item_type: String,
    pub summary: String,
    pub tokens: usize,
    pub priority: i32,
}

impl ContextCandidate {
    fn from_task(task: &Task) -> Self {
        let content = format!("{}: {}", task.id, task.title);
        let priority = match task.status {
            TaskStatus::InProgress => 100,
            TaskStatus::Open => 50,
            _ => 10,
        } + (5 - task.priority.0.clamp(0, 4)) * 10;

        Self {
            id: task.id.clone(),
            item_type: "task".to_string(),
            summary: task.preview(80),
            tokens: estimate_tokens(&content),
            priority,
        }
    }

    fn from_rule(rule: &Rule) -> Self {
        let priority = 50 + rule.helpful_count * 10;
        Self {
            id: rule.id.clone(),
            item_type: "rule".to_string(),
            summary: truncate(&rule.content, 80),
            tokens: estimate_tokens(&rule.content),
            priority,
        }
    }

    fn from_skill(skill: &Skill) -> Self {
        let priority = 30 + skill.usage_count * 5;
        Self {
            id: skill.id.clone(),
            item_type: "skill".to_string(),
            summary: truncate(&skill.description, 80),
            tokens: estimate_tokens(&format!("{}\n{}", skill.description, skill.invocation)),
            priority,
        }
    }

    fn from_entry(entry: &Entry) -> Self {
        let priority = 20 + entry.feedback_score() * 10;
        Self {
            id: entry.id.clone(),
            item_type: "memory".to_string(),
            summary: entry.preview(80),
            tokens: estimate_tokens(&entry.content),
            priority,
        }
    }

    fn from_code_symbol(symbol: &CodeSymbol) -> Self {
        // Higher priority for public API items (traits, structs, functions)
        let kind_priority = match symbol.kind {
            SymbolKind::Trait | SymbolKind::Interface => 40,
            SymbolKind::Struct | SymbolKind::Class | SymbolKind::Enum => 35,
            SymbolKind::Function => 30,
            SymbolKind::Method => 25,
            SymbolKind::Impl => 20,
            _ => 15,
        };

        // Boost items with documentation
        let doc_boost = if symbol.documentation.is_some() {
            10
        } else {
            0
        };

        let summary = if let Some(ref sig) = symbol.signature {
            truncate(sig, 80)
        } else {
            format!("{:?} {}", symbol.kind, symbol.name)
        };

        let content = format!(
            "{} {} in {}:{}",
            format!("{:?}", symbol.kind).to_lowercase(),
            symbol.qualified_name,
            symbol.file_path,
            symbol.line_start
        );

        Self {
            id: symbol.id.clone(),
            item_type: "code".to_string(),
            summary,
            tokens: estimate_tokens(&content),
            priority: kind_priority + doc_boost,
        }
    }
}

/// Build AI prompt for context prioritization
fn build_ai_prioritization_prompt(
    candidates: &[ContextCandidate],
    cwd: &str,
    token_budget: usize,
) -> String {
    let items_list: Vec<String> = candidates
        .iter()
        .map(|c| {
            format!(
                "- {} [{}] {} (~{}tk)",
                c.id, c.item_type, c.summary, c.tokens
            )
        })
        .collect();

    format!(
        r#"You are helping prioritize context items for an AI coding assistant session.

Working directory: {cwd}
Token budget: {token_budget}

Available context items (ID, type, summary, token estimate):
{items}

Select the most relevant items to include in the session context, staying within the token budget.
Consider:
- In-progress tasks are highest priority (current work)
- Rules that apply to the current directory
- Memories/skills relevant to likely tasks
- Higher feedback scores indicate more useful items

Return a JSON object with selected item IDs:
```json
{{
  "selected": ["id1", "id2", "id3"],
  "reasoning": "Brief explanation of selection"
}}
```

IMPORTANT: Only return the JSON object, no other text."#,
        cwd = cwd,
        token_budget = token_budget,
        items = items_list.join("\n")
    )
}

/// Parse AI response to extract selected item IDs
fn parse_ai_selection(response: &str) -> Vec<String> {
    // Try to extract JSON from the response
    let json_start = response.find('{');
    let json_end = response.rfind('}');

    if let (Some(start), Some(end)) = (json_start, json_end) {
        if start < end {
            let json_str = &response[start..=end];
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(json_str) {
                if let Some(selected) = parsed.get("selected").and_then(|s| s.as_array()) {
                    return selected
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect();
                }
            }
        }
    }

    // Fallback: extract IDs that look like cas-XXXX or rule-XXX patterns
    let mut ids = Vec::new();
    for word in response.split_whitespace() {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        if word.starts_with("cas-") || word.starts_with("rule-") {
            ids.push(word.to_string());
        }
    }
    ids
}

/// Call Claude to select context items
fn call_claude_for_selection(prompt: &str, model: &str) -> Result<String, MemError> {
    let mut command = Command::new("claude");
    crate::internal_llm::isolate_command(&mut command);
    command.args([
        "-p",
        prompt,
        "--model",
        model,
        "--no-input",
        "--output-format",
        "text",
    ]);
    if model == "claude-opus-5-5" {
        command.args(["--effort", "low"]);
    }
    let output = command
        .output()
        .map_err(|e| MemError::Other(format!("Failed to run claude CLI: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(MemError::Other(format!("Claude CLI error: {stderr}")));
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Fetch personal patterns from Cassy Cloud and format as context section.
///
/// Returns empty string if not logged in, no patterns, or on any error.
/// Failures are silent — personal patterns are optional enhancement.
// gate[N-51 notice]: Personal Patterns from Cloud
fn fetch_personal_patterns_for_context(cas_root: &Path) -> Result<String, MemError> {
    use crate::cloud::CloudConfig;

    let cloud_config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)
        .map_err(|e| MemError::Other(e.to_string()))?;

    if !cloud_config.is_logged_in() {
        return Ok(String::new());
    }

    let token = match &cloud_config.token {
        Some(t) => t.clone(),
        None => return Ok(String::new()),
    };

    let url = format!("{}/api/patterns", cloud_config.endpoint);
    let response = ureq::get(&url)
        .timeout(std::time::Duration::from_secs(5))
        .set("Authorization", &format!("Bearer {token}"))
        .call();

    let body: serde_json::Value = match response {
        Ok(resp) => match resp.into_json() {
            Ok(v) => v,
            Err(_) => return Ok(String::new()),
        },
        Err(_) => return Ok(String::new()),
    };

    let patterns = match body.get("patterns").and_then(|v| v.as_array()) {
        Some(arr) if !arr.is_empty() => arr,
        _ => return Ok(String::new()),
    };

    let mut section = String::from("## Personal Patterns (Cross-Project)\n\n");
    section.push_str(
        "These are your personal conventions that apply across all projects.\n\
         They should be treated as high-priority proven rules.\n\n",
    );

    for pattern in patterns.iter().take(20) {
        let content = pattern
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let category = pattern
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("general");
        let priority = pattern
            .get("priority")
            .and_then(|v| v.as_u64())
            .unwrap_or(2);

        let priority_label = match priority {
            0 => "Critical",
            1 => "High",
            2 => "Medium",
            _ => "Low",
        };

        // Truncate long content for context injection
        let display_content = if content.len() > 200 {
            format!("{}...", &content[..197])
        } else {
            content.to_string()
        };

        section.push_str(&format!(
            "- [{category}] [P{priority} {priority_label}] {display_content}\n"
        ));
    }

    if patterns.len() > 20 {
        // EPIC cas-8888 (cas-fd9f): own_tool_prefix() — this section is
        // appended in the cas-cli wrapper AFTER cas-core's
        // build_context_with_stores returns, so it falls outside that
        // function's centralized end-of-function remap and needs its own
        // fix.
        let prefix = crate::harness_policy::own_tool_prefix();
        section.push_str(&format!(
            "\n... and {} more patterns (use `{prefix}pattern action=list` to see all)\n",
            patterns.len() - 20
        ));
    }

    Ok(section)
}

/// Fetch new team suggestions from Cassy Cloud and format as context section.
///
/// Only shows pending (not yet adopted/dismissed) suggestions.
/// Returns empty string if not in a team, no suggestions, or on any error.
/// Failures are silent — team suggestions are optional enhancement.
// gate[N-52 notice]: Team Suggestions from Cloud
fn fetch_team_suggestions_for_context(cas_root: &Path) -> Result<String, MemError> {
    use crate::cloud::CloudConfig;

    let cloud_config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)
        .map_err(|e| MemError::Other(e.to_string()))?;

    if !cloud_config.is_logged_in() {
        return Ok(String::new());
    }

    let team_id = match &cloud_config.team_id {
        Some(id) => id.clone(),
        None => return Ok(String::new()),
    };

    let token = match &cloud_config.token {
        Some(t) => t.clone(),
        None => return Ok(String::new()),
    };

    let url = format!(
        "{}/api/teams/{}/suggestions/new",
        cloud_config.endpoint, team_id
    );
    let response = ureq::get(&url)
        .timeout(std::time::Duration::from_secs(5))
        .set("Authorization", &format!("Bearer {token}"))
        .call();

    let body: serde_json::Value = match response {
        Ok(resp) => match resp.into_json() {
            Ok(v) => v,
            Err(_) => return Ok(String::new()),
        },
        Err(_) => return Ok(String::new()),
    };

    let suggestions = match body.get("suggestions").and_then(|v| v.as_array()) {
        Some(arr) if !arr.is_empty() => arr,
        _ => return Ok(String::new()),
    };

    let team_name = cloud_config.team_slug.as_deref().unwrap_or("your team");
    // EPIC cas-8888 (cas-fd9f): own_tool_prefix() — see the note on the
    // patterns-section fix above; this section is likewise appended after
    // cas-core's centralized remap has already run.
    let prefix = crate::harness_policy::own_tool_prefix();

    let mut section = format!(
        "## Team Suggestions ({team_name})\n\n\
         Your team has shared pattern suggestions for you to review.\n\
         Use `{prefix}pattern action=team_adopt team_id={team_id} suggestion_id=<id>` to adopt, \
         or `action=team_dismiss` to hide.\n\n"
    );

    for s in suggestions.iter().take(10) {
        let content = s.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let category = s
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("general");
        let priority = s.get("priority").and_then(|v| v.as_u64()).unwrap_or(2);
        let recommended = s
            .get("recommended")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let id = s.get("id").and_then(|v| v.as_str()).unwrap_or("?");

        let priority_label = match priority {
            0 => "Critical",
            1 => "High",
            2 => "Medium",
            _ => "Low",
        };

        let rec = if recommended { " *RECOMMENDED*" } else { "" };

        let display_content = if content.len() > 200 {
            format!("{}...", &content[..197])
        } else {
            content.to_string()
        };

        section.push_str(&format!(
            "- [{category}] [P{priority} {priority_label}]{rec} {id} — {display_content}\n"
        ));
    }

    if suggestions.len() > 10 {
        section.push_str(&format!(
            "\n... and {} more suggestions (use `{prefix}pattern action=team_suggestions team_id={}` to see all)\n",
            suggestions.len() - 10,
            team_id
        ));
    }

    Ok(section)
}

/// Build the MCP proxy tools section from the authoritative cached snapshot.
///
/// The snapshot reader validates generation, freshness, and merged-config
/// identity before returning its catalog. Invalid or stale evidence produces no
/// SessionStart tool advertisement.
// gate[N-50 notice]: Connected MCP Tools context section
pub fn build_mcp_tools_section(cas_root: &Path) -> String {
    #[cfg(feature = "mcp-proxy")]
    let loaded = crate::integration::read_proxy_catalog_cache(cas_root);
    #[cfg(not(feature = "mcp-proxy"))]
    let loaded: std::io::Result<Vec<u8>> = Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "authoritative proxy snapshot support is disabled",
    ));
    let data = match loaded {
        Ok(d) => d,
        Err(_) => return String::new(),
    };
    const MAX_CACHE_BYTES: usize = 256 * 1024;
    if data.len() > MAX_CACHE_BYTES {
        return String::new();
    }

    let raw_servers: std::collections::BTreeMap<String, Vec<String>> =
        match serde_json::from_slice(&data) {
            Ok(s) => s,
            Err(_) => return String::new(),
        };
    let servers = sanitize_proxy_catalog(raw_servers);

    if servers.is_empty() {
        return String::new();
    }

    let total_tools: usize = servers.values().map(|v| v.len()).sum();
    let mut parts = Vec::new();
    parts.push(format!(
        "## Connected MCP Tools ({} servers, {} tools)",
        servers.len(),
        total_tools
    ));
    parts.push(String::new());
    // EPIC cas-8888 (cas-fd9f): own_tool_prefix() — appended after
    // cas-core's centralized remap has already run, same as the two
    // cloud-pattern sections above.
    let prefix = crate::harness_policy::own_tool_prefix();
    parts.push(format!(
        "Use `{prefix}mcp_search` to discover tools, `{prefix}mcp_execute` to call them."
    ));
    parts.push(String::new());

    for (server, tools) in &servers {
        parts.push(format!("- **{}**: {}", server, tools.join(", ")));
    }

    const MAX_RENDERED_BYTES: usize = 32 * 1024;
    let mut section = parts.join("\n");
    if section.len() > MAX_RENDERED_BYTES {
        section.truncate(section.floor_char_boundary(MAX_RENDERED_BYTES.saturating_sub(1)));
        section.push('…');
    }
    section
}

fn sanitize_proxy_catalog(
    raw_servers: std::collections::BTreeMap<String, Vec<String>>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    const MAX_SERVERS: usize = 64;
    const MAX_TOOLS_PER_SERVER: usize = 256;
    let public_servers = cas_types::public_upstream_ids(raw_servers.keys().map(String::as_str));
    let mut sanitized = std::collections::BTreeMap::<String, Vec<String>>::new();

    for (raw_server, raw_tools) in raw_servers.into_iter().take(MAX_SERVERS) {
        let Some(public_server) = public_servers.get(&raw_server).cloned() else {
            continue;
        };
        let public_tools = cas_types::public_tool_ids(raw_tools.iter().map(String::as_str));
        let entry = sanitized.entry(public_server).or_default();
        entry.extend(
            raw_tools
                .iter()
                .take(MAX_TOOLS_PER_SERVER)
                .filter_map(|raw_tool| public_tools.get(raw_tool).cloned()),
        );
        entry.sort();
        entry.dedup();
        entry.truncate(MAX_TOOLS_PER_SERVER);
    }
    sanitized
}

#[cfg(test)]
mod tests {
    use crate::context::*;
    use crate::test_env_guard::TestEnvGuard;
    use cas_core::hooks::HookInput;
    use cas_types::{Entry, Scope};

    #[test]
    fn ai_session_start_telemeters_selected_memory_ids() {
        use cas_store::{RuleStore, SqliteRetrievalStore, SqliteRuleStore, Store};
        use rusqlite::Connection;

        let temp = tempfile::tempdir().unwrap();
        let store = crate::store::SqliteStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let mut entry = Entry::new(
            "ai-session-memory".to_string(),
            "Memory selected by the AI session context path".to_string(),
        );
        entry.helpful_count = 1;
        store.add(&entry).unwrap();
        let mut stale = entry.clone();
        stale.id = "ai-superseded-memory".into();
        stale.tags = vec!["superseded".into()];
        stale.memory_tier = cas_types::MemoryTier::InContext;
        store.add(&stale).unwrap();

        let rules = SqliteRuleStore::open(temp.path()).unwrap();
        rules.init().unwrap();
        SqliteRetrievalStore::open(temp.path()).unwrap();

        let fake_bin = tempfile::tempdir().unwrap();
        let claude = fake_bin.path().join("claude");
        crate::test_paths::warm_stub(
            &claude,
            "#!/bin/sh\nprintf '%s' '{\"selected\": [\"ai-session-memory\",\"ai-superseded-memory\"]}'\n",
        );
        let original_path = std::env::var_os("PATH").unwrap_or_default();
        let path = format!(
            "{}:{}",
            fake_bin.path().display(),
            original_path.to_string_lossy()
        );
        let env = TestEnvGuard::with_optional_vars(&[("PATH", Some(path.as_str()))]);

        let input = HookInput {
            session_id: "ai-session-telemetry".to_string(),
            cwd: temp.path().to_string_lossy().to_string(),
            hook_event_name: "SessionStart".to_string(),
            ..HookInput::default()
        };
        let context = build_context_ai(&input, 5, temp.path()).unwrap();
        assert!(context.contains("ai-session-memory"), "{context}");
        assert!(!context.contains("ai-superseded-memory"), "{context}");

        drop(env);
        let db = Connection::open(temp.path().join("cas.db")).unwrap();
        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM retrieval_query_results
                 WHERE result_id = 'ai-session-memory'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "AI-selected memory must be telemetered");
    }

    fn add_scoped_host_memory(
        cas_dir: &Path,
        id: &str,
        scope: Scope,
        host_tag: &str,
        content: &str,
    ) {
        let store = open_store_local(cas_dir).unwrap();
        let mut entry = Entry::with_scope(id.to_string(), content.to_string(), scope);
        entry.tags = vec![host_tag.to_string()];
        entry.title = Some("Host constraint".to_string());
        entry.importance = 1.0;
        store.add(&entry).unwrap();
    }

    fn add_host_memory(cas_dir: &Path, id: &str, host_tag: &str, content: &str) {
        add_scoped_host_memory(cas_dir, id, Scope::Global, host_tag, content);
    }

    #[test]
    fn test_parse_ai_selection_json() {
        let response = r#"{"selected": ["cas-1234", "rule-001", "cas-5678"], "reasoning": "Selected based on relevance"}"#;
        let ids = parse_ai_selection(response);
        assert_eq!(ids, vec!["cas-1234", "rule-001", "cas-5678"]);
    }

    #[test]
    fn test_parse_ai_selection_with_text() {
        let response =
            "Here are the selected items:\n{\"selected\": [\"cas-abcd\"]}\nHope this helps!";
        let ids = parse_ai_selection(response);
        assert_eq!(ids, vec!["cas-abcd"]);
    }

    #[test]
    fn test_parse_ai_selection_fallback() {
        let response = "I recommend cas-1234 and rule-005 for this session.";
        let ids = parse_ai_selection(response);
        assert!(ids.contains(&"cas-1234".to_string()));
        assert!(ids.contains(&"rule-005".to_string()));
    }

    #[test]
    fn test_context_candidate_priority() {
        let mut task = Task {
            status: TaskStatus::InProgress,
            id: "test".to_string(),
            ..Default::default()
        };
        let candidate = ContextCandidate::from_task(&task);
        assert!(candidate.priority > 100); // In progress gets 100 + priority bonus

        task.status = TaskStatus::Open;
        let candidate2 = ContextCandidate::from_task(&task);
        assert!(candidate.priority > candidate2.priority);
    }

    #[test]
    fn host_constraint_memory_excludes_nonmatching_hostname() {
        let home = tempfile::tempdir().unwrap();
        let host_cas = home.path().join(".cas");
        let project = tempfile::tempdir().unwrap();
        let project_cas = project.path().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::create_dir_all(&project_cas).unwrap();
        add_host_memory(
            &host_cas,
            "g-other-host",
            "host:not-this-machine",
            "This constraint belongs to a different host.",
        );
        let _env =
            TestEnvGuard::with_optional_vars(&[("HOME", Some(home.path().to_str().unwrap()))]);

        let section =
            build_host_constraints_section_for_tag(&project_cas, "host:this-machine", 1200);
        assert!(
            section.is_empty(),
            "nonmatching host-tagged memories must be excluded: {section}"
        );
    }

    #[test]
    fn hostname_tag_normalization_rejects_empty_and_whitespace() {
        assert_eq!(normalize_hostname_tag(""), None);
        assert_eq!(normalize_hostname_tag("   \t\n"), None);
        assert_eq!(
            normalize_hostname_tag(" SoundWave.EXAMPLE "),
            Some("host:soundwave.example".to_string())
        );
    }

    #[test]
    fn host_constraint_tag_matching_is_case_insensitive() {
        let mut entry = Entry::with_scope(
            "g-host-case".to_string(),
            "case-insensitive host constraint".to_string(),
            Scope::Global,
        );
        entry.tags = vec!["HOST:SoundWave".to_string()];

        assert!(entry_has_host_tag(&entry, "host:soundwave"));
        assert!(entry_has_host_tag(&entry, "HOST:SOUNDWAVE"));
        assert!(!entry_has_host_tag(&entry, "host:other"));
    }

    #[test]
    fn host_constraint_memory_excludes_project_scoped_host_tag() {
        let home = tempfile::tempdir().unwrap();
        let host_cas = home.path().join(".cas");
        let project = tempfile::tempdir().unwrap();
        let project_cas = project.path().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::create_dir_all(&project_cas).unwrap();
        add_scoped_host_memory(
            &host_cas,
            "p-host-project-scope",
            Scope::Project,
            "host:this-machine",
            "Project-scoped host-tagged memory must not become a host constraint.",
        );
        let _env =
            TestEnvGuard::with_optional_vars(&[("HOME", Some(home.path().to_str().unwrap()))]);

        let section =
            build_host_constraints_section_for_tag(&project_cas, "host:this-machine", 1200);
        assert!(
            section.is_empty(),
            "project-scoped host-tagged memories must be excluded: {section}"
        );
    }

    #[test]
    fn host_constraint_memory_section_is_size_capped() {
        let home = tempfile::tempdir().unwrap();
        let host_cas = home.path().join(".cas");
        let project = tempfile::tempdir().unwrap();
        let project_cas = project.path().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::create_dir_all(&project_cas).unwrap();
        let host_tag = "host:budget-test";
        for i in 0..20 {
            add_host_memory(
                &host_cas,
                &format!("g-host-budget-{i:02}"),
                host_tag,
                &format!(
                    "Constraint {i}: {}",
                    "large host-specific memory text ".repeat(40)
                ),
            );
        }
        let _env =
            TestEnvGuard::with_optional_vars(&[("HOME", Some(home.path().to_str().unwrap()))]);

        let budget = 420;
        let section = build_host_constraints_section_for_tag(&project_cas, host_tag, budget);
        assert!(!section.is_empty(), "expected at least one host memory");
        assert!(
            section.len() <= budget,
            "host section must stay within its byte budget; len={} budget={budget}\n{section}",
            section.len()
        );
        assert!(
            section.contains("omitted by budget"),
            "budgeted section should disclose omitted host constraints: {section}"
        );
    }
}
