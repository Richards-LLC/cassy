//! Agent shell calls only. Trust machine auth inherited by the hook, never
//! flags, inline assignments, desktop sessions or credentials supplied as argv.
use super::*;

const SERVICE: &str = "OP_SERVICE_ACCOUNT_TOKEN";
const HOST: &str = "OP_CONNECT_HOST";
const CONNECT: &str = "OP_CONNECT_TOKEN";

pub(super) fn requires_interaction(command: &str) -> bool {
    let mut scan = ShellInvocationScan {
        arguments_only: true,
        ..Default::default()
    };
    collect_shell_invocations(command, 0, &mut scan);
    if scan.unread.iter().any(|payload| {
        payload
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|word| matches!(word, "op" | "hitchhiker"))
    }) {
        return true;
    }

    let mut needs_auth = false;
    let mut supports_connect = true;
    for (name, args) in &scan.commands {
        if !matches!(name.as_str(), "op" | "hitchhiker") {
            continue;
        }
        // Help passed to the child in `op run -- app --help` is not op help.
        let flag = |value: &str| {
            args.iter()
                .take_while(|arg| *arg != "--")
                .any(|arg| arg == value)
        };
        let mut words = args.iter().map(String::as_str);
        // Skip global flags, including options with a separate path or account.
        // A value such as `--registry help` must not be taken as the verb.
        let mut verb = || loop {
            match words.next()? {
                "--hub" | "--registry" | "--checkout" | "--account" | "--config" | "--session"
                | "--format" | "--encoding" => {
                    words.next()?;
                }
                "help" | "--version" | "-V" => return Some("help"),
                option if option.starts_with('-') => continue,
                word => return Some(word),
            }
        };
        let first = verb();
        if first == Some("help") || flag("--help") || flag("-h") {
            continue;
        }
        let second = verb();
        if name == "hitchhiker" {
            let uses_op = match (first, second) {
                (Some("secrets"), Some("help")) => false,
                (Some("secrets"), Some("vaults")) => verb() != Some("help"),
                (Some("setup"), _) | (Some("secrets"), Some("seed")) => !flag("--dry-run"),
                (Some("doctor" | "secrets"), _) => true,
                (Some("project"), Some("plan")) => flag("--check-vaults"),
                _ => false,
            };
            if !uses_op {
                continue;
            }
            supports_connect = false;
        } else {
            if matches!(first, Some("signin" | "signout")) {
                return true;
            }
            supports_connect &= matches!(
                (first, second),
                (Some("read" | "inject" | "run"), _)
                    | (Some("item" | "vault"), Some("get" | "list"))
            );
        }
        needs_auth = true;
    }
    if !needs_auth {
        return false;
    }

    // Connect overrides service account auth. Guide requires a service account.
    let present = |key| cas_core::env_overlay::var(key).is_ok_and(|value| !value.trim().is_empty());
    let authenticated = match (present(HOST), present(CONNECT)) {
        (false, false) => present(SERVICE),
        (true, true) => supports_connect,
        _ => false,
    };
    !authenticated || scan.statements.iter().any(|words| changes_auth(words))
}

// A wrapper can strip inherited auth before a nested shell runs. Inspect
// prefixes and environment builtins, leaving ordinary argument text alone.
fn changes_auth(words: &[String]) -> bool {
    let mut end = unwrapped_command_index(words).unwrap_or(words.len());
    if let Some(program) = words.get(end)
        && matches!(
            shell_word_basename(program),
            "su" | "runuser" | "unset" | "export" | "declare" | "typeset" | "local" | "readonly"
        )
    {
        end = words.len();
    }
    let mut wrapper = "";
    for word in &words[..end] {
        match shell_word_basename(word) {
            "sudo" | "doas" | "su" | "runuser" => return true,
            "env" | "exec" => wrapper = shell_word_basename(word),
            _ => {}
        }
        // Stop at value-taking flags. For example -vS'…' carries a
        // command string, not more flags, whereas -viS also clears auth.
        let short = word.strip_prefix('-').unwrap_or_default();
        let clears = match wrapper {
            "env" => {
                word == "-"
                    || (word.starts_with("--i") && "--ignore-environment".starts_with(word))
                    || short
                        .chars()
                        .take_while(|c| matches!(c, 'i' | 'v' | '0'))
                        .any(|c| c == 'i')
            }
            "exec" => short.trim_start_matches('l').starts_with('c'),
            _ => false,
        };
        if clears
            || [SERVICE, HOST, CONNECT]
                .iter()
                .any(|key| word.contains(key))
        {
            return true;
        }
    }
    false
}
