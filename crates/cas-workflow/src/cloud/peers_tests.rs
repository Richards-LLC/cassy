//! cas-e477: peer supervisor discovery model.
use super::*;
use crate::types::{Agent, AgentRole};
use chrono::Duration;

const REPO: &str = "github.com/acme/widgets";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-11T03:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn info(
    id: &str,
    status: &str,
    age_secs: i64,
    metadata: &[(&str, &str)],
    machine_id: Option<&str>,
) -> AgentInfo {
    AgentInfo {
        id: id.to_string(),
        name: format!("name-{id}"),
        agent_type: "primary".to_string(),
        status: status.to_string(),
        pid: None,
        session_id: None,
        machine_id: machine_id.map(str::to_string),
        last_heartbeat: (now() - Duration::seconds(age_secs)).to_rfc3339(),
        active_tasks: 0,
        metadata: metadata
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        user_id: None,
        team_id: None,
        project_id: None,
    }
}

fn supervisor(id: &str, repo: &str, age_secs: i64) -> AgentInfo {
    info(
        id,
        "active",
        age_secs,
        &[
            (META_ROLE, "supervisor"),
            (META_CANONICAL_ID, repo),
            (META_FOCUS, "cas-571d"),
            (META_FACTORY_SESSION, "factory-a"),
            (META_HOSTNAME, "box-a"),
        ],
        Some("machine-a"),
    )
}

#[test]
fn identity_metadata_carries_role_repo_focus_session_and_host() {
    let mut agent = Agent::new("sup-1".into(), "bright-lark-8".into());
    agent.role = AgentRole::Supervisor;
    agent.factory_session = Some("factory-a".into());
    agent
        .metadata
        .insert("clone_path".into(), "/src/widgets".into());

    let meta = identity_metadata(&agent, Some(REPO), Some("cas-571d"), Some("box-a"));
    assert_eq!(meta.get(META_ROLE).map(String::as_str), Some("supervisor"));
    assert_eq!(meta.get(META_CANONICAL_ID).map(String::as_str), Some(REPO));
    assert_eq!(meta.get(META_FOCUS).map(String::as_str), Some("cas-571d"));
    assert_eq!(
        meta.get(META_FACTORY_SESSION).map(String::as_str),
        Some("factory-a")
    );
    assert_eq!(meta.get(META_HOSTNAME).map(String::as_str), Some("box-a"));
    assert_eq!(
        meta.get("clone_path").map(String::as_str),
        Some("/src/widgets"),
        "the agent's own metadata is kept"
    );

    let bare = identity_metadata(&agent, None, Some("  "), None);
    assert!(!bare.contains_key(META_CANONICAL_ID));
    assert!(!bare.contains_key(META_FOCUS), "blank focus is omitted");
    assert!(!bare.contains_key(META_HOSTNAME));
}

#[test]
fn repo_peers_lists_same_repo_supervisors_except_self_with_liveness() {
    let agents = vec![
        supervisor("me", REPO, 10),
        supervisor("live-peer", "git@github.com:acme/widgets.git", 20),
        supervisor("stale-peer", REPO, PEER_LIVE_SECS + 60),
        supervisor("other-repo", "github.com/acme/gadgets", 5),
        supervisor("ancient", REPO, PEER_LISTING_WINDOW_SECS + 1),
        info(
            "shut",
            "shutdown",
            5,
            &[(META_ROLE, "supervisor"), (META_CANONICAL_ID, REPO)],
            None,
        ),
        info(
            "worker",
            "active",
            5,
            &[(META_ROLE, "worker"), (META_CANONICAL_ID, REPO)],
            None,
        ),
        info("legacy", "active", 5, &[], None),
    ];

    let peers = repo_peers(&agents, REPO, &[], Some("me"), now());
    let ids: Vec<&str> = peers.iter().map(|p| p.agent_id.as_str()).collect();
    assert_eq!(ids, ["live-peer", "stale-peer"], "live first, then stale");

    let live = &peers[0];
    assert!(live.live);
    assert_eq!(live.heartbeat_age_secs, 20);
    assert_eq!(live.machine, "box-a");
    assert_eq!(live.machine_id.as_deref(), Some("machine-a"));
    assert_eq!(live.session.as_deref(), Some("factory-a"));
    assert_eq!(live.focus.as_deref(), Some("cas-571d"));

    let stale = &peers[1];
    assert!(
        !stale.live,
        "a heartbeat older than PEER_LIVE_SECS is stale"
    );
    assert_eq!(stale.heartbeat_age_secs, PEER_LIVE_SECS + 60);
}

