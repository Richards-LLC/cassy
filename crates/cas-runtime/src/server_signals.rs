//! Process identity and signal disposition for long-lived `cas` servers (cas-621ec, cas-5918).
//!
//! `main` resets SIGPIPE to `SIG_DFL` for every `cas` process, so that a
//! short-lived command piped into `head` exits quietly instead of panicking
//! on "Broken pipe". That disposition is fatal to a process that serves other
//! processes. The kernel raises SIGPIPE on any write to a socket or pipe whose
//! reader has gone, unless the write passes `MSG_NOSIGNAL`. Rust's std adds
//! that flag only on some paths: `TcpStream::write_vectored` and plain
//! `write(2)` calls do not. The factory daemon, the MCP server and the bridge
//! write to Unix sockets, and the hub writes HTTP through `writev`. A peer
//! that vanishes mid-write therefore killed the whole server, which also took
//! down every other client it was serving.
//!
//! Each long-lived server entry point calls [`ignore_sigpipe_for_server`]
//! before it serves. The failing write then returns `EPIPE`, the server drops
//! that one peer, and it keeps running. Short-lived commands never call it and
//! keep `main`'s `SIG_DFL`. An ignored signal survives `exec`, but children
//! spawned through `crate::bounded_process::Command` (and so tokio's `Command` and
//! portable-pty's worker PTYs) still start with SIGPIPE at `SIG_DFL`: std
//! resets it in the child before exec (`POSIX_SPAWN_SETSIGDEF` on the
//! posix_spawn path). Worker shells and their pipelines are unaffected.
//!
//! Entry points (asserted by `every_long_lived_server_entry_point_ignores_sigpipe`):
//! - `cas hub serve`: `cli::hub::serve_foreground`
//! - `cas serve` (MCP): `cli::serve_execute`
//! - `cas bridge serve`: `bridge::server::serve`, after its startup banner
//! - the factory daemon: every process entry (`run_daemon`,
//!   `run_daemon_with_boot_progress`, `run_daemon_after_fork`, the forked
//!   children of `fork_into_daemon` and `fork_first_daemon`) and, as a
//!   backstop, `FactoryDaemon::run`.

use std::path::{Path, PathBuf};

/// Ignore SIGPIPE for the rest of this process's life, so a write to a peer
/// that has gone away fails with `EPIPE` instead of killing the server.
///
/// Call it only from a long-lived server entry point. It is idempotent.
pub fn ignore_sigpipe_for_server() {
    #[cfg(unix)]
    // SAFETY: installing SIG_IGN for SIGPIPE is async-signal-safe and does not
    // interact with any Rust-managed state.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// Check whether a PID corresponds to a live process.
///
/// Used by the agent heartbeat liveness gate (EPIC cas-9508 / cas-2749) so the
/// shared `cas serve` daemon stops faking fresh heartbeats for a Claude Code
/// client that has already died.
///
/// On Unix, sends signal 0 via `libc::kill` — returns false on ESRCH (no such
/// process). On non-Unix, falls back to `true` (best-effort; liveness gating
/// is only observed to matter on Linux factory hosts today).
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    // kill(pid, 0) performs the permission/existence check without delivering
    // a signal. errno == ESRCH (3) means the process is gone. EPERM means it
    // exists but we can't signal it — still alive, so return true.
    // Safety: `libc::kill` with signal 0 has no side effects on the target.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    errno != libc::ESRCH
}

#[cfg(not(unix))]
pub fn pid_alive(_pid: u32) -> bool {
    true
}

/// Metadata key used to stash a PID's /proc/<pid>/stat starttime fingerprint
/// (EPIC cas-9508 / cas-ea46). All writers and readers must use this constant
/// so a typo on one side cannot silently disable the liveness gate.
pub const PID_STARTTIME_KEY: &str = "pid_starttime";

