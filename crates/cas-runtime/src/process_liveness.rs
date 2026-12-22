//! Process liveness and PID reuse checks for agent registration and heartbeats.

#[cfg(unix)]
use std::path::PathBuf;

#[cfg(target_os = "macos")]
pub use crate::server_signals::read_pid_taskallinfo;
pub use crate::server_signals::{
    PID_STARTTIME_KEY, pid_alive, pid_is_zombie, pid_matches_fingerprint, read_pid_starttime,
    stamp_pid_fingerprint,
};
#[cfg(target_os = "linux")]
pub use crate::server_signals::{parse_starttime_from_stat, read_pid_stat, stat_state_is_dead};

/// Metadata key holding the start-time fingerprint of the harness that
/// spawned an eagerly registering `cas serve` (the row's `ppid`).
///
/// cas-2a49 (GH #1143): such a row records the MCP child as `pid`. The child
/// can exit and be restarted while the harness keeps running; Claude Code
/// restarts a server that rejected its pre-initialize probe. A fingerprinted
/// live parent is the harness itself, so liveness checks consult it before
/// they declare the worker dead.
pub const PPID_STARTTIME_KEY: &str = "ppid_starttime";

/// Record [`PPID_STARTTIME_KEY`] for `ppid`, but only when that parent is
/// recognisably a harness process. A reparenting target (init, launchd, a
/// subreaper) must never vouch for a worker. An existing fingerprint is
/// cleared first, so a rebound row cannot keep a previous parent's
/// fingerprint.
pub fn stamp_harness_parent_fingerprint(
    agent: &mut crate::types::Agent,
    ppid: u32,
    is_harness_process: impl FnOnce(u32) -> bool,
) {
    agent.metadata.remove(PPID_STARTTIME_KEY);
    if ppid <= 1 || !is_harness_process(ppid) {
        return;
    }
    if let Some(starttime) = read_pid_starttime(ppid) {
        agent
            .metadata
            .insert(PPID_STARTTIME_KEY.to_string(), starttime.to_string());
    }
}

/// Outcome of the daemon's agent-liveness evaluation (EPIC cas-9508 / cas-5b1c).
///
/// Extracted from the inline `if let` stack in `send_agent_heartbeat` so the
/// branch selection (fingerprint vs pid-only vs skip) can be unit-tested
/// without a live daemon, store, or tokio runtime. The caller is responsible
/// for the side effects (`tracing` + `store.mark_stale` + `self.agent_id`
/// clear) — the helper itself is pure data.
#[derive(Debug, PartialEq, Eq)]
pub enum LivenessOutcome {
    /// Agent record has no CC pid. Legacy pre-cas-2749 cohort.
    /// Caller emits `tracing::warn!` and continues heartbeating.
    NoPidRecorded,
    /// CC client is alive. `fingerprint_checked=true` means the strict
    /// (pid+starttime) check verified the process; `false` means the
    /// caller fell back to pid-only liveness because no fingerprint
    /// was stashed at registration (pre-cas-ea46 cohort). The caller
    /// uses `cc_pid` to emit a diagnostic warn! on the pid-only path so
    /// operators can see PID-reuse protection is inactive for that agent.
    Alive {
        cc_pid: u32,
        fingerprint_checked: bool,
    },
    /// CC client is gone or PID was recycled to a different process. Caller
    /// marks agent stale, clears `self.agent_id`, and stops heartbeating.
    /// `fingerprint_checked=true` means the verdict came from the
    /// pid+starttime check; `false` means pid-only.
    Dead {
        cc_pid: u32,
        fingerprint_checked: bool,
    },
}

