use super::protocol::SessionMetadata;
use cas_factory::{SessionState, SessionSummary, SessionType};
use cas_project::store::{find_cas_root_from, open_agent_store, project_cas_root};
use cas_runtime::process_liveness;
use cas_workflow::factory_binary_skew::{BuildIdentity, SupervisorMetadata};
use cas_workflow::factory_session_scope::{self, WorkerHost};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Persistable per-factory-session accounting for supervisor stalls.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SupervisorStallTracker {
    /// Completed time spent under the full detector predicate.
    #[serde(default)]
    pub actionable_idle_secs: u64,
    /// Start of the currently-active detector predicate, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_idle_started_at: Option<DateTime<Utc>>,
    /// Last wake accepted for delivery in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_wake_at: Option<DateTime<Utc>>,
    /// Last supervisor activity timestamp consumed by the detector. A newer
    /// tool call starts a fresh actionable-idle span even when the same item
    /// remains actionable in the next snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_supervisor_activity_at: Option<DateTime<Utc>>,
    /// Stable key of the wake-once state most recently delivered: a merged
    /// delivery or an idle factory's ready-task set. A changed anchor or set
    /// may wake after the rate limit, while an unchanged one must not refire
    /// the same demand every ten minutes. A due release verdict shares this
    /// one-wake record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_merged_close_blocked_key: Option<String>,
}

impl SupervisorStallTracker {
    pub fn actionable_idle_minutes_at(&self, now: DateTime<Utc>) -> u64 {
        self.actionable_idle_secs
            .saturating_add(
                self.actionable_idle_started_at
                    .map(|started_at| (now - started_at).num_seconds().max(0) as u64)
                    .unwrap_or(0),
            )
            / 60
    }
}

/// Confirmed teardown outcome retained after active metadata is removed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct SessionEndOutcome {
    pub at: String,
    pub reason: String,
    pub workers_stopped: Vec<String>,
    /// Work measured before teardown, with the observed stop and recovery outcome.
    #[serde(default)]
    pub worker_states: Vec<String>,
    pub orphans: Vec<String>,
    /// Missing ownership evidence must never count as a successful stop.
    #[serde(default)]
    pub unverified: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EndedSession {
    pub metadata: SessionMetadata,
    pub ended: SessionEndOutcome,
}

impl SupervisorMetadata for SessionMetadata {
    #[cfg(target_os = "linux")]
    fn daemon_process(&self) -> Option<(u32, u64)> {
        self.daemon_pid_starttime
            .map(|stamp| (self.daemon_pid, stamp))
    }

    fn daemon_build_hash(&self) -> Option<&str> {
        self.daemon_build_hash.as_deref()
    }

    fn supervisor_launch(&self) -> Option<BuildIdentity> {
        self.supervisor_launch.clone()
    }
}

impl factory_session_scope::SessionMetadata for SessionMetadata {
    fn worker_host(&self) -> Option<&WorkerHost> {
        self.worker_host.as_ref()
    }
    fn project_dir(&self) -> Option<&str> {
        self.project_dir.as_deref()
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn daemon_pid(&self) -> u32 {
        self.daemon_pid
    }
    fn daemon_pid_starttime(&self) -> Option<u64> {
        self.daemon_pid_starttime
    }
    fn daemon_identity_is_live(&self) -> bool {
        daemon_identity_is_live(self)
    }
    fn supervisor_name(&self) -> &str {
        &self.supervisor.name
    }
}

pub fn same_session_birth(a: &SessionMetadata, b: &SessionMetadata) -> bool {
    a.name == b.name && a.created_at == b.created_at && a.daemon_pid == b.daemon_pid
        && a.daemon_pid_starttime == b.daemon_pid_starttime
}

/// Match end evidence to the daemon's owned supervisor generation.
pub fn supervisor_end_is_current(
    metadata: &SessionMetadata,
    owned_pid: Option<u32>,
    recorded_pid: Option<u32>,
    recorded_starttime: Option<u64>,
    registered_at: &str,
) -> bool {
    if let Some(owned_pid) = owned_pid {
        if recorded_pid != Some(owned_pid) {
            return false;
        }
        if let Some((supervisor_start, daemon_start)) = recorded_starttime.zip(metadata.daemon_pid_starttime) {
            // SessionStart can finish before metadata is written. The owned
            // PTY's PID and boot-relative birth identify its generation without
            // depending on the wall-clock ordering of those two writes.
            return supervisor_start >= daemon_start;
        }
    }
    // Older receipts without process fingerprints retain the conservative
    // timestamp check; missing evidence must never borrow an earlier reason.
    chrono::DateTime::parse_from_rfc3339(registered_at).ok().zip(
        chrono::DateTime::parse_from_rfc3339(&metadata.created_at).ok())
        .is_some_and(|(registered, created)| registered >= created)
}

/// Information about a factory session
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// Session name
    pub name: String,
    /// Full metadata
    pub metadata: SessionMetadata,
    /// Whether the daemon process is running
    pub is_running: bool,
    /// Whether the socket file exists
    pub socket_exists: bool,
}

