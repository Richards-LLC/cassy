//! Worker Git history-write, push and checkout-scope guards.

use super::*;
use crate::integration;

// ── Worker commit guard helpers (cas-bea2, LAYER 1) ───────────────────────
//
// Detects history-changing Git commands from factory workers and denies them
// when HEAD is on a protected branch OR the effective cwd/git-dir/work-tree
// is outside the assigned worktree (CAS_CLONE_PATH).
//
// Fires for ALL factory workers (CAS_AGENT_ROLE=worker && CAS_FACTORY_MODE),
// whether or not they have an isolated worktree (CAS_CLONE_PATH). This
// prevents standalone-task workers without a CAS_CLONE_PATH from committing
// to protected branches (main/master/staging) in the shared primary checkout
// (cas-ba04 regression fix).
//
// cas-7e7b: branch policy changed from allowlist (only factory/*) to
// denylist (block main/master/staging + detached HEAD; everything else is
// allowed). Workers on feature/, fix/, epic/, or arbitrary branches can now
// commit without supervisor intervention.
//
// Escape-hatch note: `--no-verify` does NOT bypass this guard. That flag
// only skips git's own commit-msg/pre-commit hooks, not the Claude Code
// PreToolUse harness. The only way to commit is to be on a non-protected
// branch.

/// Return true if `branch` is a branch a factory worker is allowed to commit on.
///
/// Policy (cas-7e7b, denylist semantics — previously allowlist):
/// - DENIED: `main`, `master`, `staging`, or empty string (detached HEAD).
/// - ALLOWED: everything else — `factory/<name>`, `feature/*`, `fix/*`,
///   `epic/*`, arbitrary named branches.
///
/// This was changed from allowlist (only `factory/*`) because workers
/// legitimately work on feature branches (e.g. spawned outside the
/// isolated-worktree flow, or on a project-level branch), and blocking them
/// causes hard stalls that require supervisor intervention.
pub(crate) fn is_worker_commit_allowed_branch(branch: &str) -> bool {
    let b = branch.trim();
    !matches!(b, "main" | "master" | "staging" | "")
}

/// Return true if `cmd` needs Git scope checks: history writes or owned-checkout navigation.
///
/// Matches common forms:
/// - `git commit -m "msg"`
/// - `git -C /some/path commit`
/// - `git merge main`
/// - `git rebase main`
/// - `git reset --hard HEAD~1`
/// - `git checkout feature/my-worker`
/// - `git add -A`
/// - `git push origin HEAD:refs/heads/factory/my-worker`
/// - Commands with env-var prefixes like `GIT_AUTHOR_NAME=... git commit`
///
/// Intentionally conservative: false-negatives (missed commands) are safe
/// because LAYER 2 (pre-commit hook) is the hard floor.
pub(crate) fn looks_like_git_write_op(cmd: &str) -> bool {
    !git_write_targets(".", cmd).is_empty()
}

/// Return true when a worker command disables or persistently changes the
/// factory's required pre-push hook, including shell exports and nested
/// payloads.
pub(super) fn git_push_bypasses_required_hooks(command: &str) -> bool {
    git_config_environment_bypass_in_shell(command, 0)
        || shell_invocations(command)
            .iter()
            .any(|(name, args)| {
                name == "git"
                    && (git_invocation_writes_hooks_path(args)
                        || git_invocation_bypasses_required_hooks(args))
            })
}

// gate-audit[bypasses_hooks]: selector Detects a prohibited Git configuration; it does not accept a bypass.
// gate-audit[git_config_environment_bypass_in_shell]: selector Recursive detector for prohibited Git configuration; no authorization waiver.
// gate-audit[nested_bypass]: selector Detector result for nested prohibited Git configuration; not a request option.
// gate-audit[exported_override]: selector Detects a shell attempt to bypass required hooks and refuses it; cannot authorize one.
// gate-audit[git_config_environment_override]: selector Detector predicate only; true causes denial.
pub(super) fn git_config_environment_bypass_in_shell(command: &str, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }

    let mut exported_override = false;
    let mut auto_export = false;
    let mut assigned_overrides = std::collections::BTreeSet::new();
    for words in shell_statement_words(command) {
        if let Some(payload) = env_split_string_payload(&words)
            && git_config_environment_bypass_in_shell(&payload, depth + 1)
        {
            return true;
        }

        let command_index = unwrapped_command_index(&words);
        let assignments_end = command_index.unwrap_or(words.len());
        for word in &words[..assignments_end] {
            if let Some((name, value)) = word.split_once('=')
                && name.starts_with("GIT_CONFIG_")
            {
                let bypasses_hooks = git_config_env_value_bypasses_hooks(name, value);
                if bypasses_hooks {
                    assigned_overrides.insert(name.to_string());
                    if auto_export {
                        exported_override = true;
                    }
                } else {
                    assigned_overrides.remove(name);
                }
            }
        }

        let Some(command_index) = command_index else {
            continue;
        };
        let name = shell_word_basename(&words[command_index]);
        let args = &words[command_index + 1..];

        if name == "set" {
            let enables_auto_export = args.iter().any(|argument| {
                argument == "--allexport"
                    || argument.strip_prefix('-').is_some_and(|flags| {
                        !flags.starts_with('-') && flags.contains('a')
                    })
            }) || args
                .windows(2)
                .any(|options| options[0] == "-o" && options[1] == "allexport");
            let disables_auto_export = args.iter().any(|argument| {
                argument == "--no-allexport"
                    || argument.strip_prefix('+').is_some_and(|flags| {
                        !flags.starts_with('+') && flags.contains('a')
                    })
            }) || args
                .windows(2)
                .any(|options| options[0] == "+o" && options[1] == "allexport");
            if enables_auto_export {
                auto_export = true;
            } else if disables_auto_export {
                auto_export = false;
            }
            continue;
        }

        if name == "export" {
            exported_override |= git_config_environment_override(args)
                || args
                    .iter()
                    .any(|argument| assigned_overrides.contains(argument));
            continue;
        }

        if matches!(name, "declare" | "typeset")
            && args.iter().any(|argument| {
                matches!(argument.as_str(), "--export")
                    || argument.strip_prefix('-').is_some_and(|flags| {
                        !flags.starts_with('-') && flags.contains('x')
                    })
            })
        {
            exported_override |= git_config_environment_override(args)
                || args.iter().any(|argument| {
                    let variable = argument
                        .split_once('=')
                        .map(|(name, _)| name)
                        .unwrap_or(argument);
                    assigned_overrides.contains(variable)
                });
            continue;
        }

        if (exported_override || git_config_environment_override(&words[..command_index]))
            && shell_command_invokes_push(&shell_words_as_command(&words[command_index..]))
        {
            return true;
        }

        let nested_bypass = match name {
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "script" | "su" | "runuser" => {
                args.iter().enumerate().any(|(position, arg)| {
                    let flags_c = arg.starts_with('-')
                        && !arg.starts_with("--")
                        && arg.contains('c');
                    (flags_c || arg == "--command")
                        && args.get(position + 1).is_some_and(|payload| {
                            git_config_environment_bypass_in_shell(payload, depth + 1)
                        })
                })
            }
            "eval" => git_config_environment_bypass_in_shell(&args.join(" "), depth + 1),
            _ => false,
        };
        if nested_bypass {
            return true;
        }
    }
    false
}

