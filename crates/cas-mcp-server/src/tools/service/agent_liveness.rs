//! Factory agent liveness, shared with non-MCP consumers through cas-runtime.

#[cfg_attr(not(test), allow(unused_imports))]
pub use cas_runtime::agent_liveness::SupervisionLiveness;
pub use cas_runtime::agent_liveness::{
    WORKER_STALE_SECS, agent_heartbeat_age_secs, agent_list_status_label, agent_process_is_alive,
    agent_process_is_alive_with, evaluate_supervision_liveness, evaluate_supervision_liveness_with,
    has_live_agent_named, is_live_factory_worker, supervisor_card_live,
};
pub use cas_runtime::agent_liveness::verifier_is_running;
// Keep the crate-visible probes available at their original paths.
#[allow(unused_imports)]
pub(crate) use cas_runtime::agent_liveness::{
    agent_process_is_alive_with_table, agent_registration_is_live, should_keep_worker_pane_with_table,
};

#[cfg(test)]
pub use cas_runtime::agent_liveness::should_keep_worker_pane;

#[cfg(test)]
mod tests {
    use super::*;
    use cas_runtime::agent_liveness::ProcessTable;
    use cas_types::{Agent, AgentRole, AgentStatus};

    fn worker(status: AgentStatus, hb_age_secs: i64) -> Agent {
        let mut a = Agent::new("id-1".into(), "w1".into());
        a.role = AgentRole::Worker;
        a.status = status;
        a.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(hb_age_secs);
        a
    }

    /// A different generation advertises the retired worker's display name.
    struct ReplacementProcessTable;

    impl ProcessTable for ReplacementProcessTable {
        fn pids(&self) -> Vec<u32> {
            vec![std::process::id()]
        }

        fn cmdline(&self, _pid: u32) -> Option<Vec<u8>> {
            Some(b"codex\0".to_vec())
        }

        fn environ(&self, _pid: u32) -> Option<Vec<u8>> {
            Some(b"CAS_AGENT_NAME=w1\0".to_vec())
        }
    }

    #[test]
    fn shutdown_row_does_not_borrow_replacements_pid_cas_5037() {
        let mut retired = worker(AgentStatus::Shutdown, 0);
        retired.cc_session_id = Some("retired-session".into());
        assert!(
            !agent_process_is_alive_with_table(&retired, &ReplacementProcessTable),
            "a replacement's display-name match cannot revive the retired session"
        );
        // A Shutdown row may still own its original process during teardown;
        // keep the existing direct-PID proof, rather than ignoring all rows.
        retired.pid = Some(std::process::id());
        assert!(agent_process_is_alive_with_table(
            &retired,
            &ReplacementProcessTable,
        ));
    }

    #[test]
    fn a_quiet_live_process_holds_its_work_at_every_window_cas_9f8e() {
        for age in [100, 400] {
            let mut quiet = worker(AgentStatus::Active, age);
            quiet.name = "cas-9f8e-no-such-process".into();
            assert_eq!(cas_runtime::agent_liveness::holds_its_work(&quiet), age < 300);
            quiet.pid = Some(std::process::id());
            assert!(cas_runtime::agent_liveness::holds_its_work(&quiet), "{age}s");
            assert!(evaluate_supervision_liveness(&quiet).is_live(), "{age}s");
        }
    }

    #[test]
    fn live_fresh_heartbeat_is_live() {
        let a = worker(AgentStatus::Active, 5);
        assert_eq!(
            evaluate_supervision_liveness_with(&a, false, WORKER_STALE_SECS),
            SupervisionLiveness::Live
        );
    }

    #[test]
    fn stale_heartbeat_without_process_is_not_live() {
        let a = worker(AgentStatus::Active, 60);
        assert_eq!(
            evaluate_supervision_liveness_with(&a, false, WORKER_STALE_SECS),
            SupervisionLiveness::NotLive
        );
    }

    #[test]
    fn stale_heartbeat_with_process_is_alive_stale() {
        let a = worker(AgentStatus::Active, 60);
        assert_eq!(
            evaluate_supervision_liveness_with(&a, true, WORKER_STALE_SECS),
            SupervisionLiveness::AliveHeartbeatStale
        );
    }

    #[test]
    fn registry_stale_with_process_is_alive_stale() {
        let a = worker(AgentStatus::Stale, 120);
        assert_eq!(
            evaluate_supervision_liveness_with(&a, true, WORKER_STALE_SECS),
            SupervisionLiveness::AliveHeartbeatStale
        );
    }

    #[test]
    fn shutdown_without_process_is_not_live() {
        let a = worker(AgentStatus::Shutdown, 0);
        assert_eq!(
            evaluate_supervision_liveness_with(&a, false, WORKER_STALE_SECS),
            SupervisionLiveness::NotLive
        );
    }

    #[test]
    fn agent_process_is_alive_with_no_pid_is_false() {
        let a = Agent::new("id".into(), "n".into());
        assert!(!agent_process_is_alive_with(&a, |_| true, |_, _| true));
    }

