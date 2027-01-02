//! H-59: a supervisor does not change where Git connects or how it checks the
//! server (GH #3084). After a refused spawn, a local-model supervisor repointed
//! `origin`, added `insteadOf` rewrites, set a proxy and turned HTTPS
//! verification off. Every shape is judged on parsed arguments, so reads,
//! quoted text and ordinary fetches, merges and pushes pass.
use super::*;

/// Proxy variables other programs read too, so a change counts only when Git
/// then connects with it. `no_proxy` exempts a host from the proxy.
const PROXY_VARIABLES: &[&str] = &["http_proxy", "https_proxy", "all_proxy", "no_proxy"];

// gate[H-59 pre-tool]: Supervisor Git remote or trust change
pub(super) fn supervisor_git_trust_denial(input: &HookInput) -> Option<String> {
    if !crate::harness_policy::is_supervisor(input) {
        return None;
    }
    let what = git_config_file_target(input)
        .map(|path| format!("writes the Git config file {path}"))
        .or_else(|| {
            let command = input.tool_input.as_ref()?.get("command")?.as_str()?;
            (input.tool_name.as_deref() == Some("Bash")).then(|| trust_change(command, 0)).flatten()
        })?;
    Some(crate::gates::tag(
        "H-59",
        format!(
            "🚫 GIT TRUST SETTINGS: this call {what}. A supervisor does not change Git remotes, URL rewrites, proxies or \
             HTTPS verification; nothing was changed. If Git or a spawn was refused because a remote cannot be reached, \
             report that refusal to the operator and stop: the operator fixes the remote. Reading is fine: \
             `git remote -v`, `git config --get <key>`."
        ),
    ))
}

/// A repository, user or system Git config file this call writes directly.
fn git_config_file_target(input: &HookInput) -> Option<String> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    written_paths(input)?.into_iter().find(|raw| {
        let path = written_path(raw, &input.cwd, home.as_deref());
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return false };
        let in_git_dir = path.components().any(|part| part.as_os_str() == ".git");
        (matches!(name, "config" | "config.worktree") && (in_git_dir || path.ends_with("git/config")))
            || matches!(name, ".gitconfig" | "gitconfig")
    })
}

/// What `command` changes, as the verb phrase of the refusal.
fn trust_change(command: &str, depth: usize) -> Option<String> {
    let mut scan = ShellInvocationScan { arguments_only: true, ..Default::default() };
    collect_shell_invocations(command, depth, &mut scan);
    if scan.unread.iter().any(|payload| payload.contains("git")) {
        return Some(format!("runs {NESTED_TOO_DEEP}"));
    }
    scan.assignments()
        .iter()
        .find_map(|word| assignment_change(word))
        .or_else(|| proxy_change(&scan, depth))
        .or_else(|| git_commands(&scan).find_map(|args| git_change(args, depth)))
}

/// Every Git invocation's arguments. `$GIT remote …` is judged as Git: no other
/// program takes these arguments.
fn git_commands(scan: &ShellInvocationScan) -> impl Iterator<Item = &[String]> {
    scan.commands.iter().filter(|(name, _)| name == "git" || name.contains('$')).map(|(_, args)| args.as_slice())
}

/// Whether any Git invocation in `scan` talks to a remote.
fn connects(scan: &ShellInvocationScan) -> bool {
    git_commands(scan).any(|args| {
        let Some(at) = git_subcommand_index(args) else { return false };
        let action = args[at + 1..].iter().find(|word| !word.starts_with('-')).map(String::as_str);
        match args[at].as_str() {
            "fetch" | "pull" | "push" | "clone" | "ls-remote" => true,
            "remote" => matches!(action, Some("show" | "update" | "prune" | "set-head")),
            "submodule" => matches!(action, Some("add" | "update")),
            _ => false,
        }
    })
}

/// A proxy variable set or unset for a Git invocation that connects. In front
/// of a command it reaches only that command; exported, assigned alone or
/// `unset`, it can reach any other in the line.
fn proxy_change(scan: &ShellInvocationScan, depth: usize) -> Option<String> {
    scan.statements.iter().find_map(|words| {
        let command = unwrapped_command_index(words).filter(|&index| {
            !matches!(shell_word_basename(&words[index]), "export" | "declare" | "typeset" | "local" | "readonly" | "unset")
        });
        let name = words[..command.unwrap_or(words.len())].iter().find_map(|word| {
            // `NAME=value`, or the operand of `unset` and `env -u`.
            let word = word.strip_prefix("--unset=").or_else(|| word.strip_prefix("-u")).unwrap_or(word);
            let name = word.split('=').next()?;
            PROXY_VARIABLES.contains(&name.to_ascii_lowercase().as_str()).then_some(name)
        })?;
        let reaches_git = match command {
            Some(index) => {
                let mut own = ShellInvocationScan { arguments_only: true, ..Default::default() };
                collect_shell_invocations(&shell_words_as_command(&words[index..]), depth, &mut own);
                // A shell with no `-c` payload reads its commands elsewhere in the line.
                let reads_script = matches!(shell_word_basename(&words[index]), "sh" | "bash" | "zsh" | "dash" | "ksh")
                    && shell_command_payload(&words[index + 1..]).is_none();
                connects(if reads_script { scan } else { &own })
            }
            None => connects(scan),
        };
        reaches_git.then(|| format!("changes {name} for Git"))
    })
}

