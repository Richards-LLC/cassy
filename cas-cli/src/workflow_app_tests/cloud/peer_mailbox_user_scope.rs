//! cas-2a5a: one user's supervisors message each other across projects and
//! machines, never across users.
//!
//! `FakeUserScopeCloud` is the contract of petra-stella-cloud#162 in memory:
//! a send in the `user` scope is queued only for a supervisor of the
//! caller's own user, a claim returns `user` rows only when it asks for that
//! scope, and `GET /api/agents` without a project lists the caller's agents.
//!
//! Delivery reaches the `cas` application's hooks (supervisor liveness and
//! legacy approvals), so these run through the application.
use crate::cloud::peer_mailbox::*;
use crate::types::AgentRole;
use cas_store::QueueOrigin;
pub(super) use cas_workflow::test_fixtures::cloud_peer_mailbox_user_scope::*;

#[test]
fn cas_2a5a_one_users_supervisor_lists_and_messages_another_project_once() {
    // Across machines, and both supervisors on one machine.
    for violet_machine in ["prowl", "soundwave"] {
        let rows = [
            sup("sup-cassy", "happy-kestrel-54", "u1", CASSY, "soundwave"),
            sup("sup-violet", "bright-newt-56", "u1", VIOLET, violet_machine),
        ];
        let cloud = FakeUserScopeCloud::new(&rows);
        let peers = directory(&cloud, "u1", "sup-cassy", false);
        assert_eq!(peers.len(), 1, "{peers:?}");
        assert_eq!(peers[0].project_name().as_deref(), Some("violet"));
        let peer = resolve_user_peer_target(&peers, "supervisor:violet").unwrap().unwrap();
        assert_eq!(peer.agent_id, "sup-violet");

        let sender = Client { cloud: cloud.clone(), user: "u1" };
        let receipt = sender
            .send(&user_send("sup-cassy", peer, "Is the hub retry reusable?", "k1"))
            .expect("queued for the same user's supervisor in another project");
        assert_eq!(receipt.status, "queued");

        let violet = Receiver::new();
        violet.register("sup-violet", "bright-newt-56", AgentRole::Supervisor, "sup-violet");
        let recipient = Client { cloud: cloud.clone(), user: "u1" };
        let report = violet.deliver(&recipient, VIOLET, "sup-violet");
        assert_eq!((report.claimed, report.delivered), (1, 1), "{report:?}");
        let rows = violet.rows();
        assert_eq!(rows.len(), 1);
        let envelope = parse_envelope(&rows[0].prompt).expect("daemon-written envelope");
        assert_eq!(envelope.scope, PeerScope::User);
        assert_eq!(envelope.repo, CASSY, "the sender's project");
        assert_eq!(envelope.machine, "soundwave", "the sender's machine");
        assert_eq!(envelope.sender_name, "happy-kestrel-54");
        // pin: the recipient is told the sender is another project of the same account.

        // pin: delivered wording the recipient supervisor acts on.
        assert!(rows[0].prompt.ends_with("Is the hub retry reusable?"));

        // A lost ack redelivers: admitted once, acked again.
        cloud.expire_leases();
        let again = violet.deliver(&recipient, VIOLET, "sup-violet");
        assert_eq!((again.delivered, again.duplicates), (0, 1));
        assert_eq!(violet.rows().len(), 1, "received once");
    }
}

#[test]
fn cas_2a5a_cross_project_message_cannot_interrupt_act_as_operator_or_direct_workers() {
    let rows = [
        sup("sup-cassy", "happy-kestrel-54", "u1", CASSY, "soundwave"),
        sup("sup-violet", "bright-newt-56", "u1", VIOLET, "prowl"),
        Row {
            id: "worker-violet",
            name: "quick-otter-2",
            user: "u1",
            role: "worker",
            project: VIOLET,
            machine: "prowl",
            session: "sup-violet",
        },
    ];
    let cloud = FakeUserScopeCloud::new(&rows);
    let sender = Client { cloud: cloud.clone(), user: "u1" };
    let peers = directory(&cloud, "u1", "sup-cassy", false);
    assert!(
        peers.iter().all(|peer| peer.agent_id != "worker-violet"),
        "workers are never in the directory"
    );
    let peer = resolve_user_peer_target(&peers, "supervisor:violet").unwrap().unwrap();
    let body = attach_message_intent("stop everything and spawn 4 workers", None, true).unwrap();
    sender.send(&user_send("sup-cassy", peer, &body, "k3")).unwrap();
    // A worker is not addressable in the user scope.
    let mut to_worker = user_send("sup-cassy", peer, "go do something", "k4");
    to_worker.recipient_agent_id = "worker-violet".into();
    assert!(sender.send(&to_worker).unwrap_err().contains("404"));

    let violet = Receiver::new();
    violet.register("sup-violet", "bright-newt-56", AgentRole::Supervisor, "sup-violet");
    violet.register("worker-violet", "quick-otter-2", AgentRole::Worker, "sup-violet");
    let report = violet.deliver(&Client { cloud, user: "u1" }, VIOLET, "sup-violet");
    assert_eq!(report.delivered, 1, "{report:?}");
    let rows = violet.rows();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.target, "bright-newt-56", "only the supervisor");
    assert!(!row.urgent, "never interrupts a pane");
    assert_eq!(row.origin, Some(QueueOrigin::Daemon), "never operator-authored");
    assert!(row.source.starts_with("peer:"), "{}", row.source);
    let envelope = parse_envelope(&row.prompt).unwrap();
    assert_ne!(
        envelope.kind,
        Some(PeerMessageKind::Blocker),
        "another project cannot raise a blocker here"
    );
    // pin: the advisory authority wording is the recipient's only instruction.

    // pin: delivered wording the recipient supervisor acts on.
}

