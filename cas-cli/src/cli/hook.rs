//! Hook command - handle Claude Code hook events
//!
//! Reads JSON from stdin, processes the hook event, and outputs JSON to stdout.

use clap::{Parser, Subcommand};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::hooks::{HookInput, handle_hook_with_root};
use crate::store;
use crate::ui::components::{Formatter, Header, KeyValue, Renderable, StatusLine};
use crate::ui::theme::ActiveTheme;

use crate::cli::Cli;
use crate::cli::hook::config_gen::{
    canonical_json_pretty, get_cas_hooks_config, has_cas_hook_entries,
};

pub(crate) mod config_gen;
mod agy_adapter;
mod native_pre_tool;
pub use native_pre_tool::{execute_native_pre_tool_use, is_native_codex_pre_tool};
pub use crate::cli::hook::config_gen::{
    configure_mcp_server, global_has_cas_hooks, provision_codex_project,
    provision_codex_user_config, strip_cas_hooks,
};

/// Arguments for the hook command
#[derive(Parser)]
pub struct HookArgs {
    /// Hook subcommand or event name
    #[command(subcommand)]
    pub command: HookCommand,
}

#[derive(Subcommand)]
#[command(rename_all = "verbatim")]
pub enum HookCommand {
    /// Configure Claude Code hooks in .claude/settings.json
    #[command(name = "configure")]
    Configure {
        /// Force overwrite existing hooks configuration
        #[arg(short, long)]
        force: bool,
    },
    /// Show current hooks configuration status
    #[command(name = "status")]
    Status,
    /// Handle SessionStart hook event
    SessionStart,
    /// Record a completed native model switch
    PostModelSwitch,
    /// Handle SessionEnd hook event
    SessionEnd,
    /// Handle Stop hook event
    Stop,
    /// Handle SubagentStart hook event (verification jail unjailing)
    SubagentStart,
    /// Handle SubagentStop hook event
    SubagentStop,
    /// Handle PostToolUse hook event
    PostToolUse,
    /// Handle PostToolUseFailure hook event (sealed verifier handoff cleanup)
    PostToolUseFailure,
    /// Handle PreToolUse hook event (auto-approval)
    PreToolUse,
    /// Handle UserPromptSubmit hook event
    UserPromptSubmit,
    /// Handle PermissionRequest hook event (smart auto-approve)
    PermissionRequest,
    /// Handle PermissionDenied hook event (sealed verifier handoff cleanup)
    PermissionDenied,
    /// Handle Notification hook event (external alerts)
    Notification,
    /// Handle PreCompact hook event (context preservation)
    PreCompact,
    /// Handle MessageDisplay hook event (Ink-crash guard + assistant-text redaction, opt-in)
    MessageDisplay,
    /// Validate a non-fast-forward checkpoint push against live task/delivery state.
    #[command(name = "WorkerCheckpointPush")]
    WorkerCheckpointPush,
    /// Record a factory worker pre-push refusal for supervisor activity views.
    #[command(name = "WorkerPushRejected")]
    WorkerPushRejected,
    /// Admit the release-cut worker's recorded release branch at H-39/H-40.
    #[command(name = "WorkerReleaseCut")]
    WorkerReleaseCut,
    /// Remove duplicate Cassy hooks from project-level .claude/settings.json files
    ///
    /// When Cassy hooks are configured globally in ~/.claude/settings.json,
    /// project-level hooks cause duplicates (each hook runs twice per tool call).
    /// This command strips Cassy hook entries from project settings while preserving
    /// non-hook settings like permissions and statusLine.
    #[command(name = "cleanup")]
    Cleanup {
        /// Dry run - show what would be changed without modifying files
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
}

/// The exact, canonical Cassy session this factory hook's harness owns. A
/// nested harness, a padded ID or an unreadable agent store owns none.
fn owned_factory_session(cas_root: Option<&Path>) -> Option<String> {
    use crate::hooks::FactoryOwnership;
    match crate::hooks::factory_ownership(cas_root) {
        FactoryOwnership::Owned(session) => Some(session).filter(|id| id.trim() == id),
        FactoryOwnership::Foreign(error) => {
            tracing::debug!(%error, "not recording a nested harness's native session");
            None
        }
        FactoryOwnership::NotFactory | FactoryOwnership::Unverified => None,
    }
}

/// cas-8681a: a Codex factory pane's hook `session_id` is its native thread,
/// which the hook handlers swap for the Cassy session. Keep the pairing in this
/// pane's own `CODEX_HOME`, so `peer_transcript` reads exactly this thread's
/// rollout and never a same-cwd guess. Every session and turn start records
/// it, so a new thread replaces the old one. A failure is only logged.
pub(crate) fn record_codex_thread(event: &str, raw: &str, cas_root: Option<&Path>) {
    let codex = std::env::var("CAS_HOOK_HARNESS").is_ok_and(|h| h.eq_ignore_ascii_case("codex"));
    if !codex || !matches!(event, "SessionStart" | "UserPromptSubmit") {
        return;
    }
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    let Some(thread) = payload
        .get("session_id")
        .and_then(serde_json::Value::as_str)
    else {
        return;
    };
    let Some(home) = cas_pty::codex_trust::codex_home() else {
        return;
    };
    let Some(session) = owned_factory_session(cas_root) else {
        return;
    };
    if let Err(error) = cas_pty::record_codex_thread_in(&home, &session, thread) {
        tracing::debug!(%error, "could not record the Codex thread for this session");
    }
}

pub(crate) fn is_agy_factory_hook() -> bool {
    agy_adapter::is_agy()
        && cas_core::env_overlay::var("CAS_FACTORY_MODE").as_deref() == Ok("1")
}

/// Execute the hook command
pub fn execute(args: &HookArgs, cli: &Cli) -> anyhow::Result<()> {
    match &args.command {
        HookCommand::Configure { force } => execute_configure(*force, cli),
        HookCommand::Cleanup { dry_run } => execute_cleanup(*dry_run, cli),
        HookCommand::Status => execute_status(cli),
        HookCommand::SessionStart => execute_event("SessionStart", cli),
        HookCommand::PostModelSwitch => execute_event("PostModelSwitch", cli),
        HookCommand::SessionEnd => execute_event("SessionEnd", cli),
        HookCommand::Stop => execute_event("Stop", cli),
        HookCommand::SubagentStart => execute_event("SubagentStart", cli),
        HookCommand::SubagentStop => execute_event("SubagentStop", cli),
        HookCommand::PostToolUse => execute_event("PostToolUse", cli),
        HookCommand::PostToolUseFailure => execute_event("PostToolUseFailure", cli),
        HookCommand::PreToolUse => execute_event("PreToolUse", cli),
        HookCommand::UserPromptSubmit => execute_event("UserPromptSubmit", cli),
        HookCommand::PermissionRequest => execute_event("PermissionRequest", cli),
        HookCommand::PermissionDenied => execute_event("PermissionDenied", cli),
        HookCommand::Notification => execute_event("Notification", cli),
        HookCommand::PreCompact => execute_event("PreCompact", cli),
        HookCommand::MessageDisplay => execute_event("MessageDisplay", cli),
        HookCommand::WorkerPushRejected => execute_worker_push_rejected(),
        HookCommand::WorkerCheckpointPush => execute_worker_checkpoint_push(),
        HookCommand::WorkerReleaseCut => execute_worker_release_cut(),
    }
}

/// H-40's narrow exception for a supervisor-directed rebase of live work.
/// Commit-time branch/anchor capture is task identity, not a parked receipt.
fn execute_worker_checkpoint_push() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use cas_types::{QaPassState, TaskStatus};
    let required = |key: &str| std::env::var(key).with_context(|| format!("H-40: missing {key}; checkpoint ownership is unproven"));
    let root = std::path::PathBuf::from(required("CAS_ROOT")?);
    let worker = required("CAS_AGENT_NAME")?;
    let branch = required("CAS_PUSH_GUARD_BRANCH")?;
    let remote_ref = required("CAS_PUSH_GUARD_REMOTE_REF")?;
    let local = required("CAS_PUSH_GUARD_LOCAL_SHA")?;
    let remote = required("CAS_PUSH_GUARD_REMOTE_SHA")?;
    let sha = |value: &str| matches!(value.len(), 40 | 64)
        && value.bytes().all(|byte| byte.is_ascii_hexdigit()) && value.bytes().any(|byte| byte != b'0');
    if local.bytes().all(|byte| byte == b'0') && matches!(local.len(), 40 | 64) {
        // Deletion is not a checkpoint rewrite. It may remove only an owned,
        // disposable diagnostic ref with no task or review bound to it.
        ensure!(sha(&remote) && branch.ends_with("-diag")
            && crate::factory_isolation::own_task_branch_task_id(&worker, &branch).is_some()
            && remote_ref == format!("refs/heads/{branch}"), "H-40: deletion requires an owned diagnostic ref");
        let conn = rusqlite::Connection::open_with_flags(root.join("cas.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        cas_store::shared_db::install_busy_handler(&conn)?;
        // These stores create their tables lazily. An absent table has no
        // binding; do not initialize or scan an entire store to delete a ref.
        for (table, column) in [("worker_completion_receipts", "source_branch"),
            ("observed_delivery_merges", "source_branch"), ("qa_passes", "branch")] {
            let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [table], |row| row.get(0))?;
            if exists {
                let recorded: bool = conn.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {column}=?1)"), [&branch], |row| row.get(0))?;
                ensure!(!recorded, "H-40: this branch has a recorded delivery or review");
            }
        }
        let tasks = store::open_task_store(&root)?.list(None)?;
        for task in tasks {
            ensure!(task.branch.as_deref() != Some(branch.as_str())
                && task.deliverables.parked_branch.as_deref() != Some(branch.as_str())
                && task.deliverables.factory_branch_start.as_ref().is_none_or(|start| start.branch != branch)
                && !task.deliverables.handoff_branches.contains(&branch),
                "H-40: {} retains this delivery branch", task.id);
        }
        return Ok(());
    }
    ensure!(sha(&local) && sha(&remote), "H-40: checkpoint pushes cannot delete or use unknown tips");
    ensure!(!worker.is_empty() && crate::factory_isolation::classify_worker_binding(&worker, Some(&branch))
        == crate::factory_isolation::WorkerBinding::Own && remote_ref == format!("refs/heads/{branch}"),
        "H-40: checkpoint source and destination must be the worker's own branch");
    let git = crate::worktree::GitOperations::new(std::env::current_dir()?);
    ensure!(git.resolve_commit(&branch).as_deref() == Some(local.as_str()), "H-40: checkpoint push must publish the current worker branch tip");
    let tasks = store::open_task_store(&root)?.list(None)?;
    let mut checkpoint = false;
    for task in tasks.iter().filter(|task| {
        task.deliverables.parked_branch.as_deref() == Some(branch.as_str())
            || task.deliverables.factory_branch_start.as_ref().is_some_and(|start| start.branch == branch)
            || task.deliverables.handoff_branches.contains(&branch)
    }) {
        ensure!(task.status != TaskStatus::AwaitingMerge && (task.is_terminal()
            || (task.deliverables.review_envelope.is_none()
                && !cas_store::get_latest_verification_dispatch(&root, &task.id)?
                    .map_or(task.pending_verification, |dispatch| dispatch.is_live_at(chrono::Utc::now())))),
            "H-40: {} is parked or under review; merge the target into its branch", task.id);
        if task.is_terminal() && let Some(anchor) = &task.deliverables.factory_branch_anchor {
            ensure!(git.is_ancestor(anchor, &local), "H-40: {} has a recorded delivered anchor that must remain reachable", task.id);
        }
        if let Some((receipt, transaction)) = cas_store::get_latest_worker_delivery(&root, &task.id)?
            && receipt.source_branch == branch && !transaction.state.is_recoverable_failure()
        {
            ensure!(git.is_ancestor(&receipt.commit_sha, &local), "H-40: {} has an immutable delivery receipt; merge the target instead", task.id);
        }
        for declined in returned_delivery_tips(&git, task, &remote) {
            ensure!(git.is_ancestor(&declined, &local), "H-40: {} has returned delivery {declined} on this branch; merge the target instead", task.id);
        }
        for pass in cas_store::list_qa_passes(&root, &task.id)? {
            if pass.branch == branch && matches!(pass.state, QaPassState::Pending | QaPassState::Claimed | QaPassState::Passed | QaPassState::Waived) {
                ensure!(git.is_ancestor(&pass.bound_head, &local), "H-40: {} has a bound review tip; merge the target instead", task.id);
            }
        }
        if task.status == TaskStatus::InProgress && assigned_to(&root, task, &worker)
            && let Some(start) = &task.deliverables.factory_branch_start
            && start.branch == branch && Some(start.assignee.as_str()) == task.assignee.as_deref()
            && sha(&start.base_sha) && git.is_ancestor(&start.base_sha, &remote) && git.is_ancestor(&start.base_sha, &local)
        {
            checkpoint = true;
        }
    }
    ensure!(checkpoint, "H-40: cannot prove an owned InProgress checkpoint with its recorded start ancestry; no rewrite permitted");
    Ok(())
}