/// Evaluate the liveness of a Claude Code client from an agent record
/// (EPIC cas-9508 / cas-5b1c).
///
/// Selection logic:
/// - `agent.pid == None` → `NoPidRecorded` (legacy cas-2749 cohort).
/// - `agent.pid == Some(pid)` + fingerprint resolvable (see below):
///   strict (pid, starttime) check via `fingerprint_matches_fn`.
/// - `agent.pid == Some(pid)` + no/malformed fingerprint: pid-only liveness
///   via `pid_alive_fn` → `Alive { fingerprint_checked: false }` or `Dead` with
///   `fingerprint_checked=false`.
///
/// Fingerprint resolution order (cas-b157 typed promotion):
/// 1. `agent.pid_starttime: Option<u64>` — the first-class typed field.
///    Preferred because non-numeric writers cannot stomp it and a future
///    migration-forgot-to-backfill bug would surface as `None` rather
///    than as a parse-failure that silently disables the gate.
/// 2. `agent.metadata[PID_STARTTIME_KEY]` — legacy fallback, kept for
///    one release so agents registered on an older binary and revived
///    mid-flight still benefit from the strong check.
///
/// Both probe functions are injected so tests can drive the outcome matrix
/// without real syscalls — in production the caller passes `pid_alive` and
/// `pid_matches_fingerprint`.
pub fn evaluate_liveness(
    agent: &crate::types::Agent,
    pid_alive_fn: impl Fn(u32) -> bool,
    fingerprint_matches_fn: impl Fn(u32, u64) -> bool,
) -> LivenessOutcome {
    let Some(cc_pid) = agent.pid else {
        return LivenessOutcome::NoPidRecorded;
    };
    let expected_starttime = agent.pid_starttime.or_else(|| {
        // cas-b157 fallback: legacy agents registered pre-migration
        // still have their fingerprint in metadata. Drop this branch
        // after one release when the fleet has churned through the
        // shadow-write window.
        agent
            .metadata
            .get(PID_STARTTIME_KEY)
            .and_then(|s| s.parse::<u64>().ok())
    });
    match expected_starttime {
        Some(expected) => {
            if fingerprint_matches_fn(cc_pid, expected) {
                LivenessOutcome::Alive {
                    cc_pid,
                    fingerprint_checked: true,
                }
            } else {
                LivenessOutcome::Dead {
                    cc_pid,
                    fingerprint_checked: true,
                }
            }
        }
        None => {
            if pid_alive_fn(cc_pid) {
                LivenessOutcome::Alive {
                    cc_pid,
                    fingerprint_checked: false,
                }
            } else {
                LivenessOutcome::Dead {
                    cc_pid,
                    fingerprint_checked: false,
                }
            }
        }
    }
}

/// libproc's BSD info for `pid`; `None` for a zombie or a reaped process.
#[cfg(target_os = "macos")]
pub fn macos_bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    // SAFETY: libproc writes at most the allocated structure and keeps no pointer.
    let read = unsafe {
        libc::proc_pidinfo(
            pid.try_into().ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as libc::c_int,
        )
    };
    if read != size as libc::c_int {
        return None;
    }
    // SAFETY: exact-size success initializes all fields.
    Some(unsafe { info.assume_init() })
}

#[cfg(target_os = "linux")]
pub fn process_executable(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "macos")]
pub fn process_executable(pid: u32) -> Option<PathBuf> {
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most the supplied buffer size and does
    // not retain its pointer. The returned byte count bounds every read.
    let written = unsafe {
        libc::proc_pidpath(
            pid.try_into().ok()?,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    if written <= 0 {
        return None;
    }
    let bytes = path.get(..written as usize)?;
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..end])))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn process_executable(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "linux")]
pub fn process_commandline(pid: u32) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/cmdline")).ok()
}

#[cfg(target_os = "macos")]
pub fn process_commandline(pid: u32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid.try_into().ok()?];
    // SAFETY: sysconf is a read-only query without pointer arguments.
    let max = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).ok()?;
    let mut raw = vec![0u8; max];
    let mut size = raw.len();
    // SAFETY: sysctl writes at most `size` bytes into the allocated buffer.
    // The MIB and size pointers live through the call and are not retained.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            raw.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    raw.truncate(size);
    macos_process_argv(&raw).map(<[u8]>::to_vec)
}

#[cfg(any(target_os = "macos", test))]
fn macos_process_argv(raw: &[u8]) -> Option<&[u8]> {
    // KERN_PROCARGS2: argc, executable path, NUL padding, argv, environ.
    let argc = i32::from_ne_bytes(raw.get(..4)?.try_into().ok()?);
    if argc <= 0 {
        return None;
    }
    let mut start = 4 + raw.get(4..)?.iter().position(|byte| *byte == 0)?;
    while raw.get(start) == Some(&0) {
        start += 1;
    }
    let mut end = start;
    for _ in 0..argc {
        end += raw.get(end..)?.iter().position(|byte| *byte == 0)? + 1;
    }
    raw.get(start..end)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn process_commandline(_pid: u32) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_procargs_preserves_subcommands_without_the_exec_path_or_environment() {
        for path in ["/usr/local/bin/cas", "/Application Support/cas"] {
            let mut raw = 3_i32.to_ne_bytes().to_vec();
            raw.extend_from_slice(format!("{path}\0\0\0{path}\0hub\0serve\0TOKEN=private\0").as_bytes());
            let argv = macos_process_argv(&raw).unwrap();
            assert_eq!(
                String::from_utf8_lossy(argv).replace('\0', " ").trim_end(),
                format!("{path} hub serve")
            );
            assert!(macos_process_argv(&raw[..4]).is_none());
            let unterminated = &raw[..raw.len() - b"\0TOKEN=private\0".len()];
            assert!(macos_process_argv(unterminated).is_none());
        }
        assert!(macos_process_argv(&0_i32.to_ne_bytes()).is_none());
    }
}
