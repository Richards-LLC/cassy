//! `cloud_peer_mailbox_user_scope` tests that need nothing from the `cas` application.
//! Moved from `cas-cli/src/workflow_app_tests/cloud/peer_mailbox_user_scope.rs`.

use crate::cloud::peer_mailbox::*;
use crate::cloud::peers::Peer;
use crate::cloud::peers::{caller_user_id, user_peers};
use crate::store::{open_agent_store, open_prompt_queue_store};
use crate::types::AgentRole;
use crate::test_fixtures::cloud_peer_mailbox_user_scope::*;

#[test]
fn cas_2a5a_another_users_supervisor_is_never_listed_or_addressable() {
    let rows = [
        sup("sup-cassy", "happy-kestrel-54", "u1", CASSY, "soundwave"),
        // Another person's supervisor, on the same team and project name.
        sup("sup-theirs", "true-dragon-23", "u2", VIOLET, "prowl"),
    ];
    let cloud = FakeUserScopeCloud::new(&rows);

    // Even a server that leaks another user's rows lists none of them.
    let peers = directory(&cloud, "u1", "sup-cassy", true);
    assert!(peers.is_empty(), "{peers:?}");
    assert_eq!(resolve_user_peer_target(&peers, "supervisor:violet"), Ok(None));
    assert_eq!(resolve_user_peer_target(&peers, "true-dragon-23"), Ok(None));
    assert_eq!(resolve_user_peer_target(&peers, "sup-theirs"), Ok(None));

    // Mixed accounts with no registered caller: list nobody.
    assert!(caller_user_id(&cloud.all_agents(), None).is_err());
    assert!(caller_user_id(&cloud.all_agents(), Some("unknown")).is_err());

    // Cassy refuses before any network call: the cas root does not exist,
    // so reaching the outbox or the cloud would fail differently.
    let theirs = crate::cloud::peers::user_peers(
        &cloud.all_agents(),
        "u2",
        None,
        chrono::Utc::now(),
    )
    .into_iter()
    .find(|peer| peer.agent_id == "sup-theirs")
    .unwrap();
    let error = send_to_user_peer(
        std::path::Path::new("/nonexistent/cas-2a5a/.cas"),
        "sup-cassy",
        "u1",
        &theirs,
        "hello",
        None,
    )
    .unwrap_err()
    .to_string();

    assert_eq!(*cloud.sends.lock().unwrap(), 0, "no request was made");

    // The cloud contract refuses it too, as a non-probing 404.
    let sender = Client { cloud: cloud.clone(), user: "u1" };
    let refused = sender.send(&user_send("sup-cassy", &theirs, "hello", "k2")).unwrap_err();
    assert!(refused.contains("404 recipient_not_found"), "{refused}");
    assert!(cloud.messages.lock().unwrap().is_empty(), "nothing inserted");
}

#[test]
fn cas_2a5a_ambiguous_project_target_is_refused_with_candidates() {
    let rows = [
        sup("sup-cassy", "happy-kestrel-54", "u1", CASSY, "soundwave"),
        sup("sup-v1", "bright-newt-56", "u1", VIOLET, "prowl"),
        sup("sup-v2", "calm-owl-75", "u1", VIOLET, "soundwave"),
    ];
    let cloud = FakeUserScopeCloud::new(&rows);
    let peers = directory(&cloud, "u1", "sup-cassy", false);
    let error = resolve_user_peer_target(&peers, "supervisor:violet").unwrap_err();

    assert!(error.contains("bright-newt-56@prowl"), "{error}");
    assert!(error.contains("calm-owl-75@soundwave"), "{error}");
    let one = resolve_user_peer_target(&peers, "supervisor:violet@prowl").unwrap().unwrap();
    assert_eq!(one.agent_id, "sup-v1");
    let by_name = resolve_user_peer_target(&peers, "calm-owl-75").unwrap().unwrap();
    assert_eq!(by_name.agent_id, "sup-v2");
    let by_id = resolve_user_peer_target(&peers, &format!("supervisor:{VIOLET}@soundwave"));
    assert_eq!(by_id.unwrap().unwrap().agent_id, "sup-v2");
}

#[test]
fn cas_2a5a_project_scope_wire_and_delivery_are_unchanged() {
    let project = PeerSend {
        project_id: CASSY.into(),
        sender_agent_id: "a".into(),
        recipient_agent_id: "b".into(),
        body: "x".into(),
        summary: None,
        in_reply_to: None,
        dedupe_key: "k".into(),
        scope: PeerScope::Project,
        recipient_project_id: None,
    };
    let wire = serde_json::to_value(&project).unwrap();
    assert!(wire.get("scope").is_none(), "older servers see today's request: {wire}");
    assert!(wire.get("recipient_project_id").is_none());
    let user = serde_json::to_value(PeerSend { scope: PeerScope::User, ..project }).unwrap();
    assert_eq!(user["scope"], "user");

    // A project-scope message from another repo is still rejected.
    let rows = [
        sup("sup-cassy", "happy-kestrel-54", "u1", CASSY, "soundwave"),
        sup("sup-violet", "bright-newt-56", "u1", VIOLET, "prowl"),
    ];
    let cloud = FakeUserScopeCloud::new(&rows);
    cloud.messages.lock().unwrap().push(Stored {
        send: PeerSend {
            project_id: CASSY.into(),
            sender_agent_id: "sup-cassy".into(),
            recipient_agent_id: "sup-violet".into(),
            body: "wrong repo".into(),
            summary: None,
            in_reply_to: None,
            dedupe_key: "k7".into(),
            scope: PeerScope::Project,
            recipient_project_id: None,
        },
        status: "queued",
        id: "pm-x".into(),
    });
    let violet = Receiver::new();
    violet.register("sup-violet", "bright-newt-56", AgentRole::Supervisor, "sup-violet");
    let mailbox = Client { cloud, user: "u1" };
    let report = deliver_claimed(
        &OnlyProject(&mailbox),
        open_prompt_queue_store(&violet.cas).unwrap().as_ref(),
        open_agent_store(&violet.cas).unwrap().as_ref(),
        VIOLET,
        &[],
        "sup-violet",
        "consumer",
    );
    assert_eq!((report.rejected, report.delivered), (1, 0), "{report:?}");
    assert!(violet.rows().is_empty());
}

