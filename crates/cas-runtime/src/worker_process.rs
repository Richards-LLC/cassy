//! Worker process identity and activity probes.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(target_os = "macos")]
use std::time::SystemTime;

#[cfg(any(target_os = "linux", target_os = "macos", test))]
use crate::agent_liveness::agent_name_from_cmdline;
#[cfg(test)]
use crate::agent_liveness::{
    ProcessTable, agent_name_from_environ, environ_candidate_score, find_worker_pid,
};
#[cfg(target_os = "macos")]
use crate::process_liveness::{macos_bsd_info, process_executable};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::process_liveness::{process_commandline, read_pid_starttime};

/// A descendant process that is doing worker-owned work in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundProcess {
    pub command: String,
    pub age_secs: u64,
}

/// The process tree is either observed completely enough to report, or not
/// available. `Unavailable` is deliberately distinct from an empty list: an
/// inaccessible `/proc` must never be rendered as "no background jobs".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundProcessState {
    Available(Vec<BackgroundProcess>),
    Unavailable,
}

impl BackgroundProcessState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Available(processes) if !processes.is_empty())
    }
}

/// Enumerate live descendants of a worker's resolved pane PID.
///
/// The kernel's `children` files give a bounded, ownership-preserving walk:
/// a cargo build started by the worker is a descendant, while an unrelated
/// host build never is. Process start ages use the same `/proc/<pid>/stat`
/// starttime fingerprint source used elsewhere in Cassy. If either the root
/// traversal or uptime clock cannot be read, return `Unavailable` rather than
/// pretending there are no jobs (cas-058e's fail-honest contract). macOS uses
/// libproc's parent relation and epoch-based start fingerprints instead.
pub fn background_processes_for(root_pid: u32) -> BackgroundProcessState {
    #[cfg(target_os = "linux")]
    {
        let Some(uptime_secs) = proc_uptime_secs() else {
            return BackgroundProcessState::Unavailable;
        };
        let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks_per_second <= 0 {
            return BackgroundProcessState::Unavailable;
        }
        let root_agent = std::fs::read(format!("/proc/{root_pid}/cmdline"))
            .ok()
            .and_then(|raw| agent_name_from_cmdline(&raw));
        let mut queue = VecDeque::from([root_pid]);
        let mut visited = HashSet::from([root_pid]);
        let mut processes = Vec::new();
        while let Some(parent) = queue.pop_front() {
            let Some(children) = descendant_pids(parent) else {
                // A vanished descendant is normal; a root we cannot inspect
                // is not. The latter would turn an unknown tree into a false
                // "none" claim, so surface unavailable.
                if parent == root_pid {
                    return BackgroundProcessState::Unavailable;
                }
                continue;
            };
            for child in children {
                if !visited.insert(child) {
                    continue;
                }
                queue.push_back(child);
                let Some(start_ticks) = read_pid_starttime(child) else {
                    // The process exited during the walk. It is no longer a
                    // running job; continue rather than reporting stale data.
                    continue;
                };
                let age_secs =
                    (uptime_secs - start_ticks as f64 / ticks_per_second as f64).max(0.0) as u64;
                let command = process_command_name(child);
                let harness = std::fs::read(format!("/proc/{child}/cmdline"))
                    .is_ok_and(|raw| is_root_harness(root_pid, parent, root_agent.as_deref(), &raw));
                if !harness && !is_cas_sidecar(&command, child) {
                    processes.push(BackgroundProcess { command, age_secs });
                }
            }
        }
        processes.sort_by(|a, b| a.command.cmp(&b.command).then(a.age_secs.cmp(&b.age_secs)));
        BackgroundProcessState::Available(processes)
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(now) = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) else {
            return BackgroundProcessState::Unavailable;
        };
        let root_agent = process_commandline(root_pid)
            .and_then(|raw| agent_name_from_cmdline(&raw));
        let mut queue = VecDeque::from([root_pid]);
        let mut visited = HashSet::from([root_pid]);
        let mut processes = Vec::new();
        while let Some(parent) = queue.pop_front() {
            let Some(children) = macos_descendant_pids(parent) else {
                if parent == root_pid {
                    return BackgroundProcessState::Unavailable;
                }
                continue;
            };
            for child in children {
                if !visited.insert(child) {
                    continue;
                }
                queue.push_back(child);
                let Some(start_micros) = read_pid_starttime(child) else {
                    continue;
                };
                let raw = process_commandline(child);
                let command = raw
                    .as_deref()
                    .and_then(|raw| raw.split(|byte| *byte == 0).next())
                    .and_then(|arg| std::str::from_utf8(arg).ok())
                    .and_then(|arg| Path::new(arg).file_name()?.to_str())
                    .map(str::to_owned)
                    .or_else(|| {
                        process_executable(child)?
                            .file_name()?
                            .to_str()
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "<command unavailable>".to_string());
                if !raw.as_deref().is_some_and(|raw| {
                    is_root_harness(root_pid, parent, root_agent.as_deref(), raw)
                        || is_known_sidecar_commandline(&command, raw)
                }) {
                    processes.push(BackgroundProcess {
                        command,
                        age_secs: now.as_secs().saturating_sub(start_micros / 1_000_000),
                    });
                }
            }
        }
        processes.sort_by(|a, b| a.command.cmp(&b.command).then(a.age_secs.cmp(&b.age_secs)));
        BackgroundProcessState::Available(processes)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = root_pid;
        BackgroundProcessState::Unavailable
    }
}