pub(super) fn shell_words_as_command(words: &[String]) -> String {
    words
        .iter()
        .map(|word| format!("'{}'", word.replace('\'', "'\"'\"'")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn shell_command_invokes_push(command: &str) -> bool {
    shell_invocations(command)
        .iter()
        .any(|(name, args)| name == "git" && git_invocation_is_push_or_alias(args))
}

// gate-audit[git_config_env_value_bypasses_hooks]: selector Detector for environment values that disable hooks; refuses rather than accepts bypasses.
pub(super) fn git_config_environment_override(words: &[String]) -> bool {
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        if let Some((name, value)) = word.split_once('=')
            && git_config_env_value_bypasses_hooks(name, value)
        {
            return true;
        }
        if matches!(word.as_str(), "-u" | "--unset")
            && words.get(index + 1).is_some_and(|name| name.starts_with("GIT_CONFIG_"))
        {
            return true;
        }
        if word.starts_with("--unset=GIT_CONFIG_")
            || word == "-i"
            || word == "--ignore-environment"
        {
            return true;
        }
        index += 1;
    }
    false
}

pub(super) fn git_config_env_value_bypasses_hooks(name: &str, value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    if name == "GIT_CONFIG_PARAMETERS" {
        return value.contains("core.hookspath") || value.contains("alias.") || value.contains('$');
    }
    name.strip_prefix("GIT_CONFIG_KEY_").is_some_and(|index| {
        index.chars().all(|character| character.is_ascii_digit())
            && (value.trim_matches(['\'', '"']) == "core.hookspath" || value.contains('$'))
    })
}

pub(super) fn git_invocation_writes_hooks_path(git_words: &[String]) -> bool {
    let Some(operation_index) = git_subcommand_index(git_words) else {
        return false;
    };
    if git_words[operation_index] != "config" {
        return false;
    }

    let arguments = &git_words[operation_index + 1..];
    let section_operation = arguments.iter().position(|argument| {
        matches!(argument.as_str(), "--remove-section" | "remove-section" | "rename-section")
    });
    if let Some(index) = section_operation {
        return arguments
            .get(index + 1)
            .is_some_and(|section| section.eq_ignore_ascii_case("core"));
    }
    let Some(key_index) = arguments
        .iter()
        .position(|argument| argument.eq_ignore_ascii_case("core.hooksPath"))
    else {
        return false;
    };
    let options = &arguments[..key_index];
    if options.iter().any(|option| {
        matches!(
            option.as_str(),
            "--get" | "--get-all" | "--get-regexp" | "--get-urlmatch" | "--list"
        )
    }) {
        return false;
    }

    options
        .iter()
        .any(|option| matches!(option.as_str(), "--unset" | "--unset-all" | "unset"))
        || arguments.get(key_index + 1).is_some()
}

// gate-audit[git_global_hooks_path_override]: selector Detects forbidden Git hook configuration; true causes denial.
pub(super) fn git_invocation_bypasses_required_hooks(git_words: &[String]) -> bool {
    let Some(operation_index) = git_subcommand_index(git_words) else {
        return false;
    };
    let operation = git_words[operation_index].as_str();
    if operation != "push" {
        return git_global_alias_override(&git_words[..operation_index], operation);
    }

    if git_global_hooks_path_override(&git_words[..operation_index]) {
        return true;
    }

    git_words[operation_index + 1..]
        .iter()
        .take_while(|word| word.as_str() != "--")
        .any(|word| {
            matches!(word.as_str(), "-n" | "--dry-run") || {
                let option = word.split('=').next().unwrap_or(word);
                option.len() >= "--no-v".len() && "--no-verify".starts_with(option)
            }
        })
}

pub(super) fn git_invocation_is_push_or_alias(git_words: &[String]) -> bool {
    let Some(operation_index) = git_subcommand_index(git_words) else {
        return false;
    };
    git_words[operation_index] == "push"
        || git_global_alias_override(&git_words[..operation_index], &git_words[operation_index])
}

pub(super) fn git_global_hooks_path_override(arguments: &[String]) -> bool {
    git_global_config_override(arguments, "core.hookspath")
}

pub(super) fn git_global_alias_override(arguments: &[String], command: &str) -> bool {
    git_global_config_override(arguments, &format!("alias.{command}"))
}

pub(super) fn git_global_config_override(arguments: &[String], key: &str) -> bool {
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        let config_value = if matches!(argument.as_str(), "-c" | "--config-env") {
            arguments.get(index + 1).map(String::as_str)
        } else if let Some(value) = argument.strip_prefix("--config-env=") {
            Some(value)
        } else if let Some(value) = argument.strip_prefix("-c") {
            Some(value.trim_start_matches('='))
        } else {
            None
        };

        if config_value.is_some_and(|value| git_config_value_sets_key(value, key)) {
            return true;
        }

        index += if matches!(argument.as_str(), "-c" | "--config-env") {
            2
        } else {
            1
        };
    }
    false
}

pub(super) fn git_config_value_sets_key(value: &str, key: &str) -> bool {
    value
        .split_once('=')
        .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case(key))
}

/// Return true when a shell command invokes `git push origin`.
///
/// The local-merge route only blocks publication to the configured origin;
/// local commits and other git writes remain governed by the existing branch
/// and worktree guards.
pub(crate) fn looks_like_git_push_to_origin(cmd: &str) -> bool {
    let mut saw_git = false;
    let mut saw_push = false;
    for token in cmd.split_whitespace() {
        let token = token.trim_matches(|ch: char| matches!(ch, '\'' | '"' | '`' | ';' | '&' | '|'));
        if !saw_git {
            if token == "git" {
                saw_git = true;
            }
            continue;
        }
        if !saw_push {
            if token == "push" {
                saw_push = true;
            }
            continue;
        }
        if token == "origin" {
            return true;
        }
    }
    false
}