/// Whether an ambient `CAS_ROOT` may redirect a session's registry lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootOverride {
    /// Single-project callers keep the process-wide override.
    Honor,
    /// Multi-project callers resolve from the session's own project directory.
    Ignore,
}

impl SessionInfo {
    /// The same lifecycle label drives both the terminal and JSON receipts.
    pub fn status_label(&self) -> &'static str {
        if !self.is_running {
            "dead"
        } else if self.can_attach() {
            "running"
        } else if !self.socket_exists {
            "orphaned"
        } else {
            "starting"
        }
    }
    /// Check if this session can be attached to
    ///
    /// A session can be attached if the daemon is running AND either:
    /// - Has a WebSocket port configured (preferred)
    /// - Has a Unix socket file (legacy mode)
    pub fn can_attach(&self) -> bool {
        self.is_running && (self.metadata.ws_port.is_some() || self.socket_exists)
    }

    /// Get the socket path for this session
    pub fn socket_path(&self) -> &str {
        &self.metadata.socket_path
    }

    /// Get the names of live workers from the registry, falling back to the
    /// daemon roster when the session's registry cannot be read.
    ///
    /// An ambient `CAS_ROOT` wins here, matching every other single-project
    /// caller in this process.
    pub fn worker_names(&self) -> Vec<String> {
        self.registry_worker_names(RootOverride::Honor)
    }

    /// The roster for a caller that serves several projects at once.
    ///
    /// The Commander hub lists every session on the machine, and the process
    /// that launched it carries one project's `CAS_ROOT`. Honouring that
    /// override would read a gabber-studio session's roster out of cas-src's
    /// registry and report it as worker-less, so this resolution starts from
    /// the session's own `project_dir`.
    pub fn project_worker_names(&self) -> Vec<String> {
        self.registry_worker_names(RootOverride::Ignore)
    }

    fn registry_worker_names(&self, override_policy: RootOverride) -> Vec<String> {
        self.live_registry_worker_names(override_policy)
            .unwrap_or_else(|| {
                self.metadata
                    .workers
                    .iter()
                    .map(|w| w.name.clone())
                    .collect()
            })
    }

    // gate-audit[override_policy]: selector Chooses whether CAS_ROOT participates in read-only registry lookup.
    fn live_registry_worker_names(&self, override_policy: RootOverride) -> Option<Vec<String>> {
        let project_dir = self.metadata.project_dir.as_deref()?;
        let cas_root = match override_policy {
            RootOverride::Honor if cas_core::env_overlay::var("CAS_ROOT").is_ok() => {
                find_cas_root_from(Path::new(project_dir)).ok()?
            }
            _ => project_cas_root(Path::new(project_dir))?,
        };
        let agent_store = open_agent_store(&cas_root).ok()?;
        let agents = agent_store.list(None).ok()?;

        // A catalog poll uses the same heartbeat + harness-process evidence
        // as worker_status. A quiet live harness is still a lane, not a
        // transiently empty roster every time its heartbeat ages out.
        let mut names: std::collections::BTreeSet<_> = agents
            .iter()
            .filter(|agent| {
                agent.factory_session.as_deref() == Some(self.name.as_str())
                    && cas_runtime::agent_liveness::is_live_factory_worker(agent)
            })
            .map(|agent| agent.name.clone())
            .collect();
        // The daemon's actual pane roster spans the registration gap during
        // a same-name recycle. A dead metadata PID cannot keep a lane alive.
        names.extend(
            self.metadata.workers.iter()
                .filter(|worker| worker.pid.is_some_and(is_process_running))
                .map(|worker| worker.name.clone()),
        );
        Some(names.into_iter().collect())
    }

    /// Get the number of live workers from the registry, falling back to
    /// daemon metadata only when the registry is unreachable.
    pub fn worker_count(&self) -> usize {
        self.worker_names().len()
    }

    /// Convert to a unified SessionSummary with full metadata.
    ///
    /// This method bridges the daemon discovery info with the unified
    /// `cas_factory::SessionSummary` model.
    pub fn to_session_summary(&self) -> SessionSummary {
        let created_at = chrono::DateTime::parse_from_rfc3339(&self.metadata.created_at)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());

        SessionSummary {
            id: self.name.clone(),
            session_type: SessionType::Factory,
            state: if self.is_running {
                SessionState::Active
            } else {
                SessionState::Paused
            },
            worker_count: self.worker_count(),
            supervisor_name: Some(self.metadata.supervisor.name.clone()),
            created_at,
            project_dir: self
                .metadata
                .project_dir
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_default(),
            recording_enabled: false,
            epic_id: self.metadata.epic_id.clone(),
            last_activity: created_at,
            total_output_bytes: 0,
            agent_states: HashMap::new(),
        }
    }
}