/// Whether `task` is assigned to `worker`, by name or by its agent id in this factory session.
fn assigned_to(root: &Path, task: &cas_types::Task, worker: &str) -> bool {
    let assignee = task.assignee.as_deref();
    let session = std::env::var("CAS_FACTORY_SESSION").ok().filter(|session| !session.is_empty());
    let same_session = |agent: &cas_types::Agent| {
        session.as_deref().zip(agent.factory_session.as_deref()).is_none_or(|(own, theirs)| own == theirs)
    };
    cas_types::task_assignee_matches(assignee, "", worker)
        || store::open_agent_store(root).ok().and_then(|agents| agents.list(None).ok()).is_some_and(|agents| agents
            .iter().any(|agent| agent.name == worker && same_session(agent) && cas_types::task_assignee_matches(assignee, &agent.id, "")))
}

/// cas-c08d: the H-39/H-40 hooks have already matched the branch to the one
/// release/v<x.y.z> the project's release script recorded. Admit it only for
/// the worker whose own InProgress task is labelled `release-cut`.
fn execute_worker_release_cut() -> anyhow::Result<()> {
    use anyhow::Context;
    let root = PathBuf::from(std::env::var("CAS_ROOT").context("release cut: missing CAS_ROOT")?);
    let worker = std::env::var("CAS_AGENT_NAME").context("release cut: missing CAS_AGENT_NAME")?;
    let assigned = store::open_task_store(&root)?.list(Some(cas_types::TaskStatus::InProgress))?.iter()
        .any(|task| task.labels.iter().any(|label| label == "release-cut") && assigned_to(&root, task, &worker));
    anyhow::ensure!(assigned, "release cut: worker '{worker}' has no InProgress task labelled release-cut");
    Ok(())
}