/// Read the route selected for the current factory session. Missing or
/// malformed metadata intentionally falls back to the legacy push route.
pub(crate) fn worker_delivery_mode() -> cas_types::DeliveryMode {
    let Some(session) = std::env::var_os("CAS_FACTORY_SESSION") else {
        return cas_types::DeliveryMode::PushBranch;
    };
    integration::host()
        .session_delivery_mode(&session.to_string_lossy())
        .unwrap_or_default()
}

/// cas-6db4: the delivery mode a factory worker's `git push origin` is judged
/// by. A worker with a task in progress follows that task's `delivery_mode`,
/// which is what the close gate enforces: push_branch tasks must reach origin
/// for their merge check, so the hook may not refuse their push. Only a worker
/// with no task in progress falls back to the session's mode.
pub(crate) fn effective_worker_delivery_mode(
    session_mode: cas_types::DeliveryMode,
    active_task_modes: &[cas_types::DeliveryMode],
) -> cas_types::DeliveryMode {
    if active_task_modes.is_empty() {
        return session_mode;
    }
    if active_task_modes.contains(&cas_types::DeliveryMode::PushBranch) {
        cas_types::DeliveryMode::PushBranch
    } else {
        cas_types::DeliveryMode::LocalMerge
    }
}

/// The in-progress tasks assigned to this agent, by its registered id or its
/// pane name. Unreadable task state yields none.
pub(super) fn agent_active_tasks(stores: &mut ToolHookStores<'_>, input: &HookInput) -> Vec<cas_types::Task> {
    let agent_id = current_agent_id(input);
    let agent_name = std::env::var("CAS_AGENT_NAME")
        .ok()
        .filter(|name| !name.trim().is_empty());
    stores
        .tasks()
        .and_then(|store| store.list(Some(cas_types::TaskStatus::InProgress)).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|task| {
            task.assignee.as_deref().is_some_and(|assignee| {
                assignee == agent_id || agent_name.as_deref() == Some(assignee)
            })
        })
        .collect()
}

/// Delivery modes of the in-progress tasks assigned to this worker. Unreadable
/// task state yields none, which leaves the session's mode in charge (the
/// pre-cas-6db4 behaviour).
pub(super) fn worker_active_task_delivery_modes(
    stores: &mut ToolHookStores<'_>,
    input: &HookInput,
) -> Vec<cas_types::DeliveryMode> {
    agent_active_tasks(stores, input).into_iter().map(|task| task.delivery_mode).collect()
}

pub(super) fn local_merge_push_override() -> bool {
    std::env::var("CAS_FACTORY_LOCAL_MERGE_PUSH_OVERRIDE")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

/// Run `git symbolic-ref --short HEAD` in `cwd` and return the branch name.
/// Returns `None` on detached HEAD, git unavailable, or any error.
pub(crate) fn get_branch_at_cwd(cwd: &str) -> Option<String> {
    let output = crate::bounded_process::Command::new("git")
        .args(["-C", cwd, "symbolic-ref", "--short", "HEAD"])
        .output()
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub(super) enum GitHeadAction {
    NewBranch,
    Navigate { reference: Option<String>, guess: bool },
    RefRewrite,
    Recover { branch: Option<String> },
    /// `checkout [<tree-ish>] -- <paths>`: rewrites only index and worktree
    /// files, never HEAD or a ref (cas-7e76a).
    RestorePaths,
    Guarded,
}

#[derive(Debug, Clone)]
pub(super) struct GitCommandTarget {
    pub(super) cwd: std::path::PathBuf,
    pub(super) git_dir: Option<std::path::PathBuf>,
    pub(super) work_tree: Option<std::path::PathBuf>,
    pub(super) head_action: GitHeadAction,
    /// Checkout operands retained for a checkout-specific containment remedy.
    pub(super) checkout_args: Option<Vec<String>>,
    pub(super) unresolved_directory: bool,
    pub(super) uncertain_scope: bool,
}

impl GitCommandTarget {
    pub(super) fn from_cwd(cwd: &str) -> Self {
        let cwd = if cwd.trim().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        } else {
            std::path::PathBuf::from(cwd)
        };
        Self {
            cwd,
            git_dir: None,
            work_tree: None,
            head_action: GitHeadAction::Guarded,
            checkout_args: None,
            unresolved_directory: false,
            uncertain_scope: false,
        }
    }

    pub(super) fn path_for_scope(&self) -> &std::path::Path {
        self.work_tree
            .as_deref()
            .or(self.git_dir.as_deref())
            .unwrap_or(&self.cwd)
    }
}

pub(super) fn resolve_git_option_path(base: &std::path::Path, value: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Checkout mixes HEAD navigation with path restoration. Switch cannot
/// restore paths, but its force-create forms can rewrite an existing ref.
pub(super) fn git_head_action(operation: &str, args: &[String]) -> GitHeadAction {
    let mut words = args.iter().peekable();
    let mut references = Vec::new();
    let (mut creates, mut detach, mut track, mut guess) = (false, false, false, true);
    while let Some(word) = words.next() {
        match word.as_str() {
            "--" => {
                if operation == "checkout" && words.peek().is_some() {
                    return if references.len() <= 1 && !(creates || detach || track) {
                        GitHeadAction::RestorePaths
                    } else {
                        GitHeadAction::Guarded
                    };
                }
                references.extend(words.cloned());
                break;
            }
            "--orphan" | "--create" if word == "--orphan" || operation == "switch" => {
                if words.next().is_none() { return GitHeadAction::Guarded; }
                creates = true;
            }
            "--force-create" if operation == "switch" => return GitHeadAction::RefRewrite,
            "--detach" => detach = true,
            "--no-detach" => detach = false,
            "--track" => track = true,
            "--no-track" => track = false,
            "--guess" => guess = true,
            "--no-guess" => guess = false,
            "--conflict" => { if words.next().is_none() { return GitHeadAction::Guarded; } }
            "--quiet" | "--no-quiet" | "--progress" | "--no-progress" | "--force" | "--no-force"
            | "--merge" | "--no-merge" | "--discard-changes" | "--no-discard-changes"
            | "--recurse-submodules" | "--no-recurse-submodules" | "--overwrite-ignore"
            | "--no-overwrite-ignore" | "--ignore-other-worktrees" | "--no-ignore-other-worktrees"
            | "--overlay" | "--no-overlay" | "--no-patch" => {}
            _ if word.starts_with("--orphan=") || (operation == "switch" && word.starts_with("--create=")) => creates = true,
            _ if operation == "switch" && word.starts_with("--force-create=") => return GitHeadAction::RefRewrite,
            _ if word.starts_with("--track=") => track = true,
            _ if word.starts_with("--conflict=") || word.starts_with("--recurse-submodules=") => {}
            "-" => references.push(word.clone()),
            _ if word.starts_with('-') && !word.starts_with("--") => {
                let mut flags = word[1..].chars().peekable();
                while let Some(flag) = flags.next() {
                    match flag {
                        'b' if operation == "checkout" => {
                            if flags.peek().is_none() && words.next().is_none() { return GitHeadAction::Guarded; }
                            creates = true;
                            break;
                        }
                        'c' if operation == "switch" => {
                            if flags.peek().is_none() && words.next().is_none() { return GitHeadAction::Guarded; }
                            creates = true;
                            break;
                        }
                        'B' if operation == "checkout" => return GitHeadAction::RefRewrite,
                        'C' if operation == "switch" => return GitHeadAction::RefRewrite,
                        'd' => detach = true,
                        't' => track = true,
                        'q' | 'f' | 'm' | 'l' => {}
                        _ => return GitHeadAction::Guarded,
                    }
                }
            }
            _ if word.starts_with('-') => return GitHeadAction::Guarded,
            _ => references.push(word.clone()),
        }
    }
    if references.len() > 1 { return GitHeadAction::Guarded; }
    if creates || track { return GitHeadAction::NewBranch; }
    if detach { return GitHeadAction::Navigate { reference: None, guess: false }; }
    match references.pop() {
        Some(reference) => GitHeadAction::Navigate { reference: Some(reference), guess },
        None => GitHeadAction::Guarded,
    }
}

pub(super) fn git_history_write_operation(git_words: &[String]) -> Option<usize> {
    // Only the subcommand can change history, never a global option's value
    // or a read command's operand (e.g. `git log --grep commit`).
    let operation_index = git_subcommand_index(git_words)?;
    let operation = git_words.get(operation_index)?.as_str();
    let args = &git_words[operation_index + 1..];
    let is_write = match operation {
        "commit" | "merge" | "push" | "rebase" | "cherry-pick" => true,
        "reset" => args.iter().any(|arg| arg == "--hard" || arg == "-H"),
        "checkout" => !args.is_empty() && !matches!(git_head_action(operation, args), GitHeadAction::NewBranch),
        "switch" => matches!(git_head_action(operation, args), GitHeadAction::RefRewrite),
        "add" => args.iter().any(|arg| arg == "-A" || arg == "--all"),
        _ => false,
    };
    is_write.then_some(operation_index)
}

pub(crate) fn git_subcommand_index(git_words: &[String]) -> Option<usize> {
    let mut operation_index = 0;
    while let Some(word) = git_words.get(operation_index) {
        match word.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env" => {
                operation_index += 2;
            }
            "-h" | "--help" | "-v" | "--version" | "--exec-path" | "--html-path"
            | "--man-path" | "--info-path" => return None,
            "--" => {
                operation_index += 1;
                break;
            }
            _ if word.starts_with('-') => operation_index += 1,
            _ => break,
        }
    }
    git_words.get(operation_index).map(|_| operation_index)
}

