//! Agent shell calls only. Trust machine auth inherited by the hook, never
//! flags, inline assignments, desktop sessions or credentials supplied as argv.
use super::*;

const SERVICE: &str = "OP_SERVICE_ACCOUNT_TOKEN";
const HOST: &str = "OP_CONNECT_HOST";
const CONNECT: &str = "OP_CONNECT_TOKEN";

pub(super) fn requires_interaction(command: &str) -> bool {
    let mut scan = ShellInvocationScan {
        arguments_only: true,
        refuse: Some(refuse_interactive),
        ..Default::default()
    };
    collect_shell_invocations(command, 0, &mut scan);
    scan.refused
        || scan.unread.iter().any(|payload| {
            payload
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| matches!(word, "op" | "hitchhiker"))
        })
}

fn refuse_interactive(name: &str, args: &[String], environment: &ShellEnvironment) -> bool {
    if !matches!(name, "op" | "hitchhiker") {
        return false;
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
        return false;
    }
    let second = verb();
    let supports_connect = if name == "hitchhiker" {
        let uses_op = match (first, second) {
            (Some("secrets"), Some("help")) => false,
            (Some("secrets"), Some("vaults")) => verb() != Some("help"),
            (Some("setup"), _) | (Some("secrets"), Some("seed")) => !flag("--dry-run"),
            (Some("doctor" | "secrets"), _) => true,
            (Some("project"), Some("plan")) => flag("--check-vaults"),
            _ => false,
        };
        if !uses_op {
            return false;
        }
        false
    } else {
        if matches!(first, Some("signin" | "signout")) {
            return true;
        }
        matches!(
            (first, second),
            (Some("read" | "inject" | "run"), _) | (Some("item" | "vault"), Some("get" | "list"))
        )
    };

    // Connect overrides service account auth. Guide requires a service account.
    let present = |key| cas_core::env_overlay::var(key).is_ok_and(|value| !value.trim().is_empty());
    let authenticated = match (present(HOST), present(CONNECT)) {
        (false, false) => present(SERVICE),
        (true, true) => supports_connect,
        _ => false,
    };
    !authenticated
        || environment.cleared
        || environment
            .changed
            .iter()
            .any(|key| matches!(key.as_str(), SERVICE | HOST | CONNECT))
}