/// cas-c730 / GH #1912: reviewed delivery tips a request_changes or merge-conflict
/// return declined, among those `tip` carries. H-40 keeps each reachable from a
/// rewritten branch; the returned task's start names them before proof work.
pub(crate) fn returned_delivery_tips(
    git: &crate::worktree::GitOperations,
    task: &cas_types::Task,
    tip: &str,
) -> Vec<String> {
    task.deliverables.declined_factory_anchors().iter()
        .filter(|anchor| git.is_ancestor(anchor, tip))
        .cloned()
        .collect()
}

/// Persist a pre-push guard refusal without making the guard depend on the
/// daemon being alive. The shell hook supplies the branch/ref through the
/// environment so arbitrary Git ref text never becomes shell source.
fn execute_worker_push_rejected() -> anyhow::Result<()> {
    let Some(cas_root) = std::env::var_os("CAS_ROOT").map(std::path::PathBuf::from) else {
        return Ok(());
    };
    let worker_name = std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "unknown-worker".into());
    let branch = std::env::var("CAS_PUSH_GUARD_BRANCH").unwrap_or_else(|_| "<unknown>".into());
    let remote_ref =
        std::env::var("CAS_PUSH_GUARD_REMOTE_REF").unwrap_or_else(|_| "<unknown>".into());
    if branch.starts_with("factory/")
        && remote_ref == format!("<head:{branch}>")
        && crate::mcp::CasCore::for_cli(cas_root.clone())
            .resolve_live_supervisor_authority()
            .is_ok()
    {
        println!("supervisor-proof-route");
        return Ok(());
    }
    record_worker_push_rejection(&cas_root, &worker_name, &branch, &remote_ref);
    Ok(())
}