/// Stamp the (pid, starttime) fingerprint onto an Agent record for use by the
/// heartbeat liveness gate (EPIC cas-9508 / cas-ea46 + cas-b157 typed
/// promotion).
///
/// Call sites that set `agent.pid = Some(pid)` should call this helper
/// immediately after to keep the pair consistent. When `read_pid_starttime`
/// returns `None` (non-Linux, /proc hidden), nothing is written and the
/// liveness gate falls back to pid-only liveness for that agent — same as
/// legacy agents registered before this fix.
///
/// cas-b157: writes BOTH the typed `agent.pid_starttime` field AND the
/// legacy `metadata[PID_STARTTIME_KEY]` shadow entry for one release.
/// The typed field is the source of truth for the liveness gate; the
/// metadata shadow protects agents registered on an older binary that
/// get revived through the upgraded reader path. Drop the shadow after
/// fleet rollout confirms zero reliance on it.
pub fn stamp_pid_fingerprint(agent: &mut crate::types::Agent, pid: u32) {
    if let Some(starttime) = read_pid_starttime(pid) {
        agent.pid_starttime = Some(starttime);
        agent
            .metadata
            .insert(PID_STARTTIME_KEY.to_string(), starttime.to_string());
    }
}

/// Read the OS process-start timestamp used to fingerprint a PID
/// (EPIC cas-9508 / cas-ea46).
///
/// The Linux kernel recycles PIDs — `pid_max` defaults to 4_194_304 and a busy
/// factory host can wrap it within hours. `pid_alive(pid)` alone cannot tell
/// the difference between "our original Claude Code client is still running"
/// and "some unrelated process got recycled into that PID slot". The starttime
/// field is per-process and invariant for the lifetime of that process, so
/// pairing `(pid, starttime)` gives a collision-resistant fingerprint for the
/// liveness gate.
///
/// Returns `None` when the file cannot be read (process gone, /proc not
/// mounted, permission denied on a pid_ns/cgroup boundary) or when the parse
/// fails. See `parse_starttime_from_stat` for the parsing contract.
#[cfg(target_os = "linux")]
pub fn read_pid_starttime(pid: u32) -> Option<u64> {
    parse_starttime_from_stat(&read_pid_stat(pid)?)
}

#[cfg(target_os = "linux")]
pub fn read_pid_stat(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()
}

/// macOS exposes a stable `(seconds, microseconds)` start timestamp through
/// libproc's `PROC_PIDTBSDINFO`. Combining it into microseconds gives the same
/// equality-only fingerprint contract as Linux's clock-tick value.
#[cfg(target_os = "macos")]
pub fn read_pid_starttime(pid: u32) -> Option<u64> {
    // SAFETY: PROC_PIDTBSDINFO returns exactly a proc_bsdinfo.
    let info = unsafe { read_pidinfo::<libc::proc_bsdinfo>(pid, libc::PROC_PIDTBSDINFO) }?;
    info.pbi_start_tvsec
        .checked_mul(1_000_000)?
        .checked_add(info.pbi_start_tvusec)
}

#[cfg(target_os = "macos")]
pub fn read_pid_taskallinfo(pid: u32) -> Option<libc::proc_taskallinfo> {
    // SAFETY: PROC_PIDTASKALLINFO returns exactly a proc_taskallinfo.
    unsafe { read_pidinfo(pid, libc::PROC_PIDTASKALLINFO) }
}

// SAFETY: callers must pair the flavor with its corresponding native struct T.
#[cfg(target_os = "macos")]
unsafe fn read_pidinfo<T>(pid: u32, flavor: libc::c_int) -> Option<T> {
    cas_store::lane_guard::note_blocking_call(
        cas_store::lane_guard::BlockingKind::Proc,
        "libproc process info",
    );
    let mut info = std::mem::MaybeUninit::<T>::uninit();
    let size = std::mem::size_of::<T>();
    // SAFETY: proc_pidinfo initializes `size` bytes of the supplied
    // native buffer on success; the caller guarantees its matching layout.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            flavor,
            0,
            info.as_mut_ptr().cast(),
            size as libc::c_int,
        )
    };
    if written != size as libc::c_int {
        return None;
    }
    // SAFETY: exact-size success above guarantees full initialization.
    Some(unsafe { info.assume_init() })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn read_pid_starttime(_pid: u32) -> Option<u64> {
    // Platforms without a supported stable start-time API retain pid-only
    // agent liveness. Destructive process-group cleanup separately fails
    // closed when it cannot validate a durable fingerprint.
    None
}