#[cfg(target_os = "macos")]
pub fn macos_descendant_pids(parent: u32) -> Option<Vec<u32>> {
    // libproc reports zero for both an empty list and an error. Prove the
    // parent exists and clear errno so a failed root scan stays unavailable.
    read_pid_starttime(parent)?;
    let mut pids = vec![0 as libc::pid_t; 64];
    loop {
        // SAFETY: __error returns this thread's errno; libproc writes only
        // within the allocated PID buffer and retains no pointer.
        let count = unsafe {
            *libc::__error() = 0;
            libc::proc_listchildpids(
                parent.try_into().ok()?,
                pids.as_mut_ptr().cast(),
                std::mem::size_of_val(pids.as_slice()) as libc::c_int,
            )
        };
        if count < 0 || (count == 0 && std::io::Error::last_os_error().raw_os_error() != Some(0)) {
            return None;
        }
        if (count as usize) < pids.len() {
            pids.truncate(count as usize);
            return Some(
                pids.into_iter()
                    .filter_map(|pid| u32::try_from(pid).ok().filter(|pid| *pid > 0))
                    .collect(),
            );
        }
        // Never silently truncate a large or rapidly growing process tree.
        if pids.len() >= 65_536 {
            return None;
        }
        pids.resize(pids.len() * 2, 0);
    }
}

/// Discover immediate children spawned from *any* thread of `parent`.
///
/// `/proc/<pid>/task/<tid>/children` is per-thread, so checking only the
/// process leader misses a child spawned from an executor/test thread. The
/// PPID scan is intentionally retained as a fallback: some procfs mounts do
/// not expose `children`, while field 4 of `/proc/<pid>/stat` remains the
/// kernel's authoritative parent relation.
#[cfg(target_os = "linux")]
fn descendant_pids(parent: u32) -> Option<Vec<u32>> {
    cas_store::lane_guard::note_blocking_call(cas_store::lane_guard::BlockingKind::Proc, "/proc descendant scan");
    let task_dir = std::fs::read_dir(format!("/proc/{parent}/task")).ok()?;
    let mut children = HashSet::new();
    for task in task_dir.flatten() {
        let task_id = task.file_name();
        let Some(task_id) = task_id.to_str() else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(format!("/proc/{parent}/task/{task_id}/children"))
        else {
            continue;
        };
        children.extend(
            raw.split_whitespace()
                .filter_map(|pid| pid.parse::<u32>().ok()),
        );
    }

    // Do not depend on CONFIG_PROC_CHILDREN: scan the visible process table as
    // well, which also catches a child before its spawning thread's children
    // file is published.
    let proc_entries = std::fs::read_dir("/proc").ok()?;
    for entry in proc_entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        if parent_pid_from_stat(&stat) == Some(parent) {
            children.insert(pid);
        }
    }
    Some(children.into_iter().collect())
}

#[cfg(target_os = "linux")]
fn parent_pid_from_stat(raw: &str) -> Option<u32> {
    let tail = raw.get(raw.rfind(')')? + 1..)?.trim_start();
    // Fields after `comm`: state (3), ppid (4), ...
    tail.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "linux")]
fn proc_uptime_secs() -> Option<f64> {
    std::fs::read_to_string("/proc/uptime")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn process_command_name(pid: u32) -> String {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok();
    cmdline
        .as_deref()
        .and_then(|raw| raw.split(|b| *b == 0).find(|part| !part.is_empty()))
        .and_then(|arg0| std::str::from_utf8(arg0).ok())
        .and_then(|arg0| Path::new(arg0).file_name().and_then(|name| name.to_str()))
        .map(str::to_owned)
        .or_else(|| {
            std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .ok()
                .map(|name| name.trim().to_owned())
        })
        .unwrap_or_else(|| "<command unavailable>".to_string())
}

/// A sandbox wrapper can be the matched root. Only its direct harness child
/// shares that exemption; deeper jobs still count even with identical argv.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_root_harness(root_pid: u32, parent_pid: u32, root_agent: Option<&str>, raw: &[u8]) -> bool {
    if parent_pid != root_pid {
        return false;
    }
    let executable = raw.split(|byte| *byte == 0).next()
        .and_then(|arg| std::str::from_utf8(arg).ok())
        .and_then(|arg| Path::new(arg).file_name()?.to_str());
    matches!(executable, Some("claude" | "codex" | "grok" | "opencode" | "agy"))
        && root_agent.is_some_and(|root| agent_name_from_cmdline(raw).as_deref() == Some(root))
}