pub struct ShellGitPush {
    /// Where it may run; `None` where the projection lost the directory.
    pub directories: Vec<Option<std::path::PathBuf>>,
    /// The statement's `NAME=value` words before `git`.
    pub assignments: Vec<String>,
    /// Git's own options before `push`.
    pub options: Vec<String>,
    /// The words after `push`.
    pub args: Vec<String>,
}

/// Every `git push` in `command`, through the shared shell projection that
/// follows `cd`, `pushd`/`popd`, subshells, payloads, `eval` and
/// substitutions. `None` when the line cannot be projected.
pub fn shell_git_pushes(command: &str, cwd: &std::path::Path) -> Option<Vec<ShellGitPush>> {
    let unknown = std::ffi::OsStr::new(UNKNOWN_DIRECTORY);
    let mut pushes = Vec::new();
    for context in shell_read_contexts(command, cwd)? {
        let directories: Vec<Option<std::path::PathBuf>> = context.directories.iter()
            .map(|directory| directory.clone().filter(|directory| !directory.components().any(|part| part.as_os_str() == unknown)))
            .collect();
        for words in shell_statement_arguments(&context.command) {
            let Some(index) = unwrapped_command_index(&words) else { continue };
            let git = &words[index + 1..];
            let Some(at) = git_subcommand_index(git).filter(|&at| git[at] == "push") else { continue };
            if shell_word_basename(&words[index]) != "git" {
                continue;
            }
            pushes.push(ShellGitPush {
                directories: directories.clone(),
                assignments: words[..index].iter()
                    .filter(|word| word.split_once('=').is_some_and(|(name, _)| is_shell_variable_name(name)))
                    .cloned()
                    .collect(),
                options: git[..at].to_vec(),
                args: git[at + 1..].to_vec(),
            });
        }
    }
    Some(pushes)
}

/// Whether text that cannot be read as commands could run `git`. A longer name
/// such as `gitignore`, or a `.git` path, cannot. A backslash may escape or
/// spell the character before it, so then any `git` that ends a name counts.
fn mentions_git(command: &str) -> bool {
    let name = |ch: char| ch == '_' || ch.is_ascii_alphanumeric();
    command.match_indices("git").any(|(at, _)| {
        !command[at + 3..].starts_with(name)
            && (command.contains('\\') || !command[..at].ends_with(|ch| ch == '.' || name(ch)))
    })
}

/// Every history-changing git invocation's repository target. Statements,
/// their directory alternatives and their bindings come from the shared shell
/// projection, which already follows `cd`, `pushd`/`popd`, `cd -`, subshells,
/// shell payloads, `eval` and substitutions. Git's `-C`, `--git-dir` and
/// `--work-tree` options are parsed before the operation so a linked worktree
/// is checked instead of the hook's cwd.
pub(super) fn git_write_targets(cwd: &str, command: &str) -> Vec<GitCommandTarget> {
    let default_target = GitCommandTarget::from_cwd(cwd);
    let mut targets = Vec::new();
    collect_git_write_targets(&default_target, &default_target.cwd.clone(), command, 0, &mut targets);
    targets
}

