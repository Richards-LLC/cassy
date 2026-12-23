mod build_commands;
mod git_scope;
mod operator_guards;
mod remote_run;
mod role_tool_gates;
mod shell_effects;
mod shell_syntax;
mod tool_alias;
mod workspace_contract;

/// Commands remain paired with the cwd alternatives from their own source
/// statement; callers never align duplicate argv from independent projections.
/// `None` is a directory the recognizer could not resolve; an
/// [`UNKNOWN_DIRECTORY`] component is one unknown entry (never `.` or `..`).
pub(super) struct ShellReadContext {
    pub command: String,
    pub directories: Vec<Option<std::path::PathBuf>>,
    /// Literal values the command binds to its variables (GH #2171), so a
    /// `$VAR` operand is judged at its value rather than as a relative path.
    pub values: std::collections::HashMap<String, Vec<String>>,
    /// A statement of a shell payload, `eval` or substitution the command runs.
    pub nested: bool,
}

/// Not a valid file name, so no real directory entry has this spelling.
pub(super) const UNKNOWN_DIRECTORY: &str = "\u{0}";

pub(super) fn shell_read_contexts(command: &str, cwd: &std::path::Path) -> Option<Vec<ShellReadContext>> {
    shell_effects::read_contexts(command, cwd)
}

use crate::handlers::*;
use build_commands::*;
use git_scope::*;
use operator_guards::*;
use shell_syntax::*;
use workspace_contract::*;
pub use git_scope::{ShellGitPush, shell_git_pushes};
pub use shell_syntax::{ShellHeredoc, shell_command_invocations, shell_heredocs};
#[cfg(test)]
pub(crate) use workspace_contract::is_harness_session_scratchpad;
pub(crate) use workspace_contract::ensure_codex_session_scratch;
#[cfg(any(test, feature = "test-support"))]
pub use operator_guards::{CASSY_CONFIG_DENIAL, OPERATOR_POLICY_COMMAND_DENIAL, operator_policy_command_denial};
#[cfg(any(test, feature = "test-support"))]
pub use workspace_contract::WORKSPACE_CONTRACT_DENIAL;
pub(super) use build_commands::worker_command_rust_build;
pub(super) use operator_guards::unwrapped_command_index;
pub(super) use shell_syntax::{
    executable_word_index, expand_factory_shell_word, shell_heredoc_bodies_with_consumer, shell_invocations,
    shell_invocations_and_assignments, shell_statement_arguments, shell_statement_arguments_with_pipes,
    shell_statement_words, shell_word_basename,
};

// PreToolUse Hook Handler
// ============================================================================

/// Handle PreToolUse hook - rule-based auto-approval
///
/// This hook fires BEFORE a tool is executed and can:
/// 1. Auto-approve safe tools based on proven rules with path matching
/// 2. Block or warn for protected files/directories
/// 3. Modify tool parameters via updatedInput
///
/// Returns permission_decision: "allow" | "deny" | null (ask user)
pub fn handle_pre_tool_use(
    input: &HookInput,
    cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    // cas-f9be: every harness's shell and file-write tool, as Claude's.
    let canonical_input = tool_alias::canonical(input);
    let input: &HookInput = &canonical_input;
    let turn_cwd = Path::new(&input.cwd);
    // OpenCode's shell runs in `workdir`. Codex 0.163 reports the turn cwd and
    // drops exec_command's workdir; honor it when a newer projection supplies it.
    let mut execution_input = None;
    if input.tool_name.as_deref() == Some("Bash")
        && let Some(workdir) = input.tool_input.as_ref()
            .and_then(|tool_input| tool_input.get("workdir"))
            .and_then(|value| value.as_str())
            .filter(|path| !path.is_empty())
    {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let workdir = match (workdir.strip_prefix('~'), home) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
            _ => turn_cwd.join(workdir),
        };
        let mut resolved = input.clone();
        resolved.cwd = workdir.display().to_string();
        execution_input = Some(resolved);
    }
    let input = execution_input.as_ref().unwrap_or(input);

    let mut output = handle_pre_tool_use_inner(input, cas_root, turn_cwd)?;
    // cas-8dbe: only an edit the policy above allows takes a file lease.
    let denied = matches!(
        &output.hook_specific_output,
        Some(crate::HookSpecificOutput::PreToolUse { permission_decision: Some(decision), .. }) if decision == "deny"
    );
    if !denied && let Some(root) = cas_root {
        let codex = cas_core::env_overlay::var("CAS_HOOK_HARNESS")
            .is_ok_and(|harness| harness.eq_ignore_ascii_case("codex"));
        for note in worker_file_lease_notes(input, root, codex) {
            output.append_pre_tool_context(&note);
        }
    }
    Ok(output)
}

/// The files a worker's edit writes: Claude's Edit/Write/MultiEdit/NotebookEdit
/// target, or every file a Codex `apply_patch` adds, updates, deletes or moves.
fn worker_edit_targets(input: &HookInput) -> Vec<String> {
    let Some(tool_input) = input.tool_input.as_ref() else {
        return Vec::new();
    };
    match input.tool_name.as_deref() {
        Some("Edit" | "Write" | "MultiEdit" | "NotebookEdit") => tool_input
            .get("file_path")
            .or_else(|| tool_input.get("notebook_path"))
            .and_then(|value| value.as_str())
            .map(|file| vec![file.to_string()])
            .unwrap_or_default(),
        Some("apply_patch") => tool_input
            .get("command")
            .and_then(|value| value.as_str())
            .map(apply_patch_write_targets)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// cas-8dbe: a worker about to edit repository files claims them through
/// Cassy Cloud, and learns when another session's worker already holds one.
/// Claude gets the returned notes as PreToolUse context. Codex rejects that
/// context, so its worker is messaged instead, once per file per window
/// (cas-a30e9), and no note is returned.
fn worker_file_lease_notes(input: &HookInput, cas_root: &Path, codex: bool) -> Vec<String> {
    if !crate::harness_policy::is_worker(input) {
        return Vec::new();
    }
    let targets = worker_edit_targets(input);
    if targets.is_empty() {
        return Vec::new();
    }
    let cwd = Path::new(&input.cwd);
    let toplevel = crate::bounded_process::Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|output| output.status.success());
    let Some(toplevel) = toplevel else {
        return Vec::new();
    };
    let repo = std::path::PathBuf::from(String::from_utf8_lossy(&toplevel.stdout).trim());
    let agent_id = current_agent_id(input);
    let agent_name = std::env::var("CAS_AGENT_NAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| agent_id.clone());
    let Some(task) = crate::store::open_task_store(cas_root)
        .ok()
        .and_then(|store| store.list(Some(cas_types::TaskStatus::InProgress)).ok())
        .unwrap_or_default()
        .into_iter()
        .find(|task| {
            cas_types::task_assignee_matches(task.assignee.as_deref(), &agent_id, &agent_name)
        })
    else {
        return Vec::new();
    };
    let session = std::env::var("CAS_FACTORY_SESSION").ok().filter(|s| !s.trim().is_empty());
    let mut notes = Vec::new();
    for target in targets {
        let file = if Path::new(&target).is_absolute() {
            std::path::PathBuf::from(&target)
        } else {
            cwd.join(&target)
        };
        let Ok(relative) = file.strip_prefix(&repo) else { continue };
        let relative = relative.to_string_lossy().replace('\\', "/");
        if relative.is_empty() || relative.starts_with(".cas/") || relative.starts_with("target/") {
            continue;
        }
        if changelog_append_only_edit(input, &relative, &file) {
            continue;
        }
        let crate::cloud::file_leases::FileLease::HeldBy(holder) =
            crate::cloud::file_leases::claim(cas_root, &agent_id, &agent_name, &task.id, &relative)
        else {
            continue;
        };
        if codex {
            crate::cloud::file_leases::notify_worker_of_holder(
                cas_root, &agent_id, &agent_name, session.as_deref(), &relative, &holder,
            );
        } else {
            notes.push(crate::cloud::file_leases::collision_note(&relative, &holder));
        }
    }
    notes
}

fn changelog_append_only_edit(input: &HookInput, relative: &str, file: &Path) -> bool {
    if relative != "CHANGELOG.md" {
        return false;
    }
    let Some(tool_input) = input.tool_input.as_ref() else {
        return false;
    };
    let Ok(old_text) = std::fs::read_to_string(file) else {
        return false;
    };
    let new_text = match input.tool_name.as_deref() {
        Some("Edit") => apply_changelog_string_edit(&old_text, tool_input),
        Some("MultiEdit") => tool_input
            .get("edits")
            .and_then(serde_json::Value::as_array)
            .filter(|edits| !edits.is_empty())
            .and_then(|edits| {
                edits.iter().try_fold(old_text.clone(), |text, edit| {
                    apply_changelog_string_edit(&text, edit)
                })
            }),
        Some("Write") => tool_input
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        Some("apply_patch") => tool_input
            .get("command")
            .and_then(serde_json::Value::as_str)
            .and_then(|patch| apply_changelog_patch(&old_text, patch)),
        _ => None,
    };
    new_text.is_some_and(|new| changelog_diff_adds_whole_lines(&old_text, &new))
}

fn apply_changelog_string_edit(text: &str, edit: &serde_json::Value) -> Option<String> {
    let old = edit.get("old_string")?.as_str()?;
    let new = edit.get("new_string")?.as_str()?;
    if old.is_empty() {
        return None;
    }
    let count = text.matches(old).count();
    let replace_all = edit
        .get("replace_all")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if count == 0 || (count != 1 && !replace_all) {
        return None;
    }
    Some(if replace_all {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    })
}

fn changelog_diff_adds_whole_lines(old: &str, new: &str) -> bool {
    use similar::{ChangeTag, TextDiff};
    let mut inserted = false;
    let diff = TextDiff::from_lines(old, new);
    let changes: Vec<_> = diff.iter_all_changes().collect();
    let mut previous_equal: Option<&str> = None;
    let mut index = 0;
    while index < changes.len() {
        match changes[index].tag() {
            ChangeTag::Delete => return false,
            ChangeTag::Equal => {
                previous_equal = Some(changes[index].value());
                index += 1;
            }
            ChangeTag::Insert => {
                let start = index;
                while index < changes.len() && changes[index].tag() == ChangeTag::Insert {
                    if !changes[index].value().ends_with('\n') {
                        return false;
                    }
                    index += 1;
                }
                let block = changes[start..index]
                    .iter()
                    .map(|change| change.value())
                    .collect::<String>();
                let next_nonblank_equal = changes[index..]
                    .iter()
                    .find(|change| {
                        change.tag() == ChangeTag::Equal && !change.value().trim().is_empty()
                    })
                    .map(|change| change.value());
                if !is_changelog_entry_block(&block)
                    || !is_changelog_entry_boundary(previous_equal, next_nonblank_equal)
                {
                    return false;
                }
                inserted = true;
            }
        }
    }
    inserted
}

fn is_changelog_entry_block(block: &str) -> bool {
    let mut lines = block.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    if !is_changelog_heading(first) && !is_changelog_bullet(first) {
        return false;
    }

    let mut follows_inserted_bullet = is_changelog_bullet(first);
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            if !follows_inserted_bullet {
                return false;
            }
            continue;
        }
        if is_changelog_heading(line) {
            follows_inserted_bullet = false;
        } else if is_changelog_bullet(line) {
            follows_inserted_bullet = true;
        } else {
            return false;
        }
    }
    true
}

fn is_changelog_entry_boundary(previous: Option<&str>, next: Option<&str>) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    if previous.trim().is_empty() || is_changelog_heading(previous) {
        return true;
    }
    // A following indented line is still part of the preceding wrapped entry.
    // Ignore blank separators when deciding whether the insertion split it.
    let next_nonblank = next.filter(|line| !line.trim().is_empty());
    !next_nonblank.is_some_and(|line| line.starts_with([' ', '\t']))
}

fn is_changelog_heading(line: &str) -> bool {
    let hashes = line.chars().take_while(|ch| *ch == '#').count();
    (1..=6).contains(&hashes) && line[hashes..].starts_with(' ')
}

fn is_changelog_bullet(line: &str) -> bool {
    line.starts_with("- ") || line.starts_with("* ") || line.starts_with("1. ")
}

