//! Which native session a Cassy factory session is running.
//!
//! agy mints its own conversation id and Codex its own thread id, while Cassy
//! registers the pane under its own session id, which names no transcript. The
//! pane's hook payload carries the native id, so the owning hook records the
//! pairing: one file per Cassy session in the harness's own state directory.
//! Two panes sharing a working directory never read each other's transcript,
//! and a reader looks only in the account the pane runs under.

use std::io;
use std::path::Path;

/// Where Codex pairings live under `CODEX_HOME` (cas-8681a).
const CODEX_THREADS: &str = "cas-threads";

/// Names that become one path component.
pub(crate) fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Record in `dir` that `cas_session` runs `native`. Returns whether the file
/// was written.
pub(crate) fn record_in(dir: &Path, cas_session: &str, native: &str) -> io::Result<bool> {
    if !safe_name(cas_session) || !safe_name(native) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "session or native session id is not a plain name",
        ));
    }
    let link = dir.join(cas_session);
    if std::fs::read_to_string(&link).is_ok_and(|current| current.trim() == native) {
        return Ok(false);
    }
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    io::Write::write_all(&mut temp, native.as_bytes())?;
    temp.persist(&link).map_err(|error| error.error)?;
    Ok(true)
}

/// The native session recorded in `dir` for `cas_session`, as written.
pub(crate) fn recorded_in(dir: &Path, cas_session: &str) -> Option<String> {
    safe_name(cas_session)
        .then(|| std::fs::read_to_string(dir.join(cas_session)).ok())
        .flatten()
        .map(|native| native.trim().to_owned())
}

/// Record which Codex thread a Cassy factory session is running, under the
/// pane's own `codex_home`.
pub fn record_codex_thread_in(
    codex_home: &Path,
    cas_session: &str,
    thread: &str,
) -> io::Result<bool> {
    record_in(&codex_home.join(CODEX_THREADS), cas_session, thread)
}

/// The Codex thread [`record_codex_thread_in`] recorded for `cas_session`
/// under `codex_home`.
pub fn codex_thread_in(codex_home: &Path, cas_session: &str) -> Option<String> {
    recorded_in(&codex_home.join(CODEX_THREADS), cas_session).filter(|thread| safe_name(thread))
}