#[test]
fn repo_peers_honours_the_registered_alias_class() {
    let agents = vec![supervisor("renamed", "github.com/acme/widgets-old", 5)];
    assert!(repo_peers(&agents, REPO, &[], None, now()).is_empty());
    let class = vec![REPO.to_string(), "github.com/acme/widgets-old".to_string()];
    assert_eq!(repo_peers(&agents, REPO, &class, None, now()).len(), 1);
}

#[test]
fn repo_peers_falls_back_to_machine_id_and_unknown() {
    let mut no_host = supervisor("p", REPO, 5);
    no_host.metadata.remove(META_HOSTNAME);
    let mut nothing = supervisor("q", REPO, 6);
    nothing.metadata.remove(META_HOSTNAME);
    nothing.machine_id = None;
    let peers = repo_peers(&[no_host, nothing], REPO, &[], None, now());
    assert_eq!(peers[0].machine, "machine-a");
    assert_eq!(peers[1].machine, "unknown");
}

#[test]
fn render_peers_names_machine_session_focus_age_and_liveness() {
    let agents = vec![
        supervisor("live-peer", REPO, 20),
        supervisor("stale-peer", REPO, 900),
    ];
    let peers = repo_peers(&agents, REPO, &[], None, now());
    let text = render_peers(REPO, &peers);
    assert!(text.contains(REPO), "{text}");
    assert!(text.contains("name-live-peer"), "{text}");
    assert!(text.contains("box-a"), "{text}");
    assert!(text.contains("factory-a"), "{text}");
    assert!(text.contains("cas-571d"), "{text}");

    let none = render_peers(REPO, &[]);

}

#[test]
fn cas_f707_cas_status_knows_its_own_session_and_does_not_list_it() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("CAS_SESSION_ID", "sup-self");
    let dir = tempfile::tempdir().unwrap();
    let self_id = cli_self_id(dir.path());
    assert_eq!(self_id.as_deref(), Some("sup-self"));
    let agents = [supervisor("sup-self", REPO, 5), supervisor("sup-peer", REPO, 5)];
    let peers = repo_peers(&agents, REPO, &[], self_id.as_deref(), now());
    let ids: Vec<&str> = peers.iter().map(|peer| peer.agent_id.as_str()).collect();
    assert_eq!(ids, ["sup-peer"]);
}