/// Parse the `starttime` (field 22) out of a raw `/proc/<pid>/stat` line.
///
/// Extracted as a pure function so the parsing contract is testable without
/// a live PID (EPIC cas-9508 / cas-ea46, testing persona feedback).
///
/// Parsing note: field 2 is `comm` wrapped in parens and may itself contain
/// spaces and parens (e.g., `cc-wrapper (1)`). We split on the *last* `)` in
/// the file, not the first, before splitting the remainder on whitespace.
/// Field 22 is then index 19 of that remainder (fields 3–52 become indices
/// 0–49).
#[cfg(target_os = "linux")]
pub fn parse_starttime_from_stat(raw: &str) -> Option<u64> {
    let last_paren = raw.rfind(')')?;
    // Skip the `)` and the whitespace that follows it, then split the tail.
    let tail = raw.get(last_paren + 1..)?.trim_start();
    let fields: Vec<&str> = tail.split_whitespace().collect();
    // Field 22 = starttime; the tail begins at field 3, so index = 22 - 3 = 19.
    fields.get(19).and_then(|s| s.parse::<u64>().ok())
}

/// Verify `(pid, expected_starttime)` still identifies the *same* process that
/// was fingerprinted at agent registration (EPIC cas-9508 / cas-ea46).
///
/// Semantics — STRICT by design (adversarial review feedback):
/// - `pid` not alive → `false`.
/// - `pid` exited but not yet reaped (Linux zombie) → `false`.
/// - `pid` alive and starttime matches → `true`.
/// - `pid` alive but starttime differs OR /proc is unreadable → `false`.
///
/// Callers must only invoke this helper when they know a fingerprint was
/// previously stashed at registration (i.e., `agent.metadata` contains
/// `PID_STARTTIME_KEY`). If no fingerprint was stashed — the common case on
/// non-Linux or for legacy agents — the caller should bypass this helper and
/// use `pid_alive` directly. The strict None→false semantics exists so a
/// transient /proc read failure on a host where /proc *did* work at
/// registration is treated as suspicious, not silently trusted.
pub fn pid_matches_fingerprint(pid: u32, expected_starttime: u64) -> bool {
    if !pid_alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        read_pid_stat(pid).is_some_and(|raw| {
            !stat_state_is_dead(&raw) && parse_starttime_from_stat(&raw) == Some(expected_starttime)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        matches!(read_pid_starttime(pid), Some(actual) if actual == expected_starttime)
    }
}

/// True when `pid` has exited and only awaits reaping. Such a process still
/// answers `kill(pid, 0)` and keeps its start time. Always `false` off Linux.
pub fn pid_is_zombie(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        read_pid_stat(pid).is_some_and(|raw| stat_state_is_dead(&raw))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "linux")]
fn stat_state_is_dead(raw: &str) -> bool {
    raw.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| matches!(state, "Z" | "X"))
}

/// Identity of the executable backing a running process, captured at startup.
///
/// Used to detect the "squatter" case: a `cas serve` still running from a
/// binary that has since been deleted or replaced on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExeIdentity {
    /// Executable path with any `" (deleted)"` marker stripped.
    path: PathBuf,
    /// True when the executable was already deleted when we captured it.
    deleted_at_capture: bool,
    /// `(device, inode)` of the executable when captured, if it could be read.
    file_id: Option<(u64, u64)>,
}

impl ExeIdentity {
    /// Capture the identity of the currently running executable.
    pub fn current() -> Option<Self> {
        std::env::current_exe().ok().map(Self::from_exe_path)
    }

    /// Capture the identity of a specific executable path.
    ///
    /// On Linux `/proc/self/exe` (which `current_exe` reads) resolves to
    /// `"<path> (deleted)"` once the file is unlinked, so that suffix is
    /// treated as an immediate staleness signal.
    pub fn from_exe_path(raw: PathBuf) -> Self {
        let text = raw.to_string_lossy().to_string();
        let (path, deleted_at_capture) = match text.strip_suffix(" (deleted)") {
            Some(clean) => (PathBuf::from(clean), true),
            None => (raw, false),
        };
        let file_id = file_identity(&path);
        Self {
            path,
            deleted_at_capture,
            file_id,
        }
    }

    /// The executable path this identity refers to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True when the executable behind this process is no longer the file on
    /// disk: it was already deleted at capture, has since been removed, or was
    /// replaced by a different inode (the usual shape of `cargo install`).
    pub fn is_stale(&self) -> bool {
        if self.deleted_at_capture {
            return true;
        }
        match (self.file_id, file_identity(&self.path)) {
            // Replaced in place (new inode) — an install landed under us.
            (Some(captured), Some(current)) => captured != current,
            // Removed since capture.
            (Some(_), None) => true,
            // We never had an identity to compare against; don't guess stale.
            (None, _) => false,
        }
    }

