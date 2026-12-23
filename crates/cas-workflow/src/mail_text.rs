//! What a submitted prompt says about itself: the queued messages it carries or
//! names, a peer copy's parties, and whether a harness wrote it.

/// cas-8cbe: the lead of the supervisor's copy of a worker-to-worker message.
const PEER_COPY_LEAD: &str = "Peer worker message copy — from ";

/// The text of the supervisor's copy of a worker peer message.
pub fn peer_copy_text(from: &str, to: &str, message: &str) -> String {
    format!("{PEER_COPY_LEAD}{from} to {to}.\n\n{message}")
}

/// `(from, to, body)` of a supervisor peer copy built by [`peer_copy_text`].
pub fn parse_peer_copy(prompt: &str) -> Option<(&str, &str, &str)> {
    let (header, body) = prompt.strip_prefix(PEER_COPY_LEAD)?.split_once(".\n\n")?;
    let (from, to) = header.split_once(" to ")?;
    Some((from, to, body))
}

/// cas-7ce4: the `[cas #N …]` message ids in a submitted prompt. The daemon
/// stamps every queued message's body with this envelope, so a teams copy
/// Claude Code renders as a teammate message names its row.
pub fn envelope_ids(prompt: &str) -> Vec<i64> {
    const MARKER: &str = "[cas #";
    let mut ids = Vec::new();
    let mut rest = prompt;
    while let Some(start) = rest.find(MARKER) {
        rest = &rest[start + MARKER.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(id) = digits.parse::<i64>()
            && rest[digits.len()..].starts_with(' ')
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// cas-ad92: the message ids named by daemon pointer wakes in a submitted
/// prompt (`CAS wake: message {id} from …`, see `pointer_wake_payload`).
/// cas-7aca: also a typed supervisor wake line (`wake: … (msg {id}) · state
/// below`, see [`crate::state_snapshot::wake_line`]).
/// A named id only selects among rows already addressed to this recipient.
pub fn wake_named_ids(prompt: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    for id in prompt.lines().filter_map(wake_line_id) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// cas-7a05: the one anchored wake-line parse. A wake starts its line, after
/// any paste wrapper; a handle quoted mid-sentence names no wake.
pub fn wake_line_id(line: &str) -> Option<i64> {
    let line = line.trim_start().trim_start_matches("\x1b[200~");
    let line = line
        .strip_prefix("<pasted_content")
        .and_then(|rest| rest.split_once('>'))
        .map_or(line, |(_, body)| body.trim_start());
    let rest = line.strip_prefix("CAS wake: message ").or_else(|| {
        let (wake, _) = line.strip_prefix("wake: ")?.split_once(") · state below")?;
        wake.rsplit_once(" (msg ").map(|(_, id)| id)
    })?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// cas-8737: a prompt carrying a harness envelope (relayed messages, wakes,
/// reminders, lifecycle relays) on any line. Shared with the Commander reply
/// mirror (cas-5c89), so the two agree on what an operator question is.
pub fn is_harness_prompt(prompt: &str) -> bool {
    const MACHINE_PREFIXES: &[&str] = &[
        "Another Claude session sent a message:",
        "CAS wake:",
        "CAS provenance:",
        "[cas #",
        "[supervisor reminder]",
        "[lifecycle",
        "[system-reminder]",
        "<task-notification",
        "<teammate-message",
        "<system-reminder",
    ];
    prompt.lines().any(|line| {
        let line = line.trim_start();
        // cas-7aca: a typed supervisor wake line starts its line, after any
        // paste wrapper (the shared anchored parse).
        MACHINE_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
            || wake_line_id(line).is_some()
    }) || is_harness_whole_message(prompt.trim())
}

/// cas-7cd1: Codex records its launch context as user turns of their own
/// (`# AGENTS.md instructions for …`, or a whole `<environment_context>`
/// block), and the factory daemon types agent mail into a pane as
/// `Message from <sender>: [cas #…]` (`delivery::attribute_for_pty`) and its
/// wakes as `Message from lifecycle-…: …`. These shapes are classified on the
/// whole trimmed message, never per line, so an operator who pastes one of
/// them inside their own text still reaches Commander.
fn is_harness_whole_message(message: &str) -> bool {
    if message.starts_with("# AGENTS.md instructions for ")
        || (message.starts_with("<environment_context>")
            && message.ends_with("</environment_context>"))
    {
        return true;
    }
    message
        .strip_prefix("Message from ")
        .and_then(|rest| rest.split_once(": "))
        .is_some_and(|(sender, body)| {
            !sender.is_empty()
                && !sender.contains(char::is_whitespace)
                && (body.starts_with("[cas #")
                    || sender.starts_with("lifecycle-")
                    || sender.starts_with("lifecycle:"))
        })
}

/// cas-cd3f: the source CAS stamps on the startup brief it queues for a
/// freshly launched supervisor. Read only on a Daemon-stamped row.
pub const SUPERVISOR_STARTUP_SOURCE: &str = "cas-startup";

/// The operator's host-local clock, including its actual zone abbreviation.
/// Chrono's Local offset formats `%Z` as a numeric offset; libc retains the
/// host/TZ zone name and DST rules. Keep the numeric offset as a truthful fallback.
pub fn operator_clock_at(observed_at: chrono::DateTime<chrono::Utc>) -> String {
    #[cfg(unix)]
    {
        let timestamp = observed_at.timestamp() as libc::time_t;
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        let mut buffer = [0u8; 80];
        // SAFETY: timestamp is valid for this call, local points to writable tm
        // storage, and strftime reads it only after localtime_r initializes it.
        // The output buffer and NUL-terminated format have their stated lengths.
        let len = unsafe {
            if libc::localtime_r(&timestamp, local.as_mut_ptr()).is_null() {
                0
            } else {
                libc::strftime(buffer.as_mut_ptr().cast(), buffer.len(), c"%I:%M %p %Z".as_ptr(), local.as_ptr())
            }
        };
        if len > 0 && let Ok(clock) = std::str::from_utf8(&buffer[..len]) {
            let clock = clock.trim_start_matches('0');
            // ET names the same operator zone in standard and daylight time.
            if let Some(time) = clock.strip_suffix(" EST").or_else(|| clock.strip_suffix(" EDT")) {
                return format!("{time} ET");
            }
            return clock.to_owned();
        }
    }
    observed_at.with_timezone(&chrono::Local).format("%-I:%M %p %:z").to_string()
}