fn apply_changelog_patch(text: &str, patch: &str) -> Option<String> {
    let mut current = text.to_owned();
    let mut in_changelog = false;
    let mut hunk: Vec<(char, String)> = Vec::new();
    let mut changed = false;
    for line in patch.lines() {
        if let Some(path) = line.strip_prefix("*** Update File: ") {
            if in_changelog && !apply_changelog_patch_hunk(&mut current, &mut hunk) {
                return None;
            }
            in_changelog = path.trim().trim_start_matches("./") == "CHANGELOG.md";
            changed |= in_changelog;
            continue;
        }
        if line.starts_with("*** Add File: ")
            || line.starts_with("*** Delete File: ")
            || line.starts_with("*** Move to: ")
            || line == "*** End Patch"
        {
            if in_changelog && !apply_changelog_patch_hunk(&mut current, &mut hunk) {
                return None;
            }
            in_changelog = false;
            continue;
        }
        if !in_changelog {
            continue;
        }
        if line.starts_with("@@") {
            if !apply_changelog_patch_hunk(&mut current, &mut hunk) {
                return None;
            }
            continue;
        }
        let mut chars = line.chars();
        if let Some(tag @ (' ' | '+' | '-')) = chars.next() {
            hunk.push((tag, chars.as_str().to_owned()));
        }
    }
    if in_changelog && !apply_changelog_patch_hunk(&mut current, &mut hunk) {
        return None;
    }
    changed.then_some(current)
}

fn apply_changelog_patch_hunk(text: &mut String, hunk: &mut Vec<(char, String)>) -> bool {
    if hunk.is_empty() {
        return true;
    }
    let rows = std::mem::take(hunk);
    let old: Vec<&str> = rows
        .iter()
        .filter(|(tag, _)| *tag != '+')
        .map(|(_, row)| row.as_str())
        .collect();
    let new: Vec<&str> = rows
        .iter()
        .filter(|(tag, _)| *tag != '-')
        .map(|(_, row)| row.as_str())
        .collect();
    if old.is_empty() {
        return false;
    }
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    let matches = lines
        .windows(old.len())
        .enumerate()
        .filter_map(|(at, window)| {
            window
                .iter()
                .zip(&old)
                .all(|(line, expected)| line.trim_end_matches(['\r', '\n']) == *expected)
                .then_some(at)
        })
        .collect::<Vec<_>>();
    let [at] = matches.as_slice() else { return false; };
    let inserted = new.into_iter().map(|line| format!("{line}\n")).collect::<Vec<_>>();
    lines.splice(*at..*at + old.len(), inserted);
    *text = lines.concat();
    true
}

/// cas-d95c: the verifier's supported capped command for a task's named tests.
fn verifier_rust_build_denial(what: &str, cas_root: Option<&Path>) -> String {
    let root = cas_root.map_or_else(|| "<cas root>".to_string(), |root| root.display().to_string());
    format!(
        "🚫 VERIFIER RUST BUILD: `{what}` would build outside the host builder cap and PSI admission. \
         Run the task's named tests at the verification's bound head through the counted verifier lane: \
         `cas factory verifier-test --cas-root {root} --task-id <task-id> --dispatch-id <dispatch-id> --head <full bound head SHA> -- nextest run -p <crate> [--lib|--test <harness>] -E 'test(module::name)'` \
         (omit --dispatch-id only when the task has no dispatch). \
         A \"Waiting for build admission\" refusal means retry later; it is not a test failure."
    )
}

/// cas-3751a, cas-cd6b: text guards replaced by the worker OS sandbox
/// (capability-guard stage A). While a Claude worker runs under the generated
/// sandbox profile in shadow mode, these only record a would-deny for the Bash
/// tool, where the OS enforces the same boundary. Write, Edit and other harness
/// tools run outside the sandbox, so the guards keep refusing them.
///
/// A guard belongs here only when the sandbox denies the harm itself: the
/// profile is a filesystem-write allowlist plus a network allowlist, and the
/// bypass corpus proves write escapes only. H-22, H-28 and H-29 judge where a
/// Bash command writes, and H-33 is narrowed to the secret names the profile
/// denies. The kept anti-tamper rails and the process-signal rail stay out
/// because no profile rule or corpus probe covers them (the decision of cas-cd6b):
/// - H-12: a role spoof is an environment change on the `cas` process.
/// - H-11: operator-only `cas` actions (hub pairing, factory launch, holds, QA
///   overrides) act through the store, hub and daemon.
/// - H-14: the checkout is writable, so its own `.cas/config.*` and
///   `.cas/operator/` are not denied.
/// - H-16: no rule limits signals to the worker's own processes.
pub(crate) const SANDBOX_SHADOWED_GUARDS: [&str; 4] = ["H-22", "H-28", "H-29", "H-33"];

/// The harness process's sandbox mode, set only by the Claude worker launch
/// that applies the generated profile. A tool call cannot change it: hooks
/// inherit the harness environment, not the sandboxed shell's.
fn worker_sandbox_shadow(input: &HookInput, tool_name: &str) -> bool {
    tool_name == "Bash"
        && std::env::var("CAS_WORKER_SANDBOX").is_ok_and(|mode| mode == "shadow")
        && crate::harness_policy::is_factory_agent(input)
        && !crate::harness_policy::is_supervisor(input)
}

/// H-33 is shadowed only for a secret file the generated profile itself
/// denies: one of its names, inside the worker checkout. Other protected
/// names and paths keep the text guard.
fn sandbox_denies_secret(path: &str) -> bool {
    let path = Path::new(path);
    std::env::var_os("CAS_CLONE_PATH").is_some_and(|worktree| path.starts_with(worktree))
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(cas_mux::worker_sandbox::secret_write_denied)
}

/// Record a stage-A guard's would-deny instead of refusing. Returns `true`
/// when the refusal is shadowed and the call should proceed.
fn shadowed_by_sandbox(input: &HookInput, tool_name: &str, cas_root: Option<&Path>, reason: &str) -> bool {
    if !worker_sandbox_shadow(input, tool_name) {
        return false;
    }
    let Some(code) = crate::gates::codes_in(reason)
        .into_iter()
        .find(|code| SANDBOX_SHADOWED_GUARDS.contains(code))
    else {
        return false;
    };
    if let Some(root) = cas_root {
        let recorded = crate::store::open_event_store(root)
            .map_err(anyhow::Error::from)
            .and_then(|store| crate::gates::facts::record_shadowed(store.as_ref(), code, reason));
        if let Err(error) = recorded {
            tracing::warn!(%error, code, "could not record sandbox shadow fact");
        }
    }
    tracing::info!(code, "worker sandbox shadow: text guard would deny; OS sandbox enforces");
    true
}

/// Pre-tool guards that keep denying: the census KEEP rows. Every other guard
/// records a fact and warns, whatever its code family.
const BLOCKING_GUARDS: [&str; 42] = [
    "H-03", "H-04", "H-06", "H-09", "H-11", "H-12", "H-14", "H-16", "H-17", "H-22", "H-23",
    "H-28", "H-29", "H-31", "H-33", "H-52", "H-53", "H-54", "H-55", "H-56", "H-57", "G-19", "G-36",
    "G-59", "G-73", "G-92", "G-104", "G-111", "G-135", "G-136", "G-137", "G-138", "G-139",
    "G-140", "G-143", "G-144", "G-145", "G-154", "G-156", "G-165", "G-173", "G-179",
];

/// `Some(deny)` for a blocking refusal; a demoted guard records its fact, queues a
/// warning and returns `None` so the remaining guards still run.
fn refuse(input: &HookInput, cas_root: Option<&Path>, reason: String, warnings: &mut Vec<String>) -> Option<HookOutput> {
    let codes = crate::gates::codes_in(&reason);
    if codes.is_empty() || codes.iter().any(|code| BLOCKING_GUARDS.contains(code)) {
        return Some(HookOutput::with_pre_tool_permission("deny", &reason));
    }
    if let Some(root) = cas_root {
        record_demoted(Some(input), root, &reason);
    }
    let heading = reason.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
    warnings.push(format!("Warning only, the call proceeds: {heading} {}", codes.iter().map(|code| format!("[{code}]")).collect::<Vec<_>>().join(" ")));
    None
}

