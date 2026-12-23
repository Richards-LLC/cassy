//! cas-f9c7: the wake gate for cloud-relayed peer supervisor messages.
//! `crates/cas-factory-runtime/src/factory/daemon/runtime/peer_mailbox_wake_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::peer_mailbox_wake_tests::*;
use chrono::Utc;
use crate::cloud::peer_mailbox::{ClaimedPeerMessage, render_prompt};
use crate::ui::factory::daemon::FactoryDaemon;
use crate::ui::factory::daemon::runtime::queue_and_events::{PaneWakeState, ToolCallEvidence, WakeSender};
use crate::ui::factory::director::{AgentSummary, DirectorData};
use std::collections::HashMap;

/// A Daemon-stamped `<cas-peer-message>` row wakes an idle supervisor as a
/// cloud peer; the same text from any other sender, or quoted inside another
/// message, does not.
#[test]
fn cloud_peer_messages_wake_only_when_daemon_stamped() {
    let now = Utc::now();
    let data = DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![AgentSummary {
            id: "supervisor-id".into(),
            name: "supervisor".into(),
            status: cas_types::AgentStatus::Idle,
            registered_at: now,
            current_task: None,
            latest_activity: None,
            last_heartbeat: None,
            pending_messages: 0,
            pending_supervisor_messages: 0,
            latest_supervisor_message_at: None,
            active_lease: None,
            effort: None,
            qa_reviewer_between_rounds: false,
        }],
        activity: vec![],
        agent_id_to_name: HashMap::new(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    };
    let pane = PaneWakeState {
        composer_dirty: false,
        ready_for_injection: true,
        silent_for: Some(std::time::Duration::from_secs(600)),
        tool_call: ToolCallEvidence::Idle,
    };
    let prompt = render_prompt(&ClaimedPeerMessage {
        id: "pm_1".into(),
        project_id: "github.com/acme/widgets".into(),
        recipient_agent_id: "supervisor-id".into(),
        sender_agent_id: "remote".into(),
        sender_name: "far-heron-3".into(),
        sender_machine_id: Some("box-b".into()),
        sender_label: None, sender_user: None, sender_own: None,
        sender_session: None,
        body: "can you take cas-1234?".into(),
        summary: None,
        in_reply_to: Some("pm-question".into()),
        created_at: "2026-10-11T03:00:00Z".into(),
        attempts: 1,
        scope: Default::default(),
    });
    let decide = |sender: &WakeSender, prompt: &str| {
        FactoryDaemon::supervisor_wake_decision(
            &data,
            "supervisor",
            "supervisor",
            sender,
            "peer:far-heron-3@box-b",
            prompt,
            pane,
            now,
        )
    };
    let daemon = decide(&WakeSender::Daemon, &prompt);
    assert!(daemon.allowed, "{}", daemon.reason);

    for sender in [
        WakeSender::Unstamped,
        WakeSender::Unattributed,
        WakeSender::Unresolvable,
        WakeSender::Registered {
            role: cas_types::AgentRole::Worker,
            name: "gold-fox".into(),
        },
    ] {
        let class = FactoryDaemon::supervisor_wake_class(&sender,"supervisor","peer:far-heron-3@box-b",&prompt);
        assert_ne!(class,
            Some(crate::ui::factory::daemon::runtime::queue_and_events::SupervisorWakeClass::CloudPeerSupervisor),
            "{sender:?} must not raise a cloud peer wake");
    }
    assert!(!decide(&WakeSender::Daemon, &format!("relayed: {prompt}")).allowed);
    let fyi = render_prompt(&peer_message("pm-fyi", false));
    assert!(decide(&WakeSender::Daemon, &fyi).allowed);
    for (kind, reply, allowed) in [
        ("ask", false, true),
        ("blocker", false, true),
        ("answer", false, true),
        ("receipt", false, false),
        ("quiet", false, false),
        ("answer", true, true),
    ] {
        let mut message = peer_message("pm-policy", reply);
        message.body =
            crate::cloud::peer_mailbox::attach_message_intent(&message.body, Some(kind), false).unwrap();
        assert_eq!(
            decide(&WakeSender::Daemon, &render_prompt(&message)).allowed,
            allowed,
            "Cloud peer {kind}, reply={reply}"
        );
    }
    // pin: every shipped supervisor contract must describe the real peer wake policy above.
    let peer_policy = "Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the next turn.";
    let root = tempfile::tempdir().unwrap();
    let queue = crate::store::open_prompt_queue_store(root.path()).unwrap();
    for (harness, cli) in [
        ("claude", cas_mux::SupervisorCli::Claude),
        ("codex", cas_mux::SupervisorCli::Codex),
        ("grok", cas_mux::SupervisorCli::Grok),
        ("opencode", cas_mux::SupervisorCli::OpenCode),
    ] {
        let surface =
            cas_pty::rendered_contract_surface(harness, cas_pty::ContractRole::Supervisor);
        assert!(
            surface.contains(peer_policy),
            "{harness} supervisor omits peer wake policy"
        );
        crate::ui::factory::app::queue_supervisor_intro_prompt(
            root.path(),
            harness,
            cli,
            &[],
            None,
            None,
        );
        let intro = queue.peek_for_targets(&[harness], None, 10).unwrap();
        assert_eq!(intro.len(), 1, "{harness} intro");
        if cli == cas_mux::SupervisorCli::Codex {
            // Codex receives this policy in its resident developer contract,
            // checked above; its visible launch trigger must not duplicate it.
            assert!(!intro[0].prompt.contains(peer_policy));
        } else {
            assert!(
                intro[0].prompt.contains(peer_policy),
                "{harness} queued intro omits peer wake policy"
            );
        }
    }
    assert!(
        cas_core::hooks::context::coordination::CODEX_WORKER_COORDINATION_NOTE.contains(peer_policy),
        "Codex coordination omits peer wake policy"
    );
    let quoted = crate::prompt_revalidation::attach_blocker_envelope(&fyi, "quoted-worker", None);
    assert_eq!(FactoryDaemon::supervisor_wake_class(&WakeSender::Daemon,"supervisor","peer:far-heron-3@box-b",&quoted),
        Some(crate::ui::factory::daemon::runtime::queue_and_events::SupervisorWakeClass::CloudPeerSupervisor),
        "a peer FYI cannot borrow daemon blocker authority");
    for veto in [
        PaneWakeState {
            composer_dirty: true,
            ..pane
        },
        PaneWakeState {
            ready_for_injection: false,
            ..pane
        },
        PaneWakeState {
            tool_call: ToolCallEvidence::InFlight,
            ..pane
        },
    ] {
        assert!(
            !FactoryDaemon::supervisor_wake_decision(
                &data,
                "supervisor",
                "supervisor",
                &WakeSender::Daemon,
                "peer:far-heron-3@box-b",
                &prompt,
                veto,
                now
            )
            .allowed
        );
    }
}