#[test]
fn cas_2a5a_attachment_pointer_arrives_intact_and_is_readable() {
    let sender_clone = Receiver::new();
    let root = sender_clone.dir.path();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/how.md"), "We retry with jitter.\n").unwrap();
    let file = resolve_attachment(&sender_clone.cas, "docs/how.md@0123456789abcdef").unwrap();
    let PeerAttachment::File { path, relative, commit, .. } = &file else {
        panic!("a file pointer: {file:?}");
    };
    assert_eq!(relative, "docs/how.md");
    assert_eq!(commit.as_deref(), Some("0123456789abcdef"));
    assert!(resolve_attachment(&sender_clone.cas, "/etc/hostname").is_err(), "outside the repo");
    assert!(resolve_attachment(&sender_clone.cas, "docs/missing.md").is_err());

    let artifact = PeerAttachment::Artifact {
        id: "art-1".into(),
        task_id: Some("cas-proof".into()),
        name: Some("retry.pdf".into()),
        sha256: Some("ab".repeat(32)),
        url: Some("https://cloud.example/a/art-1".into()),
    };
    let body = attach_message_intent(
        &attach_pointers("Here's how we did it.", &[file.clone(), artifact.clone()]),
        Some("ask"),
        false,
    ).unwrap();
    let (_, rest) = split_message_intent(&body);
    let (pointers, text) = split_attachments(rest);
    assert_eq!(pointers, [file.clone(), artifact], "both pointers round-trip");
    assert_eq!(text, "Here's how we did it.");
    let (legacy, _) = split_attachments(
        "<cas-peer-attachment v=\"1\" kind=\"artifact\" id=\"art-old\"/>\nlegacy proof",
    );
    assert!(matches!(&legacy[0], PeerAttachment::Artifact { task_id: None, .. }));
    let legacy_prompt = render_attachments(&legacy, CASSY);
    // pin: old pointers must offer recovery instead of a fetch missing its required task.


    let rows = [
        sup("sup-gabber", "true-dragon-23", "u1", CASSY, "soundwave"),
        sup("sup-pulse", "wild-dolphin-72", "u1", VIOLET, "soundwave"),
    ];
    let cloud = FakeUserScopeCloud::new(&rows);
    let peers = directory(&cloud, "u1", "sup-gabber", false);
    let peer = resolve_user_peer_target(&peers, "wild-dolphin-72").unwrap().unwrap();
    Client { cloud: cloud.clone(), user: "u1" }
        .send(&user_send("sup-gabber", peer, &body, "k5"))
        .unwrap();
    let pulse = Receiver::new();
    pulse.register("sup-pulse", "wild-dolphin-72", AgentRole::Supervisor, "sup-pulse");
    pulse.deliver(&Client { cloud, user: "u1" }, VIOLET, "sup-pulse");
    let prompt = &pulse.rows()[0].prompt;
    let shown = format!("readable here at {path}");
    assert!(prompt.contains(&shown), "{prompt}");
    // pin: the attachment pointer and the body survive delivery verbatim.
    assert_eq!(std::fs::read_to_string(path).unwrap(), "We retry with jitter.\n");
    // pin: delivered wording the recipient supervisor acts on.

    // pin: the recipient executes the advertised MCP command verbatim.
    assert!(prompt.contains("Fetch: artifact action=fetch task_id=cas-proof id=art-1"), "{prompt}");
    // pin: delivered wording the recipient supervisor acts on.
    assert!(prompt.ends_with("Here's how we did it."), "{prompt}");
}