    /// Human-readable reason a doctor/status surface can print.
    pub fn staleness_reason(&self) -> Option<String> {
        if !self.is_stale() {
            return None;
        }
        let path = self.path.display();
        if self.deleted_at_capture || file_identity(&self.path).is_none() {
            Some(format!("running binary {path} no longer exists on disk"))
        } else {
            Some(format!("running binary {path} was replaced on disk"))
        }
    }
}

fn file_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn an_exited_unreaped_process_state_is_dead_cas_7a27() {
        let tail = "1 1 1 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 4242 0 0";
        let cases = [
            ("harness", "Z", true),
            ("harness", "X", true),
            ("harness", "S", false),
            ("harness", "R", false),
            ("my (weird) proc", "Z", true),
            ("my (weird) proc", "S", false),
            ("Z) Z", "S", false),
        ];
        for (comm, state, dead) in cases {
            let raw = format!("77 ({comm}) {state} {tail}");
            assert_eq!(stat_state_is_dead(&raw), dead, "{raw}");
            assert_eq!(parse_starttime_from_stat(&raw), Some(4242), "{raw}");
        }
    }

    /// How the forked child wrote to its gone peer.
    #[cfg(unix)]
    #[derive(Clone, Copy)]
    enum WriteKind {
        /// `write(2)`, what the factory daemon and the MCP socket use.
        Scalar,
        /// `writev(2)`, what hyper uses for the hub's HTTP/1 responses.
        Vectored,
    }

    /// Fork, reproduce `main`'s SIGPIPE reset, optionally apply the server
    /// fix, then write to a Unix socket whose reader has been dropped. Returns
    /// the raw wait status: exit 0 means the write failed with `EPIPE`, exit 3
    /// means it succeeded or failed some other way. The child only makes
    /// async-signal-safe calls (`signal`, `write`/`writev`, `_exit`), so forking
    /// from the multithreaded test harness is sound.
    #[cfg(unix)]
    fn write_to_closed_peer_in_child(ignore_sigpipe: bool, kind: WriteKind) -> libc::c_int {
        use std::io::{IoSlice, Write};
        use std::os::unix::net::UnixStream;

        let (writer, reader) = UnixStream::pair().unwrap();
        drop(reader);
        let payload = [b'x'; 64];
        // SAFETY: see the function comment; the child never returns.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            // SAFETY: async-signal-safe; this is exactly what `main` does.
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            }
            if ignore_sigpipe {
                ignore_sigpipe_for_server();
            }
            let result = match kind {
                WriteKind::Scalar => (&writer).write(&payload),
                WriteKind::Vectored => {
                    (&writer).write_vectored(&[IoSlice::new(&payload), IoSlice::new(&payload)])
                }
            };
            let code = match result {
                Err(error) if error.raw_os_error() == Some(libc::EPIPE) => 0,
                _ => 3,
            };
            // SAFETY: terminate the forked child without running harness code.
            unsafe { libc::_exit(code) }
        }
        drop(writer);
        let mut status = 0;
        // SAFETY: waiting on our own child.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid, "waitpid failed");
        status
    }

    #[cfg(unix)]
    #[test]
    fn vectored_write_to_a_gone_peer_kills_a_process_with_mains_sigpipe_disposition() {
        // cas-621ec root cause: std's vectored socket write is a bare writev
        // with no MSG_NOSIGNAL, so under `main`'s SIG_DFL it is fatal.
        let status = write_to_closed_peer_in_child(false, WriteKind::Vectored);
        assert!(libc::WIFSIGNALED(status), "wait status {status:#x}");
        assert_eq!(libc::WTERMSIG(status), libc::SIGPIPE);
    }

    #[cfg(unix)]
    #[test]
    fn a_server_that_ignores_sigpipe_sees_epipe_for_every_write_kind() {
        for (kind, name) in [
            (WriteKind::Scalar, "write"),
            (WriteKind::Vectored, "writev"),
        ] {
            let status = write_to_closed_peer_in_child(true, kind);
            assert!(
                libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
                "{name}: the server must survive and observe EPIPE; wait status {status:#x}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn ignoring_sigpipe_twice_is_harmless() {
        // SAFETY: the child only calls async-signal-safe functions (`signal`,
        // `_exit`) before it exits.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            ignore_sigpipe_for_server();
            ignore_sigpipe_for_server();
            // SAFETY: querying the current disposition without changing it.
            let current = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
            // SAFETY: terminate the forked child without running harness code.
            unsafe { libc::_exit(if current == libc::SIG_IGN { 0 } else { 3 }) }
        }
        let mut status = 0;
        // SAFETY: waiting on our own child.
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid, "waitpid failed");
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "wait status {status:#x}"
        );
    }

    /// The body of `fn <name>` in `source`, from its signature to the next
    /// top-level `fn` or `impl` (enough to find a call near its start).
    fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
        let start = source
            .find(signature)
            .unwrap_or_else(|| panic!("`{signature}` not found"));
        let rest = &source[start + signature.len()..];
        let end = [
            "\npub fn ",
            "\npub async fn ",
            "\nfn ",
            "\nasync fn ",
            "\n    pub fn ",
            "\n    pub async fn ",
            "\n    pub fn ",
            "\n    fn ",
            "\n    async fn ",
        ]
        .iter()
        .filter_map(|marker| rest.find(marker))
        .min()
        .unwrap_or(rest.len());
        &rest[..end]
    }

    #[test]
    // pin: SIGPIPE policy is structural across every long-lived entry and fork branch; short-lived main retains the shell pipeline default.
    fn every_long_lived_server_entry_point_ignores_sigpipe() {
        const CALL: &str = "ignore_sigpipe_for_server()";
        let cases: [(&str, &str, &str); 7] = [
            (
                "cli/hub.rs",
                include_str!("../../../cas-cli/src/cli/hub.rs"),
                "fn serve_foreground(",
            ),
            (
                "cli/mod.rs",
                include_str!("../../../cas-cli/src/cli/mod.rs"),
                "fn serve_execute(",
            ),
            (
                "bridge/server/mod.rs",
                include_str!("../../../cas-cli/src/bridge/server/mod.rs"),
                "pub fn serve(",
            ),
            (
                "ui/factory/daemon/process.rs",
                include_str!("../../cas-factory-runtime/src/factory/daemon/process.rs"),
                "pub async fn run_daemon(",
            ),
            (
                "ui/factory/daemon/process.rs",
                include_str!("../../cas-factory-runtime/src/factory/daemon/process.rs"),
                "pub async fn run_daemon_with_boot_progress(",
            ),
            (
                "ui/factory/daemon/process.rs",
                include_str!("../../cas-factory-runtime/src/factory/daemon/process.rs"),
                "pub async fn run_daemon_after_fork(",
            ),
            (
                "ui/factory/daemon/runtime/lifecycle.rs",
                include_str!("../../cas-factory-runtime/src/factory/daemon/runtime/lifecycle.rs"),
                "pub async fn run(&mut self)",
            ),
        ];
        for (file, source, signature) in cases {
            assert!(
                function_body(source, signature).contains(CALL),
                "{file}: `{signature}` must call {CALL} before serving"
            );
        }
        // The two forked daemon children set it right after setsid, before
        // they talk to the parent's boot client.
        for (file, source) in [
            (
                "ui/factory/daemon/process.rs",
                include_str!("../../cas-factory-runtime/src/factory/daemon/process.rs"),
            ),
            (
                "ui/factory/daemon/fork_first.rs",
                include_str!("../../cas-factory-runtime/src/factory/daemon/fork_first.rs"),
            ),
        ] {
            let child = source
                .split("Ok(NixForkResult::Child) => {")
                .nth(1)
                .unwrap_or_else(|| panic!("{file}: no forked child branch"));
            let setsid = child
                .find("setsid()")
                .unwrap_or_else(|| panic!("{file}: child has no setsid"));
            let call = child
                .find(CALL)
                .unwrap_or_else(|| panic!("{file}: forked child must call {CALL}"));
            assert!(
                call > setsid && call - setsid < 400,
                "{file}: {CALL} belongs right after setsid"
            );
        }
    }

    #[test]
    // pin: SIGPIPE policy is structural across every long-lived entry and fork branch; short-lived main retains the shell pipeline default.
    fn short_lived_commands_keep_mains_sigpipe_default() {
        let main = include_str!("../../../cas-cli/src/main.rs");
        assert!(
            main.contains("libc::signal(libc::SIGPIPE, libc::SIG_DFL)"),
            "main.rs must keep SIG_DFL for CLI commands"
        );
        assert!(
            !main.contains("ignore_sigpipe_for_server"),
            "main.rs must not ignore SIGPIPE for every command"
        );
    }
}