/// Emit one worker-activity event for a refused push. The daemon socket is the
/// fast path used by ordinary hooks; direct EventStore recording is the
/// fail-open fallback for a worker whose daemon is restarting or unavailable.
pub(crate) fn record_worker_push_rejection(
    cas_root: &Path,
    worker_name: &str,
    branch: &str,
    remote_ref: &str,
) {
    let expected = format!("factory/{worker_name}");
    let session_id = std::env::var("CAS_SESSION_ID")
        .or_else(|_| std::env::var("CAS_FACTORY_SESSION"))
        .unwrap_or_else(|_| worker_name.to_string());
    let description = format!(
        "worker push blocked: not your branch — worker '{worker_name}' is on '{branch}', requested destination '{remote_ref}'; expected 'refs/heads/{expected}'"
    );
    let event = crate::mcp::socket::DaemonEvent::WorkerActivity {
        session_id: session_id.clone(),
        event_type: "worker_push_blocked".to_string(),
        description: description.clone(),
        entity_id: Some(worker_name.to_string()),
    };
    if crate::mcp::socket::send_event(cas_root, &event).is_ok() {
        return;
    }

    use cas_store::{EventStore, SqliteEventStore};
    use cas_types::{Event, EventEntityType, EventType};
    let Ok(store) = SqliteEventStore::open(cas_root) else {
        return;
    };
    let event = Event::new(
        EventType::WorkerPushBlocked,
        EventEntityType::Agent,
        worker_name,
        description,
    )
    .with_session(session_id);
    let _ = store.record(&event);
}

/// Handle a hook event (reads JSON from stdin)
fn execute_event(event: &str, cli: &Cli) -> anyhow::Result<()> {
    // The CLI already initializes logging. Keep the fallback for a failed
    // startup initialization or callers that invoke the command directly.
    if !tracing::dispatcher::has_been_set() {
        init_hook_logging(store::find_cas_root().ok().as_deref(), cli.verbose);
    }

    // Read JSON from stdin; the guard answers an unreadable stream itself.
    let mut input_json = String::new();
    let input = io::stdin().read_to_string(&mut input_json).map(|_| input_json);

    let output = process_hook_input(event, input, false)?;

    // agy reads its own reply shape and blocks only on exit 0 plus `deny`.
    if agy_adapter::is_agy() {
        let sealed = std::env::var_os(cas_pty::PRE_TOOL_SEAL_ENV).is_some();
        println!("{}", agy_adapter::printable_output(event, &output, sealed));
        return Ok(());
    }

    // Output JSON to stdout
    println!("{}", serde_json::to_string(&output)?);

    Ok(())
}

/// Shared entry enclosing native fast validation and ordinary hook handlers.
/// A PreToolUse failure on either route becomes a fail-closed H-01 output
/// before leaving this entry. Claude Code and Grok let a tool run when the
/// guard exits non-zero without honoring `onFailure: block`, and always when
/// it exits zero with a reply they cannot parse, so the guard never leaves its
/// own failure to the harness.
// gate-audit[native]: selector Chooses the harness projection; both routes share this final fact observer.
pub(crate) fn process_hook_input(
    event: &str,
    input: Result<String, io::Error>,
    native: bool,
) -> anyhow::Result<crate::hooks::HookOutput> {
    let root = std::cell::OnceCell::new();
    let resolve_root = || root.get_or_init(|| store::find_cas_root().ok()).as_deref();
    let handled = if native {
        input.map_err(anyhow::Error::from)
            .and_then(|text| native_pre_tool::process_native_input(&text, resolve_root))
    } else if agy_adapter::is_agy() && event == "PreToolUse" {
        // A panic exits non-zero, which agy treats as "allow".
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_event_input(event, input, resolve_root)
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("PreToolUse hook panicked")))
    } else {
        handle_event_input(event, input, resolve_root)
    };
    let output = match handled {
        Ok(output) => output,
        Err(_) if event == "PreToolUse" => crate::hooks::HookOutput::with_pre_tool_permission(
            "deny", &crate::gates::tag("H-01", "CASSY GUARD UNAVAILABLE: hook processing failed; retry when the host is responsive."),
        ),
        Err(error) => return Err(error),
    };
    if let Some(root) = resolve_root() {
        crate::gates::facts::observe_hook_output(root, &output);
    }
    Ok(output)
}

fn handle_event_input<'a>(
    event: &str,
    input: Result<String, io::Error>,
    resolve_root: impl FnOnce() -> Option<&'a Path>,
) -> anyhow::Result<crate::hooks::HookOutput> {
    let text = input?;
    let root = resolve_root();
    let resolve_root = || root;
    let text = if agy_adapter::is_agy() {
        agy_adapter::record_conversation(&text, root);
        if !agy_adapter::runs_at_turn_start(event, &text) {
            return Ok(crate::hooks::HookOutput::empty());
        }
        agy_adapter::to_claude_input(&text)?
    } else {
        record_codex_thread(event, &text, root);
        text
    };
    let mut input: HookInput = serde_json::from_str(&text)
        .map_err(|error| anyhow::anyhow!("Failed to parse hook input: {error}"))?;
    if input.agent_role.is_none() {
        input.agent_role = crate::harness_policy::role_name_from_env();
    }
    Ok(handle_hook_with_root(event, input, resolve_root)?)
}

/// Initialize logging for hook execution
fn init_hook_logging(cas_root: Option<&Path>, verbose: bool) {
    let logging_config = cas_root
        .and_then(|root| Config::load(root).ok())
        .and_then(|c| c.logging)
        .unwrap_or_default();

    // Initialize logging - ignore errors (may already be initialized)
    let _ = crate::logging::init(cas_root, verbose, &logging_config);
}