/// Persistent MCP/harness sidecars are inherited by every worker; treating
/// them as jobs would suppress stall detection forever. They are not user
/// background commands, unlike the cargo/rustc descendants this feature
/// reports. Keep this allowlist tied to their command-line identity rather
/// than filtering every `node`/`npm` process a worker might intentionally run.
#[cfg(target_os = "linux")]
fn is_cas_sidecar(command: &str, pid: u32) -> bool {
    let Some(raw) = std::fs::read(format!("/proc/{pid}/cmdline")).ok() else {
        return false;
    };
    is_known_sidecar_commandline(command, &raw)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_known_sidecar_commandline(command: &str, raw: &[u8]) -> bool {
    if is_tool_host(raw) {
        return true;
    }
    if (command == "cas" || command.starts_with("cas-"))
        && raw.split(|byte| *byte == 0).any(|part| part == b"serve")
    {
        return true;
    }
    // The locked Playwright CLI bundles MCP. Its browser server is a sidecar;
    // `playwright test` remains an actual worker job. npm may rewrite argv[0]
    // into a process title instead of retaining the original argument vector.
    let argv: Vec<_> = raw.split(|byte| *byte == 0).collect();
    let bundled_cli = argv.windows(2).any(|pair| {
        pair[1] == b"mcp" && std::str::from_utf8(pair[0]).is_ok_and(|arg| {
            let path = Path::new(arg);
            path.file_name().is_some_and(|name| name == "playwright")
                || path.ends_with("playwright/cli.js")
        })
    });
    let npm_title = argv.first().is_some_and(|arg| {
        std::str::from_utf8(arg).is_ok_and(|title| {
            title.split_whitespace().take(4).eq(["npm", "exec", "playwright", "mcp"])
        })
    });
    if (command == "node" || command == "npx" || command.starts_with("npm"))
        && (bundled_cli || npm_title)
    {
        return true;
    }
    let commandline = String::from_utf8_lossy(raw).to_ascii_lowercase();
    [
        "@playwright/mcp",
        "playwright-mcp",
        ".playwright-mcp-profile",
        "@neondatabase/mcp-server-neon",
        "mcp-server-neon",
    ]
    .iter()
    .any(|marker| commandline.contains(marker))
}

/// A harness's own long-lived process that starts its tools. OpenCode's TUI
/// runs its engine as `opencode serve --stdio`, which keeps `opencode-pty`.
fn is_tool_host(raw: &[u8]) -> bool {
    let mut argv = raw.split(|byte| *byte == 0);
    let name = argv
        .next()
        .and_then(|arg0| std::str::from_utf8(arg0).ok())
        .and_then(|arg0| Path::new(arg0).file_name()?.to_str());
    match name {
        Some("codex-code-mode-host" | "node_repl" | "opencode-pty") => true,
        Some("opencode") => argv.next() == Some(b"serve"),
        _ => false,
    }
}

/// Sum of user+system jiffies from `/proc/<pid>/stat` (fields 14 and 15
/// after the parenthesized `comm`). `None` when unreadable or non-Linux.
pub fn process_cpu_ticks(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        process_cpu_sample(pid).map(|(_, ticks)| ticks)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// CPU counters with start-time identities for live worker-owned work.
/// When jobs exist, harness timers cannot prove those jobs are progressing.
/// Otherwise retain harness CPU as evidence of foreground inference. Persistent
/// MCP sidecars and their descendants cannot supply either signal.
/// Keep counters separate: summing lifetime ticks before taking a delta would
/// mistake a newly attached process for activity and lose work when one exits.
pub fn worker_cpu_samples(root_pid: u32) -> Option<Vec<(u32, String, u64)>> {
    #[cfg(target_os = "linux")]
    {
        let mut queue = VecDeque::from([root_pid]);
        let mut visited = HashSet::from([root_pid]);
        let mut samples = Vec::new();
        while let Some(parent) = queue.pop_front() {
            let Some(children) = descendant_pids(parent) else {
                if parent == root_pid {
                    return None;
                }
                continue; // A descendant can exit during the sample.
            };
            for child in children {
                if !visited.insert(child) {
                    continue;
                }
                let raw = process_commandline(child).unwrap_or_default();
                let sidecar = is_known_sidecar_commandline(&process_command_name(child), &raw);
                if sidecar && !is_tool_host(&raw) {
                    continue;
                }
                queue.push_back(child);
                if !sidecar && let Some((fingerprint, ticks)) = process_cpu_sample(child) {
                    samples.push((child, fingerprint, ticks));
                }
            }
        }
        if samples.is_empty() {
            let (fingerprint, ticks) = process_cpu_sample(root_pid)?;
            samples.push((root_pid, fingerprint, ticks));
        }
        Some(samples)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root_pid;
        None
    }
}

#[cfg(target_os = "linux")]
fn process_cpu_sample(pid: u32) -> Option<(String, u64)> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tail = raw.get(raw.rfind(')')? + 1..)?;
    // After comm: state(3), ... utime(14), stime(15), ... starttime(22).
    let mut parts = tail.split_whitespace();
    let utime: u64 = parts.nth(11)?.parse().ok()?;
    let stime: u64 = parts.next()?.parse().ok()?;
    let fingerprint = parts.nth(6)?.to_owned();
    Some((fingerprint, utime.saturating_add(stime)))
}

/// Per-descendant CPU and output counters. Counter changes prove work even
/// when a quiet harness is waiting on a non-Rust child that only writes logs.
/// Never include the harness's own timers or persistent service subtrees.
/// Each counter is fenced by the kernel's parent and start-time identities.
pub fn worker_child_samples(root: u32) -> Option<Vec<(u32, u64, u64, u64)>> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let root_start = read_pid_starttime(root)?;
        let mut queue = VecDeque::from([(root, root_start)]);
        let mut visited = HashSet::from([root]);
        let mut samples = Vec::new();
        while let Some((parent, parent_start)) = queue.pop_front() {
            #[cfg(target_os = "linux")]
            let children = descendant_pids(parent);
            #[cfg(target_os = "macos")]
            let children = macos_descendant_pids(parent);
            let Some(children) = children else { continue };
            for pid in children {
                if visited.len() >= 1024 { return None; }
                if !visited.insert(pid) { continue; }
                let Some(start) = read_pid_starttime(pid) else { continue };
                let Some(raw) = process_commandline(pid).filter(|raw| !raw.is_empty()) else { continue };
                let command = raw.split(|byte| *byte == 0).next()
                    .and_then(|arg| std::str::from_utf8(arg).ok())
                    .and_then(|arg| Path::new(arg).file_name()?.to_str()).unwrap_or_default();
                let sidecar = is_known_sidecar_commandline(command, &raw);
                // Code-mode hosts launch real tool children. The host itself
                // cannot prove work; daemon/MCP service subtrees cannot either.
                if sidecar && !is_tool_host(&raw) { continue; }
                if process_parent(pid) != Some(parent)
                    || read_pid_starttime(parent) != Some(parent_start) { continue; }
                queue.push_back((pid, start));
                if sidecar { continue; }
                if let Some((cpu, written)) = child_counters(pid)
                    && read_pid_starttime(pid) == Some(start)
                    && process_parent(pid) == Some(parent)
                {
                    samples.push((pid, start, cpu, written));
                }
            }
        }
        (read_pid_starttime(root) == Some(root_start)).then_some(samples)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    { let _ = root; None }
}