pub fn record_demoted(input: Option<&HookInput>, cas_root: &Path, reason: &str) {
    let codes = crate::gates::codes_in(reason);
    let actor = std::env::var("CAS_AGENT_NAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| input.map(current_agent_id))
        .unwrap_or_else(|| "unknown".into());
    let harness = cas_core::env_overlay::var("CAS_HOOK_HARNESS")
        .ok()
        .filter(|harness| !harness.trim().is_empty())
        .unwrap_or_else(|| format!("{:?}", crate::harness_policy::own_harness_from_env()))
        .to_lowercase();
    let task_id = input
        .and_then(|input| agent_active_tasks(&mut ToolHookStores::new(cas_root), input).into_iter().next())
        .map(|task| task.id);
    let recorded = crate::store::open_event_store(cas_root).map_err(anyhow::Error::from).and_then(|store| {
        crate::gates::facts::record_allowed(store.as_ref(), &codes, task_id.as_deref(), &actor, &harness, reason)
    });
    if let Err(error) = recorded {
        tracing::warn!(%error, ?codes, "could not record demoted guard fact");
    }
}

/// The Bash write targets H-33 judges: as the command spells them, and as the
/// workspace guard resolved them.
fn secret_write_targets(command: &str, cwd: &str) -> Vec<String> {
    let mut targets = bash_write_targets(command);
    targets.extend(shell_effects::resolved_writes(command, Path::new(cwd)).writes.into_iter().map(|(path, _)| path));
    targets
}

/// The native entry's fail-open answer when the hook cannot run with its stores: the guards
/// that need none, then the default secret-file patterns (R5).
pub fn pre_tool_without_stores(input: &HookInput) -> HookOutput {
    let output = handle_pre_tool_use(input, None).unwrap_or_else(|_| HookOutput::empty());
    if crate::gates::facts::hook_denial(&output).is_some() {
        return output;
    }
    let protection = crate::config::PreToolUseProtectionConfig::default();
    let shell_targets: Vec<String> = input
        .tool_input
        .as_ref()
        .and_then(|tool_input| tool_input.get("command").and_then(|command| command.as_str()))
        .filter(|_| input.tool_name.as_deref() == Some("Bash"))
        .map(|command| secret_write_targets(command, &input.cwd))
        .unwrap_or_default()
        .into_iter()
        .map(|target| Path::new(&input.cwd).join(target).to_string_lossy().into_owned())
        .collect();
    let file_path = input.tool_input.as_ref().and_then(|tool_input| tool_input.get("file_path")).and_then(|path| path.as_str());
    let secret = file_path.into_iter().chain(shell_targets.iter().map(String::as_str)).any(|path| {
        protection.files.iter().any(|pattern| path.ends_with(pattern.as_str()) || path.contains(&format!("/{pattern}")))
            || protection.patterns.iter().any(|pattern| path.ends_with(pattern.as_str()) || path.contains(pattern.as_str()))
    });
    if secret {
        return HookOutput::with_pre_tool_permission("deny", &crate::gates::tag("H-33", "Protected file: may contain secrets or credentials"));
    }
    output
}

// gate-audit[git_push_bypasses_required_hooks]: selector A detector result used to reject skipped hooks; never authorizes skipping them.
pub fn handle_pre_tool_use_inner(
    input: &HookInput,
    cas_root: Option<&Path>,
    turn_cwd: &Path,
) -> Result<HookOutput, MemError> {
    let mut accepted_override_codes = Vec::new();
    let mut warnings = Vec::new();
    let mut output = handle_pre_tool_use_checked(input, cas_root, turn_cwd, &mut accepted_override_codes, &mut warnings)?;
    for warning in &warnings {
        output.append_pre_tool_context(warning);
    }
    if crate::gates::facts::hook_denial(&output).is_none() {
        for code in accepted_override_codes {
            output.system_message = Some(crate::gates::override_tag(code, output.system_message.take().unwrap_or_default()));
        }
    }
    Ok(output)
}

// gate-audit[local_merge_push_override]: bypass H-23 Explicitly authorized env switch permits this local-merge push; later denials discard the accepted tag.
// gate-audit[git_push_bypasses_required_hooks]: selector Detects forbidden hook skips; does not authorize them.
fn handle_pre_tool_use_checked(
    input: &HookInput,
    cas_root: Option<&Path>,
    turn_cwd: &Path,
    accepted_override_codes: &mut Vec<&'static str>,
    warnings: &mut Vec<String>,
) -> Result<HookOutput, MemError> {
    let tool_name = match &input.tool_name {
        Some(name) => name.as_str(),
        None => return Ok(HookOutput::empty()),
    };

    // Run before factory auto-approval and the missing-root early return.
    // Slack transport is an operator policy for every session.
    // gate[H-06 pre-tool]: Slack transport (Violet only)
    if let Some(reason) =
        super::slack_transport::denial(tool_name, input.tool_input.as_ref(), cas_root)
    {
        return Ok(HookOutput::with_pre_tool_permission("deny", &crate::gates::tag("H-06", reason)));
    }
    // cas-f6ad (GH #1057): no deliverable share before its epic's
    // verification passes, for every harness and role.
    // gate[H-07 pre-tool]: Publication gate
    if let Some(reason) =
        super::publication_gate::denial_with_overrides(tool_name, input.tool_input.as_ref(), cas_root, accepted_override_codes)
    {
        // A post-release hold already carries its own gate code (G-120).
        let reason = if crate::gates::codes_in(&reason).is_empty() { crate::gates::tag("H-07", reason) } else { reason };
        if let Some(denial) = refuse(input, cas_root, reason, warnings) {
            return Ok(denial);
        }
    }

    // gate[H-08 pre-tool]: Browser test tier
    if let Some(reason) = super::browser_tier_guard::denial(input)
        && let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-08", reason), warnings)
    {
        return Ok(denial);
    }

    // gate[H-09 pre-tool]: Worker operator-credential store read
    // The credential gate refuses a shell command it cannot project. With a
    // Cassy root, the workspace contract below refuses one the shell-effects
    // recognizer cannot resolve, with that specific reason.
    let artifact_projection = (|| {
        if tool_name != "Bash" || !crate::harness_policy::is_factory_agent(input)
            || !crate::harness_policy::is_worker(input)
        {
            return None;
        }
        let root = cas_root?;
        let command = input.tool_input.as_ref()?.get("command")?.as_str()?;
        let projected = shell_effects::project_generated_artifact_preview(command, || {
            let config = Config::load(root).ok()?;
            Some(crate::config::resolved_factory_artifact_paths(root, config.factory().artifacts_root.as_deref()).project_root)
        })?;
        let mut projection = input.clone();
        projection.tool_input.as_mut()?.as_object_mut()?.insert("command".into(), projected.into());
        Some(projection)
    })();
    let path_input = artifact_projection.as_ref().unwrap_or(input);
    let workspace_refuses_unresolved = cas_root.is_some()
        && tool_name == "Bash"
        && crate::harness_policy::is_factory_agent(input)
        && path_input.tool_input.as_ref().and_then(|tool_input| tool_input.get("command"))
            .and_then(|command| command.as_str())
            .is_some_and(|command| shell_effects::collect(command, Path::new(&input.cwd)).is_err());
    if !workspace_refuses_unresolved
        && let Some(reason) =
            super::worker_denied_tools::credential_store_access_denial(path_input, tool_name)
    {
        return Ok(HookOutput::with_pre_tool_permission("deny", &crate::gates::tag("H-09", reason)));
    }

    // cas-d757 (GH #1219): operator-authenticated CLIs (vercel/neonctl) and their
    // MCP tools are the supervisor's. Workers only; before auto-approval and
    // the missing-root early return.
    // gate[H-10 pre-tool]: Worker-denied CLIs and MCP tools
    if let Some((production_rail, reason)) = super::worker_denied_tools::denial(input, tool_name, cas_root)
        && let Some(denial) = refuse(
            input,
            cas_root,
            if production_rail { crate::gates::tag("H-17", reason) } else { crate::gates::tag("H-10", reason) },
            warnings,
        )
    {
        return Ok(denial);
    }

    // cas-3147 (GH #1169): write roots and grants are operator-only. Every
    // harness tool call is an agent's, so the operator-only CLI is refused
    // here for every role, before any auto-approval or root early return.
    // gate[H-11 pre-tool]: Operator-only policy commands
    // gate[H-12 pre-tool]: Role env tampering
    if tool_name == "Bash"
        && let Some(reason) = input
            .tool_input
            .as_ref()
            .and_then(|tool_input| tool_input.get("command"))
            .and_then(|command| command.as_str())
            .and_then(|command| {
                operator_policy_command_denial(command)
                    .map(|reason| crate::gates::tag("H-11", reason))
                    .or_else(|| role_env_tampering_denial(command).map(|reason| crate::gates::tag("H-12", reason)))
            })
    {
        return Ok(HookOutput::with_pre_tool_permission("deny", &reason));
    }
    // cas-0d4f0: no agent writes a Cassy config file directly, for every role.
    // gate[H-14 pre-tool]: Cassy config file direct write
    if let Some(reason) = cas_config_file_write_denial(input).map(|reason| crate::gates::tag("H-14", reason)) {
        return Ok(HookOutput::with_pre_tool_permission("deny", &reason));
    }

    // cas-803f: a supervisor in a long foreground Bash call cannot hear the
    // operator; such calls run in the background or go to a worker.
    // gate[H-49 pre-tool]: Supervisor long foreground Bash
    if let Some(reason) = super::supervisor_foreground::denial(input)
        && let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-49", reason), warnings)
    {
        return Ok(denial);
    }

    // cas-5495: a `while pgrep -f` loop matches its own shell and never ends;
    // `cas wait` is the paved wait on a PID or a log marker.
    // gate[H-51 pre-tool]: Self-matching pgrep wait loop
    if let Some(reason) = super::wait_loop::warning(input)
        && let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-51", reason), warnings)
    {
        return Ok(denial);
    }

    // cas-2c0b8: a `gh` CI poll spends the shared quota on every pass; the
    // daemon's watcher answers a `ci_completed` reminder instead.
    // gate[H-58 pre-tool]: GitHub CI polling loop
    if let Some(reason) = super::wait_loop::gh_poll_warning(input)
        && let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-58", reason), warnings)
    {
        return Ok(denial);
    }

    // cas-1cc5c: a long remote run with no remote bound, or a stdin script that
    // spawns worker processes, leaves an orphan on the remote host.
    if let Some(reason) = remote_run::denial(input)
        && let Some(denial) = refuse(input, cas_root, reason, warnings)
    {
        return Ok(denial);
    }

    // cas-a047: no shell push or rerun into a branch red the same way twice.
    if tool_name == "Bash"
        && let Some(root) = cas_root
        && let Some(command) = input.tool_input.as_ref().and_then(|tool_input| tool_input.get("command")).and_then(|command| command.as_str())
        && let Some(reason) = crate::deterministic_red::shell_refusal(root, Path::new(&input.cwd), command)
        && let Some(denial) = refuse(input, cas_root, reason, warnings)
    {
        return Ok(denial);
    }

    let is_factory_agent = crate::harness_policy::is_factory_agent(input);

    // A worker or reviewer must not skip Git's pre-push hook: it enforces
    // parked delivery anchors and every fast-row check. Keep this above the
    // factory auto-approve path so it also runs when `cas_root` is unavailable.
    // gate[H-15 pre-tool]: Worker push hook bypass
    if is_factory_agent
        && !crate::harness_policy::is_supervisor(input)
        && tool_name == "Bash"
        && input
            .tool_input
            .as_ref()
            .and_then(|tool_input| tool_input.get("command"))
            .and_then(|command| command.as_str())
            .is_some_and(git_push_bypasses_required_hooks)
        && let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-15", "🚫 WORKER PUSH POLICY: `--no-verify`, Git config environment overrides, and `core.hooksPath` overrides can skip required factory push checks. `-n` is a dry-run and still runs the pre-push hook; worker pushes must use a plain `git push`. If an exception is needed, ask the supervisor to run the supervisor-approved push."), warnings)
    {
        return Ok(denial);
    }

    // ========================================================================
    // FACTORY PROCESS SIGNAL GUARD (cas-a290)
    // ========================================================================
    // Native subagents inherit their parent's role. Pattern signals must be
    // refused for every factory role before Bash auto-approval, including a
    // supervisor's subagent: full argv can contain another worker's task text.
    // gate[H-16 pre-tool]: Factory process signal guard
    if is_factory_agent && tool_name == "Bash"
        && input.tool_input.as_ref()
            .and_then(|tool_input| tool_input.get("command"))
            .and_then(|command| command.as_str())
            .is_some_and(worker_command_pattern_kill)
    {
        return Ok(HookOutput::with_pre_tool_permission(
            "deny",
            &crate::gates::tag("H-16", "FACTORY PROCESS SIGNAL: pattern-based kills can terminate another worker's processes on this shared host. Kill by the PID you started: capture $! or use your own PID file, then run `kill <pid>` (or `kill -0 <pid>` to inspect it)."),
        ));
    }

    // ========================================================================
    // WORKER COMMAND-SCOPE GUARDS (cas-eb39, cas-852a0)
    //
    // A mutating `cargo fmt` selects Cargo targets rather than source paths,
    // and direct rustfmt follows child modules unless skip_children is set.
    // In a workspace that is not fmt-clean, either shape spills unrelated
    // changes. Workers use scoped format commands, and compile and test Rust
    // only through the capped `cas factory worker-check` runner, which holds
    // the builder cap and host-pressure admission; raw cargo is refused
    // (cas-b538, cas-23114).
    // Hoist this before the cas_root early return and factory Bash auto-allow so
    // an unscoped run always gets the loud, actionable refusal.
    // ========================================================================
    if is_factory_agent && crate::harness_policy::is_worker(input) && tool_name == "Bash" {
        let command = input
            .tool_input
            .as_ref()
            .and_then(|tool_input| tool_input.get("command"))
            .and_then(|command| command.as_str());
        // gate[H-05 pre-tool]: Unscoped worker format run
        if command.is_some_and(worker_command_runs_dangerous_formatter)
            && let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-05", "🚫 UNSCOPED WORKER FORMAT RUN: this repository is not workspace-rustfmt-clean, and rustfmt follows child modules by default. Either command can rewrite hundreds of unrelated files.\n\n\
                 Use a non-mutating check:\n  \
                 `cargo fmt --all -- --check`\n  \
                 `rustfmt --edition 2024 --check --config skip_children=true <task-files>`\n\n\
                 To format task files, make recursion explicit:\n  \
                 `rustfmt --edition 2024 --config skip_children=true <task-files>`\n\n\
                 A workspace normalization requires separate operator approval and must not be run from a worker."), warnings)
        {
            return Ok(denial);
        }
        // gate[H-03 pre-tool]: NO RAW WORKER CARGO
        // The capped runner is a `cas` invocation, so it never matches here.
        if let Some(what) = command.and_then(|command| worker_command_rust_build(command, Path::new(&input.cwd))) {
            // A binary is not a worker build: the daemon builds one at an exact SHA.
            let candidate = if matches!(what.as_str(), "cargo build" | "cargo b" | "cargo install" | "cargo run" | "cargo r") {
                " For a Cassy binary of your commit (`cas update --sync`, QA or proof) call \
                 `factory action=candidate_request task_id=<your-task> revision=<full-sha>`; \
                 the factory daemon builds it and messages you the path."
            } else {
                ""
            };
            return Ok(HookOutput::with_pre_tool_permission(
                "deny",
                &crate::gates::tag("H-03", format!(
                    "🚫 NO RAW WORKER CARGO: `{what}`.{candidate} {rule} (cas-4cbb)",
                    rule = cas_types::tool_contract::WORKER_TEST_RULE,
                )),
            ));
        }
    }

    // cas-d95c: a task-verifier subagent's Rust build runs on the shared host
    // like a worker's. Plain Cargo there bypassed the builder cap and PSI
    // admission; send it to the counted verifier lane at the bound head.
    // gate[H-04 pre-tool]: Verifier Rust build
    if tool_name == "Bash"
        && input.agent_type.as_deref() == Some("task-verifier")
        && let Some(what) = input
            .tool_input
            .as_ref()
            .and_then(|tool_input| tool_input.get("command"))
            .and_then(|command| command.as_str())
            .and_then(|command| worker_command_rust_build(command, Path::new(&input.cwd)))
    {
        return Ok(HookOutput::with_pre_tool_permission("deny", &crate::gates::tag("H-04", verifier_rust_build_denial(&what, cas_root))));
    }

    // ========================================================================
    // WORKER NEON PRODUCTION WRITE GUARD (cas-d8fc, GH #907)
    //
    // A worker's Neon run_sql / run_sql_transaction that carries a write and
    // resolves to production (no branchId, or the recorded production branch)
    // is denied with the branch it resolved to. Reads and writes to other
    // branches pass. Hoisted with the other root-independent worker guards so
    // a missing Cassy root cannot skip it.
    // ========================================================================
    // gate[H-17 pre-tool]: Neon production write
    if is_factory_agent && crate::harness_policy::is_worker(input) {
        let mut roots = vec![std::path::PathBuf::from(&input.cwd)];
        if let Some(parent) = cas_root.and_then(Path::parent) {
            roots.push(parent.to_path_buf());
        }
        if let Some(reason) = super::neon_sql_guard::neon_production_write_denial(
            tool_name,
            input.tool_input.as_ref(),
            &roots,
        ) {
            return Ok(HookOutput::with_pre_tool_permission("deny", &crate::gates::tag("H-17", reason)));
        }
    }

    // ========================================================================
    // SUPERVISOR DISCIPLINE: Block Agent(isolation="worktree") for supervisors
    //
    // Supervisors must spawn workers via `mcp__cas__factory spawn_workers`
    // so worktrees are factory-tracked and garbage-collected. Raw `Agent` calls
    // with `isolation: "worktree"` create worktrees Claude Code cleans up only
    // on process exit — which leaks across Petrastella repos when the session
    // is long-lived (see EPIC cas-7c88 / project_factory_worktree_leak).
    //
    // Non-isolation Agent calls (Explore, code-review personas, task-verifier)
    // stay allowed — they're load-bearing for correctness verification.
    //
    // Placed before the cas_root check so the gate fires even if Cassy isn't
    // initialized in the supervisor's cwd (belt-and-suspenders; should never
    // happen in factory mode).
    // ========================================================================
    if tool_name == "Agent" && crate::harness_policy::is_supervisor(input) {
        let tool_input = input.tool_input.as_ref();
        let isolation = tool_input.and_then(|ti| ti.get("isolation").and_then(|v| v.as_str()));
        let subagent_type =
            tool_input.and_then(|ti| ti.get("subagent_type").and_then(|v| v.as_str()));
        // Task-verifier is exempt: supervisors legitimately spawn it to resolve
        // a task-scoped verification dispatch.
        let is_verifier_exempt = subagent_type == Some("task-verifier");
        // gate[H-18 pre-tool]: Supervisor Agent(isolation=worktree)
        if isolation == Some("worktree") && !is_verifier_exempt {
            // EPIC cas-8888 (cas-fd9f): own_tool_prefix() — this reminder
            // tells the supervisor what IT can call, so it needs the
            // supervisor's own tool prefix, not a hardcoded mcp__cas__.
            let prefix = crate::harness_policy::own_tool_prefix();
            if let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-18", format!(
                "🚫 Supervisors must not spawn isolated-worktree subagents.\n\
                Use {prefix}factory action=spawn_workers — factory-managed worktrees get cleaned up; Agent(isolation=\"worktree\") ones leak.\n\
                If you genuinely need a throwaway subagent, drop `isolation` or run as a worker via `cas factory`."
            )), warnings) {
                return Ok(denial);
            }
        }
    }

    // cas-9fe8: root-independent Agent/Task gates, before any auto-approval.
    if let Some(reason) = role_tool_gates::worker_verifier_spawn_denial(input, tool_name)
        .or_else(|| role_tool_gates::maintenance_job_spawn_denial(tool_name))
        && let Some(denial) = refuse(input, cas_root, reason, warnings)
    {
        return Ok(denial);
    }

    // Launch argv excludes factory questions and supervisor native messages.
    // Workers may use native messaging only to their own recorded child IDs.
    // gate[H-21 pre-tool]: SendMessage, worker
    if is_factory_agent
        && tool_name == "SendMessage"
        && crate::harness_policy::is_worker(input)
        && !owns_native_message_target(input, cas_root)
        && let Some(denial) = refuse(input, cas_root, factory_worker_send_message_denial(), warnings)
    {
        return Ok(denial);
    }

    // ========================================================================
    // WORKER COMMIT GUARD — HOISTED ABOVE cas_root check (cas-bea2, LAYER 1)
    //
    // Must run before the hoisted FACTORY_AUTO_APPROVE block below. That
    // block returns "allow" for all Bash tool calls when cas_root=None,
    // which would bypass this guard. Placing it here ensures it fires on
    // both the cas_root=None and cas_root=Some paths.
    //
    // Intercepts `git commit` / `git merge` / `git push` from ALL factory workers
    // (CAS_AGENT_ROLE=worker && CAS_FACTORY_MODE set), whether or not
    // they have an isolated worktree (CAS_CLONE_PATH). Non-factory roles
    // fall through silently. This prevents standalone-task workers that
    // lack a CAS_CLONE_PATH from committing directly to main/master/staging
    // in the shared primary checkout (cas-ba04).
    // ========================================================================
    {
        let is_factory_worker_guard = crate::harness_policy::is_worker_from_env()
            && std::env::var("CAS_FACTORY_MODE").is_ok();
        if is_factory_worker_guard && tool_name == "Bash" {
            let command = input
                .tool_input
                .as_ref()
                .and_then(|ti| ti.get("command").and_then(|v| v.as_str()));
            if let Some(cmd) = command {
                // cas-6db4: judge the push by the delivery mode of the task
                // the worker is delivering, the same field the close gate
                // reads. The session-wide mode (set by any spawn with
                // delivery_mode) only decides for a worker with no task in
                // progress; otherwise a push_branch task in a local_merge
                // session could neither push nor pass its close's merge check.
                // gate[H-23 pre-tool]: Local-merge push deny
                if looks_like_git_push_to_origin(cmd)
                    && effective_worker_delivery_mode(
                        worker_delivery_mode(),
                        &cas_root
                            .map(|root| {
                                let mut stores = ToolHookStores::new(root);
                                worker_active_task_delivery_modes(&mut stores, input)
                            })
                            .unwrap_or_default(),
                    ) == cas_types::DeliveryMode::LocalMerge
                {
                    if local_merge_push_override() {
                        accepted_override_codes.push("H-23");
                    } else {
                    return Ok(HookOutput::with_pre_tool_permission(
                        "deny",
                        &crate::gates::tag("H-23", "🚫 LOCAL-MERGE DELIVERY: git push origin is disabled for this factory session. Commit locally; the supervisor merges your local factory branch. Set CAS_FACTORY_LOCAL_MERGE_PUSH_OVERRIDE=1 only when explicitly authorized by the supervisor."),
                    ));
                }
                }
                // gate[H-22 pre-tool]: Worker commit guard / git scope (layer 1)
                if looks_like_git_write_op(cmd) {
                    // `CAS_CLONE_PATH` is the bootstrap value, but SessionStart
                    // persists the authoritative checkout binding in the agent
                    // row. Resolve it when the hook has a Cassy root so a
                    // worker whose environment was refreshed (or whose hook
                    // process inherited only CAS_ROOT) cannot turn the shared
                    // primary checkout into an apparently unbound target.
                    let registered_worktree = cas_root.and_then(|root| {
                        let mut stores = ToolHookStores::new(root);
                        registered_factory_worktree_root(&mut stores, input)
                    });
                    if let Some((target, deny_msg)) =
                        worker_git_scope_violation_for_command_with_worktree(
                            &input.cwd,
                            cmd,
                            registered_worktree.as_deref(),
                        )
                    {
                        if let Some(root) = cas_root {
                            log_factory_git_scope_rejection(root, input, &target, cmd);
                        }
                        let reason = crate::gates::tag("H-22", deny_msg);
                        if !shadowed_by_sandbox(input, tool_name, cas_root, &reason) {
                            return Ok(HookOutput::with_pre_tool_permission("deny", &reason));
                        }
                    }
                }
            }
        }
    }

    // cas-2ee2 (GH #1023): a pull request merged on GitHub skips both Cassy
    // merge paths, and any agent holding a `gh` token can do it, so the raw
    // GitHub merge check (PR head CI, production receipt) applies to every role.
    // gate[H-25 pre-tool]: GitHub raw merge (PR CI and production receipt)
    if tool_name == "Bash"
        && let Some(root) = cas_root
        && let Some(cmd) = input
            .tool_input
            .as_ref()
            .and_then(|ti| ti.get("command").and_then(|v| v.as_str()))
        && let Some(refusal) =
            crate::qa_pass::github_merge_refusal(root, std::path::Path::new(&input.cwd), cmd)
        && let Some(denial) = refuse(input, Some(root), crate::gates::tag("H-25", refusal), warnings)
    {
        return Ok(denial);
    }

    // cas-bddf9: a supervisor's raw PR merge waits on its own unanswered ask
    // to a peer about that PR, unless the ask is visibly overridden.
    // gate[H-26 pre-tool]: Peer-ask merge hold
    if tool_name == "Bash"
        && crate::harness_policy::is_supervisor(input)
        && let Some(root) = cas_root
        && let Some(cmd) = input
            .tool_input
            .as_ref()
            .and_then(|ti| ti.get("command").and_then(|v| v.as_str()))
        && let Some(refusal) = crate::peer_ask_gate::github_merge_refusal_with_overrides(
            root,
            std::path::Path::new(&input.cwd),
            cmd,
            &crate::handlers::handlers_state::current_agent_id(input),
            &std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "supervisor".into()),
            std::env::var("CAS_FACTORY_SESSION").ok().as_deref(),
            accepted_override_codes,
        )
        && let Some(denial) = refuse(input, Some(root), crate::gates::tag("H-26", refusal), warnings)
    {
        return Ok(denial);
    }

    // cas-fee3: an epic PR opens as a draft so every merge into the epic does
    // not rerun its full CI; the release PR is the one gate.
    // gate[H-27 pre-tool]: Epic PR draft
    if tool_name == "Bash"
        && let Some(cmd) = input
            .tool_input
            .as_ref()
            .and_then(|ti| ti.get("command").and_then(|v| v.as_str()))
        && let Some(refusal) = crate::ci_waste::epic_pr_draft_refusal(cmd, || {
            crate::bounded_process::Command::new("git")
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .current_dir(&input.cwd)
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        })
        && let Some(denial) = refuse(input, cas_root, crate::gates::tag("H-27", refusal), warnings)
    {
        return Ok(denial);
    }

    // ========================================================================
    // FACTORY WORKSPACE CONTRACT — ROOT-INDEPENDENT FALLBACK
    //
    // Filesystem auto-approval must remain available when Cassy cannot resolve
    // a root for the hook invocation, but it must not bypass the workspace
    // contract. The normal guard below can read the registered checkout and
    // configured roots from Cassy's stores; this fallback uses the bootstrap
    // `CAS_CLONE_PATH` binding without granting a shared artifact base, so an isolated
    // worker cannot write into the primary checkout on the cas_root=None path.
    // ========================================================================
    // gate[H-28 pre-tool]: Workspace contract, root-less fallback
    if cas_root.is_none() && is_factory_agent {
        let worktree_root = std::env::var_os("CAS_CLONE_PATH")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| turn_cwd.to_path_buf());
        // Without a store identity, sanction only the bound worktree and
        // harness scratchpad. An unbound root comes from the turn cwd, never
        // the supplied execution workdir; neither may widen the artifact root.
        let artifacts_root = Some(worktree_root.display().to_string());
        if let Some(violation) = factory_write_violation(
            input,
            &artifacts_root,
            None,
            crate::harness_policy::is_supervisor(input),
            Some(&worktree_root),
        ) {
            let reason = crate::gates::tag("H-28", factory_workspace_contract_denial(
                input,
                &violation,
                artifacts_root.as_deref(),
                None,
                Some(&worktree_root),
            ));
            if !shadowed_by_sandbox(input, tool_name, None, &reason) {
                return Ok(HookOutput::with_pre_tool_permission("deny", &reason));
            }
        }
    }

    // ========================================================================
    // FACTORY AUTO-APPROVE — HOISTED ABOVE cas_root check (cas-7f33)
    //
    // The factory filesystem auto-approve also runs below, AFTER all
    // protection gates, for the cas_root=Some case. But that path is
    // unreachable when `cas_root` is `None` because of the early return
    // immediately following this block. Since `is_factory_agent` derives
    // from the hook's role snapshot with an env fallback (no store access
    // required), we fire the allow here to rescue the cas_root=None case — the
    // scenario the user hit in the BUG-factory-write-permission-deadlock
    // report where a supervisor session runs the hook without a Cassy root
    // resolved at dispatch time.
    //
    // Invariant preservation: protection gates (.env deny, credential
    // patterns) live inside the `cas_root=Some` section below. When
    // `cas_root` is `None` those gates cannot run anyway (they read
    // config via `stores.config()`), so hoisting here does not widen the
    // surface on any path where the guard previously applied. When
    // `cas_root` is `Some`, this block is a no-op — we fall through to
    // the normal flow where the post-protection auto-approve still fires.
    // ========================================================================
    if cas_root.is_none() && is_factory_agent && FACTORY_AUTO_APPROVE_TOOLS.contains(&tool_name) {
        return Ok(HookOutput::with_pre_tool_permission(
            "allow",
            &format!(
                "Factory agent auto-approve ({tool_name}) — bypasses Claude Code team-mode leader-escalation deadlock (UG9 bug); cas_root=None path"
            ),
        ));
    }

    // Check if Cassy is initialized
    let cas_root = match cas_root {
        Some(root) => root,
        None => return Ok(HookOutput::empty()),
    };

    // Create shared store cache — all store accesses below go through this
    // instead of calling open_*() directly, reducing ~11 SQLite connections to ~3-4.
    let mut stores = ToolHookStores::new(cas_root);

    // cas-9fe8: a Cassy project tracks work in Cassy tasks, and its supervisor
    // delegates source edits.
    if let Some(reason) = role_tool_gates::builtin_tracker_denial(tool_name)
        .or_else(|| role_tool_gates::supervisor_source_edit_denial(input, cas_root))
        && let Some(denial) = refuse(input, Some(cas_root), reason, warnings)
    {
        return Ok(denial);
    }

    // Durable workspace contract (GH #196, GH #528). Factory file creation is
    // intentionally narrow: the checked-out worktree, a configured durable
    // artifacts root, an optional configured scratch root, and the
    // harness-provided scratchpad are sanctioned.
    // Supervisors may also write the harness's per-project file-memory tree;
    // workers remain restricted to the original roots.
    // A scratchpad may itself be under /tmp, but it is explicitly ephemeral
    // and is rejected later if cited as close evidence.
    // Read has no workspace write targets. Its read-specific guards still
    // run on their original paths.
    if is_factory_agent && tool_name != "Read" {
        // `input.cwd` is the tool's current directory, not the worker's
        // registered checkout. Claude can report a nested cwd (and it may
        // change during a long session), so resolve the durable binding from
        // the current agent row on every hook invocation. The environment is
        // the bootstrap fallback until SessionStart has registered the row.
        // A supplied execution workdir resolves targets, but cannot widen an
        // unbound agent's roots beyond the original turn directory.
        let worktree_root = registered_factory_worktree_root(&mut stores, input)
            .unwrap_or_else(|| turn_cwd.to_path_buf());
        let (artifacts_root, scratch_root) = {
            let config = stores.config();
            let factory = config.factory();
            (
                factory.artifacts_root.clone(),
                config
                    .staging
                    .as_ref()
                    .and_then(|staging| staging.scratch_root.clone()),
            )
        };
        let artifact_paths = crate::config::resolved_factory_artifact_paths(
            cas_root, artifacts_root.as_deref(),
        );
        let mut artifacts_root = Some(artifact_paths.project_root.display().to_string());
        if artifacts_root.as_deref().is_some_and(|root| {
            std::fs::symlink_metadata(root).is_ok_and(|metadata| metadata.file_type().is_symlink())
        }) {
            // An aliased namespace must not authorize writes to its target.
            // Leave worktree operations and historical reads available.
            artifacts_root = Some(worktree_root.display().to_string());
        }
        // cas-3147 (GH #1169): operator write roots and task grants.
        let is_supervisor = crate::harness_policy::is_supervisor(input);
        let (write_policy, write_task_ids) =
            operator_write_policy_for(cas_root, &mut stores, input, is_supervisor);
        // gate[H-29 pre-tool]: Factory workspace contract / write roots
        match factory_write_decision(
            path_input,
            &artifacts_root,
            scratch_root.as_deref(),
            is_supervisor,
            Some(&worktree_root),
            &write_policy,
            &write_task_ids,
        ) {
            FactoryWriteDecision::Allowed => {}
            FactoryWriteDecision::AllowedByRoot(uses) => {
                log_write_root_uses(cas_root, input, &uses);
            }
            FactoryWriteDecision::Denied(violation) => {
                log_factory_workspace_rejection(cas_root, input, &violation);
                let mut reason = factory_workspace_contract_denial_with_roots(
                    input,
                    &violation,
                    artifacts_root.as_deref(),
                    scratch_root.as_deref(),
                    Some(&worktree_root),
                    &write_policy,
                    &write_task_ids,
                );
                if tool_name == "Bash"
                    && matches!(violation.matched_rule, "unresolved shell variable" | "an unresolved shell write target")
                    && let Some(assignment) = literal_task_artifact_assignment(&mut stores, input, &artifact_paths)
                {
                    let retry = format!(
                        " Use `{assignment}` and write under `\"$ARTIFACT_DIR\"`."
                    );
                    if reason.len() + retry.len() + " [H-29]".len() <= 1000 {
                        reason.push_str(&retry);
                    }
                }
                // cas-6eef: the refusal stays two lines, so the code rides the second.
                let reason = crate::gates::tag("H-29", reason).replacen("\n\n[H-29]", " [H-29]", 1);
                if !shadowed_by_sandbox(input, tool_name, Some(cas_root), &reason) {
                    return Ok(HookOutput::with_pre_tool_permission("deny", &reason));
                }
            }
        }
    }

    // Compute current agent's task IDs (via leases) once for all jail checks.
    // This prevents cross-agent jail contamination where Agent A's pending tasks
    // block Agent B in a different session.
    let current_agent_id = current_agent_id(input);
    let agent_task_ids: std::collections::HashSet<String> = stores
        .agents()
        .and_then(|store| store.list_agent_leases(&current_agent_id).ok())
        .map(|leases| leases.into_iter().map(|l| l.task_id).collect())
        .unwrap_or_default();

    // ========================================================================
    // FACTORY MODE: clean up stranded legacy native SendMessage copies
    //
    // New messages use the dedicated coordination command. Keep this
    // housekeeping for inert copies left by older auto-routing hooks.
    // ========================================================================
    // `is_factory_agent` already computed above for the hoisted
    // cas_root=None auto-approve check (cas-7f33).
    if is_factory_agent {
        // cas-7aa2 (GH #176): the auto-route below returns `allow`, so the
        // harness's native SendMessage runs too and writes a second copy into
        // THIS process's config-dir teams tree. When that tree is not the one
        // the factory daemon delivers into (a worker spawned with an explicit
        // `config_dir`), the copy is a dead letter that nothing consumes and
        // retention never prunes. Sweep it inert here rather than in the
        // auto-route itself: the native write happens AFTER the hook returns,
        // so the only seam that can see it is a LATER hook invocation. This
        // event fires on every intercepted tool call, so the stray is
        // neutralised within a call or two of being written. Cheap: two stat()
        // calls in the overwhelmingly common same-tree case, and a no-op
        // whenever `config.json` says this IS the factory's tree.
        reap_stranded_native_send_message_copies();
    }

    // ========================================================================
    // WORKTREE MERGE JAIL: Block all tools except the worktree merge when pending
    //
    // When a task has pending_worktree_merge=true, block all tools except:
    // 1. `factory action=worktree_merge` (any harness prefix), or a
    //    Task/Agent spawn of a project-defined `worktree-merger` agent —
    //    either unjails by clearing pending_worktree_merge.
    //
    // The unjail happens in PreToolUse when one of those calls is detected.
    //
    // NOTE: This entire system is EXPERIMENTAL and only active when worktrees.enabled=true
    //
    // Only jail the agent that owns the tasks (via leases), not all agents.
    // ========================================================================
    let worktrees_enabled = stores.config().worktrees_enabled();

    // Factory workers manage their own worktrees — skip Cassy worktree enforcement
    // to avoid conflicting redirects (factory uses per-worker worktrees, Cassy uses per-epic)
    let is_factory_worker_for_wt = crate::harness_policy::is_worker_from_env();

    if worktrees_enabled && !is_factory_worker_for_wt {
        if let Some(task_store) = stores.tasks().cloned() {
            if let Ok(tasks) = task_store.list_pending_worktree_merge() {
                // Only consider tasks the current agent owns (reuses agent_task_ids from above)
                let pending_merge_tasks: Vec<_> = tasks
                    .iter()
                    .filter(|t| {
                        agent_task_ids.contains(&t.id)
                            // cas-7f48: by id only; a name match would jail more agents.
                            || cas_types::task_assignee_matches(t.assignee.as_deref(), &current_agent_id, "")
                    })
                    .collect();

                // gate[H-30 pre-tool]: Worktree merge jail
                if !pending_merge_tasks.is_empty() {
                    // cas-dc1b (M38): the sanctioned exit is the Cassy
                    // `factory action=worktree_merge` call under any
                    // harness prefix. No `worktree-merger` agent ships, so
                    // the legacy Task/Agent spawn is only honoured for
                    // projects that define one themselves.
                    let tool_input_str = |key: &str| {
                        input
                            .tool_input
                            .as_ref()
                            .and_then(|ti| ti.get(key).and_then(|v| v.as_str()))
                    };
                    let is_worktree_merger = ((tool_name == "Task" || tool_name == "Agent")
                        && tool_input_str("subagent_type") == Some("worktree-merger"))
                        || ((tool_name.ends_with("factory")
                            || tool_name.ends_with("coordination"))
                            && tool_input_str("action") == Some("worktree_merge"));

                    if is_worktree_merger {
                        // Clear jail - worktree-merger agent will handle the merge
                        let task_ids: Vec<_> =
                            pending_merge_tasks.iter().map(|t| t.id.as_str()).collect();
                        for task in &pending_merge_tasks {
                            let mut task_to_update = (*task).clone();
                            task_to_update.pending_worktree_merge = false;
                            task_to_update.updated_at = chrono::Utc::now();
                            let _ = task_store.update(&task_to_update);
                        }
                        eprintln!(
                            "cas: Unjailing for worktree-merger (tasks: {})",
                            task_ids.join(", ")
                        );
                    } else {
                        let task_ids: Vec<_> =
                            pending_merge_tasks.iter().map(|t| t.id.as_str()).collect();
                        let task_list = task_ids.join(", ");

                        if let Some(denial) = refuse(input, Some(cas_root), crate::gates::tag("H-30", format!(
                                "🔒 WORKTREE MERGE JAIL: Task(s) {task_list} require worktree merge before you can continue.\n\n\
                            Merge and clean up each task's worktree with \
                            `{prefix}factory action=worktree_merge id=<worktree branch> task_id=<task-id> cleanup=true` \
                            (the close rejection names the branch). That call is allowed through the jail and releases it; \
                            then retry `{prefix}task action=close id=<task-id>`.",
                                prefix = crate::harness_policy::own_tool_prefix()
                            )), warnings) {
                            return Ok(denial);
                        }
                    }
                }
            }
        }

        // ========================================================================
        // WORKTREE PATH ENFORCEMENT: Redirect file ops to worktree when applicable
        //
        // When an agent is working on a task that belongs to an epic with a worktree,
        // block file operations in the main repo and redirect to the worktree.
        // This ensures isolation between concurrent agents working on different epics.
        // ========================================================================
        let file_tools = ["Read", "Write", "Edit", "Glob", "Grep", "Bash"];
        // gate[H-31 pre-tool]: Worktree redirect
        if file_tools.iter().any(|t| tool_name.eq_ignore_ascii_case(t)) {
            // Get file path from tool input
            let tool_file_path = input.tool_input.as_ref().and_then(|ti| {
                ti.get("file_path")
                    .or_else(|| ti.get("path"))
                    .and_then(|v| v.as_str())
            });

            if let Some(file_path) = tool_file_path {
                // Check if agent has tasks in epics with worktrees
                if let Some(agent_store) = stores.agents().cloned() {
                    if let Some(task_store) = stores.tasks().cloned() {
                        if let Ok(leases) = agent_store.list_agent_leases(&current_agent_id) {
                            for lease in &leases {
                                if let Ok(task) = task_store.get(&lease.task_id) {
                                    // Check if this task belongs to an epic with a worktree
                                    if let Ok(deps) = task_store.get_dependencies(&task.id) {
                                        for dep in &deps {
                                            if dep.dep_type == DependencyType::ParentChild {
                                                if let Ok(parent) = task_store.get(&dep.to_id) {
                                                    if parent.task_type == TaskType::Epic {
                                                        if let Some(ref worktree_id) =
                                                            parent.worktree_id
                                                        {
                                                            // Epic has a worktree - check if file is in main repo
                                                            if let Some(wt_store) =
                                                                stores.worktrees().cloned()
                                                            {
                                                                if let Ok(worktree) =
                                                                    wt_store.get(worktree_id)
                                                                {
                                                                    let worktree_path = worktree
                                                                        .path
                                                                        .to_string_lossy();
                                                                    let main_repo =
                                                                        input.cwd.clone();

                                                                    // If file is in main repo but NOT in worktree, block
                                                                    let file_in_main = file_path
                                                                        .starts_with(&main_repo);
                                                                    let file_in_worktree =
                                                                        file_path.starts_with(
                                                                            worktree_path.as_ref(),
                                                                        );

                                                                    if file_in_main
                                                                        && !file_in_worktree
                                                                    {
                                                                        // Calculate the equivalent path in worktree
                                                                        let relative_path =
                                                                            file_path
                                                                                .strip_prefix(
                                                                                    &main_repo,
                                                                                )
                                                                                .unwrap_or(
                                                                                    file_path,
                                                                                )
                                                                                .trim_start_matches(
                                                                                    '/',
                                                                                );
                                                                        let suggested_path = format!(
                                                                            "{worktree_path}/{relative_path}"
                                                                        );

                                                                        return Ok(HookOutput::with_pre_tool_permission(
                                                                        "deny",
                                                                        &crate::gates::tag("H-31", format!(
                                                                            "🌳 WORKTREE REDIRECT: You're working on epic [{}] \"{}\" which has a dedicated worktree.\n\n\
                                                                            ❌ Blocked: {}\n\
                                                                            ✅ Use instead: {}\n\n\
                                                                            All file operations for this epic should happen in the worktree directory:\n\
                                                                            📁 {}",
                                                                            parent.id,
                                                                            parent.title,
                                                                            file_path,
                                                                            suggested_path,
                                                                            worktree_path
                                                                        )),
                                                                    ));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // ========================================================================
                // WORKTREE LEASE CHECK: Warn if accessing a worktree locked by another agent
                //
                // If the file path is in a worktree directory and another agent holds
                // the lease, warn the user (coordination-level, not blocking)
                // ========================================================================
                if let Some(wt_store) = stores.worktrees().cloned() {
                    if let Some(agent_store) = stores.agents().cloned() {
                        // Get all active worktrees and check if file is in any of them
                        if let Ok(worktrees) = wt_store.list_active() {
                            for worktree in worktrees {
                                let worktree_path_str = worktree.path.to_string_lossy();
                                if file_path.starts_with(worktree_path_str.as_ref()) {
                                    // File is in this worktree - check the lease
                                    if let Ok(Some(lease)) =
                                        agent_store.get_worktree_lease(&worktree.id)
                                    {
                                        if lease.agent_id != current_agent_id && lease.is_valid() {
                                            // Another agent holds the lease - warn but don't block
                                            eprintln!(
                                                "⚠️  WORKTREE LEASE: {} is locked by agent {} (expires in {}s)",
                                                worktree.path.display(),
                                                lease.agent_id,
                                                lease.remaining_secs()
                                            );
                                        }
                                    }
                                    break; // Found the worktree, no need to check others
                                }
                            }
                        }
                    }
                }
            }
        }
    } // End of worktrees_enabled block

    // cas-9fe8: a worker edits files only while a task of its own is started.
    if let Some(reason) = role_tool_gates::worker_edit_before_start_denial(&mut stores, input)
        && let Some(denial) = refuse(input, Some(cas_root), reason, warnings)
    {
        return Ok(denial);
    }

    // Get file path from tool input (if applicable)
    let file_path = input
        .tool_input
        .as_ref()
        .and_then(|ti| ti.get("file_path").and_then(|v| v.as_str()));

    for rule in stores.rules()?.list_proven_for_auto_approval(tool_name)? {
        // If rule has path patterns, check if the file matches
        if let Some(path) = file_path {
            if rule.matches_auto_approve_path(path) {
                eprintln!(
                    "cas: PreToolUse auto-approved {} on {} via rule {}",
                    tool_name, path, &rule.id
                );
                return Ok(HookOutput::with_pre_tool_permission(
                    "allow",
                    &format!("Auto-approved by rule {}: {}", rule.id, rule.preview(50)),
                ));
            }
        } else {
            // No file path - auto-approve if tool is in safe list and rule allows it
            if Rule::SAFE_AUTO_APPROVE_TOOLS
                .iter()
                .any(|t| t.eq_ignore_ascii_case(tool_name))
            {
                eprintln!(
                    "cas: PreToolUse auto-approved {} (safe tool) via rule {}",
                    tool_name, &rule.id
                );
                return Ok(HookOutput::with_pre_tool_permission(
                    "allow",
                    &format!("Auto-approved safe tool by rule {}", rule.id),
                ));
            }
        }
    }

    // Check for protected paths that should be blocked (configurable)
    let protection = &stores.config().hooks().pre_tool_use.protection;
    // gate[H-33 pre-tool]: Protection files/patterns (.env, keys)
    if protection.enabled {
        // Operator Neon/Vercel store reads belong to supervisors and plain
        // sessions. Workers were refused before auto-approval above; writes
        // and unrelated credential files retain the generic protection.
        let operator_store_read = matches!(tool_name, "Read" | "Grep" | "Glob" | "NotebookRead")
            && (!is_factory_agent || crate::harness_policy::is_supervisor(input))
            && file_path.is_some_and(|path| {
                // Check the protected operand itself, not any other path field.
                let path_input = HookInput {
                    tool_input: Some(serde_json::json!({"file_path": path})),
                    ..input.clone()
                };
                super::operator_credentials::references_store(&path_input, tool_name)
            });
        // Bash has no file_path. Reuse the structural destination recognizer
        // from workspace containment; credential reads and quoted command text
        // do not name write targets. Resolve relative destinations as a direct
        // Write would name them, including .env.local / .env.example paths.
        let shell_targets: Vec<String> = if tool_name == "Bash" {
            input
                .tool_input
                .as_ref()
                .and_then(|ti| ti.get("command").and_then(|v| v.as_str()))
                .map(|command| secret_write_targets(command, &input.cwd))
                .unwrap_or_default()
                .into_iter()
                .map(|target| {
                    Path::new(&input.cwd)
                        .join(target)
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        } else {
            Vec::new()
        };
        for path in file_path
            .into_iter()
            .chain(shell_targets.iter().map(String::as_str))
        {
            let exact_granted = has_env_exact_edit_grant(cas_root, &mut stores, input, path);
            // Block access to protected files (e.g., .env files)
            for pattern in &protection.files {
                if pattern == ".env" && exact_granted {
                    continue;
                }
                if path.ends_with(pattern) || path.contains(&format!("/{pattern}")) {
                    let reason = crate::gates::tag("H-33", format!("Protected file: {pattern} files may contain secrets"));
                    if !(sandbox_denies_secret(path) && shadowed_by_sandbox(input, tool_name, Some(cas_root), &reason)) {
                        return Ok(HookOutput::with_pre_tool_permission("deny", &reason));
                    }
                }
            }

            // Block access to credential files
            if operator_store_read {
                continue;
            }
            for pattern in &protection.patterns {
                if path.ends_with(pattern) || path.contains(pattern) {
                    let reason = crate::gates::tag("H-33", "Protected file: may contain credentials or private keys");
                    if !(sandbox_denies_secret(path) && shadowed_by_sandbox(input, tool_name, Some(cas_root), &reason)) {
                        return Ok(HookOutput::with_pre_tool_permission("deny", &reason));
                    }
                }
            }
        }
    }

    // cas-beaf: a factory `Agent` verifier mints no handoff, so its verdict
    // is recorded under the spawning session. While a bound verifier is
    // still running on the dispatch, a second verifier's verdict cannot land
    // once the first resolves it; refuse that spawn and name the running one.
    // gate[H-34 pre-tool]: Duplicate task-verifier
    if tool_name == "Agent"
        && is_factory_agent
        && let Some(tool_input) = input.tool_input.as_ref()
        && tool_input.get("subagent_type").and_then(|value| value.as_str()) == Some("task-verifier")
        && let Some(task_id) = unique_existing_task_id(
            tool_input.get("prompt").and_then(|value| value.as_str()).unwrap_or_default(),
            stores.tasks(),
        )
        && let Ok(Some(dispatch)) = cas_store::get_latest_verification_dispatch(cas_root, &task_id)
        && dispatch.state == cas_types::VerificationDispatchState::Claimed
        && let Some(verifier) = dispatch.verifier_agent_id.as_deref()
        && stores.agents().is_some_and(|agents| agents.get(verifier).is_ok_and(|agent| cas_runtime::agent_liveness::verifier_is_running(&agent)))
        && let Some(denial) = refuse(input, Some(cas_root), crate::gates::tag("H-34", format!(
            "Verifier {verifier} is already running on dispatch {} for task {task_id}; a second verifier's verdict could not be recorded once that dispatch resolves. Next: wait for its verdict or supervisor_call (`{}verification action=latest task_id={task_id}`).",
            dispatch.id,
            crate::harness_policy::own_tool_prefix(),
        )), warnings)
    {
        return Ok(denial);
    }

    // Mint verifier authority only on the authenticated parent's Task/Agent
    // spawn path. Authority stays entirely server-side: this hook leaves the
    // model-visible prompt/input byte-for-byte unchanged, while SubagentStart
    // binds the sole sealed handoff to the official distinct child agent_id.
    //
    // Factory settings install PreToolUse without the `SubagentStart` binding
    // half. A handoff minted for a factory agent's `Agent` spawn could never
    // bind and would deny that parent's next verifier spawn with "already
    // awaiting SubagentStart" until expiry. Keep factory `Agent` excluded;
    // generated solo settings install both halves atomically.
    // gate[H-35 pre-tool]: Verifier spawn handoff gate
    if matches!(tool_name, "Task" | "Agent")
        && !(tool_name == "Agent" && is_factory_agent)
        && input
            .tool_input
            .as_ref()
            .and_then(|value| value.get("subagent_type"))
            .and_then(|value| value.as_str())
            == Some("task-verifier")
    {
        // cas-90e8: every denial names the next call the spawning agent
        // can make, rendered once in close_ops::gate_text.
        use crate::integration::{VerifierSpawnDenial, verifier_spawn_denial};
        let mut verifier_denial = |denial: VerifierSpawnDenial, task_id: Option<&str>| {
            let reason = crate::gates::tag("H-35", verifier_spawn_denial(denial, task_id, crate::harness_policy::own_tool_prefix()));
            refuse(input, Some(cas_root), reason, warnings).unwrap_or_else(HookOutput::empty)
        };
        let Some(agent_store) = stores.agents() else {
            return Ok(verifier_denial(VerifierSpawnDenial::RegistryUnavailable, None));
        };
        let Ok(parent) = agent_store.get(&current_agent_id) else {
            return Ok(verifier_denial(VerifierSpawnDenial::UnregisteredParent, None));
        };
        if !matches!(
            parent.status,
            crate::types::AgentStatus::Active | crate::types::AgentStatus::Idle
        ) {
            return Ok(verifier_denial(VerifierSpawnDenial::InactiveParent, None));
        }

        let Some(tool_input) = input.tool_input.as_ref() else {
            return Ok(verifier_denial(VerifierSpawnDenial::MissingPrompt, None));
        };
        let prompt = tool_input
            .get("prompt")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let Some(task_id) = unique_existing_task_id(prompt, stores.tasks()) else {
            return Ok(verifier_denial(VerifierSpawnDenial::NoUniqueTask, None));
        };
        let dispatch_id = match cas_store::get_latest_verification_dispatch(cas_root, &task_id) {
            Ok(Some(dispatch))
                if matches!(
                    dispatch.state,
                    cas_types::VerificationDispatchState::Pending
                        | cas_types::VerificationDispatchState::Claimed
                ) =>
            {
                if dispatch.owner_agent_id != current_agent_id {
                    return Ok(verifier_denial(VerifierSpawnDenial::DispatchOwnedElsewhere, Some(task_id.as_str())));
                }
                if dispatch.deadline_at <= chrono::Utc::now() {
                    return Ok(verifier_denial(VerifierSpawnDenial::DispatchDeadlineElapsed, Some(task_id.as_str())));
                }
                dispatch.id
            }
            Ok(_) => {
                return Ok(verifier_denial(VerifierSpawnDenial::NoActiveDispatch, Some(task_id.as_str())));
            }
            Err(_) => {
                return Ok(verifier_denial(VerifierSpawnDenial::DispatchUnreadable, Some(task_id.as_str())));
            }
        };
        let Some(tool_use_id) = input
            .tool_use_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Ok(verifier_denial(VerifierSpawnDenial::MissingToolUseId, Some(task_id.as_str())));
        };
        match issue_hook_verifier_handoff(
            cas_root,
            &task_id,
            &dispatch_id,
            &current_agent_id,
            tool_use_id,
        ) {
            Ok(_) => {}
            Err(error) => {
                let message = error.to_string();
                if message.contains("already awaiting SubagentStart") {
                    return Ok(verifier_denial(VerifierSpawnDenial::SpawnAlreadyPending, Some(task_id.as_str())));
                }
                return Ok(verifier_denial(VerifierSpawnDenial::HandoffFailed, Some(task_id.as_str())));
            }
        }
        return Ok(HookOutput::empty());
    }

    // ========================================================================
    // FACTORY MODE: Unconditional auto-approve for filesystem tool families.
    //
    // Claude Code 2.1.116's team-mode permission layer escalates any "ask"
    // decision to the team leader via `Mq4()`, gated on a broken self-check:
    //
    //     function UG9(H) {
    //       let q = hP();                    // self agentId
    //       return !q || q === "team-lead";  // hardcoded string compare
    //     }
    //     function L6$(){ ... return teamName && selfAgentId && !UG9(); }
    //
    // Cassy gives the supervisor agentId `supervisor@<team>` and workers
    // `<worker-name>@<team>` — neither is the literal string `"team-lead"`,
    // so `UG9()` returns false for every factory agent, `L6$()` returns true,
    // and every Write/Edit/Bash permission check routes to the leader. The
    // leader IS the supervisor, which has no UX path to self-approve → the
    // modal `Waiting for team lead approval` hangs forever. Workers hit it
    // too, escalating to a supervisor that may be busy or idle.
    //
    // cas-e15d (ffb76df) tried to bypass this by shipping `--settings`
    // allowlist files with `permissions.allow: ["Write",...]` for supervisor
    // and workers, expecting the classifier to return `{behavior:"allow"}`
    // and skip `Mq4`. Empirically the escalation still fires — the classifier
    // does not honor bare-toolname allow rules the way we assumed, or merge
    // precedence clobbers them. We keep those files as belt-and-suspenders
    // but the real fix lives HERE: a PreToolUse hook runs *before* the
    // classifier, and an explicit `permissionDecision: "allow"` short-circuits
    // the entire local-then-team decision flow.
    //
    // Scope: only the filesystem tool families whose allowlist matched the
    // supervisor/worker settings file. MCP tools, Agent, Task, and the rest
    // still flow through Claude Code's normal paths so their own rule logic
    // keeps working. Protection gates above (this block runs AFTER) still
    // win — .env / credential writes are denied before we reach here.
    //
    // cas-7f33: a second copy of this gate runs ABOVE the cas_root=None
    // early return to rescue factory sessions where Cassy isn't initialized
    // in the supervisor's cwd at hook-dispatch time. That hoisted copy
    // fires only when cas_root is None (so no protection gates apply
    // anyway). When cas_root is Some the flow reaches HERE, preserving
    // the .env-deny-before-auto-approve invariant.
    //
    // See: project_cas_team_permission_escalation_bug memory for the
    // full disassembly that identified the upstream root cause.
    // ========================================================================
    if is_factory_agent && FACTORY_AUTO_APPROVE_TOOLS.contains(&tool_name) {
        // cas-4143: Claude Code can still re-check this allow against its
        // own safety rules (e.g. a heredoc) and park the call as a teammate
        // permission request for a lead nobody plays. Record CAS's verdict
        // for exactly this call so the factory daemon can answer that
        // request with it (crate::factory_permission_relay).
        if let Some(tool_use_id) = input.tool_use_id.as_deref() {
            crate::factory_permission_relay::record_hook_allow(cas_root, tool_use_id, tool_name);
        }
        return Ok(HookOutput::with_pre_tool_permission(
            "allow",
            &format!(
                "Factory agent auto-approve ({tool_name}) — bypasses Claude Code team-mode leader-escalation deadlock (UG9 bug)"
            ),
        ));
    }

    // No rule matched, no protection triggered - let Claude ask the user
    Ok(HookOutput::empty())
}

pub fn shell_quote_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
}

fn literal_task_artifact_assignment(
    stores: &mut ToolHookStores<'_>,
    input: &HookInput,
    paths: &crate::config::FactoryArtifactPaths,
) -> Option<String> {
    let leases = stores.agents()?.list_renewable_task_leases(&current_agent_id(input)).ok()?;
    let [lease] = leases.as_slice() else { return None };
    let [task_dir, _legacy] = paths.task_dirs(&lease.task_id);
    let path = crate::config::canonical_factory_task_artifact_dir(&paths.base, &task_dir)?;
    if path.to_str()?.contains(['$', '`', '\n', '\r']) {
        return None;
    }
    Some(format!("ARTIFACT_DIR={}", shell_quote_path(&path)))
}

/// Filesystem tool families auto-approved for factory agents (supervisor and
/// workers). Matches the `permissions.allow` list written by
/// `crates/cas-factory-runtime/src/factory/daemon/runtime/teams.rs::worker_settings_contents`
/// and `supervisor_settings_contents` — keep the two lists in sync or the
/// belt-and-suspenders settings-file path diverges from the hook path.
///
/// Consumers in this crate (keep all in sync when editing membership):
/// - `handle_pre_tool_use` (this file) — PreToolUse auto-approve. Two
///   copies: hoisted `cas_root=None` rescue and the post-protection
///   `cas_root=Some` path.
/// - `super::notifications::handle_permission_request` — the cas-7f33
///   PermissionRequest belt #3 that covers Claude Code 2.1.x builds where
///   PreToolUse `allow` doesn't pre-empt team-mode leader escalation.
pub(crate) const FACTORY_AUTO_APPROVE_TOOLS: &[&str] = &[
    "Read",
    "Write",
    "Edit",
    "Glob",
    "Grep",
    "Bash",
    "NotebookEdit",
];

#[cfg(test)]
mod workspace_contract_tests {
    use super::*;

    mod roots_and_policy_tests;
    mod targets_and_paths_tests;

    fn bash_input(command: &str, cwd: &Path) -> HookInput {
        HookInput {
            cwd: cwd.to_string_lossy().to_string(),
            tool_name: Some("Bash".to_string()),
            tool_input: Some(serde_json::json!({ "command": command })),
            ..Default::default()
        }
    }

    fn tool_input(tool: &str, payload: serde_json::Value, cwd: &Path) -> HookInput {
        HookInput {
            cwd: cwd.to_string_lossy().to_string(),
            tool_name: Some(tool.to_string()),
            tool_input: Some(payload),
            ..Default::default()
        }
    }

    #[test]
    fn apply_patch_targets_every_added_updated_deleted_and_moved_file_cas_49c0() {
        let patch = "*** Begin Patch\n\
                     *** Add File: src/new.rs\n+pub fn new() {}\n\
                     *** Update File: /abs/src/lib.rs\n*** Move to: /abs/src/moved.rs\n@@\n-a\n+b\n\
                     *** Delete File: ../other/gone.rs\n\
                     *** End Patch\n";
        assert_eq!(
            apply_patch_write_targets(patch),
            vec!["src/new.rs", "/abs/src/lib.rs", "/abs/src/moved.rs", "../other/gone.rs"]
        );
        // Patch body lines are content, never targets.
        assert!(apply_patch_write_targets("*** Begin Patch\n+*** Add File: /etc/x\n*** End Patch\n").is_empty());
    }

    /// cas-3147 (GH #1169): fixture with a managed directory outside the
    /// worktree. Returns (root, home, worktree, managed, outside).
    fn write_roots_fixture(
        root: &Path,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let root = root.canonicalize().expect("canonical fixture root");
        let home = root.join("home");
        let worktree = root.join("main/.cas/worktrees/brisk-otter-7");
        let managed = home.join("soundwave-config/docs/requests");
        let outside = home.join("elsewhere");
        for dir in [&worktree, &managed, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(managed.join("existing.md"), "x").unwrap();
        std::fs::write(outside.join("dotfile"), "x").unwrap();
        (root, home, worktree, managed, outside)
    }

    fn root_policy(path: &Path, modes: &[super::super::write_roots::WriteMode], task: Option<&str>)
        -> super::super::write_roots::WritePolicy {
        super::super::write_roots::WritePolicy {
            roots: vec![super::super::write_roots::WriteRoot {
                path: path.to_path_buf(),
                modes: modes.iter().copied().collect(),
                task_id: task.map(str::to_string),
                creatable: false,
            }],
            protected: Vec::new(),
            configured: true,
        }
    }
}

/// Return the single existing Cassy task ID named in a verifier prompt.
///
/// Ambiguous prompts fail closed: authority must bind to one exact task, not
/// whichever task ID happens to be encountered first.
fn unique_existing_task_id(
    prompt: &str,
    task_store: Option<&std::sync::Arc<dyn TaskStore>>,
) -> Option<String> {
    let store = task_store?;
    let mut matches = std::collections::BTreeSet::new();
    for token in prompt.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-')) {
        if token.starts_with("cas-") && store.get(token).is_ok() {
            matches.insert(token.to_string());
        }
    }
    if matches.len() == 1 {
        matches.into_iter().next()
    } else {
        None
    }
}

fn issue_hook_verifier_handoff(
    cas_root: &Path,
    task_id: &str,
    dispatch_id: &str,
    issuer_agent_id: &str,
    tool_use_id: &str,
) -> cas_store::Result<cas_types::VerifierCapability> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(secret) = TEST_VERIFIER_HANDOFF_SECRET.with(|slot| slot.borrow().as_ref().cloned())
    {
        return cas_store::issue_server_verifier_handoff_with_secret(
            cas_root,
            task_id,
            dispatch_id,
            issuer_agent_id,
            tool_use_id,
            &secret,
        );
    }
    cas_store::issue_server_verifier_handoff(
        cas_root,
        task_id,
        dispatch_id,
        issuer_agent_id,
        tool_use_id,
    )
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_VERIFIER_HANDOFF_SECRET: std::cell::RefCell<Option<Vec<u8>>> =
        const { std::cell::RefCell::new(None) };
}

/// Issue verifier handoffs with a fixed secret while `f` runs on this thread.
#[cfg(any(test, feature = "test-support"))]
pub fn with_test_verifier_handoff_secret<T>(secret: &[u8], f: impl FnOnce() -> T) -> T {
    TEST_VERIFIER_HANDOFF_SECRET.with(|slot| {
        *slot.borrow_mut() = Some(secret.to_vec());
    });
    let result = f();
    TEST_VERIFIER_HANDOFF_SECRET.with(|slot| {
        *slot.borrow_mut() = None;
    });
    result
}

/// cas-7aa2 (GH #176): make this agent's stranded native `SendMessage` copies
/// inert.
///
/// Thin env-reading wrapper over
/// [`cas_notices::teams_inbox::reap_stranded_native_inbox_copies`]
/// — see that function for the full mechanism. Resolves the inboxes this agent
/// may legitimately be the reader of so the sweep never touches them: its pane
/// name, plus the `supervisor` alias, which is the inbox file name the
/// supervisor's own messages arrive under (its `CAS_AGENT_NAME` is the
/// generated pane name, not `supervisor`).
///
/// Silent and infallible by construction: housekeeping must never fail a tool
/// call.
fn reap_stranded_native_send_message_copies() {
    let Ok(session) = std::env::var("CAS_FACTORY_SESSION") else {
        return;
    };
    let session = session.trim();
    if session.is_empty() {
        return;
    }

    let mut own_inbox_names: Vec<String> = Vec::new();
    if let Ok(name) = std::env::var("CAS_AGENT_NAME") {
        let name = name.trim();
        if !name.is_empty() {
            own_inbox_names.push(name.to_string());
        }
    }
    if crate::harness_policy::is_supervisor_from_env() {
        own_inbox_names.push("supervisor".to_string());
    }

    let reaped = cas_notices::teams_inbox::reap_stranded_native_inbox_copies(
        session,
        &own_inbox_names,
    );
    if reaped > 0 {
        info!(
            session,
            reaped,
            "cas-7aa2: neutralised stranded native SendMessage copies in a non-factory teams tree"
        );
    }
}


/// Only the official child ID from this session's SubagentStart can use
/// the native transport. Missing, conflicting and broadcast targets fail closed.
fn owns_native_message_target(input: &HookInput, cas_root: Option<&Path>) -> bool {
    let Some(args) = input.tool_input.as_ref() else { return false; };
    if args.get("type").and_then(serde_json::Value::as_str).is_some_and(|kind| kind != "message") {
        return false;
    }
    let target = args.get("recipient").or_else(|| args.get("to")).and_then(serde_json::Value::as_str);
    let (Some(root), Some(target)) = (cas_root, target) else { return false; };
    if args.get("recipient").zip(args.get("to")).is_some_and(|(a, b)| a != b) {
        return false;
    }
    if matches!(target, "supervisor" | "director" | "all_workers" | "team-lead") {
        return false;
    }
    // A claimed child never overrides a registered factory recipient.
    let Ok(store) = crate::store::open_agent_store(root) else { return false; };
    let Ok(agents) = store.list(None) else { return false; };
    if agents.iter().any(|agent| (agent.id == target || agent.name == target)
        && matches!(agent.role, crate::types::AgentRole::Worker | crate::types::AgentRole::Supervisor))
    {
        return false;
    }
    crate::handlers::owns_native_subagent(root, &input.session_id, target)
}

/// The refusal of the host harness transport for factory workers.
fn factory_worker_send_message_denial() -> String {
    let prefix = crate::harness_policy::own_tool_prefix();
    crate::gates::tag("H-21", format!(
        "🚫 Native SendMessage is limited to this session's recorded subagent IDs.\n\n\
         Use {prefix}coordination action=message target=<peer> summary=\"<brief summary>\" message=\"<message>\".\n\n\
         This sends the message through the durable factory coordination path."
    ))
}

#[cfg(test)]
mod worker_commit_guard_tests {
    use super::*;

    use crate::test_env_guard::TestEnvGuard;

    mod commit_scope_tests;
    mod pre_tool_integration_tests;

    // Helper: create a temp git repo with an initial commit on `main`.
    fn make_git_repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path();
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.email", "test@test.com"],
            vec!["config", "user.name", "Test"],
        ] {
            crate::bounded_process::Command::new("git")
                .args(&args)
                .current_dir(p)
                .output()
                .unwrap();
        }
        std::fs::write(p.join("f.txt"), "hi").unwrap();
        for args in [vec!["add", "."], vec!["commit", "-m", "init"]] {
            crate::bounded_process::Command::new("git")
                .args(&args)
                .current_dir(p)
                .output()
                .unwrap();
        }
        tmp
    }

    #[cfg(unix)]
    fn attach_failing_pre_push_probe(repo: &std::path::Path) -> tempfile::TempDir {
        let remote = tempfile::tempdir().expect("probe remote");
        let initialized = crate::bounded_process::Command::new("git")
            .args(["init", "--bare"])
            .arg(remote.path())
            .output()
            .expect("initialize probe remote");
        assert!(initialized.status.success());

        let configured = crate::bounded_process::Command::new("git")
            .args(["remote", "add", "origin"])
            .arg(remote.path())
            .current_dir(repo)
            .output()
            .expect("configure probe remote");
        assert!(configured.status.success());

        let rejection = "probe pre-push hook rejected push";
        let hook = repo.join(".git/hooks/pre-push");
        std::fs::write(&hook, format!("#!/bin/sh\nprintf '{}\\n' >&2\nexit 1\n", rejection))
            .expect("write failing probe hook");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&hook)
                .expect("hook metadata")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&hook, permissions).expect("make probe hook executable");
        }

        let hooks_path = repo.join(".git/hooks");
        let configured_hooks = crate::bounded_process::Command::new("git")
            .args(["config", "core.hooksPath"])
            .arg(&hooks_path)
            .current_dir(repo)
            .output()
            .expect("configure probe hook path");
        assert!(configured_hooks.status.success());

        let push = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "factory/guard-test"])
            .current_dir(repo)
            .output()
            .expect("probe plain push");
        assert!(
            !push.status.success()
                && String::from_utf8_lossy(&push.stderr).contains(rejection),
            "probe must reject a plain push via pre-push: {}",
            String::from_utf8_lossy(&push.stderr)
        );
        remote
    }

    // ── looks_like_git_write_op tests ─────────────────────────────────────

    fn add_linked_worktree(repo: &std::path::Path, worktree: &std::path::Path, branch: &str) {
        let output = crate::bounded_process::Command::new("git")
            .args(["worktree", "add", "-b", branch])
            .arg(worktree)
            .current_dir(repo)
            .output()
            .expect("create linked worktree");
        assert!(
            output.status.success(),
            "git worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn hook_git_write_input(cwd: &str, command: &str) -> crate::handlers::HookInput {
        let mut input = crate::handlers::HookInput::default();
        input.hook_event_name = "PreToolUse".to_string();
        input.tool_name = Some("Bash".to_string());
        input.cwd = cwd.to_string();
        input.tool_input = Some(serde_json::json!({"command": command}));
        input
    }

    #[test]
    fn pre_tool_allows_git_c_commit_in_linked_factory_worktree() {
        let repo = make_git_repo();
        let linked = tempfile::tempdir().expect("linked worktree path");
        add_linked_worktree(repo.path(), linked.path(), "factory/linked-worker");
        let repo_path = repo.path().to_string_lossy().to_string();
        let linked_path = linked.path().to_string_lossy().to_string();
        let remote = tempfile::tempdir().expect("bare remote path");
        let remote_init = crate::bounded_process::Command::new("git")
            .args(["init", "--bare", &remote.path().to_string_lossy()])
            .output()
            .expect("initialize probe remote");
        assert!(remote_init.status.success());
        let remote_add = crate::bounded_process::Command::new("git")
            .args(["remote", "add", "origin", &remote.path().to_string_lossy()])
            .current_dir(linked.path())
            .output()
            .expect("add probe remote");
        assert!(remote_add.status.success());
        let failing_hooks = tempfile::tempdir().expect("failing hooks path");
        let pre_push = failing_hooks.path().join("pre-push");
        std::fs::write(
            &pre_push,
            "#!/bin/sh\necho 'probe pre-push hook refused' >&2\nexit 1\n",
        )
        .expect("write failing probe hook");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &pre_push,
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("make probe hook executable");
        }
        let hook_config = crate::bounded_process::Command::new("git")
            .args([
                "config",
                "core.hooksPath",
                &failing_hooks.path().to_string_lossy(),
            ])
            .current_dir(linked.path())
            .output()
            .expect("configure failing probe hook");
        assert!(hook_config.status.success());
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_FACTORY_MODE", Some("1")),
            ("CAS_CLONE_PATH", None),
            ("CAS_AGENT_NAME", Some("linked-worker")),
        ]);

        let artifacts = tempfile::tempdir().unwrap();
        let cwd = artifacts.path().display().to_string();
        let ledger = format!("cat > LEDGER.md <<'EOF'\ngit config\ncommit failed; commits normally\n$(git -C '{repo_path}' commit -m inert)\nEOF");
        let mut mismatches = Vec::new();
        for (command, denied) in [
            (ledger.to_string(), false),
            ("printf '%s' git commit".to_string(), false),
            (format!("git -C '{repo_path}' log --grep commit"), false),
            ("GIT_CONFIG_KEY_0=core.hooksPath git status".to_string(), false),
            (format!("git -C '{linked_path}' push origin factory/linked-worker"), false),
            (format!("git -C '{linked_path}' commit -m work"), false),
            (format!("{ledger}\ngit -C '{repo_path}' commit -m work"), true),
            (format!("cat > LEDGER.md <<EOF\n$(git -C '{repo_path}' commit -m work)\nEOF"), true),
        ] {
            let input = hook_git_write_input(&cwd, &command);
            let out = handle_pre_tool_use(&input, None).expect("handler ok");
            let val = serde_json::to_value(&out).unwrap();
            if (val["hookSpecificOutput"]["permissionDecision"] == "deny") != denied {
                mismatches.push(format!("{command}: expected denied={denied}: {val}"));
            }
        }
        assert!(mismatches.is_empty(), "{mismatches:#?}");

        let push = crate::bounded_process::Command::new("git")
            .args(["push", "origin", "factory/linked-worker"])
            .current_dir(linked.path())
            .output()
            .expect("run baseline push against failing probe hook");
        assert!(!push.status.success(), "the probe pre-push hook must fail");
        assert!(
            String::from_utf8_lossy(&push.stderr).contains("probe pre-push hook refused"),
            "push must reach the configured failing probe hook: {}",
            String::from_utf8_lossy(&push.stderr)
        );
    }

    #[test]
    fn pre_tool_denies_git_commit_on_main_without_clone_path() {
        // Regression test for cas-ba04: a factory worker with no CAS_CLONE_PATH
        // (standalone task, no isolated worktree) must still be blocked from
        // committing to main via handle_pre_tool_use, not just check_worker_git_commit_scope.
        let tmp = make_git_repo(); // starts on `main`
        let p = tmp.path().to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_FACTORY_MODE", Some("1")),
            ("CAS_AGENT_NAME", Some("worker{a,b}!e")),
            ("CAS_CLONE_PATH", None), // no isolated worktree
        ]);

        let mut input = crate::handlers::HookInput::default();
        input.hook_event_name = "PreToolUse".to_string();
        input.tool_name = Some("Bash".to_string());
        input.cwd = p.clone();
        input.tool_input = Some(serde_json::json!({"command": "git commit -m 'oops on main'"}));

        let out = handle_pre_tool_use(&input, None).expect("handler ok");
        let val = serde_json::to_value(&out).unwrap();
        let reason = val["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap();
        // pin: actual handler worktree/create/switch/push advice preserves shell argv.
        for command in ["git worktree add '../factory-worker{a,b}!e' -b 'factory/worker{a,b}!e'", "git switch -c 'factory/worker{a,b}!e'", "git push -u origin 'factory/worker{a,b}!e'"] {
            assert!(reason.contains(command), "{reason}");
        }
        let decision = val
            .get("hookSpecificOutput")
            .and_then(|h| h.get("permissionDecision"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert_eq!(
            decision, "deny",
            "non-isolated factory worker on main must be denied (cas-ba04), got: {val}"
        );
    }
}