    #[test]
    fn agent_process_is_alive_with_pid_only() {
        let mut a = Agent::new("id".into(), "n".into());
        a.pid = Some(9);
        assert!(agent_process_is_alive_with(&a, |p| p == 9, |_, _| false));
        assert!(!agent_process_is_alive_with(&a, |_| false, |_, _| true));
    }

    /// GH #1143: the row an eager `cas serve` registration leaves behind
    /// (`pid` = MCP child, `ppid` = harness). Claude restarted that child
    /// after the pre-initialize probe, so the child pid is dead while the
    /// harness runs on.
    fn restarted_mcp_child_row(ppid_fingerprint: Option<u64>) -> Agent {
        let mut a = Agent::new("id".into(), "n".into());
        a.pid = Some(9);
        a.pid_starttime = Some(90);
        a.ppid = Some(7);
        if let Some(starttime) = ppid_fingerprint {
            a.metadata.insert(
                crate::daemon::PPID_STARTTIME_KEY.to_string(),
                starttime.to_string(),
            );
        }
        a
    }

    #[test]
    fn dead_mcp_child_with_live_fingerprinted_harness_parent_is_alive_gh_1143() {
        let a = restarted_mcp_child_row(Some(70));
        let only_harness_alive = |pid: u32, starttime: u64| pid == 7 && starttime == 70;
        assert!(agent_process_is_alive_with(
            &a,
            |_| false,
            only_harness_alive
        ));
    }

    #[test]
    fn harness_parent_never_vouches_without_a_matching_fingerprint_gh_1143() {
        // No recorded parent fingerprint: a bare ppid is not evidence.
        let unfingerprinted = restarted_mcp_child_row(None);
        assert!(!agent_process_is_alive_with(
            &unfingerprinted,
            |_| true,
            |pid, _| pid == 7
        ));
        // Parent pid recycled into a different process.
        let recycled = restarted_mcp_child_row(Some(70));
        assert!(!agent_process_is_alive_with(
            &recycled,
            |_| true,
            |pid, st| pid == 7 && st == 71
        ));
        // A reparenting target is never consulted, even when every live
        // process other than the dead child would match its fingerprint.
        let mut reparented = restarted_mcp_child_row(Some(70));
        reparented.ppid = Some(1);
        assert!(!agent_process_is_alive_with(
            &reparented,
            |_| true,
            |pid, _| pid != 9
        ));
        // Both processes gone: the harness really exited.
        let gone = restarted_mcp_child_row(Some(70));
        assert!(!agent_process_is_alive_with(&gone, |_| false, |_, _| false));
    }

    /// Production probe on the real process table. The test process stands
    /// in for the harness, and a dead pid stands in for the restarted MCP
    /// child. The unique name keeps the `find_worker_pid` fallback from
    /// matching anything, so only the parent fingerprint can make this pass.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn real_probe_keeps_worker_alive_across_mcp_child_restart_gh_1143() {
        let harness = std::process::id();
        let mut a = Agent::new(
            "id".into(),
            format!("gh-1143-no-such-worker-{}", uuid::Uuid::new_v4()),
        );
        a.pid = Some(i32::MAX as u32);
        a.ppid = Some(harness);
        a.metadata.insert(
            crate::daemon::PPID_STARTTIME_KEY.to_string(),
            crate::daemon::read_pid_starttime(harness)
                .expect("own start time is readable")
                .to_string(),
        );
        assert!(agent_process_is_alive(&a));
        a.metadata.remove(crate::daemon::PPID_STARTTIME_KEY);
        assert!(
            !agent_process_is_alive(&a),
            "without the fingerprint the dead child decides"
        );
    }

    #[test]
    fn harness_parent_fingerprint_is_only_stamped_for_a_harness_gh_1143() {
        let key = crate::daemon::PPID_STARTTIME_KEY;
        let mut a = restarted_mcp_child_row(Some(70));
        crate::daemon::stamp_harness_parent_fingerprint(&mut a, 1);
        assert!(
            !a.metadata.contains_key(key),
            "init/launchd must never vouch"
        );
        let mut a = restarted_mcp_child_row(Some(70));
        // The test binary is not a claude/codex/grok harness.
        crate::daemon::stamp_harness_parent_fingerprint(&mut a, std::process::id());
        assert!(
            !a.metadata.contains_key(key),
            "a previous parent's fingerprint is cleared"
        );
    }

    #[test]
    fn pane_kept_when_unregistered_or_live() {
        assert!(should_keep_worker_pane("spawning", std::iter::empty()));
        let live = worker(AgentStatus::Active, 5);
        assert!(should_keep_worker_pane("w1", std::iter::once(&live)));
    }

    #[test]
    fn pane_dropped_when_all_matching_not_live() {
        let dead = worker(AgentStatus::Stale, 120);
        assert!(!should_keep_worker_pane("w1", std::iter::once(&dead)));
        let shutdown = worker(AgentStatus::Shutdown, 0);
        assert!(!should_keep_worker_pane("w1", std::iter::once(&shutdown)));
    }
}