pub(super) fn collect_git_write_targets(
    default_target: &GitCommandTarget,
    cwd: &std::path::Path,
    command: &str,
    depth: usize,
    targets: &mut Vec<GitCommandTarget>,
) {
    let uncertain = || GitCommandTarget { uncertain_scope: true, ..default_target.clone() };
    let mentions_git = mentions_git(command);
    let Some(contexts) = (depth <= 6).then(|| shell_read_contexts(command, cwd)).flatten() else {
        if mentions_git {
            targets.push(uncertain());
        }
        return;
    };
    let unknown = std::ffi::OsStr::new(UNKNOWN_DIRECTORY);
    let mut sourced = false;
    for context in contexts {
        let directories: Vec<Option<std::path::PathBuf>> = context.directories.iter()
            .map(|directory| directory.clone().filter(|directory| !directory.components().any(|part| part.as_os_str() == unknown)))
            .collect();
        let lexed = factory_shell_lex(&shell_command_without_heredoc_bodies(&context.command), ShellProjection::Words, 0);
        let mut literal_words = std::collections::HashMap::<String, bool>::new();
        for (token, literal) in lexed.tokens.iter().zip(&lexed.literals) {
            if let ShellToken::Word(word) = token {
                *literal_words.entry(word.clone()).or_insert(*literal) &= *literal;
            }
        }
        let literal = |word: &String| literal_words.get(word).copied().unwrap_or(false)
            && !word.starts_with('~') && !word.contains(['*', '?', '[', '{']);
        let arguments = shell_statement_arguments(&context.command);
        let statements = shell_statement_words(&context.command);
        let paired = arguments.len() == statements.len();
        let mut pending: std::collections::VecDeque<(Vec<String>, Option<Vec<String>>, bool)> = statements.into_iter()
            .enumerate()
            .map(|(at, words)| (words, paired.then(|| arguments[at].clone()), false))
            .collect();
        let resolve = |mut words: Vec<String>| {
            for _ in 0..16 {
                let Some(index) = unwrapped_command_index(&words) else { break };
                if !words[index].contains(['$', '`']) || literal_words.get(&words[index]) == Some(&true) {
                    break;
                }
                let [value] = expand_factory_shell_word(&words[index], &context.values).try_into().ok()?;
                if value == words[index] {
                    return None;
                }
                words.splice(index..=index, value.split_whitespace().map(String::from));
            }
            Some(words)
        };
        while let Some((words, argv, from_find)) = pending.pop_front() {
            let (Some(words), argv) = (resolve(words), argv.map(resolve)) else {
                if mentions_git {
                    targets.push(uncertain());
                }
                continue;
            };
            let argv = argv.flatten();
            let Some(command_index) = unwrapped_command_index(&words) else { continue };
            let name = shell_word_basename(&words[command_index]);
            if matches!(name, "source" | ".") {
                sourced = true;
                continue;
            }
            if matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh") {
                let argv = argv.unwrap_or_else(|| words.clone());
                let Some(index) = unwrapped_command_index(&argv) else { continue };
                let args = &argv[index + 1..];
                match shell_effects::shell_source(name, args) {
                    Ok(shell_effects::ShellSource::Command(at)) => if from_find {
                        for directory in &directories {
                            match directory {
                                Some(directory) => collect_git_write_targets(default_target, directory, &args[at], depth + 1, targets),
                                None => targets.push(uncertain()),
                            }
                        }
                    },
                    // An unquoted expansion could become options or another script.
                    Ok(shell_effects::ShellSource::Script(at)) if args[..=at].iter().all(literal) => {}
                    Ok(shell_effects::ShellSource::Stdin) if !mentions_git => {}
                    Ok(shell_effects::ShellSource::Rejected) => {}
                    _ => targets.push(uncertain()),
                }
                continue;
            }
            if matches!(name, "script" | "su" | "runuser") {
                let args = &words[command_index + 1..];
                if !matches!(args, [flag, ..] if flag == "-c") {
                    targets.push(uncertain());
                }
                continue;
            }
            if name == "find" {
                // find runs each -exec/-execdir payload as a command.
                for (index, word) in words.iter().enumerate().rev() {
                    if matches!(word.as_str(), "-exec" | "-execdir") {
                        let payload = &words[index + 1..];
                        let end = payload.iter()
                            .position(|word| word == ";" || word == "+")
                            .unwrap_or(payload.len());
                        pending.push_front((payload[..end].to_vec(), None, true));
                    }
                }
                continue;
            }
            if name != "git" {
                continue;
            }
            let git_words = &words[command_index + 1..];
            let Some(write_index) = git_history_write_operation(git_words) else {
                continue;
            };
            let operation = git_words[write_index].as_str();
            let operands = &git_words[write_index + 1..];
            let head_action = if (matches!(operation, "cherry-pick" | "merge" | "rebase")
                    && operands == ["--abort"])
                || (operation == "reset" && operands == ["--merge"])
            {
                GitHeadAction::Recover { branch: None }
            } else if operation == "switch" && matches!(operands.len(), 2 | 3)
                && matches!(operands[0].as_str(), "-C" | "--force-create")
            {
                GitHeadAction::Recover { branch: Some(operands[1].clone()) }
            } else if matches!(operation, "checkout" | "switch") {
                git_head_action(operation, operands)
            } else { GitHeadAction::Guarded };
            let resolve_path = |base: &std::path::Path, value: &str| {
                let expanded = match literal_words.get(value) {
                    Some(true) => vec![value.to_string()],
                    _ => expand_factory_shell_word(value, &context.values),
                };
                let [value] = expanded.try_into().ok()?;
                let value: String = match value.strip_prefix('~') {
                    Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{}{rest}", std::env::var("HOME").ok()?),
                    _ => value,
                };
                (!value.contains(['$', '`', '*', '?'])).then(|| resolve_git_option_path(base, &value))
            };
            for directory in &directories {
                let mut target = default_target.clone();
                target.head_action = head_action.clone();
                target.checkout_args = (operation == "checkout").then(|| operands.to_vec());
                let Some(directory) = directory else {
                    target.unresolved_directory = true;
                    targets.push(target);
                    continue;
                };
                target.unresolved_directory = sourced;
                target.cwd = super::super::operator_credentials::wrapper_cwd(&words[..command_index], directory);
                let mut index = 0;
                while index < write_index {
                    let word = &git_words[index];
                    let (option, value, width) = if let Some(path) = word.strip_prefix("-C").filter(|path| !path.is_empty()) {
                        ("-C", Some(path), 1)
                    } else if let Some((option, path)) = word.split_once('=').filter(|(option, _)| matches!(*option, "--git-dir" | "--work-tree")) {
                        (option, Some(path), 1)
                    } else if matches!(word.as_str(), "-C" | "--git-dir" | "--work-tree") {
                        (word.as_str(), git_words.get(index + 1).map(String::as_str), 2)
                    } else {
                        index += 1;
                        continue;
                    };
                    let Some(value) = value else { break };
                    let path = resolve_path(&target.cwd, value);
                    target.unresolved_directory |= path.is_none();
                    match option {
                        "-C" => if let Some(path) = path { target.cwd = path },
                        "--git-dir" => target.git_dir = path,
                        _ => target.work_tree = path,
                    }
                    index += width;
                }
                targets.push(target);
            }
        }
    }
}