/// Strip duplicate Cassy hooks from project-level .claude/settings.json files
fn execute_cleanup(dry_run: bool, cli: &Cli) -> anyhow::Result<()> {
    use config_gen::{config_dirs_missing_cas_hooks, known_claude_config_dirs};

    // Mass-stripping project hooks is only safe when EVERY config dir a session
    // could run under already has global Cassy hooks. With
    // CLAUDE_CONFIG_DIR=~/.claude-alt and hooks only in ~/.claude, stripping
    // leaves alt-dir sessions with zero hooks (cas-5b96).
    let config_dirs = known_claude_config_dirs();
    let missing = config_dirs_missing_cas_hooks(&config_dirs);
    if !missing.is_empty() {
        let all_missing = missing.len() == config_dirs.len();
        let missing_list: Vec<String> = missing
            .iter()
            .map(|p| p.join("settings.json").display().to_string())
            .collect();
        if cli.json {
            let reason = if all_missing {
                "no_global_hooks"
            } else {
                "config_dir_missing_hooks"
            };
            println!(
                r#"{{"status":"skipped","reason":"{reason}","missing_config_dirs":{}}}"#,
                serde_json::to_string(&missing_list)?
            );
        } else {
            let theme = ActiveTheme::default();
            let mut stdout = io::stdout();
            let mut fmt = Formatter::stdout(&mut stdout, theme);
            if all_missing {
                StatusLine::info("No Cassy hooks found in global Claude settings")
                    .render(&mut fmt)?;
            } else {
                StatusLine::info(
                    "Some Claude config dirs have no global Cassy hooks — refusing to strip project hooks",
                )
                .render(&mut fmt)?;
            }
            fmt.newline()?;
            for path in &missing_list {
                fmt.bullet(&format!("missing Cassy hooks: {path}"))?;
            }
            fmt.newline()?;
            fmt.info("Nothing to clean up. Sessions using those config dirs rely on project-level hooks; add Cassy hooks there first (or run 'cas hook configure' in the project).")?;
        }
        return Ok(());
    }

    // Find all project-level .claude/settings.json files with Cassy hooks
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Cannot determine home directory"))?;
    let protected: Vec<std::path::PathBuf> = config_dirs
        .iter()
        .map(|d| d.join("settings.json"))
        .collect();

    let mut candidates = Vec::new();
    find_settings_files_with_cas_hooks(&home, &protected, &mut candidates);

    if candidates.is_empty() {
        if cli.json {
            println!(r#"{{"status":"no_candidates_found","candidates":0}}"#);
        } else {
            let theme = ActiveTheme::default();
            let mut stdout = io::stdout();
            let mut fmt = Formatter::stdout(&mut stdout, theme);
            StatusLine::success("No duplicate Cassy hooks found in scanned project settings").render(&mut fmt)?;
        }
        return Ok(());
    }

    let mut cleaned = 0u32;
    let mut deleted = 0u32;
    let mut errors = 0u32;

    let theme = ActiveTheme::default();
    let mut stdout = io::stdout();
    let mut fmt = Formatter::stdout(&mut stdout, theme);

    if !cli.json {
        Header::h1(&format!(
            "Cassy Hook Cleanup{}",
            if dry_run { " (dry run)" } else { "" }
        ))
        .render(&mut fmt)?;
        fmt.newline()?;
    }

    for path in &candidates {
        match cleanup_single_file(path, dry_run) {
            Ok(CleanupAction::Stripped) => {
                cleaned += 1;
                if !cli.json {
                    fmt.bullet(&format!("Stripped hooks: {}", path.display()))?;
                }
            }
            Ok(CleanupAction::Deleted) => {
                deleted += 1;
                if !cli.json {
                    fmt.bullet(&format!("Deleted (hooks-only file): {}", path.display()))?;
                }
            }
            Ok(CleanupAction::Unchanged) => {}
            Err(e) => {
                errors += 1;
                if !cli.json {
                    eprintln!("  Error processing {}: {e}", path.display());
                }
            }
        }
    }

    if cli.json {
        println!(
            r#"{{"status":"processed","dry_run":{dry_run},"stripped":{cleaned},"deleted":{deleted},"errors":{errors}}}"#
        );
    } else {
        fmt.newline()?;
        StatusLine::success(&format!(
            "{}: {} stripped, {} deleted, {} errors",
            if dry_run { "Would process" } else { "Processed" },
            cleaned,
            deleted,
            errors
        ))
        .render(&mut fmt)?;
    }

    Ok(())
}

enum CleanupAction {
    Stripped,
    Deleted,
    Unchanged,
}

/// Clean up a single project-level settings file by stripping Cassy hooks.
fn cleanup_single_file(path: &Path, dry_run: bool) -> anyhow::Result<CleanupAction> {
    let content = std::fs::read_to_string(path)?;
    let mut settings: serde_json::Value = serde_json::from_str(&content)?;

    if !strip_cas_hooks(&mut settings) {
        return Ok(CleanupAction::Unchanged);
    }

    // Also strip Cassy statusLine if present (global provides it)
    if let Some(obj) = settings.as_object_mut() {
        if obj.get("statusLine").and_then(|v| v.get("command")).and_then(|v| v.as_str()).is_some_and(|c| c.starts_with("cas ")) {
            obj.remove("statusLine");
        }
    }

    // Check if the file is now empty or only has empty objects
    let is_empty = settings
        .as_object()
        .map(|obj| {
            obj.is_empty()
                || obj.iter().all(|(_, v)| {
                    v.as_object().map(|o| o.is_empty()).unwrap_or(false)
                        || v.as_array().map(|a| a.is_empty()).unwrap_or(false)
                })
        })
        .unwrap_or(false);

    if dry_run {
        return Ok(if is_empty {
            CleanupAction::Deleted
        } else {
            CleanupAction::Stripped
        });
    }

    if is_empty {
        std::fs::remove_file(path)?;
        // Also remove empty .claude directory if it's now empty
        if let Some(parent) = path.parent() {
            if parent.file_name().is_some_and(|n| n == ".claude") {
                if let Ok(mut entries) = std::fs::read_dir(parent) {
                    if entries.next().is_none() {
                        let _ = std::fs::remove_dir(parent);
                    }
                }
            }
        }
        Ok(CleanupAction::Deleted)
    } else {
        let output = canonical_json_pretty(&settings)?;
        std::fs::write(path, output)?;
        Ok(CleanupAction::Stripped)
    }
}

/// Recursively find .claude/settings.json files containing Cassy hooks.
///
/// `protected` lists global settings files (one per known Claude config dir)
/// that must never be treated as project-level duplicates.
fn find_settings_files_with_cas_hooks(
    dir: &Path,
    protected: &[std::path::PathBuf],
    results: &mut Vec<std::path::PathBuf>,
) {
    // Check this directory for .claude/settings.json
    let settings_path = dir.join(".claude").join("settings.json");
    if settings_path.exists() && !protected.contains(&settings_path) {
        if let Ok(content) = std::fs::read_to_string(&settings_path) {
            if let Ok(settings) = serde_json::from_str::<serde_json::Value>(&content) {
                if has_cas_hook_entries(&settings) {
                    results.push(settings_path);
                }
            }
        }
    }

    // Recurse into subdirectories, but skip heavy/irrelevant paths
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();

        // Skip directories that won't have project settings
        if name.starts_with('.')
            && name != ".cas" // .cas/worktrees/ may have settings
        {
            continue;
        }
        if matches!(
            name.as_ref(),
            "node_modules" | "target" | "dist" | ".git" | "__pycache__" | "venv"
        ) {
            continue;
        }

        find_settings_files_with_cas_hooks(&path, protected, results);
    }
}