#[test]
fn cas_f707_cas_status_finds_its_agent_by_an_ancestor_pid_without_env() {
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[
        ("CAS_SESSION_ID", None),
        ("CLAUDE_CODE_SESSION_ID", None),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(dir.path()).unwrap();
    let store = crate::store::open_agent_store(&cas_root).unwrap();
    let mut agent = Agent::new("sup-by-pid".into(), "pid-sup".into());
    agent.role = AgentRole::Supervisor;
    #[cfg(unix)]
    {
        agent.pid = Some(std::os::unix::process::parent_id());
    }
    store.register(&agent).unwrap();
    if cfg!(unix) {
        assert_eq!(cli_self_id(&cas_root).as_deref(), Some("sup-by-pid"));
    }
}

#[test]
fn cas_f707_claims_and_discovery_name_this_machine_the_same_way() {
    let label = machine_label();
    assert!(!label.trim().is_empty());
    let holder = crate::cloud::peer_claims::ClaimHolder::new(
        crate::cloud::peer_claims::ClaimKind::Task,
        "alpha-sup",
        REPO,
    );
    assert_eq!(holder.machine, label);
    let mut agent = Agent::new("sup-1".into(), "alpha-sup".into());
    agent.role = AgentRole::Supervisor;
    let metadata = identity_metadata(&agent, Some(REPO), None, Some(label.as_str()));
    assert_eq!(metadata.get(META_HOSTNAME), Some(&label));
    // A peer registered that way is shown on the same machine the claim names.
    let registered = info(
        "sup-1",
        "active",
        5,
        &[
            (META_ROLE, "supervisor"),
            (META_CANONICAL_ID, REPO),
            (META_HOSTNAME, label.as_str()),
        ],
        Some("a-machine-uuid"),
    );
    let peers = repo_peers(&[registered], REPO, &[], None, now());
    assert_eq!(peers[0].machine, holder.machine);
}

#[test]
fn cas_f707_a_peer_the_cloud_reports_stale_is_not_live() {
    let mut stale = supervisor("sup-stale", REPO, 5);
    stale.status = "stale".to_string();
    let peers = repo_peers(&[stale, supervisor("sup-live", REPO, 5)], REPO, &[], None, now());
    let live: Vec<(&str, bool)> = peers.iter().map(|p| (p.agent_id.as_str(), p.live)).collect();
    assert_eq!(live, [("sup-live", true), ("sup-stale", false)]);
}

#[test]
fn cas_f707_peer_lines_fit_an_80_column_terminal() {
    let mut long = supervisor("sup-long", REPO, 20);
    long.metadata.insert(META_FACTORY_SESSION.into(), "cassy-swift-gazelle-77".into());
    long.metadata.insert(META_HOSTNAME.into(), "build-host-with-a-long-name".into());
    let peers = repo_peers(&[long, supervisor("sup-b", REPO, 900)], REPO, &[], None, now());
    let text = render_peers(REPO, &peers);
    // `cas status` indents the section by two more columns.
    assert!(text.lines().all(|line| line.chars().count() + 2 <= 80), "{text}");
}

#[test]
fn cas_50713_unregistered_local_supervisor_is_not_a_live_cloud_peer() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.register(&Agent::new("ended-local".into(), "predecessor".into())).unwrap();
    agents.unregister("ended-local").unwrap();
    let cloud = supervisor("ended-local", REPO, 1);
    let mut peers = repo_peers(&[cloud], REPO, &[], None, now());
    assert_eq!(peers.len(), 1, "cloud still has the fresh pre-exit heartbeat");
    exclude_project_agents(&root, &mut peers).unwrap();
    assert!(peers.is_empty(), "local SessionEnd receipt outranks stale cloud presence");
}

/// cas-2f10: Dec 16 the crown holder's peer list showed its own idle peer on
/// prowl only as "live" while it sat at 0/8 workers for 149 minutes. Free
/// means the workers the peer's project limit still admits: a machine limit
/// of 20 with a project limit of 2 offers two, not twenty.
#[test]
fn cas_2f10_peers_show_staffing_and_offer_only_an_idle_own_peer() {
    let observed = now() - Duration::seconds(30);
    let capacity = |workers: usize, slots: usize, idle_secs: Option<i64>| {
        serde_json::json!({
            "observed_at": observed, "free_slots": 9, "live_workers": workers, "max_workers": 20,
            "project_workers": workers, "worker_slots": slots,
            "idle_since": idle_secs.map(|secs| observed - Duration::seconds(secs)),
            "load_1m": null, "cpu_count": 8, "cpu_psi_avg10": null, "memory_psi_avg10": null,
        })
        .to_string()
    };
    let with = |id: &str, age: i64, capacity: String| {
        let mut agent = supervisor(id, REPO, age);
        agent.metadata.insert(crate::factory_build_routing::CAPACITY_META.into(), capacity);
        agent
    };
    let agents = [
        with("idle", 20, capacity(0, 2, Some(149 * 60))),
        with("busy", 20, capacity(2, 0, None)),
        with("closed", 20, capacity(0, 0, Some(149 * 60))),
        with("gone", 900, capacity(0, 2, Some(149 * 60))),
    ];
    let mut peers = repo_peers(&agents, REPO, &[], None, now());
    for peer in &mut peers {
        peer.own = Some(true);
    }
    let text = render_peers(REPO, &peers);
    assert!(text.contains("    workers 0, 2 free, idle 2h\n"), "{text}");
    assert!(text.contains("    workers 2, 0 free\n"), "{text}");
    assert!(text.contains("    workers 0, 0 free, idle 2h\n"), "{text}");
    assert_eq!(text.matches("    workers").count(), 3, "a stale sample is not shown: {text}");

    let hint = |peers: &[Peer]| idle_peer_hint(peers).split_whitespace().collect::<Vec<_>>().join(" ");
    let offered = hint(&peers[..]);
    assert!(offered.contains("name-idle@box-a has no workers and 2 free slots, idle 2h"), "{offered}");
    assert_eq!(
        offered.matches("Idle peer capacity").count(),
        1,
        "busy, project-capped and stale peers are not offered: {offered}"
    );
    peers.iter_mut().find(|peer| peer.agent_id == "idle").unwrap().own = Some(false);
    assert_eq!(hint(&peers[..]), "", "another account's supervisor is not offered");
}