pub fn daemon_identity_is_live(metadata: &SessionMetadata) -> bool {
    is_process_running(metadata.daemon_pid)
        && metadata.daemon_pid_starttime.is_none_or(|expected| {
            // An unreadable identity is ambiguous, rather than evidence of death.
            process_liveness::read_pid_starttime(metadata.daemon_pid)
                .is_none_or(|actual| actual == expected)
        })
}

/// Check if a process is running by PID
pub fn is_process_running(pid: u32) -> bool {
    // Never let an invalid PID turn kill(0) into a process-group query.
    if pid == 0 || pid > i32::MAX as u32 || !process_liveness::pid_alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if stat
            .rsplit_once(')')
            .is_some_and(|(_, tail)| matches!(tail.trim_start().chars().next(), Some('Z' | 'X')))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cec1_end_reason_matches_owned_process_even_when_registration_precedes_metadata() {
        // Existing sessions can predate process fingerprints and stall accounting.
        let mut metadata: SessionMetadata = serde_json::from_str(r#"{
            "name":"session-a","created_at":"2026-10-28T18:41:32.004138274Z",
            "daemon_pid":100,"socket_path":"session-a.sock",
            "supervisor":{"name":"supervisor-a"},"workers":[]
        }"#).unwrap();
        assert_eq!(metadata.daemon_pid_starttime, None);
        assert_eq!(metadata.supervisor_launch, None);
        assert!(metadata.worker_host.is_none());
        assert_eq!(metadata.delivery_mode, cas_types::DeliveryMode::PushBranch);
        assert!(metadata.held_workers.is_empty());
        assert_eq!(metadata.supervisor_stall, SupervisorStallTracker::default());
        metadata.daemon_pid_starttime = Some(54141857);
        // Measured real /exit: registration preceded metadata by 18.06 ms.
        for (pid, start, registered, expected) in [
            (Some(2729301), Some(54141868), "2026-10-28T18:41:31.986078318Z", true),
            (Some(2729301), Some(54141856), "2026-10-28T18:41:31Z", false),
            (Some(2729302), Some(54141868), "2026-10-28T18:41:33Z", false),
            (Some(2729301), None, "2026-10-28T18:41:31Z", false),
        ] {
            assert_eq!(supervisor_end_is_current(&metadata, Some(2729301), pid, start, registered), expected,
                "pid={pid:?} start={start:?} registered={registered}");
        }
    }
}