/// Configure Claude Code hooks
// gate-audit[force]: selector Chooses replacement of an existing hook configuration rather than leaving it unchanged; no running factory work is admitted.
fn execute_configure(force: bool, cli: &Cli) -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;

    match configure_claude_hooks(&cwd, force) {
        Ok(created) => {
            if cli.json {
                println!(
                    r#"{{"status":"configured","created":{created},"hooks_skipped":false}}"#
                );
            } else {
                let theme = ActiveTheme::default();
                let mut stdout = io::stdout();
                let mut fmt = Formatter::stdout(&mut stdout, theme);

                if created {
                    StatusLine::success("Created .claude/settings.json with Cassy hooks")
                        .render(&mut fmt)?;
                    fmt.newline()?;
                    Header::h2("Hooks configured").render(&mut fmt)?;
                    fmt.bullet("SessionStart - Injects context at session start")?;
                    fmt.bullet("Stop - Generates session summary")?;
                    fmt.bullet("PostToolUse - Captures Write/Edit/Bash activity")?;
                    fmt.bullet("StatusLine - Shows Cassy status in Claude Code footer")?;
                    fmt.newline()?;
                    Header::h2("Permissions configured (Claude Code 2.1.0+)").render(&mut fmt)?;
                    fmt.bullet("Bash(cas :*) - All Cassy commands auto-allowed")?;
                    fmt.newline()?;
                    StatusLine::info("Restart your Claude Code session for hooks to take effect.")
                        .render(&mut fmt)?;
                } else {
                    StatusLine::success("Updated .claude/settings.json with Cassy hooks")
                        .render(&mut fmt)?;
                    fmt.newline()?;
                    StatusLine::info("Restart your Claude Code session for hooks to take effect.")
                        .render(&mut fmt)?;
                }
            }
        }
        Err(e) => {
            if cli.json {
                println!(r#"{{"status":"error","message":"{e}"}}"#);
            } else {
                anyhow::bail!("Failed to configure hooks: {e}");
            }
        }
    }

    Ok(())
}