pub fn process_parent(pid: u32) -> Option<u32> {
    #[cfg(target_os = "linux")]
    { parent_pid_from_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?) }
    #[cfg(target_os = "macos")]
    { Some(macos_bsd_info(pid)?.pbi_ppid) }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    { let _ = pid; None }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn child_counters(pid: u32) -> Option<(u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        let cpu = process_cpu_sample(pid)?.1;
        // wchar includes buffered log and pipe writes, unlike write_bytes
        // which counts only physical disk IO. Unreadable IO is unknown.
        let written = std::fs::read_to_string(format!("/proc/{pid}/io")).ok()?
            .lines().find_map(|line| line.strip_prefix("wchar:")?.trim().parse().ok())?;
        Some((cpu, written))
    }
    #[cfg(target_os = "macos")]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v2>::uninit();
        // SAFETY: RUSAGE_INFO_V2 initializes exactly this allocated layout.
        let result = unsafe { libc::proc_pid_rusage(pid.try_into().ok()?, libc::RUSAGE_INFO_V2,
            usage.as_mut_ptr().cast()) };
        if result != 0 { return None; }
        // SAFETY: libproc returned success for the complete v2 structure.
        let usage = unsafe { usage.assume_init() };
        Some((usage.ri_user_time.saturating_add(usage.ri_system_time), usage.ri_diskio_byteswritten))
    }
}

/// True when `pid` consumed CPU between two short samples — the mid-
/// inference signal for codex workers whose rollout path is unresolved
/// (cas-c655). 50 ms ceiling keeps `is-wedged` snappy.
pub fn process_cpu_busy(pid: u32) -> bool {
    let Some(t1) = process_cpu_ticks(pid) else {
        return false;
    };
    std::thread::sleep(Duration::from_millis(50));
    let Some(t2) = process_cpu_ticks(pid) else {
        return false;
    };
    t2 > t1
}

/// How long an unread Claude Code team permission request must remain pending
/// before it is an operator-visible approval hang rather than a transient
/// routing delay. The inbox is the authoritative signal because Claude can
/// suspend before writing the corresponding `tool_use` to its transcript.
pub const LEADER_APPROVAL_PENDING_THRESHOLD_SECS: u64 = 5 * 60;

const PENDING_COMMAND_EXCERPT_CHARS: usize = 240;

/// A Claude Code team permission request that is still waiting in the lead's
/// inbox. This deliberately carries a bounded command excerpt: it is enough
/// to identify the blocked operation without copying a potentially large or
/// secret-bearing tool payload into every status poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPermission {
    pub request_id: Option<String>,
    pub tool_name: String,
    pub command_excerpt: String,
    pub age_secs: u64,
}

fn command_excerpt(command: &str) -> String {
    let collapsed = command.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut excerpt: String = collapsed
        .chars()
        .take(PENDING_COMMAND_EXCERPT_CHARS)
        .collect();
    if collapsed.chars().count() > PENDING_COMMAND_EXCERPT_CHARS {
        excerpt.push('…');
    }
    excerpt
}

/// Resolve the Claude config root for worker permission and recovery evidence.
pub fn claude_config_root(account_dir: Option<&str>) -> Option<PathBuf> {
    let expand_home = |value: &str| {
        value.strip_prefix("~/").map_or_else(
            || PathBuf::from(value),
            |suffix| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(suffix))
                    .unwrap_or_else(|| PathBuf::from(value))
            },
        )
    };
    let configured = account_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(expand_home)
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        });
    configured.or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".claude"))
    })
}