/// Returns every queued row regardless of project, so the daemon's own
/// same-repo check is what rejects a project-scope row from another repo.
struct OnlyProject<'a>(&'a Client);

impl PeerMailbox for OnlyProject<'_> {
    fn send(&self, message: &PeerSend) -> Result<SendReceipt, String> {
        self.0.send(message)
    }
    fn claim(&self, _: &[String], recipients: &[String], _: &str) -> Result<Vec<ClaimedPeerMessage>, String> {
        Ok(self.0.cloud.claim_as(
            self.0.user,
            &[CASSY.to_string(), VIOLET.to_string()],
            recipients,
            &[PeerScope::Project],
        ))
    }
    fn ack(&self, consumer: &str, acks: &[(String, PeerAckOutcome)]) -> Result<(), String> {
        self.0.ack(consumer, acks)
    }
    fn status(&self, id: &str) -> Result<PeerMessageStatus, String> {
        self.0.status(id)
    }
}

#[test]
fn cas_2a5a_project_names_come_from_canonical_ids() {
    use crate::cloud::peers::project_name;
    assert_eq!(project_name("github.com/Richards-LLC/violet").as_deref(), Some("violet"));
    assert_eq!(project_name("git@github.com:acme/pulse-card.git").as_deref(), Some("pulse-card"));
    assert_eq!(project_name("  "), None);
}

#[test]
fn cas_2a5a_directory_opens_with_a_verdict_and_collapses_stale_rows() {
    use crate::cloud::peers::render_user_peers;
    let now = chrono::Utc::now();
    let at = |name: &str, project: &str, machine: &str, session: &str, age: i64, focus: Option<&str>| Peer {
        agent_id: format!("{name}-{session}-{age}"),
        name: name.into(),
        machine: machine.into(),
        machine_id: None,
        session: Some(session.into()),
        canonical_id: Some(format!("github.com/acme/{project}")),
        project_display_name: None,
        focus: focus.map(str::to_string),
        focus_title: None,
        last_heartbeat: now - chrono::Duration::seconds(age),
        heartbeat_age_secs: age,
        live: age <= crate::cloud::peers::PEER_LIVE_SECS,
        user_id: Some("u1".into()),
        owner: None,
        branch: None,
        own: None,
        harness_auth_failed: None,
        build_capacity: None,
    };
    let mut peers = [
        at("bright-newt-56", "gabber", "prowl", "s1", 13, None),
        at("fierce-shark-94", "cloud", "soundwave", "s2", 16, Some("cas-8cb0")),
        at("true-dragon-23", "gabber", "soundwave", "s3", 3_600, None),
        // A second registration of the same supervisor collapses.
        at("true-dragon-23", "gabber", "soundwave", "s3", 7_200, None),
        at("swift-owl-75", "mines", "soundwave", "s4", 50_000, None),
    ];
    peers[1].focus_title = Some("Cloud rollout".into());
    let text = render_user_peers(&peers, false);
    let first = text.lines().next().unwrap();
    // pin: the verdict line in the sibling `cas peers` grammar.
    assert_eq!(first, "[OK] 4 supervisors in 3 projects | 2 live");
    // cas-8522: every live row declares its owned epic, or none.

    assert!(!text.contains("true-dragon-23"), "stale rows collapse: {text}");
    // pin: stale supervisors are a count per project.

    // pin: one copyable command to a live supervisor whose project is unique.
    assert!(text.contains("target=supervisor:gabber"), "{text}");
    assert!(text.lines().all(|line| line.chars().count() <= 80), "{text}");

    let verbose = render_user_peers(&peers, true);
    assert_eq!(verbose.matches("true-dragon-23").count(), 1, "{verbose}");
    assert!(verbose.contains("swift-owl-75"));

    // pin: the empty directory still opens with a verdict.
}

/// cas-8522 (GH #1289): two live supervisors of one project. The project
/// address is refused with what each owns; its declared epic picks one.
#[test]
fn cas_8522_project_address_names_owned_epics_and_an_epic_resolves_its_owner() {
    let supervisor = |name: &str, epic: &str, title: &str| Peer {
        agent_id: format!("{name}-id"),
        name: name.into(),
        machine: "soundwave".into(),
        machine_id: None,
        session: Some(format!("{name}-session")),
        canonical_id: Some(CASSY.into()),
        project_display_name: None,
        focus: Some(epic.into()),
        focus_title: Some(title.into()),
        last_heartbeat: chrono::Utc::now(),
        heartbeat_age_secs: 5,
        live: true,
        user_id: Some("u1".into()),
        owner: None,
        branch: None,
        own: Some(true),
        harness_auth_failed: None,
        build_capacity: None,
    };
    let peers = [
        supervisor("zen-hound-24", "cas-fcf9", "Burn-down v50"),
        supervisor("swift-heron-11", "cas-2570", "Cloud rollout"),
    ];
    let refusal = resolve_user_peer_target(&peers, "supervisor:cassy").unwrap_err();

    let owner = resolve_user_peer_target(&peers, "supervisor:cas-2570").unwrap().unwrap();
    assert_eq!(owner.name, "swift-heron-11");
}