fn assignment_change(word: &str) -> Option<String> {
    let (name, value) = word.split_once('=')?;
    let changes = match name {
        "GIT_SSL_NO_VERIFY" | "GIT_SSL_CAINFO" | "GIT_SSL_CAPATH" | "GIT_PROXY_COMMAND" => true,
        "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM" => value != "/dev/null",
        "GIT_CONFIG_PARAMETERS" => {
            value.contains('$')
                || value.split(['\'', ' ']).any(|entry| {
                    trusted_key(entry.split_once('=').map_or(entry, |(key, _)| key), None)
                })
        }
        _ if name.starts_with("GIT_CONFIG_KEY_") => trusted_key(value, None),
        _ => false,
    };
    changes.then(|| format!("sets {name} for Git"))
}

fn git_change(args: &[String], depth: usize) -> Option<String> {
    let at = git_subcommand_index(args)?;
    let rest = &args[at + 1..];
    if let Some(what) = option_change(&args[..at], depth) {
        return Some(what);
    }
    let action = rest.iter().find(|word| !word.starts_with('-')).map(String::as_str);
    match (args[at].as_str(), action) {
        ("remote", Some(action @ ("add" | "set-url" | "rename" | "remove" | "rm" | "set-branches")))
        | ("submodule", Some(action @ "set-url")) => Some(format!("runs `git {} {action}`", args[at])),
        ("clone", _) => option_change(rest, depth),
        ("config", _) => config_change(rest, depth),
        _ => None,
    }
}

/// `-c key=value`, `--config key=value` (clone) and `--config-env key=NAME`.
fn option_change(options: &[String], depth: usize) -> Option<String> {
    options.iter().enumerate().find_map(|(index, word)| {
        let from_env = word.starts_with("--config-env");
        let setting = if matches!(word.as_str(), "-c" | "--config" | "--config-env") {
            options.get(index + 1)?.as_str()
        } else {
            word.strip_prefix("--config-env=")
                .or_else(|| word.strip_prefix("--config="))
                .or_else(|| word.strip_prefix("-c"))?
        };
        // Git reads a key without `=` as true.
        let (key, value) = setting.split_once('=').unwrap_or((setting, "true"));
        setting_change(key, (!from_env).then_some(value), depth)
    })
}

/// A `git config` write in either its option or its subcommand form.
fn config_change(args: &[String], depth: usize) -> Option<String> {
    const EDIT: &str = "opens the Git config in an editor";
    let (mut write, mut section) = (false, false);
    let mut operands = Vec::new();
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match word {
            "-f" | "--file" | "--blob" | "--type" | "--default" | "--value" | "--url" | "--comment" => _ = words.next(),
            "-l" | "--list" => return None,
            _ if word.starts_with("--get") => return None,
            "-e" | "--edit" => return Some(EDIT.into()),
            "--add" | "--replace-all" | "--unset" | "--unset-all" => write = true,
            "--remove-section" | "--rename-section" => section = true,
            _ if word.starts_with('-') => {}
            _ => operands.push(word),
        }
    }
    match operands.first().copied() {
        Some("get" | "list") => return None,
        Some("edit") => return Some(EDIT.into()),
        Some("set" | "unset") => {
            write = true;
            operands.remove(0);
        }
        Some("remove-section" | "rename-section") => {
            section = true;
            operands.remove(0);
        }
        _ => {}
    }
    if section {
        return operands.into_iter().find(|name| {
            let first = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
            first.starts_with('$') || matches!(first.as_str(), "remote" | "url" | "http" | "https" | "include" | "includeif")
        }).map(|name| format!("changes the Git config section {name}"));
    }
    let key = *operands.first()?;
    if !write && operands.len() < 2 {
        return None;
    }
    setting_change(key, operands.get(1).copied(), depth)
}

fn setting_change(key: &str, value: Option<&str>, depth: usize) -> Option<String> {
    // An alias runs its value: a shell command after `!`, else Git arguments.
    if key.to_ascii_lowercase().starts_with("alias.") {
        let alias = value?;
        return trust_change(&alias.strip_prefix('!').map_or_else(|| format!("git {alias}"), String::from), depth + 1);
    }
    trusted_key(key, value).then(|| format!("sets or clears the Git setting {key}"))
}

/// Whether writing `key` changes where Git connects or how it checks the
/// server. Turning HTTPS verification on is the one change that is safe.
fn trusted_key(key: &str, value: Option<&str>) -> bool {
    let key = key.trim().to_ascii_lowercase();
    if key.starts_with(['$', '`']) {
        return true;
    }
    let Some((section, _)) = key.split_once('.') else { return false };
    let name = key.rsplit('.').next().unwrap_or_default();
    let computed = name.contains(['$', '`']);
    match section {
        "remote" => computed || matches!(name, "url" | "pushurl" | "fetch" | "push" | "pushdefault" | "proxy" | "vcs" | "uploadpack" | "receivepack"),
        "url" => computed || matches!(name, "insteadof" | "pushinsteadof"),
        "http" | "https" => match name {
            "sslverify" => !value.is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1")),
            _ => computed || name.starts_with("proxy") || matches!(name, "sslcainfo" | "sslcapath"),
        },
        "core" => computed || name == "gitproxy",
        // An included file can carry any of the settings above.
        "include" | "includeif" => true,
        _ => false,
    }
}