pub(super) fn git_command_at_target(target: &GitCommandTarget) -> crate::bounded_process::Command {
    let mut command = crate::bounded_process::Command::new("git");
    if let Some(git_dir) = &target.git_dir {
        command.args(["--git-dir"]).arg(git_dir);
    } else {
        command.args(["-C"]).arg(&target.cwd);
    }
    if let Some(work_tree) = &target.work_tree {
        command.args(["--work-tree"]).arg(work_tree);
    }
    command
}

pub(super) fn get_branch_at_git_target(target: &GitCommandTarget) -> Option<String> {
    let mut command = git_command_at_target(target);
    let output = command
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

/// During a rebase Git detaches HEAD, but records the branch being rebased in
/// one of these metadata files. Continuation commands must be checked against
/// that branch just like any other history-changing operation; a detached HEAD
/// without either file remains a hard refusal.
pub(super) fn get_branch_at_rebase_git_target(target: &GitCommandTarget) -> Option<String> {
    for metadata_path in ["rebase-merge/head-name", "rebase-apply/head-name"] {
        let Ok(output) = git_command_at_target(target)
            .args(["rev-parse", "--git-path", metadata_path])
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }

        let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if path.is_empty() {
            continue;
        }
        let path = std::path::PathBuf::from(&path);
        let path = if path.is_absolute() {
            path
        } else {
            target.path_for_scope().join(path)
        };
        let Ok(branch) = std::fs::read_to_string(path) else {
            continue;
        };
        let branch = branch.trim();
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch).trim();
        if !branch.is_empty() {
            return Some(branch.to_string());
        }
    }
    None
}

#[cfg(test)]
pub(super) fn check_worker_git_commit_scope_for_command(cwd: &str, command: &str) -> Option<String> {
    worker_git_scope_violation_for_command(cwd, command).map(|(_, message)| message)
}

#[cfg(test)]
pub(super) fn worker_git_scope_violation_for_command(
    cwd: &str,
    command: &str,
) -> Option<(GitCommandTarget, String)> {
    worker_git_scope_violation_for_command_with_worktree(cwd, command, None)
}

pub(super) fn worker_git_scope_violation_for_command_with_worktree(
    cwd: &str,
    command: &str,
    registered_worktree_root: Option<&std::path::Path>,
) -> Option<(GitCommandTarget, String)> {
    git_write_targets(cwd, command)
        .into_iter()
        .find_map(|target| {
            check_worker_git_commit_scope_at_target(&target, registered_worktree_root)
                .map(|message| (target, message))
        })
}

pub(super) fn git_target_is_head_navigation(target: &GitCommandTarget) -> bool {
    let GitHeadAction::Navigate { reference, guess } = &target.head_action else { return false; };
    let Some(reference) = reference else {
        return git_command_at_target(target).args(["rev-parse", "--git-dir"])
            .output().is_ok_and(|output| output.status.success());
    };
    let reference = if reference == "-" { "@{-1}" } else { reference.as_str() };
    let is_commit = |name: &str| git_command_at_target(target)
        .args(["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{name}^{{commit}}")])
        .output().is_ok_and(|output| output.status.success());
    if is_commit(reference) { return true; }
    // Git can create a tracking branch when a unique remote owns this name.
    // A real path stays guarded when no local ref disambiguates it.
    if !guess || target.cwd.join(reference).exists() { return false; }
    let Ok(output) = git_command_at_target(target).args(["for-each-ref", "--format=%(refname)", "refs/remotes/"]).output() else { return false; };
    if !output.status.success() { return false; }
    let names = String::from_utf8_lossy(&output.stdout);
    let suffix = format!("/{reference}");
    let candidates: Vec<_> = names.lines().filter(|name| name.ends_with(&suffix)).collect();
    if candidates.len() == 1 { return is_commit(candidates[0]); }
    let Ok(remote) = git_command_at_target(target).args(["config", "--get", "checkout.defaultRemote"]).output() else { return false; };
    if !remote.status.success() { return false; }
    let preferred = format!("refs/remotes/{}/{reference}", String::from_utf8_lossy(&remote.stdout).trim());
    candidates.iter().any(|candidate| *candidate == preferred) && is_commit(&preferred)
}

/// Check whether a factory worker's history-changing Git operation
/// should be denied.
///
/// Returns `Some(denial_message)` when:
/// - HEAD at `cwd` is a protected branch (`main`, `master`, `staging`) or detached.
/// - the registered worker worktree (or `CAS_CLONE_PATH`) exists AND `cwd` is
///   outside that worktree.
///
/// Returns `None` to allow when HEAD is on the worker's own factory branch.
///
/// This guard fires for BOTH isolated workers (CAS_CLONE_PATH set) and
/// non-isolated workers (no CAS_CLONE_PATH). Non-isolated (standalone-task)
/// workers that run in the shared primary checkout must not commit to
/// main/master/staging either (cas-ba04).
///
/// Note: `--no-verify` does NOT bypass this guard — it only skips git's own
/// commit-msg/pre-commit hooks, not the Claude Code PreToolUse harness.
/// Switching to a non-protected branch is the only way to unblock.
#[cfg(test)]
pub(crate) fn check_worker_git_commit_scope(cwd: &str) -> Option<String> {
    check_worker_git_commit_scope_at_target(&GitCommandTarget::from_cwd(cwd), None)
}

