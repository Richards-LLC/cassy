use super::*;

// app-test #[test]
pub fn owner_notices_wake_only_with_daemon_authority() {
    // cas-5a84: merge_outcome and batch_receipt_offer reached an idle
    // supervisor 47-64 min late because only listed kinds woke.
    for kind in ["epic_orphaned", "premerge_verification", "retired_epic_target", "merge_outcome", "batch_receipt_offer"] {
        let body = format!("<cas-supervisor-notice kind=\"{kind}\" notification_id=\"42\">\nOwner action required.\n</cas-supervisor-notice>");
        let body = body.as_str();
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(
                &WakeSender::Daemon,
                "owner",
                "supervisor-notice:42",
                body
            ),
            Some(SupervisorWakeClass::Blocker)
        );
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(
                &WakeSender::Unattributed,
                "owner",
                "supervisor-notice:42",
                body
            ),
            None
        );
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(
                &WakeSender::Registered {
                    role: cas_types::AgentRole::Worker,
                    name: "worker".into()
                },
                "owner",
                "supervisor-notice:42",
                body
            ),
            Some(SupervisorWakeClass::DirectedMessage),
            "an authenticated worker may wake, but cannot borrow the daemon's Blocker class"
        );
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(
                &WakeSender::Daemon,
                "owner",
                "supervisor-notice:42",
                "ordinary text"
            ),
            None
        );
    }
    // A release runs one QA round, so a queued hourly overdue row left by an
    // older daemon must not wake a supervisor to start another.
    for kind in ["qa_batch_overdue", "factory_binary_skew"] {
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(
                &WakeSender::Daemon,
                "owner",
                "supervisor-notice:42",
                &format!("<cas-supervisor-notice kind=\"{kind}\" notification_id=\"42\">\nNotice.\n</cas-supervisor-notice>")
            ),
            None,
            "{kind} must stay inbox-only"
        );
    }
}