/// Show hooks configuration status
fn execute_status(cli: &Cli) -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;
    let claude_dir = cwd.join(".claude");
    let settings_path = claude_dir.join("settings.json");

    if !settings_path.exists() {
        if cli.json {
            println!(r#"{{"configured":false,"reason":"no_settings_file"}}"#);
        } else {
            let theme = ActiveTheme::default();
            let mut stdout = io::stdout();
            let mut fmt = Formatter::stdout(&mut stdout, theme);
            StatusLine::error("No .claude/settings.json found").render(&mut fmt)?;
            fmt.newline()?;
            fmt.info("Run 'cas hook configure' to set up Claude Code hooks.")?;
        }
        return Ok(());
    }

    // Read and parse settings
    let content = std::fs::read_to_string(&settings_path)?;
    let settings: serde_json::Value = serde_json::from_str(&content)?;

    let has_hooks = settings.get("hooks").is_some();

    let check_hook = |name: &str| -> bool {
        settings
            .pointer(&format!("/hooks/{name}"))
            .map(|v| v.is_array() && !v.as_array().unwrap().is_empty())
            .unwrap_or(false)
    };

    let has_session_start = check_hook("SessionStart");
    let has_session_end = check_hook("SessionEnd");
    let has_post_model_switch = check_hook("PostModelSwitch");
    let has_stop = check_hook("Stop");
    let has_subagent_stop = check_hook("SubagentStop");
    let has_post_tool = check_hook("PostToolUse");
    let has_pre_tool = check_hook("PreToolUse");
    let has_user_prompt = check_hook("UserPromptSubmit");
    let has_permission_request = check_hook("PermissionRequest");
    let has_notification = check_hook("Notification");
    let has_pre_compact = check_hook("PreCompact");

    if cli.json {
        println!(
            r#"{{"configured":{has_hooks},"session_start":{has_session_start},"session_end":{has_session_end},"post_model_switch":{has_post_model_switch},"stop":{has_stop},"subagent_stop":{has_subagent_stop},"post_tool_use":{has_post_tool},"pre_tool_use":{has_pre_tool},"user_prompt_submit":{has_user_prompt},"permission_request":{has_permission_request},"notification":{has_notification},"pre_compact":{has_pre_compact}}}"#
        );
    } else {
        let theme = ActiveTheme::default();
        let mut stdout = io::stdout();
        let mut fmt = Formatter::stdout(&mut stdout, theme);

        Header::h1("Claude Code Hooks Status").render(&mut fmt)?;

        let status_str = |configured: bool| -> &'static str {
            if configured {
                "configured"
            } else {
                "not configured"
            }
        };

        KeyValue::new()
            .add("SessionStart", status_str(has_session_start))
            .add("SessionEnd", status_str(has_session_end))
            .add("PostModelSwitch", status_str(has_post_model_switch))
            .add("Stop", status_str(has_stop))
            .add("SubagentStop", status_str(has_subagent_stop))
            .add("PostToolUse", status_str(has_post_tool))
            .add("PreToolUse", status_str(has_pre_tool))
            .add("UserPromptSubmit", status_str(has_user_prompt))
            .add("PermissionRequest", status_str(has_permission_request))
            .add("Notification", status_str(has_notification))
            .add("PreCompact", status_str(has_pre_compact))
            .render(&mut fmt)?;

        let all_configured = has_session_start
            && has_post_model_switch
            && has_session_end
            && has_stop
            && has_subagent_stop
            && has_post_tool
            && has_pre_tool
            && has_user_prompt
            && has_permission_request
            && has_notification
            && has_pre_compact;
        if !all_configured {
            fmt.newline()?;
            fmt.info("Run 'cas hook configure' to set up missing hooks.")?;
        }
    }

    Ok(())
}

/// Configure Claude Code hooks in .claude/settings.json
///
/// This function creates or updates the settings.json file to include
/// Cassy hooks for SessionStart, Stop, and PostToolUse events.
///
/// Project settings are the canonical generated hook surface. Global settings
/// may also carry hooks, but must never change the project file's generated
/// shape: config-dir-dependent stripping made tracked settings churn whenever
/// sessions used a different `CLAUDE_CONFIG_DIR` (cas-ce22).
///
/// Returns Ok(true) if file was created, Ok(false) if updated.
/// Configure Cassy hooks, injecting an explicit home directory for the global-settings
/// check. Pass `None` for production (uses `dirs::home_dir()`); pass `Some(path)` in
/// tests to avoid reading the real `~/.claude/settings.json` (cas-1888).
pub(crate) fn configure_claude_hooks_from(
    project_root: &Path,
    cas_root: &Path,
    force: bool,
    home_dir: Option<&Path>,
) -> anyhow::Result<bool> {
    use config_gen::known_claude_config_dirs_from;

    // Resolve every config dir a session on this machine could launch under:
    // `<home>/.claude` plus the active $CLAUDE_CONFIG_DIR (cas-5b96).
    let home = home_dir.map(Path::to_path_buf).or_else(dirs::home_dir);
    // An injected home is an isolated test seam, never a request to mutate
    // an ambient profile from the caller's real home.
    let env_config_dir = home_dir.is_none().then(|| std::env::var("CLAUDE_CONFIG_DIR").ok()).flatten();
    let mut config_dirs = known_claude_config_dirs_from(home.as_deref(), env_config_dir.as_deref());
    if let Some(home) = &home {
        for account in crate::accounts::discover(crate::accounts::Provider::Claude, home)? {
            if !config_dirs.contains(&account.path) { config_dirs.push(account.path); }
        }
    }

    migrate_claude_statuslines(&config_dirs, |warning| eprintln!("{warning}"));
    configure_claude_hooks_at(project_root, force, project_root, cas_root, cas_root)
}

#[cfg(test)]
fn configure_claude_hooks_with_home(
    project_root: &Path,
    force: bool,
    home_dir: Option<&Path>,
) -> anyhow::Result<bool> {
    configure_claude_hooks_from(project_root, &project_root.join(".cas"), force, home_dir)
}

/// Configure Cassy hooks against an explicit list of Claude config dirs.
///
/// Project-level hooks are only skipped/stripped when EVERY config dir in
/// `config_dirs` already has Cassy hooks — otherwise a session launched under a
/// hookless config dir (e.g. `CLAUDE_CONFIG_DIR=~/.claude-alt`) would end up
/// with no Cassy hooks at all (cas-5b96).
#[cfg(test)]
pub(crate) fn configure_claude_hooks_with_config_dirs(
    project_root: &Path,
    force: bool,
    config_dirs: &[std::path::PathBuf],
) -> anyhow::Result<bool> {
    configure_claude_hooks_with_warnings(project_root, force, config_dirs, |warning| eprintln!("{warning}"))
}

#[cfg(test)]
fn configure_claude_hooks_with_warnings(
    project_root: &Path,
    force: bool,
    config_dirs: &[std::path::PathBuf],
    warning: impl FnMut(String),
) -> anyhow::Result<bool> {
    migrate_claude_statuslines(config_dirs, warning);
    let cas_root = project_root.join(".cas");
    configure_claude_hooks_at(project_root, force, project_root, &cas_root, &cas_root)
}

fn migrate_claude_statuslines(config_dirs: &[PathBuf], mut warning: impl FnMut(String)) {
    for dir in config_dirs {
        if let Err(error) = config_gen::migrate_claude_statusline(dir) {
            warning(format!("Warning: {error:#}\n  Repair this profile settings file, then run `cas hook configure` again."));
        }
    }
}