pub(super) fn check_worker_git_commit_scope_at_target(
    target: &GitCommandTarget,
    registered_worktree_root: Option<&std::path::Path>,
) -> Option<String> {
    if target.uncertain_scope {
        return Some("WORKER COMMIT GUARD: Cannot determine nested shell command scope. Use the plain -c '<cmd>' form inside your assigned worktree; split deeply nested commands into explicit operations.".to_string());
    }
    let unresolved = || format!(
        "WORKER_GIT_TARGET_UNRESOLVED: Cannot determine Git identity for the commit directory ({}). Branch state is unknown. Use a literal directory or a previously bound literal path, then retry.",
        crate::worktree::GitOperations::visible_git_label(&target.cwd.to_string_lossy()),
    );
    if target.unresolved_directory { return Some(unresolved()); }
    let cwd = target.path_for_scope().display().to_string();
    let clone_path = registered_worktree_root
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| std::env::var("CAS_CLONE_PATH").ok());
    let is_isolated = clone_path
        .as_deref()
        .map(|s| !s.is_empty())
        .unwrap_or(false);

    // DENY: a history-changing command's effective cwd/git-dir/work-tree is
    // outside the assigned worktree. This applies to every factory worker
    // with a registered CAS_CLONE_PATH, including commands that first `cd`
    // into the primary checkout. Do not rely on string prefixes: sibling
    // paths such as `/worktree-sibling` are outside `/worktree`.
    if is_isolated {
        let clone_path = clone_path.as_deref().unwrap();
        let cwd_path = std::path::Path::new(&cwd);
        let worktree_path = std::path::Path::new(clone_path);

        let inside_worktree = canonicalize_for_containment(cwd_path)
            .zip(canonicalize_for_containment(worktree_path))
            .is_some_and(|(cwd, worktree)| cwd.starts_with(worktree));

        if !inside_worktree {
            if let Some(checkout_args) = &target.checkout_args {
                let args: Vec<&str> = ["-C", clone_path, "checkout"].into_iter()
                    .chain(checkout_args.iter().map(String::as_str)).collect();
                let [checkout] = match crate::worktree::GitOperations::shell_remedies([("git", &args[..])]) {
                    Ok(commands) => commands,
                    Err(refusal) => return Some(refusal),
                };
                let cwd = crate::worktree::GitOperations::visible_git_label(&cwd);
                let clone_path = crate::worktree::GitOperations::visible_git_label(clone_path);
                return Some(format!(
                    "WORKER_CHECKOUT_OUTSIDE_WORKTREE: 🚫 a worker runs checkouts only in \
                    its assigned worktree ({clone_path}); {cwd} is outside it.\n\n\
                    Run the checkout there:\n  {checkout}\n\n\
                    To read another revision without moving your checkout, use \
                    `git show <rev>:<path>`."
                ));
            }
            let worker_name =
                std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "<worker-name>".to_string());
            let lane = format!("factory/{worker_name}");
            let [change_dir, switch] = match crate::worktree::GitOperations::shell_remedies([
                ("cd", &[clone_path][..]),
                ("git", &["switch", &lane]),
            ]) {
                Ok(commands) => commands,
                Err(refusal) => return Some(refusal),
            };
            let cwd = crate::worktree::GitOperations::visible_git_label(&cwd);
            let clone_path = crate::worktree::GitOperations::visible_git_label(clone_path);
            return Some(format!(
                "🚫 WORKER COMMIT GUARD: Your current directory ({cwd}) is outside \
                your assigned worktree ({clone_path}).\n\n\
                Switch first:\n  \
                {change_dir}\n  {switch}\n\n\
                Then retry your commit from there.\n\n\
                Note: --no-verify does NOT bypass this guard (it only skips git hooks,\n\
                not the Claude Code PreToolUse harness)."
            ));
        }
    }

    // Recovery in a registered checkout must remain possible after an
    // incidental suffix was mistaken for another worker. Compare actual Git
    // directories too: --git-dir/--work-tree must not redirect this allowance.
    if is_isolated && let GitHeadAction::Recover { branch } = &target.head_action {
        let owned = branch.as_deref().is_none_or(|branch| {
            std::env::var("CAS_AGENT_NAME").ok().is_some_and(|worker|
                crate::factory_isolation::classify_worker_binding(&worker, Some(branch))
                    == crate::factory_isolation::WorkerBinding::Own)
        });
        let git_dir = |output: std::io::Result<std::process::Output>| output.ok()
            .filter(|output| output.status.success())
            .and_then(|output| std::path::Path::new(String::from_utf8_lossy(&output.stdout).trim()).canonicalize().ok());
        let actual = git_dir(git_command_at_target(target).args(["rev-parse", "--absolute-git-dir"]).output());
        let expected = git_dir(crate::bounded_process::Command::new("git").arg("-C").arg(clone_path.as_deref().unwrap())
            .args(["rev-parse", "--absolute-git-dir"]).output());
        if owned && actual.is_some() && actual == expected { return None; }
    }

    // Navigation never creates a commit. Keep the effective-directory and
    // worktree containment checks above, then distinguish checkout refs from
    // ambiguous path operands using this command's actual Git identity.
    if git_target_is_head_navigation(target) {
        return None;
    }

    // Resolve HEAD once. Protected branches retain the established WORKER
    // COMMIT GUARD contract before identity-specific checks run. A rebase is
    // the one valid detached-HEAD case: Git records the original branch in
    // rebase-merge/head-name or rebase-apply/head-name, so continuation
    // commands can still be checked against the worker branch. A detached
    // HEAD without rebase metadata remains refused.
    let worker_name =
        std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "<worker-name>".to_string());

    let branch = match get_branch_at_git_target(target)
        .or_else(|| get_branch_at_rebase_git_target(target))
    {
        None => {
            // A failed lookup is not proof of detachment (cas-84ea). Missing
            // directories, non-repositories and unreadable Git state stay unknown.
            if !git_command_at_target(target).args(["rev-parse", "--verify", "HEAD"])
                .output().is_ok_and(|output| output.status.success())
            {
                return Some(unresolved());
            }
            let lane = format!("factory/{worker_name}");
            let [switch] = match crate::worktree::GitOperations::git_remedies([&["switch", &lane]])
            {
                Ok(commands) => commands,
                Err(refusal) => return Some(refusal),
            };
            return Some(format!(
                "🚫 WORKER COMMIT GUARD: HEAD is detached — cannot determine branch.\n\n\
                Switch to your work branch first:\n  \
                {switch}   # or your feature/fix branch\n\n\
                Your staged changes are preserved — only the branch matters.\n\n\
                Note: --no-verify does NOT bypass this guard (it only skips git hooks,\n\
                not the Claude Code PreToolUse harness)."
            ));
        }
        Some(branch) if !is_worker_commit_allowed_branch(&branch) => {
            // cas-5bef (GH #120): the refusal below used to end at "create a
            // branch here", and a non-isolated worker took exactly that escape
            // — it left the SHARED checkout parked on factory/*, after which
            // the supervisor's `git merge --ff-only` / `git push origin main`
            // both reported success while landing nothing on main. For the
            // non-isolated case the remedy must preserve shared HEAD (own
            // worktree), and the in-place fallback must say: restore trunk
            // after pushing.
            let lane = format!("factory/{worker_name}");
            let path = format!("../factory-{worker_name}");
            let [
                switch,
                commit,
                add,
                change_dir,
                create,
                push,
                trunk,
                trunk_push,
                ff,
            ] = match crate::worktree::GitOperations::shell_remedies([
                ("git", &["switch", &lane][..]),
                ("git", &["commit", "..."]),
                ("git", &["worktree", "add", &path, "-b", &lane]),
                ("cd", &[&path]),
                ("git", &["switch", "-c", &lane]),
                ("git", &["push", "-u", "origin", &lane]),
                ("git", &["switch", &branch]),
                ("git", &["push", "origin", &branch]),
                ("git", &["merge", "--ff-only"]),
            ]) {
                Ok(commands) => commands,
                Err(refusal) => return Some(refusal),
            };
            let branch = crate::worktree::GitOperations::visible_git_label(&branch);
            let remedy = if is_isolated {
                format!(
                    "Switch to your work branch and commit there:\n  \
                    {switch}   # or your feature branch\n  \
                    git commit ...\n"
                )
            } else {
                format!(
                    "\nYou are running without an isolated worktree (CAS_CLONE_PATH not set), so \
                    this is the SHARED checkout.\n\
                    Its HEAD is read by every other agent here and by the supervisor's \
                    merge/tag sequence — do NOT leave it pointing at a factory branch.\n\n\
                    PREFERRED — keep shared HEAD on '{branch}' and work in your own worktree:\n  \
                    {add}\n  \
                    {change_dir}   # commit and push from there\n\n\
                    FALLBACK — if you must branch in place, RESTORE TRUNK AFTER PUSH:\n  \
                    {create}\n  \
                    {commit} && {push}\n  \
                    {trunk}   # MANDATORY: a shared checkout left on factory/* \
                    makes `{ff}` and `{trunk_push}` silently \
                    misfire (GH #120)\n"
                )
            };
            return Some(format!(
                "🚫 WORKER COMMIT GUARD: Direct commits to '{branch}' are blocked.\n\n\
                Workers must NOT commit directly to protected branches \
                (main, master, staging).\n\
                {remedy}\n\
                Your staged changes are preserved — only the branch matters.\n\n\
                Note: --no-verify does NOT bypass this guard (it only skips git hooks,\n\
                not the Claude Code PreToolUse harness)."
            ));
        }
        Some(branch) => branch,
    };

    // DENY: a shared, non-isolated checkout is not on the exact branch this
    // worker owns (cas-0efb). The earlier sibling-only comparison still
    // allowed a worker to push `HEAD:refs/heads/factory/<mine>` while the
    // shared checkout sat on a feature/epic branch. Isolated worktrees keep
    // the established denylist semantics: feature/epic branches are valid
    // because CAS_CLONE_PATH already proves checkout ownership, while a
    // sibling factory branch remains an identity mismatch (cas-30c6).
    //
    // The denylist above only protects the trunk, and `factory/*` is an
    // allowed prefix (cas-7e7b), so a worker whose harness was bound to a
    // sibling's worktree passed every check and could commit onto that
    // sibling's branch — respawn 1034. Resolve the canonical binding from the
    // worker's own registered identity instead; `my_context` reports the same
    // classification from the same module, so the two never disagree.
    //
    // Only fires when the worker's identity is actually known: without
    // CAS_AGENT_NAME there is no canonical branch to compare against, and
    // guessing would deny every legitimate `factory/*` commit.
    if let Some(registered_name) = std::env::var("CAS_AGENT_NAME")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
    {
        // cas-ea31: allow/deny is the shared syntactic rule; the checkout's
        // own registry only names a real owner, never one read off the branch.
        match crate::factory_isolation::classify_worker_binding_at(
            &registered_name,
            Some(&branch),
            std::path::Path::new(&cwd),
        ) {
            crate::factory_isolation::WorkerBinding::Own => {}
            // cas-7e76a: restoring files inside the registered worktree is
            // the cleanup an authorized takeover needs before adoption; it
            // cannot put a commit on the other worker's branch.
            crate::factory_isolation::WorkerBinding::Sibling { .. }
            | crate::factory_isolation::WorkerBinding::Unowned
                if is_isolated && matches!(target.head_action, GitHeadAction::RestorePaths) => {}
            crate::factory_isolation::WorkerBinding::Sibling { owner } => {
                // cas-ea31 (takeover case 1): inside the worker's own registered
                // checkout the refusal carries the admitted way back.
                let recovery = is_isolated.then(|| takeover_patch(&cwd, &registered_name));
                return Some(crate::factory_isolation::sibling_misbinding_message(
                    &registered_name,
                    &owner,
                    &branch,
                    &cwd,
                    recovery.as_ref(),
                ));
            }
            crate::factory_isolation::WorkerBinding::Unowned => {
                return Some(crate::factory_isolation::branch_not_owned_message(
                    &registered_name,
                    &branch,
                    &takeover_patch(&cwd, &registered_name),
                ));
            }
            crate::factory_isolation::WorkerBinding::Other if !is_isolated => {
                let expected = crate::factory_isolation::expected_worker_branch(&registered_name);
                return Some(format!(
                    "🚫 WORKER BRANCH MISMATCH: you are '{registered_name}', but {cwd} is \
                     checked out on '{branch}'.\n\nCommits, merges, and pushes are permitted only \
                     from your own '{expected}' branch. A shared checkout can change HEAD between \
                     tool calls; pushing from whatever branch happens to be current can graft \
                     another worker's commits onto '{expected}'.\n\nMove to the worktree that owns \
                     '{expected}', verify `git rev-parse --abbrev-ref HEAD` prints that exact \
                     branch, then retry. If this is a non-isolated worker in the shared checkout, \
                     stop and ask the supervisor to respawn it with isolate=true."
                ));
            }
            crate::factory_isolation::WorkerBinding::SharedTrunk => {
                unreachable!("protected trunk branches return before identity classification")
            }
            crate::factory_isolation::WorkerBinding::Other => {}
        }
    }

    None
}

/// Where a recovery refusal tells the worker to save its edits: the project's
/// artifact root, which the workspace guard admits; else the checkout itself,
/// where `git restore` leaves the untracked patch alone.
pub(super) fn takeover_patch(cwd: &str, worker: &str) -> crate::factory_isolation::TakeoverPatch {
    let dir = crate::store::find_cas_root_ignoring_env(std::path::Path::new(cwd))
        .ok()
        .map(|root| {
            let configured = crate::config::Config::load(&root)
                .ok()
                .and_then(|config| config.factory().artifacts_root.clone());
            crate::config::resolved_factory_artifact_paths(&root, configured.as_deref()).project_root
        })
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let quote = |path: &std::path::Path| {
        let path = path.display().to_string();
        if path.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+@".contains(c)) {
            path
        } else {
            format!("'{}'", path.replace('\'', "'\\''"))
        }
    };
    crate::factory_isolation::TakeoverPatch {
        file: quote(&dir.join(format!("takeover-{worker}.patch"))),
        dir: quote(&dir),
    }
}