fn pending_permission_from_inbox(
    inbox: &serde_json::Value,
    worker_name: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<PendingPermission> {
    let mut newest: Option<(chrono::DateTime<chrono::Utc>, PendingPermission)> = None;
    for entry in inbox.as_array()? {
        if entry.get("from").and_then(serde_json::Value::as_str) != Some(worker_name)
            || entry.get("read").and_then(serde_json::Value::as_bool) != Some(false)
        {
            continue;
        }
        let Some(text) = entry.get("text").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Ok(request) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        if request.get("type").and_then(serde_json::Value::as_str) != Some("permission_request") {
            continue;
        }
        let timestamp = entry
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&chrono::Utc));
        let Some(timestamp) = timestamp else {
            continue;
        };
        let tool_name = request
            .get("tool_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let command = request
            .get("input")
            .and_then(|input| input.get("command"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let pending = PendingPermission {
            request_id: request
                .get("request_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            tool_name,
            command_excerpt: command_excerpt(command),
            age_secs: (now - timestamp).num_seconds().max(0) as u64,
        };
        if newest
            .as_ref()
            .is_none_or(|(newest_timestamp, _)| timestamp > *newest_timestamp)
        {
            newest = Some((timestamp, pending));
        }
    }
    newest.map(|(_, pending)| pending)
}

/// Read Claude Code's durable team-lead inbox. This is intentionally
/// best-effort: missing/unreadable state means the caller must fall back to
/// transcript and process evidence, never that a permission wait is present.
pub fn pending_permission_for_worker(
    worker_name: &str,
    factory_session: Option<&str>,
    account_dir: Option<&str>,
) -> Option<PendingPermission> {
    let session = factory_session?.trim();
    if session.is_empty() {
        return None;
    }
    let path = claude_config_root(account_dir)?
        .join("teams")
        .join(session)
        .join("inboxes")
        .join("team-lead.json");
    let body = std::fs::read_to_string(path).ok()?;
    let inbox = serde_json::from_str(&body).ok()?;
    pending_permission_from_inbox(&inbox, worker_name, chrono::Utc::now())
}

/// A pending team permission request is a hang only when the worker process
/// remains alive and the process table proves there is no child doing the
/// requested work. `Unavailable` is not treated as an empty process list.
pub fn is_leader_approval_hang(
    pid_alive: bool,
    pending_permission: Option<&PendingPermission>,
    background_processes: &BackgroundProcessState,
) -> bool {
    pid_alive
        && pending_permission
            .is_some_and(|pending| pending.age_secs >= LEADER_APPROVAL_PENDING_THRESHOLD_SECS)
        && matches!(
            background_processes,
            BackgroundProcessState::Available(processes) if processes.is_empty()
        )
}

/// Shared positive-work predicate for every liveness surface. A transcript
/// can say that no tool call is in flight while a background `cargo`/`rustc`
/// descendant is still running, so neither signal alone is authoritative.
pub fn has_active_work(
    in_flight_tool_call: bool,
    background_processes: &BackgroundProcessState,
) -> bool {
    in_flight_tool_call || background_processes.is_active()
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use std::io::{BufRead, BufReader};

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::*;

    #[test]
    fn pending_permission_parser_uses_newest_unread_request_and_excerpt() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-06T18:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let inbox = serde_json::json!([
            {
                "from": "worker",
                "read": false,
                "timestamp": "2026-09-06T17:50:00Z",
                "text": serde_json::json!({
                    "type": "permission_request",
                    "request_id": "old",
                    "tool_name": "Bash",
                    "input": {"command": "echo old"}
                }).to_string()
            },
            {
                "from": "worker",
                "read": false,
                "timestamp": "2026-09-06T17:54:00Z",
                "text": serde_json::json!({
                    "type": "permission_request",
                    "request_id": "new",
                    "tool_name": "Bash",
                    "input": {"command": "python3 - <<'PY'\nrewrite target\nPY"}
                }).to_string()
            },
            {
                "from": "other-worker",
                "read": false,
                "timestamp": "2026-09-06T17:59:00Z",
                "text": serde_json::json!({
                    "type": "permission_request",
                    "request_id": "other",
                    "tool_name": "Bash",
                    "input": {"command": "echo other"}
                }).to_string()
            },
            {
                "from": "worker",
                "read": true,
                "timestamp": "2026-09-06T17:59:30Z",
                "text": serde_json::json!({"type": "permission_request"}).to_string()
            }
        ]);
        let pending = pending_permission_from_inbox(&inbox, "worker", now)
            .expect("unread worker permission request");
        assert_eq!(pending.request_id.as_deref(), Some("new"));
        assert_eq!(pending.tool_name, "Bash");
        assert_eq!(pending.age_secs, 360);
        assert_eq!(
            pending.command_excerpt,
            "python3 - <<'PY' rewrite target PY"
        );
    }


    #[test]
    fn environ_candidate_score_prefers_codex_over_cas_serve() {
        assert!(
            environ_candidate_score(Some(b"codex\0--yolo\0"))
                > environ_candidate_score(Some(b"cas\0serve\0--foreground\0"))
        );
        assert_eq!(
            environ_candidate_score(Some(b"cas\0serve\0--foreground\0")),
            0
        );
        assert_eq!(environ_candidate_score(Some(b"codex\0--yolo\0")), 100);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn background_processes_reports_a_real_long_running_child_and_no_child_case() {
        use crate::bounded_process::Command;
        use std::process::{Child, Stdio};

        struct HeldJob(Child);
        impl Drop for HeldJob {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let root = std::process::id();
        assert_eq!(
            background_processes_for(root),
            BackgroundProcessState::Available(vec![])
        );
        assert_eq!(
            background_processes_for(u32::MAX),
            BackgroundProcessState::Unavailable
        );
        for (command, argument, active) in [
            ("cargo", "build", true),
            ("cas", "serve", false),
            ("node", "@playwright/mcp/cli.js", false),
            ("node", "node_modules/playwright/cli.js", true),
        ] {
            let started = std::time::Instant::now();
            let mut child = HeldJob(
                Command::new("/bin/bash")
                    .arg0(command)
                    .args([
                        "--noprofile",
                        "--norc",
                        "-c",
                        "printf 'ready\\n'; read -r _",
                        "fixture",
                        argument,
                    ])
                    // The lookup must inspect argv, never inherited env markers.
                    .env("CAS_PROCESS_TEST_MARKER", "@playwright/mcp")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .expect("spawn owned background fixture"),
            );
            let mut ready = String::new();
            BufReader::new(child.0.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            assert_eq!(ready, "ready\n", "fixture must be running before lookup");
            let observed = background_processes_for(root);
            let BackgroundProcessState::Available(processes) = &observed else {
                panic!("native child lookup unexpectedly unavailable: {observed:?}");
            };
            assert_eq!(
                has_active_work(false, &observed),
                active,
                "{command} {argument}: {observed:?}"
            );
            if active {
                assert!(
                    processes.iter().any(|process| process.command == command
                        && process.age_secs <= started.elapsed().as_secs() + 1),
                    "expected named, age-bearing evidence: {processes:?}"
                );
            }
            drop(child);
        }
        assert_eq!(
            background_processes_for(root),
            BackgroundProcessState::Available(vec![])
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn codex_host_tree_is_idle_except_for_owned_work() {
        use std::io::Write;
        use crate::bounded_process::Command;
        use std::process::{Child, Stdio};

        struct Harness(Child);
        impl Drop for Harness {
            fn drop(&mut self) {
                // EOF lets the host reap its job and the harness reap the host.
                drop(self.0.stdin.take());
                let _ = self.0.wait();
            }
        }
        let host = r#"
            job=
            trap 'if [[ -n "$job" ]]; then kill "$job"; wait "$job" || :; fi' EXIT
            printf 'idle\n'
            while read -r command; do
                case "$command" in
                    start)
                        (exec -a cargo /bin/bash --noprofile --norc -c 'printf "working\n"; read -r _') <&0 &
                        job=$!
                        wait "$job" || :
                        job=
                        printf 'idle\n'
                        ;;
                esac
            done
        "#;
        // A dedicated Codex root owns a persistent host; tool jobs belong below
        // that host. No reliance on other tests leaving this process child-free.
        let mut harness = Harness(Command::new("/bin/bash")
            .arg0("codex")
            .args(["--noprofile", "--norc", "-c", r#"
                /bin/bash --noprofile --norc -c \
                    'exec -a /vendor/bin/codex-code-mode-host /bin/bash --noprofile --norc -c "$1"' \
                    fixture "$1" <&0 &
                wait "$!"
            "#, "fixture", host])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
        let mut output = BufReader::new(harness.0.stdout.take().unwrap());
        for (command, expected, active) in [("", "idle", false), ("start", "working", true), ("stop", "idle", false)] {
            if !command.is_empty() {
                writeln!(harness.0.stdin.as_mut().unwrap(), "{command}").unwrap();
            }
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), expected);
            let observed = background_processes_for(harness.0.id());
            assert!(matches!(observed, BackgroundProcessState::Available(_)), "{observed:?}");
            assert_eq!(has_active_work(false, &observed), active, "{expected}: {observed:?}");
        }
    }

    /// cas-cff4: a sandbox wrapper (bwrap) carries the worker's argv, so it is
    /// the matched root and the harness is its child. An idle harness is not
    /// its own background job; counting it hid every stall of such a worker.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn sandboxed_harness_is_not_its_own_background_job_cas_cff4() {
        use crate::bounded_process::Command;
        use std::process::{Child, Stdio};

        struct Sandbox(Child);
        impl Drop for Sandbox {
            fn drop(&mut self) {
                drop(self.0.stdin.take());
                let _ = self.0.wait();
            }
        }
        // The job deliberately carries the same flag as the harness. Identity
        // alone cannot exempt a real job, either beside or below the harness.
        for (program, active) in [
            (r#"exec -a claude /bin/bash --noprofile --norc -c 'printf "ready\n"; read -r _' fixture --agent-name sandboxed-worker"#, false),
            (r#"exec -a cargo /bin/bash --noprofile --norc -c 'printf "ready\n"; read -r _' fixture --agent-name sandboxed-worker"#, true),
            (r#"exec -a claude /bin/bash --noprofile --norc -c '(exec -a claude /bin/bash --noprofile --norc -c '\''printf "ready\n"; read -r _'\'' fixture --agent-name sandboxed-worker) <&0 & wait "$!"' fixture --agent-name sandboxed-worker"#, true),
        ] {
            let mut sandbox = Sandbox(Command::new("/bin/bash")
                .arg0("bwrap")
                .args(["--noprofile", "--norc", "-c", &format!("({program}) <&0 & wait \"$!\""),
                    "fixture", "--agent-name", "sandboxed-worker"])
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
            let mut line = String::new();
            BufReader::new(sandbox.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "ready");
            let observed = background_processes_for(sandbox.0.id());
            assert!(matches!(observed, BackgroundProcessState::Available(_)), "{observed:?}");
            assert_eq!(has_active_work(false, &observed), active, "{program}: {observed:?}");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn known_mcp_sidecars_do_not_count_as_worker_background_jobs() {
        assert!(is_known_sidecar_commandline(
            "npm",
            b"npm\0exec\0@playwright/mcp@0.0.70\0"
        ));
        assert!(is_known_sidecar_commandline(
            "node",
            b"node\0.../@playwright/mcp/cli.js\0"
        ));
        for (command, raw) in [
            ("node_repl", b"/vendor/bin/node_repl\0".as_slice()),
            ("opencode", b"/home/u/.opencode/bin/opencode\0serve\0--stdio\0--port\x000\0".as_slice()),
            ("opencode-pty", b"/cache/opencode-pty\0daemon\0".as_slice()),
            ("node", b"node\0node_modules/playwright/cli.js\0mcp\0".as_slice()),
            ("node", b"node\0node_modules/.bin/playwright\0mcp\0".as_slice()),
            ("npm", b"npm\0exec\0--prefix\0hub-web\0playwright\0mcp\0".as_slice()),
            ("npm exec playwr", b"npm exec playwright mcp --headless\0".as_slice()),
        ] {
            assert!(is_known_sidecar_commandline(command, raw));
        }
        assert!(is_known_sidecar_commandline("cas", b"cas\0serve\0"));
        assert!(!is_known_sidecar_commandline("node", b"node\0server.js\0"));
        for (command, raw) in [
            ("cargo", b"cargo\0test\0".as_slice()),
            ("cargo", b"cargo\0test\0codex-code-mode-host\0".as_slice()),
            ("cargo", b"cargo\0test\0node_repl\0".as_slice()),
            ("opencode", b"opencode\0run\0review\0".as_slice()),
            ("node", b"node\0codex-code-mode-host.js\0".as_slice()),
            ("cargo-nextest", b"cargo-nextest\0nextest\0run\0".as_slice()),
            ("node", b"node\0node_modules/playwright/cli.js\0test\0".as_slice()),
            ("node", b"node\0node_modules/vite/bin/vite.js\0".as_slice()),
        ] {
            assert!(!is_known_sidecar_commandline(command, raw), "owned build/browser job must count: {command}");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cas_6eec_background_activity_excludes_another_process_tree() {
        let mut idle_pane = crate::bounded_process::Command::new("sleep").arg("30").spawn().unwrap();
        let mut unrelated_job = crate::bounded_process::Command::new("sleep").arg("30").spawn().unwrap();
        let observed = background_processes_for(idle_pane.id());
        unrelated_job.kill().unwrap();
        unrelated_job.wait().unwrap();
        idle_pane.kill().unwrap();
        idle_pane.wait().unwrap();
        assert_eq!(observed, BackgroundProcessState::Available(vec![]), "a live sibling job must not suppress this worker's quiet warning");
    }

    struct FakeProcessTable {
        entries: std::collections::HashMap<u32, (Option<Vec<u8>>, Option<Vec<u8>>)>,
    }

    impl ProcessTable for FakeProcessTable {
        fn pids(&self) -> Vec<u32> {
            self.entries.keys().copied().collect()
        }
        fn cmdline(&self, pid: u32) -> Option<Vec<u8>> {
            self.entries.get(&pid).and_then(|e| e.0.clone())
        }
        fn environ(&self, pid: u32) -> Option<Vec<u8>> {
            self.entries.get(&pid).and_then(|e| e.1.clone())
        }
    }

    #[test]
    fn agent_name_from_cmdline_extracts_flag_value() {
        let cmdline = b"claude\0--dangerously-skip-permissions\0--agent-name\0hv-live\0";
        assert_eq!(
            agent_name_from_cmdline(cmdline),
            Some("hv-live".to_string())
        );
    }

    #[test]
    fn agent_name_from_cmdline_tolerates_nice_wrapper_prefix() {
        // maybe_wrap_with_nice (cas-pty) may prepend `nice -n <N>` — the
        // flag search must not assume a fixed argv position.
        let cmdline = b"nice\0-n\010\0claude\0--agent-name\0hv-live\0";
        assert_eq!(
            agent_name_from_cmdline(cmdline),
            Some("hv-live".to_string())
        );
    }

    #[test]
    fn agent_name_from_cmdline_none_without_flag() {
        let cmdline = b"cas\0serve\0--foreground\0";
        assert_eq!(agent_name_from_cmdline(cmdline), None);
    }

    #[test]
    fn agent_name_from_environ_extracts_codex_env_var() {
        // Codex workers carry identity only in env (no --agent-name in
        // argv) — cas-f781 investigation.
        let environ = b"PATH=/usr/bin\0CAS_AGENT_NAME=hv-live\0CAS_AGENT_ROLE=worker\0";
        assert_eq!(
            agent_name_from_environ(environ),
            Some("hv-live".to_string())
        );
    }

    #[test]
    fn agent_name_from_environ_none_without_var() {
        let environ = b"PATH=/usr/bin\0HOME=/root\0";
        assert_eq!(agent_name_from_environ(environ), None);
    }

    #[test]
    fn find_worker_pid_prefers_live_agent_name_match_over_unrelated_process() {
        let mut entries = std::collections::HashMap::new();
        // An unrelated process (e.g. the tracked stale child pid from the
        // agent store) with no agent-name of its own.
        entries.insert(9999, (Some(b"cas\0serve\0".to_vec()), None));
        // The real worker: claude spawned with --agent-name hv-live.
        entries.insert(
            4242,
            (
                Some(b"claude\0--dangerously-skip-permissions\0--agent-name\0hv-live\0".to_vec()),
                None,
            ),
        );
        let table = FakeProcessTable { entries };
        assert_eq!(find_worker_pid(&table, "hv-live"), Some(4242));
    }

    #[test]
    fn find_worker_pid_matches_codex_via_environ() {
        let mut entries = std::collections::HashMap::new();
        entries.insert(
            5555,
            (
                Some(b"codex\0exec\0".to_vec()),
                Some(b"PATH=/usr/bin\0CAS_AGENT_NAME=hv-live\0".to_vec()),
            ),
        );
        let table = FakeProcessTable { entries };
        assert_eq!(find_worker_pid(&table, "hv-live"), Some(5555));
    }

    /// cas-c655: when both `cas serve` (MCP child) and the real `codex`
    /// binary inherit `CAS_AGENT_NAME`, prefer the codex PID — is-wedged
    /// was previously reporting the cas-serve PID as the worker.
    #[test]
    fn find_worker_pid_prefers_codex_binary_over_cas_serve_environ_twin() {
        let mut entries = std::collections::HashMap::new();
        entries.insert(
            111084, // cas serve — the false PID from the bug report
            (
                Some(b"cas\0serve\0--foreground\0".to_vec()),
                Some(b"PATH=/usr/bin\0CAS_AGENT_NAME=worker-android\0".to_vec()),
            ),
        );
        entries.insert(
            222000,
            (
                Some(b"/home/x/.local/bin/codex\0--yolo\0--no-alt-screen\0".to_vec()),
                Some(b"PATH=/usr/bin\0CAS_AGENT_NAME=worker-android\0".to_vec()),
            ),
        );
        let table = OrderedFakeProcessTable {
            // Enumerate cas-serve FIRST so a naive .find() would pick it.
            order: vec![111084, 222000],
            entries,
        };
        assert_eq!(
            find_worker_pid(&table, "worker-android"),
            Some(222000),
            "codex harness binary must win over cas-serve descendant"
        );
    }

    #[test]
    fn find_worker_pid_none_when_no_process_matches() {
        let mut entries = std::collections::HashMap::new();
        entries.insert(1, (Some(b"init\0".to_vec()), None));
        let table = FakeProcessTable { entries };
        assert_eq!(find_worker_pid(&table, "hv-live"), None);
    }

    /// A `ProcessTable` whose `pids()` returns entries in an EXPLICIT,
    /// caller-controlled order — `FakeProcessTable`'s `HashMap`-backed
    /// `pids()` has unspecified iteration order, which can't reliably
    /// reproduce "the wrong candidate is scanned first" (cas-a91b).
    struct OrderedFakeProcessTable {
        order: Vec<u32>,
        entries: std::collections::HashMap<u32, (Option<Vec<u8>>, Option<Vec<u8>>)>,
    }

    impl ProcessTable for OrderedFakeProcessTable {
        fn pids(&self) -> Vec<u32> {
            self.order.clone()
        }
        fn cmdline(&self, pid: u32) -> Option<Vec<u8>> {
            self.entries.get(&pid).and_then(|e| e.0.clone())
        }
        fn environ(&self, pid: u32) -> Option<Vec<u8>> {
            self.entries.get(&pid).and_then(|e| e.1.clone())
        }
    }

    #[test]
    fn find_worker_pid_prefers_cmdline_match_over_environ_match_regardless_of_scan_order() {
        // cas-a91b P1: CAS_AGENT_NAME is inherited by EVERY descendant of the
        // worker (its `cas serve` child, git, cargo, ...) — an environ-only
        // match is not proof of being the actual leader, unlike argv, which
        // is never copied to children. Simulate the exact failure mode: a
        // descendant (environ match only) is enumerated BEFORE the real
        // leader (cmdline match) — proving the two-pass priority fix picks
        // the leader regardless of scan order, where the pre-fix single-pass
        // `.find()` would have nondeterministically returned the descendant.
        let mut entries = std::collections::HashMap::new();
        entries.insert(
            9999,
            (
                Some(b"cas\0serve\0".to_vec()),
                Some(b"PATH=/usr/bin\0CAS_AGENT_NAME=hv-live\0".to_vec()),
            ),
        );
        entries.insert(
            4242,
            (
                Some(b"claude\0--dangerously-skip-permissions\0--agent-name\0hv-live\0".to_vec()),
                None,
            ),
        );
        let table = OrderedFakeProcessTable {
            order: vec![9999, 4242], // descendant (environ match) scanned FIRST
            entries,
        };
        assert_eq!(
            find_worker_pid(&table, "hv-live"),
            Some(4242),
            "the cmdline (leader) match must win even though the environ-matching \
             descendant was scanned first"
        );
    }

    #[test]
    fn pending_permission_requires_live_worker_and_empty_process_tree() {
        let pending = PendingPermission {
            request_id: Some("perm".to_string()),
            tool_name: "Bash".to_string(),
            command_excerpt: "rm -rf $B/$h/$sk".to_string(),
            age_secs: LEADER_APPROVAL_PENDING_THRESHOLD_SECS,
        };
        assert!(is_leader_approval_hang(
            true,
            Some(&pending),
            &BackgroundProcessState::Available(vec![])
        ));
        assert!(!is_leader_approval_hang(
            false,
            Some(&pending),
            &BackgroundProcessState::Available(vec![])
        ));
        assert!(!is_leader_approval_hang(
            true,
            Some(&pending),
            &BackgroundProcessState::Available(vec![BackgroundProcess {
                command: "python3".to_string(),
                age_secs: 1,
            }])
        ));
        assert!(!is_leader_approval_hang(
            true,
            Some(&pending),
            &BackgroundProcessState::Unavailable
        ));
    }
}