/// Render an index-side settings file with the real project's permission paths.
pub(crate) fn configure_claude_hooks_for_index(
    target: &Path,
    project: &Path,
    cas_root: &Path,
) -> anyhow::Result<bool> {
    configure_claude_hooks_at(target, false, project, &target.join(".cas"), cas_root)
}

// gate-audit[force]: selector Replaces hook configuration instead of merging it; generated hook permissions remain enforced.
// gate-audit[allow_arr]: selector Installs the explicitly requested optional automatic-response route; no policy refusal is bypassed.
fn configure_claude_hooks_at(
    project_root: &Path,
    force: bool,
    permission_root: &Path,
    config_dir: &Path,
    notice_root: &Path,
) -> anyhow::Result<bool> {
    let claude_dir = project_root.join(".claude");
    let settings_path = claude_dir.join("settings.json");

    // Create .claude directory if needed
    if !claude_dir.exists() {
        std::fs::create_dir_all(&claude_dir)?;
    }

    let config = Config::load_with_notice_root(config_dir, notice_root).unwrap_or_default();
    let cas_hooks = get_cas_hooks_config(&config.hooks());

    let created = if settings_path.exists() && !force {
        // Merge with existing settings
        let content = std::fs::read_to_string(&settings_path)?;
        let mut settings: serde_json::Value = serde_json::from_str(&content)?;

        if !settings.is_object() {
            anyhow::bail!("settings.json is not an object");
        }

        strip_cas_hooks(&mut settings);
        let hooks = settings
            .as_object_mut()
            .unwrap()
            .entry("hooks")
            .or_insert_with(|| serde_json::json!({}));

        let hooks_obj = hooks
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("hooks is not an object"))?;

        let cas_hooks_obj = cas_hooks.as_object().unwrap();
        for (key, value) in cas_hooks_obj.get("hooks").unwrap().as_object().unwrap() {
            let existing = hooks_obj
                .entry(key.clone())
                .or_insert_with(|| serde_json::json!([]));
            let entries = existing
                .as_array_mut()
                .ok_or_else(|| anyhow::anyhow!("hook event is not an array"))?;
            entries.extend(value.as_array().unwrap().iter().cloned());
        }

        // Add statusLine configuration (overwrite if exists - Cassy owns this)
        let settings_obj = settings.as_object_mut().unwrap();
        if let Some(status_line) = cas_hooks.get("statusLine") {
            settings_obj.insert("statusLine".to_string(), status_line.clone());
        }

        // Merge Cassy Bash permissions (Claude Code 2.1.0+ wildcard patterns)
        if let Some(cas_permissions) = cas_hooks.get("permissions") {
            let permissions = settings_obj
                .entry("permissions")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(permissions_obj) = permissions.as_object_mut() {
                let allow = permissions_obj
                    .entry("allow")
                    .or_insert_with(|| serde_json::json!([]));
                if let Some(allow_arr) = allow.as_array_mut() {
                    // Add Cassy permissions if not already present
                    if let Some(cas_allow) = cas_permissions.get("allow").and_then(|a| a.as_array())
                    {
                        for pattern in cas_allow {
                            if !allow_arr.contains(pattern) {
                                allow_arr.push(pattern.clone());
                            }
                        }
                    }
                }
            }
        }

        // Add worktree directory to additionalDirectories if worktrees are enabled
        merge_worktree_permissions(permission_root, &config, settings_obj);

        // Write back
        let output = canonical_json_pretty(&settings)?;
        if output != content {
            std::fs::write(&settings_path, output)?;
        }
        false
    } else {
        // Create new settings file
        let mut settings = cas_hooks.clone();

        // Add worktree directory if worktrees are enabled
        if let Some(settings_obj) = settings.as_object_mut() {
            merge_worktree_permissions(permission_root, &config, settings_obj);
        }

        let output = canonical_json_pretty(&settings)?;
        std::fs::write(&settings_path, output)?;
        true
    };

    Ok(created)
}

/// Public API: configure Cassy Claude hooks for a project.
pub fn configure_claude_hooks(project_root: &Path, force: bool) -> anyhow::Result<bool> {
    configure_claude_hooks_from(project_root, &project_root.join(".cas"), force, None)
}

/// Merge worktree additionalDirectories into settings permissions if enabled.
fn merge_worktree_permissions(
    project_root: &Path,
    config: &Config,
    settings_obj: &mut serde_json::Map<String, serde_json::Value>,
) {
    let worktrees_config = config.worktrees();
    if !worktrees_config.enabled {
        return;
    }
    let base = worktrees_config.base_path.replace(
        "{project}",
        project_root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("project"),
    );

    let worktree_path = if base.starts_with('/') {
        base
    } else {
        project_root
            .parent()
            .unwrap_or(project_root)
            .join(&base)
            .to_string_lossy()
            .to_string()
    };

    let permissions = settings_obj
        .entry("permissions")
        .or_insert_with(|| serde_json::json!({}));
    if let Some(permissions_obj) = permissions.as_object_mut() {
        let additional_dirs = permissions_obj
            .entry("additionalDirectories")
            .or_insert_with(|| serde_json::json!([]));
        if let Some(dirs_arr) = additional_dirs.as_array_mut() {
            let path_value = serde_json::Value::String(worktree_path);
            if !dirs_arr.contains(&path_value) {
                dirs_arr.push(path_value);
            }
        }
    }
}

#[cfg(test)]
#[path = "hook_tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "hook_tests/matcher_churn.rs"]
mod matcher_churn_tests;
