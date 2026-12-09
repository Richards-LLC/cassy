//! A `while pgrep -f` wait loop warns (cas-5495). `pgrep -f` matches every
//! command line, including the shell that runs the loop, so the loop waits on
//! itself. `cas wait` names the process by PID or reads a log marker instead.
//! A `gh` CI poll warns too (cas-2c0b8): the daemon's watcher reads CI once
//! for every `ci_completed` subscriber.
use super::pre_tool::shell_invocations;
use cas_core::hooks::types::HookInput;

pub(super) fn warning(input: &HookInput) -> Option<String> {
    if input.tool_name.as_deref() != Some("Bash") {
        return None;
    }
    let command = input.tool_input.as_ref()?.get("command")?.as_str()?;
    let words: Vec<&str> = command.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').collect();
    let loops = words.contains(&"do") && words.contains(&"done") && (words.contains(&"while") || words.contains(&"until"));
    let full_command_line_search = shell_invocations(command).iter().any(|(name, args)| {
        name == "pgrep"
            && args.iter().any(|arg| arg == "--full" || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('f')))
    });
    (loops && full_command_line_search).then(|| {
        "⚠️ SELF-MATCHING WAIT LOOP: `pgrep -f` searches every command line, including the shell running this loop, so the loop can wait on itself forever. \
         Wait by PID with `cas wait --pid <pid>` (capture `$!` when you start it), or on a log marker with `cas wait --log <path> --until <regex>`."
            .to_string()
    })
}

/// cas-2c0b8: `gh run watch`, `gh pr checks --watch`, or a loop around a `gh`
/// CI read, spends the account's shared GitHub quota on every pass.
pub(super) fn gh_poll_warning(input: &HookInput) -> Option<String> {
    if input.tool_name.as_deref() != Some("Bash") {
        return None;
    }
    let command = input.tool_input.as_ref()?.get("command")?.as_str()?;
    let words: Vec<&str> = command.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').collect();
    let looped = words.contains(&"do")
        && words.contains(&"done")
        && ["while", "until", "for"].iter().any(|word| words.contains(word));
    let polls = shell_invocations(command).iter().any(|(name, args)| match name.as_str() {
        "gh" => gh_polls(args, looped),
        // `watch -n 30 gh run list` repeats the `gh` it wraps, and `watch -n 30
        // 'gh run list'` hands one quoted payload to a shell.
        "watch" => match args.iter().position(|arg| arg == "gh") {
            Some(at) => gh_polls(&args[at + 1..], true),
            None => args.last().is_some_and(|payload| {
                shell_invocations(payload).iter().any(|(name, args)| name == "gh" && gh_polls(args, true))
            }),
        },
        _ => false,
    });
    polls.then(|| {
        "⚠️ GITHUB CI POLL: each pass spends the GitHub quota every agent shares; wait with one reminder and end the turn: `coordination action=remind remind_event=ci_completed cross_session=true remind_message=\"CI done\" remind_filter='{\"sha\":\"<40-hex sha>\"}'`. The factory daemon's watcher reads CI once for every subscriber and wakes you when the runs finish."
            .to_string()
    })
}

/// Whether one `gh` invocation's arguments read CI and either wait on it or
/// are repeated by the loop or `watch` around them.
fn gh_polls(gh: &[String], repeated: bool) -> bool {
    let watches = gh.iter().any(|arg| arg == "--watch");
    let gh: Vec<&str> = gh.iter().map(String::as_str).filter(|arg| !arg.starts_with('-')).collect();
    match gh.as_slice() {
        ["run", "watch", ..] => true,
        ["pr", "checks", ..] => watches || repeated,
        ["run", "list" | "view", ..] | ["pr", "view", ..] => repeated,
        ["api", rest @ ..] => {
            repeated && rest.iter().any(|arg| ["/actions/runs", "/check-runs", "/status"].iter().any(|path| arg.contains(path)))
        }
        _ => false,
    }
}
