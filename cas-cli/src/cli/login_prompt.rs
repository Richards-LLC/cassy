//! Account profile names and the answers a login prompt reads.

/// Sibling directories that share a profile prefix without being accounts.
///
/// Lock and scratch directories are created next to a profile by other tooling
/// (`~/.claude-support@example.com.lock`). Listing one as a selectable account
/// offers the operator a choice that cannot work.
const NON_ACCOUNT_SUFFIXES: [&str; 5] = [".lock", ".tmp", ".bak", ".old", ".backup"];

/// Whether a `<prefix><name>` directory names a real account profile.
pub(crate) fn is_account_profile_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let lowered = name.to_ascii_lowercase();
    if NON_ACCOUNT_SUFFIXES
        .iter()
        .any(|suffix| lowered.ends_with(suffix))
    {
        return false;
    }
    // Dotted scratch names like `foo.bak.1777306474` are not accounts either,
    // but `support@petrastella.io` must survive: only reject a marker segment
    // after a dot. A whole alias such as `old` or `backup` is a real account.
    !lowered
        .split('.')
        .skip(1)
        .any(|segment| matches!(segment, "lock" | "tmp" | "bak" | "old" | "backup"))
}

/// Whether an operator-entered account name can become `<prefix><name>`.
pub(crate) fn validate_new_profile_name(
    name: &str,
    main_name: &str,
) -> std::result::Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("enter an email address or account name".to_string());
    }
    if trimmed == main_name {
        return Err(format!(
            "`{main_name}` is the default profile; pick another name"
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c == '/' || c == '\\' || c == '\0')
    {
        return Err("account name cannot contain whitespace or path separators".to_string());
    }
    if trimmed.starts_with('.') {
        return Err("account name cannot start with a dot".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("account name cannot start with a dash".to_string());
    }
    if !is_account_profile_name(trimmed) {
        return Err("that name is reserved for lock/scratch directories".to_string());
    }
    Ok(())
}

/// Keystrokes typed after the email prompt's Enter, for the login flow's
/// later question (the duplicate-account confirmation).
pub(crate) static TYPEAHEAD: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// A typed-ahead Ctrl-D: ends the line it follows, as the terminal would.
pub(crate) const TYPED_EOF: char = '\u{4}';

/// Read the duplicate-account answer from input the picker did not buffer.
///
/// A terminal in canonical mode returns one record per read: a line ending in
/// a newline, or the text before a Ctrl-D, or nothing for Ctrl-D on an empty
/// line. Ctrl-D ends the answer unsent, so a record without a newline is EOF
/// (`None`); waiting for more would make the reader press Ctrl-D twice. A
/// canonical line never exceeds the kernel's line limit, far below the
/// buffer. Pipes and files are streams, not records: a short chunk is not EOF,
/// so they keep `read_line` semantics and only an empty read is EOF.
pub(crate) fn read_answer(input: &mut impl std::io::BufRead, terminal: bool) -> std::io::Result<Option<String>> {
    if !terminal {
        let mut line = String::new();
        return Ok((input.read_line(&mut line)? > 0).then_some(line));
    }
    let record = loop {
        match input.fill_buf() {
            Ok(record) => break record,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    };
    let (line, used) = match record.iter().position(|&byte| byte == b'\n') {
        Some(end) => (Some(String::from_utf8_lossy(&record[..=end]).into_owned()), end + 1),
        None => (None, record.len()),
    };
    input.consume(used);
    Ok(line)
}

/// The next finished line typed ahead of the question that asks for it, as
/// `read_line` returns it: `y\n`, or `""` for Ctrl-D (EOF). An unfinished
/// fragment is discarded: it was read after the email's Enter and never shown,
/// and from here the terminal's own line discipline owns all input.
pub(crate) fn take_typeahead_line() -> Option<String> {
    next_typed_line(&mut TYPEAHEAD.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

pub(crate) fn next_typed_line(typed: &mut String) -> Option<String> {
    let Some(end) = typed.find(['\n', TYPED_EOF]) else {
        typed.clear();
        return None;
    };
    let line: String = typed.drain(..=end).collect();
    Some(if line.ends_with(TYPED_EOF) { String::new() } else { line })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn answers_are_terminal_records_but_pipe_streams() {
        use std::io::{BufReader, Read, Write};
        use std::os::fd::FromRawFd;
        // A real terminal pair in its default canonical mode.
        let (mut master, mut slave) = (0, 0);
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let mut keyboard = unsafe { std::fs::File::from_raw_fd(master) };
        let mut terminal = BufReader::new(unsafe { std::fs::File::from_raw_fd(slave) });
        let mut type_keys = |keys: &[u8]| {
            keyboard.write_all(keys).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // Erase is the terminal's; each record is read once, in order.
        type_keys(b"nx\x7f\x7fy\rn\r");
        assert_eq!(read_answer(&mut terminal, true).unwrap().as_deref(), Some("y\n"));
        assert_eq!(read_answer(&mut terminal, true).unwrap().as_deref(), Some("n\n"));
        // Ctrl-D after an unfinished answer, and on an empty line, is EOF.
        type_keys(b"y\x04");
        assert_eq!(read_answer(&mut terminal, true).unwrap(), None);
        type_keys(b"\x04");
        assert_eq!(read_answer(&mut terminal, true).unwrap(), None);
        // A pipe chunk without a newline is not EOF: the stream continues.
        let stream = std::io::Cursor::new(b"y".to_vec()).chain(std::io::Cursor::new(b"es\n".to_vec()));
        let mut pipe = BufReader::with_capacity(1, stream);
        assert_eq!(read_answer(&mut pipe, false).unwrap().as_deref(), Some("yes\n"));
        assert_eq!(read_answer(&mut pipe, false).unwrap(), None);
    }

    #[test]
    fn new_profile_names_that_could_escape_or_collide_are_refused() {
        assert!(validate_new_profile_name("work@example.com", "main").is_ok());

        for bad in [
            "",
            "   ",
            "main",
            "../escape",
            "a/b",
            "a b",
            ".hidden",
            "-flag",
            "x.lock",
        ] {
            assert!(
                validate_new_profile_name(bad, "main").is_err(),
                "{bad:?} should be refused as a profile directory name"
            );
        }
    }
}