#[test]
fn cas_6383_proven_same_session_supersession_and_boundary_invariants() {
    use crate::cloud::peer_mailbox::resolve_peer_target;

    let make = |id: &str,
                name: &str,
                repo: &str,
                machine_id: Option<&str>,
                session: Option<&str>,
                user_id: Option<&str>,
                age_secs: i64,
                supersedes: &[&str]| {
        let mut meta = vec![
            (META_ROLE, "supervisor".to_string()),
            (META_CANONICAL_ID, repo.to_string()),
            (META_HOSTNAME, "soundwave".to_string()),
        ];
        if let Some(session) = session {
            meta.push((META_FACTORY_SESSION, session.to_string()));
        }
        if !supersedes.is_empty() {
            meta.push((
                META_SUPERSEDES,
                serde_json::to_string(supersedes).unwrap(),
            ));
        }
        let mut agent = AgentInfo {
            id: id.to_string(),
            name: name.to_string(),
            agent_type: "primary".to_string(),
            status: "active".to_string(),
            pid: None,
            session_id: None,
            machine_id: machine_id.map(str::to_string),
            last_heartbeat: (now() - Duration::seconds(age_secs)).to_rfc3339(),
            active_tasks: 0,
            metadata: meta.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            user_id: user_id.map(str::to_string),
            team_id: None,
            project_id: None,
        };
        agent.project_id = Some(repo.to_string());
        agent
    };

    // Positive: proven same-session supersession retires predecessor even when
    // the predecessor has a fresher heartbeat (proves supersession is never
    // inferred by heartbeat), honours project aliases, and collapses chains.
    let old = make(
        "codex-old",
        "warm-cardinal-96",
        "github.com/acme/widgets-old",
        Some("machine-sw"),
        Some("tender-swan-30"),
        Some("u1"),
        5,
        &[],
    );
    let mid = make(
        "codex-mid",
        "warm-cardinal-96",
        REPO,
        Some("machine-sw"),
        Some("tender-swan-30"),
        Some("u1"),
        20,
        &["codex-old"],
    );
    let cur = make(
        "codex-cur",
        "warm-cardinal-96",
        REPO,
        Some("machine-sw"),
        Some("tender-swan-30"),
        Some("u1"),
        40,
        &["codex-mid"],
    );
    let aliases = vec![REPO.to_string(), "github.com/acme/widgets-old".to_string()];
    let peers = repo_peers(&[old.clone(), mid.clone(), cur.clone()], REPO, &aliases, None, now());
    assert_eq!(
        peers.iter().map(|p| p.agent_id.as_str()).collect::<Vec<_>>(),
        ["codex-cur"]
    );
    let ended = repo_ended_peers(&[old.clone(), mid.clone(), cur.clone()], REPO, &aliases, None, now());
    assert_eq!(ended.len(), 2);
    assert!(ended.iter().all(|p| !p.live));
    assert_eq!(
        resolve_peer_target(&peers, "warm-cardinal-96@soundwave")
            .unwrap()
            .unwrap()
            .agent_id,
        "codex-cur"
    );
    // Excluding self_id still hides the successor's own superseded predecessors.
    assert!(
        repo_peers(
            &[old.clone(), mid.clone(), cur.clone()],
            REPO,
            &aliases,
            Some("codex-cur"),
            now()
        )
        .is_empty()
    );
    // Account-wide discovery applies the same proven supersession.
    let account_peers = user_peers(&[mid.clone(), cur.clone()], "u1", None, now());
    assert_eq!(
        account_peers
            .iter()
            .map(|p| p.agent_id.as_str())
            .collect::<Vec<_>>(),
        ["codex-cur"]
    );

    // Negative boundary matrix: every variant without valid proven supersession
    // must keep BOTH rows active and keep name@machine ambiguous (never picking
    // by heartbeat); exact agent IDs continue to resolve.
    let cases: [(&str, AgentInfo, AgentInfo, bool); 10] = [
        (
            "unproven_live_twins",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 120, &[]),
            make("b", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 1, &[]),
            true,
        ),
        (
            "mutual_cycle",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 120, &["b"]),
            make("b", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 1, &["a"]),
            true,
        ),
        (
            "stale_claimer_cannot_retire_live",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 10, &[]),
            make("b", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), PEER_LIVE_SECS + 60, &["a"]),
            false,
        ),
        (
            "missing_session",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), None, Some("u1"), 20, &[]),
            make("b", "warm-cardinal-96", REPO, Some("machine-sw"), None, Some("u1"), 10, &["a"]),
            true,
        ),
        (
            "distinct_session",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 20, &[]),
            make("b", "warm-cardinal-96", REPO, Some("machine-sw"), Some("other-session-99"), Some("u1"), 10, &["a"]),
            true,
        ),
        (
            "missing_machine_id",
            make("a", "warm-cardinal-96", REPO, None, Some("tender-swan-30"), Some("u1"), 20, &[]),
            make("b", "warm-cardinal-96", REPO, None, Some("tender-swan-30"), Some("u1"), 10, &["a"]),
            true,
        ),
        (
            "distinct_machine_id_same_hostname",
            make("a", "warm-cardinal-96", REPO, Some("machine-1"), Some("tender-swan-30"), Some("u1"), 20, &[]),
            make("b", "warm-cardinal-96", REPO, Some("machine-2"), Some("tender-swan-30"), Some("u1"), 10, &["a"]),
            true,
        ),
        (
            "distinct_account",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 20, &[]),
            make("b", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u2"), 10, &["a"]),
            true,
        ),
        (
            "known_vs_unknown_account",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), None, 20, &[]),
            make("b", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 10, &["a"]),
            true,
        ),
        (
            "distinct_name",
            make("a", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 20, &[]),
            make("b", "cool-heron-12", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 10, &["a"]),
            false,
        ),
    ];
    for (label, first, second, expect_ambiguous) in cases {
        let got = repo_peers(&[first.clone(), second.clone()], REPO, &[], None, now());
        assert_eq!(got.len(), 2, "{label}: both rows must stay active: {got:?}");
        assert!(
            repo_ended_peers(&[first.clone(), second.clone()], REPO, &[], None, now()).is_empty(),
            "{label}: neither row may be moved to ended"
        );
        if expect_ambiguous {
            let err = resolve_peer_target(&got, "warm-cardinal-96@soundwave").unwrap_err();
            assert!(
                err.contains(&first.id) && err.contains(&second.id),
                "{label}: {err}"
            );
            assert_eq!(
                resolve_peer_target(&got, &first.id).unwrap().unwrap().agent_id,
                first.id
            );
            assert_eq!(
                resolve_peer_target(&got, &second.id).unwrap().unwrap().agent_id,
                second.id
            );
        }
    }

    // Distinct projects on the same user/machine/session must never supersede each other.
    let proj_a = make("pa", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 20, &[]);
    let proj_b = make("pb", "warm-cardinal-96", "github.com/acme/gadgets", Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 10, &["pa"]);
    assert_eq!(user_peers(&[proj_a, proj_b], "u1", None, now()).len(), 2);

    // slot_holder: never redirects across accounts; narrows to unique same-session successor
    // when another live supervisor runs on the same machine, and refuses if ambiguous.
    let foreign_live = repo_peers(
        &[make("u2-live", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u2"), 5, &[])],
        REPO,
        &[],
        None,
        now(),
    );
    let mut ended_u1 = repo_peers(
        &[make("u1-old", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 5, &[])],
        REPO,
        &[],
        None,
        now(),
    )
    .pop()
    .unwrap();
    ended_u1.live = false;
    assert!(matches!(slot_holder(&foreign_live, &ended_u1, true), SlotHolder::Refused(_)));

    let two_live = repo_peers(
        &[
            make("u1-new", "warm-cardinal-96", REPO, Some("machine-sw"), Some("tender-swan-30"), Some("u1"), 5, &[]),
            make("u1-other", "other-sup", REPO, Some("machine-sw"), Some("other-session"), Some("u1"), 5, &[]),
        ],
        REPO,
        &[],
        None,
        now(),
    );
    match slot_holder(&two_live, &ended_u1, true) {
        SlotHolder::Successor { peer, .. } => assert_eq!(peer.agent_id, "u1-new"),
        other => panic!("expected same-session successor, got {other:?}"),
    }
    let mut ended_unrelated = ended_u1.clone();
    ended_unrelated.session = Some("third-session".into());
    assert!(matches!(slot_holder(&two_live, &ended_unrelated, true), SlotHolder::Refused(_)));
}
