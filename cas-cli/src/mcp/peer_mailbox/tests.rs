//! Cross-layer mailbox tests with real coordination, lifecycle and receipt handlers.
use crate::cloud::peer_mailbox::tests::{Machine, REPO, deliver_train_mail, message};
use crate::cloud::peer_mailbox::{
    ClaimedPeerMessage, PeerAckOutcome, PeerMessageKind, PeerSend, send_raw, split_message_intent,
    train_parks,
};
use crate::mcp::tools::core::workflow_bindings::test_fixtures::FactoryTestHost;
use crate::store::open_agent_store;
use crate::types::{Agent, AgentRole};

#[tokio::test]
async fn owner_and_worker_host_send_directly_and_lifecycle_notices_survive_park_cas_b674() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use crate::mcp::tools::core::task::lifecycle::supervisor_push;
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let owner_machine = Machine::new();
    let host_machine = Machine::new();
    let mut train = crate::types::Task::new("cas-train".into(), "Train".into());
    train.task_type = crate::types::TaskType::Epic;
    train.epic_verification_owner = Some("owner".into());
    let generation = crate::factory_session_scope::train_owner_generation(&train).unwrap();
    let mut task = crate::types::Task::new("cas-delivery".into(), "Delivery".into());
    task.assignee = Some("worker".into());
    for machine in [&owner_machine, &host_machine] {
        let tasks = crate::store::open_task_store_local(&machine.cas).unwrap();
        tasks.add(&train).unwrap();
        tasks.add(&task).unwrap();
        tasks.add_dependency(&crate::types::Dependency::new(task.id.clone(), train.id.clone(), crate::types::DependencyType::ParentChild)).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&machine.cas, REPO).unwrap();
        crate::cloud::CloudConfig { endpoint:server.uri(), token:Some("test-token".into()), ..Default::default() }
            .save_to_cas_dir(&machine.cas).unwrap();
    }
    owner_machine.register("owner", "owner", AgentRole::Supervisor, "owner-session");
    host_machine.register("worker", "worker", AgentRole::Worker, "owner-session");
    for (machine, id, physical) in [(&owner_machine,"owner","soundwave"), (&host_machine,"worker","prowl")] {
        let agents = open_agent_store(&machine.cas).unwrap();
        let mut agent = agents.get(id).unwrap();
        agent.machine_id = Some(physical.into());
        if id == "worker" {
            agent.parent_id = Some("owner".into());
            agent.metadata.insert("train".into(), train.id.clone());
            agent.metadata.insert("train_owner".into(), "owner".into());
            agent.metadata.insert("train_owner_generation".into(), generation.clone());
        }
        agents.update(&agent).unwrap();
    }
    let mut metadata = FactoryTestHost::create_metadata("owner-session", 0, "owner", &["worker".into()],
        Some(&train.id), Some(host_machine._dir.path().to_str().unwrap()));
    metadata.worker_host = Some(crate::factory_session_scope::WorkerHost {
        train:train.id.clone(), owner:"owner".into(), generation:generation.clone(), name:"owner".into(),
        session:"owner-session".into(), machine:"soundwave".into(), predecessor:None,
    });
    let metadata_file = cas_runtime::factory_session::metadata_path("owner-session");
    std::fs::create_dir_all(metadata_file.parent().unwrap()).unwrap();
    std::fs::write(metadata_file, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let registry = [serde_json::json!({"id":"owner", "name":"owner", "agent_type":"primary", "status":"active",
        "machine_id":"soundwave", "last_heartbeat":chrono::Utc::now().to_rfc3339(), "active_tasks":0, "user_id":"account",
        "metadata":{"role":"supervisor", "factory_session":"owner-session", "canonical_id":REPO, "hostname":"soundwave"}}),
        serde_json::json!({"id":"worker", "name":"worker", "agent_type":"worker", "status":"active",
        "machine_id":"prowl", "last_heartbeat":chrono::Utc::now().to_rfc3339(), "active_tasks":0, "user_id":"account",
        "metadata":{"role":"worker", "factory_session":"owner-session", "canonical_id":REPO, "hostname":"prowl",
            "train":"cas-train", "train_owner":"owner", "train_owner_generation":generation}})];
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"agents":registry}))).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/agents/locks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"status":"ok", "locks":[]}))).mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"mail", "status":"queued"})))
        .mount(&server).await;
    for (machine, sender, target) in [(&host_machine,"worker","supervisor"), (&owner_machine,"owner","worker@prowl")] {
        let core = crate::mcp::CasCore::with_daemon(machine.cas.clone(), None, None);
        core.set_agent_id_for_testing(sender.into());
        #[cfg(feature="mcp-proxy")]
        let service = crate::mcp::tools::CasService::new(core, None);
        #[cfg(not(feature="mcp-proxy"))]
        let service = crate::mcp::tools::CasService::new(core);
        let req = serde_json::from_value(serde_json::json!({"action":"message", "target":target,
            "summary":"delivery status", "kind":"status", "message":"caller payload"})).unwrap();
        assert!(!service.coordination(Parameters(req)).await.unwrap().is_error.unwrap_or(false));
        assert!(machine.rows().is_empty());
    }
    env.set("CAS_FACTORY_SESSION", "owner-session");
    let lifecycle_task = task.clone();
    let root = owner_machine.cas.clone();
    let id = tokio::task::spawn_blocking(move || {
        let closed = supervisor_push::queue_cassy_merge_close_notice(&root, &task, "merged-tip").unwrap().unwrap();
        assert_eq!(supervisor_push::queue_cassy_merge_close_notice(&root, &task, "merged-tip").unwrap(), Some(closed));
        assert!(matches!(supervisor_push::queue_auto_unblock_worker_wake(&root, &task, "cas-blocker", "occurrence").unwrap(), supervisor_push::AutoUnblockWakeResult::Queued { .. }));
        closed
    }).await.unwrap();
    assert!(id > 0);
    assert_eq!(server.received_requests().await.unwrap().iter().filter(|request| request.method.as_str() == "POST" && request.url.path() == "/api/peer-messages").count(), 2);
    assert!(owner_machine.rows().is_empty());
    let connection = rusqlite::Connection::open(owner_machine.cas.join("cas.db")).unwrap();
    let payloads = connection.prepare("SELECT payload FROM peer_message_outbox").unwrap()
        .query_map([], |row| row.get::<_,String>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    assert_eq!(payloads.len(), 3); // one explicit message, one result, one auto-unblock
    let mut intents = Vec::new();
    for payload in payloads {
        let sent: PeerSend = serde_json::from_str(&payload).unwrap();
        assert_eq!((sent.sender_agent_id.as_str(), sent.recipient_agent_id.as_str()), ("owner", "worker"));
        intents.push(split_message_intent(&sent.body).0);
    }
    assert_eq!(intents.iter().filter(|kind| **kind == Some(PeerMessageKind::Ask)).count(), 1);
    assert_eq!(intents.iter().filter(|kind| **kind == Some(PeerMessageKind::Status)).count(), 2);
    let root = host_machine.cas.clone();
    tokio::task::spawn_blocking(move || {
        use supervisor_push::{LifecycleTransition as Transition, LifecyclePushResult};
        let core = crate::mcp::CasCore::with_daemon(root.clone(),None,None);
        core.set_agent_id_for_testing("worker".into());
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        for (kind,old,new,occurrence) in [
            (Transition::Closed,crate::types::TaskStatus::InProgress,crate::types::TaskStatus::Closed,"closed"),
            (Transition::Blocked,crate::types::TaskStatus::InProgress,crate::types::TaskStatus::Blocked,"blocked"),
        ] {
            let mut current = tasks.get(&lifecycle_task.id).unwrap(); current.status = new; tasks.update(&current).unwrap();
            let first = core.push_task_lifecycle(&current.id,&current.title,old,new,"worker",Some("fixture lifecycle"),kind,occurrence).unwrap();
            assert!(matches!(first,LifecyclePushResult::Enqueued { .. }));
            assert_eq!(core.push_task_lifecycle(&current.id,&current.title,old,new,"worker",Some("fixture lifecycle"),kind,occurrence).unwrap(),first);
        }
        let connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let payloads = connection.prepare("SELECT payload FROM peer_message_outbox").unwrap()
            .query_map([],|row| row.get::<_,String>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(payloads.len(),3); // explicit message plus two distinct lifecycle occurrences
        for payload in payloads {
            let sent: PeerSend = serde_json::from_str(&payload).unwrap();
            assert_eq!((sent.sender_agent_id.as_str(),sent.recipient_agent_id.as_str()),("worker","owner"));
        }
        core.push_task_lifecycle(&lifecycle_task.id,&lifecycle_task.title,crate::types::TaskStatus::InProgress,
            crate::types::TaskStatus::AwaitingMerge,"worker",None,Transition::AwaitingMerge,"early-ready").unwrap();
        assert_eq!(connection.query_row("SELECT COUNT(*) FROM peer_message_outbox",[],|row| row.get::<_,i64>(0)).unwrap(),3);
        assert!(crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap().is_empty());
    }).await.unwrap();
    assert!(open_agent_store(&host_machine.cas).unwrap().list(None).unwrap().iter().all(|agent| agent.role != AgentRole::Supervisor));
}

#[tokio::test]
async fn remote_park_admission_binds_identity_evidence_and_g91_cas_b674() {
    use train_parks::{Park, TrainMail};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use sha2::{Digest, Sha256};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let host = Machine::new();
    let owner = Machine::new();
    let git = |repo: &std::path::Path, args: &[&str]| -> String {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().into()
    };
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let source = host._dir.path();
    git(source, &["init", "-q", "-b", "main"]);
    std::fs::write(source.join(".gitignore"), ".cas/\ntarget/\n").unwrap();
    git(source, &["add", "."]);
    git(source, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "-qm", "base"]);
    git(source, &["checkout", "-q", "-b", "factory/w"]);
    std::fs::write(source.join("delivery"), "worker bytes\n").unwrap();
    git(source, &["add", "."]);
    git(source, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "-qm", "delivery"]);
    let tip = git(source, &["rev-parse", "HEAD"]);
    git(source, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(source, &["push", "-q", "origin", "main", "factory/w"]);
    let repo = owner._dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(repo, &["fetch", "-q", "origin"]);
    git(repo, &["checkout", "-q", "-B", "main", "origin/main"]);
    assert!(crate::bounded_process::Command::new("git").args(["show-ref", "--verify", "refs/heads/factory/w"]).current_dir(repo).output().unwrap().status.code() != Some(0));
    owner.register("owner", "owner", AgentRole::Supervisor, "owner-session");
    host.register("worker", "w", AgentRole::Worker, "owner-session");
    let agents = open_agent_store(&owner.cas).unwrap();
    let mut recipient = agents.get("owner").unwrap();
    recipient.machine_id = Some("soundwave".into());
    agents.update(&recipient).unwrap();
    let mut train = crate::types::Task::new("cas-train".into(), "Train".into());
    train.task_type = crate::types::TaskType::Epic;
    train.epic_verification_owner = Some("owner".into());
    let generation = crate::factory_session_scope::train_owner_generation(&train).unwrap();
    let bytes = b"committed portable proof\n";
    let digest = hex::encode(Sha256::digest(bytes));
    let artifact = cas_store::PublishedArtifact {
        id:"art-park-proof".into(), task_id:"cas-park".into(), name:"LEDGER.md".into(), mime:"text/markdown".into(),
        size_bytes:bytes.len() as u64, sha256:digest.clone(), cloud_artifact_id:Some("cloud-proof".into()),
        status:"committed".into(), cloud_url:None, slack_permalink:None, created_at:chrono::Utc::now().to_rfc3339(), revocation:None,
    };
    let mut task = crate::types::Task::new("cas-park".into(), "Remote park".into());
    task.status = crate::types::TaskStatus::AwaitingMerge;
    task.assignee = Some("w".into());
    task.deliverables.parked_branch = Some("factory/w".into());
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.work_target = Some(crate::types::WorkTarget { repo_selector:format!("project:{REPO}"), target_branch:"main".into() });
    task.notes = format!("ARTIFACT_PROOF: {}\nEVIDENCE_SYNC: {}", serde_json::to_string(&artifact).unwrap(),
        serde_json::json!({"machine_id":"prowl", "root":"/worker/evidence", "strict":false,
            "files":[{"name":"LEDGER.md", "sha256":digest, "artifact_id":"art-park-proof"}]}));
    let mut park = Park { project:REPO.into(), train:train.id.clone(), owner:"owner".into(), generation:generation.clone(),
        worker:"worker".into(), name:"w".into(), machine:"prowl".into(), session:"owner-session".into(), task:task.id.clone(),
        epoch:1, cycle:0, branch:"factory/w".into(), tip:tip.clone(), target:"main".into(), evidence:train_parks::evidence_key(&task).unwrap() };
    task.notes.push_str(&format!("\n{}{}", train_parks::NOTE, serde_json::to_string(&park).unwrap()));
    for machine in [&host, &owner] {
        let tasks = crate::store::open_task_store_local(&machine.cas).unwrap();
        tasks.add(&train).unwrap();
        let mut stored = task.clone();
        stored.notes = task.notes.lines().filter(|line| !line.starts_with("ARTIFACT_PROOF:")).collect::<Vec<_>>().join("\n");
        tasks.add(&stored).unwrap();
        tasks.append_trusted_note(&task.id, &format!("ARTIFACT_PROOF: {}", serde_json::to_string(&artifact).unwrap())).unwrap();
        tasks.add_dependency(&crate::types::Dependency::new(task.id.clone(), train.id.clone(), crate::types::DependencyType::ParentChild)).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&machine.cas, REPO).unwrap();
        crate::cloud::CloudConfig { endpoint:server.uri(), token:Some("test-token".into()), ..Default::default() }.save_to_cas_dir(&machine.cas).unwrap();
    }
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"agents":[
            {"id":"owner", "name":"owner", "agent_type":"primary", "status":"active", "machine_id":"soundwave", "active_tasks":0,
             "user_id":"account", "last_heartbeat":chrono::Utc::now().to_rfc3339(), "metadata":{"role":"supervisor", "factory_session":"owner-session", "canonical_id":REPO}},
            {"id":"worker", "name":"w", "agent_type":"worker", "status":"active", "machine_id":"prowl", "active_tasks":0,
             "user_id":"account", "last_heartbeat":chrono::Utc::now().to_rfc3339(), "metadata":{"role":"worker", "factory_session":"owner-session", "canonical_id":REPO,
                 "train":"cas-train", "train_owner":"owner", "train_owner_generation":generation}}
        ]}))).mount(&server).await;
    let claim_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let active = claim_active.clone();
    let claim = serde_json::json!({"id":"claim", "task_id":crate::cloud::peer_claims::claim_key(REPO,&task.id),
        "agent_id":"worker", "status":"active", "expires_at":(chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339(),
        "renewed_at":chrono::Utc::now().to_rfc3339(), "renewal_count":1, "epoch":1});
    Mock::given(method("GET")).and(path("/api/agents/locks"))
        .respond_with(move |_: &wiremock::Request| {
            let locks = if active.load(std::sync::atomic::Ordering::SeqCst) { vec![claim.clone()] } else { Vec::new() };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"status":"ok", "locks":locks}))
        }).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/artifacts/cloud-proof/url"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"artifact_id":"cloud-proof", "url":format!("{}/blob",server.uri()), "size_bytes":bytes.len()})))
        .mount(&server).await;
    Mock::given(method("GET")).and(path("/blob"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec())).mount(&server).await;
    let host_agents = open_agent_store(&host.cas).unwrap();
    let mut worker = host_agents.get("worker").unwrap();
    worker.machine_id = Some("prowl".into()); worker.parent_id = Some("owner".into());
    worker.metadata.insert("train".into(), train.id.clone());
    worker.metadata.insert("train_owner".into(), "owner".into());
    worker.metadata.insert("train_owner_generation".into(), park.generation.clone());
    host_agents.update(&worker).unwrap();
    let mut metadata = FactoryTestHost::create_metadata("owner-session",0,"owner",&["w".into()],Some(&train.id),Some(source.to_str().unwrap()));
    metadata.worker_host = Some(crate::factory_session_scope::WorkerHost { train:train.id.clone(), owner:"owner".into(),
        generation:park.generation.clone(), name:"owner".into(), session:"owner-session".into(), machine:"soundwave".into(), predecessor:None });
    let metadata_file = cas_runtime::factory_session::metadata_path("owner-session");
    std::fs::create_dir_all(metadata_file.parent().unwrap()).unwrap();
    std::fs::write(metadata_file,serde_json::to_vec(&metadata).unwrap()).unwrap();
    let host_tasks = crate::store::open_task_store_local(&host.cas).unwrap();
    let mut unsealed = host_tasks.get(&task.id).unwrap();
    unsealed.notes = unsealed.notes.lines().filter(|line| !line.starts_with(train_parks::NOTE)).collect::<Vec<_>>().join("\n");
    host_tasks.update(&unsealed).unwrap();
    host_agents.try_claim(&task.id,&worker.id,1800,None).unwrap();
    host_agents.release_lease_for_task(&task.id,"parked fixture").unwrap();
    let (root,publishing,actor) = (host.cas.clone(),unsealed,worker);
    let publication = tokio::task::spawn_blocking(move || train_parks::publish_ready(&root,&publishing,&actor)).await.unwrap().unwrap();
    assert!(publication.is_some());
    let sealed = host_tasks.get(&task.id).unwrap();
    park = train_parks::parked(&sealed).unwrap().unwrap();
    assert_eq!((park.worker.as_str(),park.machine.as_str(),park.tip.as_str()),("worker","prowl",tip.as_str()));
    assert_eq!(park.epoch,host_agents.get_lease_history(&task.id,Some(1)).unwrap()[0].epoch);
    let connection = rusqlite::Connection::open(host.cas.join("cas.db")).unwrap();
    let payload: String = connection.query_row("SELECT payload FROM peer_message_outbox WHERE id=?1",[publication.unwrap()],|row|row.get(0)).unwrap();
    let sent: PeerSend = serde_json::from_str(&payload).unwrap();
    assert_eq!((sent.sender_agent_id.as_str(),sent.recipient_agent_id.as_str()),("worker","owner"));
    task.notes = sealed.notes;
    let owner_tasks = crate::store::open_task_store_local(&owner.cas).unwrap();
    owner_tasks.update_if_current(&task, &owner_tasks.get(&task.id).unwrap()).unwrap();
    let send = |id: &str, park: &Park| {
        let mut mail = message(id, "owner", REPO, &format!("{}{}", train_parks::TAG,
            serde_json::to_string(&TrainMail::Ready { park:park.clone() }).unwrap()));
        mail.sender_agent_id = "worker".into(); mail.sender_name = "w".into();
        mail.sender_machine_id = Some("prowl".into()); mail.sender_session = Some("owner-session".into());
        mail
    };
    let root = owner.cas.clone();
    let deliver = move |mail: ClaimedPeerMessage| {
        let root = root.clone();
        tokio::task::spawn_blocking(move || {
            deliver_train_mail(&root, "soundwave:owner-session", "owner", mail)
        })
    };
    let (held, ack) = deliver(send("before-claim-release", &park)).await.unwrap();
    assert_eq!((held.delivered,held.rejected), (0,0)); assert!(ack.is_empty());
    assert!(held.errors.iter().any(|error| error.contains("TRAIN_PARK_CLAIM_ACTIVE")));
    assert!(owner.rows().is_empty());
    claim_active.store(false, std::sync::atomic::Ordering::SeqCst);
    let (report, _) = deliver(send("ready", &park)).await.unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    assert_eq!(report.delivered, 1);
    assert!(crate::mcp::tools::core::task::lifecycle::merge_close::pushed_delivery_tip(repo, &task, "factory/w", &tip).is_ok());
    assert!(train_parks::admitted(&owner.cas, &task, "factory/w", &tip));
    let evidence = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(&owner.cas,&task).unwrap();
    assert_eq!(std::fs::read(evidence.join("LEDGER.md")).unwrap(), bytes);
    let delivered_task = task.clone();
    let delivered_park = park.clone();
    let ready_row = owner.rows()[0].clone();
    let (root,row) = (owner.cas.clone(),ready_row.clone());
    let selected = tokio::task::spawn_blocking(move || {
        let now = chrono::Utc::now(); let spent = now-chrono::Duration::minutes(10);
        let cap = crate::config::Config::load(&root).unwrap().factory().supervisor_message_wakes_per_hour.max(1);
        let ledger = crate::supervisor_message_wakes::open_ledger(&root).unwrap();
        let senders = [format!("cloud:{REPO}:worker")];
        for lead in 1..=cap {
            crate::supervisor_message_wakes::record_in(&ledger, -(lead as i64), "owner", &senders, spent, spent).unwrap();
        }
        let mut rows = vec![row];
        let agents = open_agent_store(&root).unwrap().list(None).unwrap();
        FactoryTestHost::schedule_wakes(&root, "owner-session", "owner", &agents, &mut rows, now).unwrap();
        rows
    }).await.unwrap();
    assert!(selected.iter().any(|row| row.id == ready_row.id));
    assert_eq!(crate::prompt_revalidation::parse_worker_action_envelope(&ready_row.prompt).unwrap().task_id.as_deref(),Some(task.id.as_str()));
    let mut competing = Agent::new_with_role("other".into(),"other".into(),AgentRole::Supervisor);
    competing.factory_session = Some("owner-session".into()); competing.machine_id = Some("soundwave".into());
    agents.register(&competing).unwrap();
    assert!(train_parks::authorize(&owner.cas, &task, &competing).is_ok());
    let mut ineligible = competing.clone();
    ineligible.role = AgentRole::Worker;
    assert!(train_parks::authorize(&owner.cas, &task, &ineligible).is_err());
    ineligible = competing.clone();
    ineligible.last_heartbeat -= chrono::Duration::seconds(crate::factory_supervisor_overlap::SUPERVISOR_LIVE_SECS + 1);
    assert!(train_parks::authorize(&owner.cas, &task, &ineligible).is_err());
    assert_eq!(crate::store::open_task_store_local(&owner.cas).unwrap().get(&task.id).unwrap().status,crate::types::TaskStatus::AwaitingMerge);
    assert!(cas_store::get_latest_verification_dispatch(&owner.cas,&task.id).unwrap().is_none());
    let mut unparked = task.clone();
    unparked.status = crate::types::TaskStatus::Open;
    assert!(!train_parks::admitted(&owner.cas, &unparked, "factory/w", &tip));
    assert!(crate::mcp::tools::core::task::lifecycle::merge_close::pushed_delivery_tip(repo, &unparked, "factory/w", &tip).is_err());
    let (duplicate, _) = deliver(send("same-ready-another-cloud-id", &park)).await.unwrap();
    assert_eq!((duplicate.delivered, duplicate.duplicates), (0, 1));
    for field in ["owner", "generation", "cycle", "epoch", "branch", "tip", "target", "evidence"] {
        let mut changed = serde_json::to_value(&park).unwrap();
        changed[field] = if matches!(field,"cycle"|"epoch") { 99.into() } else { "other".into() };
        let wrong: Park = serde_json::from_value(changed).unwrap();
        let (report, ack) = deliver(send(field, &wrong)).await.unwrap();
        assert_eq!((report.delivered,report.rejected), (0,1), "field={field}: {report:?}");
        assert!(matches!(ack.as_slice(), [(_,PeerAckOutcome::Rejected)]));
    }
    // Cached matching bytes cannot stand in for a missing committed artifact record.
    let tasks = crate::store::open_task_store_local(&owner.cas).unwrap();
    task.notes = task.notes.replace("art-park-proof", "art-missing");
    task.notes = task.notes.lines().filter(|line| !line.starts_with("ARTIFACT_PROOF:") && !line.starts_with(train_parks::NOTE)).collect::<Vec<_>>().join("\n");
    park.evidence = train_parks::evidence_key(&task).unwrap();
    task.notes.push_str(&format!("\n{}{}",train_parks::NOTE,serde_json::to_string(&park).unwrap()));
    tasks.update(&task).unwrap();
    let (held, ack) = deliver(send("missing-artifact", &park)).await.unwrap();
    assert_eq!((held.delivered,held.rejected), (0,0)); assert!(ack.is_empty());
    assert!(!train_parks::admitted(&owner.cas, &task, "factory/w", &tip));
    assert_eq!(owner.rows().len(), 1);
    task.deliverables.delivery_cycle += 1;
    tasks.update(&task).unwrap();
    assert!(!train_parks::admitted(&owner.cas, &task, "factory/w", &tip));
    let mut closed = delivered_task.clone(); closed.status = crate::types::TaskStatus::Closed;
    let (root,notice,merge_tip) = (owner.cas.clone(),closed.clone(),tip.clone());
    let notification = tokio::task::spawn_blocking(move || crate::mcp::tools::core::task::lifecycle::supervisor_push::queue_cassy_merge_close_notice(&root,&notice,&merge_tip)).await.unwrap().unwrap().unwrap();
    let connection = rusqlite::Connection::open(owner.cas.join("cas.db")).unwrap();
    let payload: String = connection.query_row("SELECT payload FROM peer_message_outbox WHERE id=?1",[notification],|row|row.get(0)).unwrap();
    let sent: PeerSend = serde_json::from_str(&payload).unwrap();
    let (_,body) = split_message_intent(&sent.body);
    let result: serde_json::Value = serde_json::from_str(body.strip_prefix(train_parks::TAG).unwrap()).unwrap();
    assert_eq!(result["cycle"],0); assert_eq!(result["status"],"closed");
    let mut result_mail = message("closed-result","worker",REPO,&sent.body);
    result_mail.sender_agent_id = "owner".into(); result_mail.sender_name = "owner".into();
    result_mail.sender_machine_id = Some("soundwave".into()); result_mail.sender_session = Some("owner-session".into());
    let root = host.cas.clone();
    let receive = move |mail: ClaimedPeerMessage| {
        let root = root.clone();
        tokio::task::spawn_blocking(move || {
            deliver_train_mail(&root, "prowl:owner-session", "worker", mail)
        })
    };
    let (waiting,ack) = receive(result_mail.clone()).await.unwrap();
    assert_eq!((waiting.delivered,waiting.rejected),(0,0)); assert!(ack.is_empty());
    assert!(waiting.errors.iter().any(|error| error.contains("TRAIN_RESULT_STATE_PENDING")));
    host_tasks.update(&closed).unwrap();
    let (result,_) = receive(result_mail.clone()).await.unwrap(); assert_eq!(result.delivered,1);
    let mut duplicate = result_mail.clone(); duplicate.id = "same-result-new-cloud-id".into();
    let (duplicate,_) = receive(duplicate).await.unwrap(); assert_eq!(duplicate.duplicates,1);
    let mut changes = delivered_task; changes.status = crate::types::TaskStatus::Open;
    changes.deliverables.historical_factory_branch_anchors.push(delivered_park.tip.clone());
    changes.deliverables.factory_branch_anchor = None; changes.deliverables.parked_branch = None;
    host_tasks.update(&changes).unwrap();
    let changes = host_tasks.get(&changes.id).unwrap();
    assert!(changes.deliverables.delivery_cycle > delivered_park.cycle);
    let (stale,_) = receive(result_mail).await.unwrap(); assert_eq!(stale.rejected,1);
    let (root,notice) = (owner.cas.clone(),changes);
    let notification = tokio::task::spawn_blocking(move || crate::mcp::tools::core::task::lifecycle::supervisor_push::queue_request_changes_notice(&root,&notice,"repair fixture","retain branch")).await.unwrap().unwrap();
    let payload: String = connection.query_row("SELECT payload FROM peer_message_outbox WHERE id=?1",[notification],|row|row.get(0)).unwrap();
    let sent: PeerSend = serde_json::from_str(&payload).unwrap();
    let mut correction = message("correction-result","worker",REPO,&sent.body);
    correction.sender_agent_id = "owner".into(); correction.sender_name = "owner".into();
    correction.sender_machine_id = Some("soundwave".into()); correction.sender_session = Some("owner-session".into());
    let (corrected,_) = receive(correction).await.unwrap(); assert_eq!(corrected.delivered,1,"{corrected:?}");
    assert_eq!(host.rows().len(),2);
    assert!(open_agent_store(&host.cas).unwrap().list(None).unwrap().iter().all(|a| a.role != AgentRole::Supervisor));
}

/// cas-435a (G-113): the owner's own restart explicitly adopts its train while
/// two remote deliveries are parked. The host re-seals the held park and
/// publishes the journalled one for the authenticated slot successor, which
/// admits each once. An unrelated takeover, the stale seal, changed evidence
/// and an active claim stay refused.
#[tokio::test]
async fn adopted_train_reseals_remote_parks_for_the_owner_slot_successor_cas_435a() {
    use train_parks::{Park, TrainMail};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let (host, owner) = (Machine::new(), Machine::new());
    let mut train = crate::types::Task::new("cas-train".into(), "Train".into());
    train.task_type = crate::types::TaskType::Epic;
    train.epic_verification_owner = Some("owner".into());
    let generation = crate::factory_session_scope::train_owner_generation(&train).unwrap();
    let deliveries = [("cas-park-a", "worker-a", "a", "a".repeat(40)), ("cas-park-b", "worker-b", "b", "b".repeat(40))];
    let host_tasks = crate::store::open_task_store_local(&host.cas).unwrap();
    let owner_tasks = crate::store::open_task_store_local(&owner.cas).unwrap();
    for (machine, tasks) in [(&host, &host_tasks), (&owner, &owner_tasks)] {
        tasks.add(&train).unwrap();
        for (id, _, name, tip) in &deliveries {
            let mut task = crate::types::Task::new((*id).into(), "Remote park".into());
            task.status = crate::types::TaskStatus::AwaitingMerge;
            task.assignee = Some((*name).into());
            task.deliverables.parked_branch = Some(format!("factory/{name}"));
            task.deliverables.factory_branch_anchor = Some(tip.clone());
            task.deliverables.work_target = Some(crate::types::WorkTarget { repo_selector:format!("project:{REPO}"), target_branch:"main".into() });
            task.notes = format!("EVIDENCE_SYNC: {}", serde_json::json!({"machine_id":"prowl", "root":"/worker/evidence", "strict":false, "files":[]}));
            tasks.add(&task).unwrap();
            tasks.add_dependency(&crate::types::Dependency::new(task.id.clone(), train.id.clone(), crate::types::DependencyType::ParentChild)).unwrap();
        }
        crate::cloud::set_canonical_id_in_config_toml(&machine.cas, REPO).unwrap();
        crate::cloud::CloudConfig { endpoint:server.uri(), token:Some("test-token".into()), ..Default::default() }.save_to_cas_dir(&machine.cas).unwrap();
    }
    // Cloud registry after the restart: the original owner ended; its successor
    // holds the same account, machine, factory session and name.
    let now = chrono::Utc::now().to_rfc3339();
    let ended = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
    let supervisor_row = |id: &str, name: &str, status: &str, seen: &str| serde_json::json!({"id":id, "name":name,
        "agent_type":"primary", "status":status, "machine_id":"soundwave", "active_tasks":0, "user_id":"account",
        "last_heartbeat":seen, "metadata":{"role":"supervisor", "factory_session":"owner-session", "canonical_id":REPO}});
    let worker_row = |id: &str, name: &str| serde_json::json!({"id":id, "name":name, "agent_type":"worker", "status":"active",
        "machine_id":"prowl", "active_tasks":0, "user_id":"account", "last_heartbeat":now, "metadata":{"role":"worker",
        "factory_session":"owner-session", "canonical_id":REPO, "train":"cas-train", "train_owner":"owner", "train_owner_generation":generation}});
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"agents":[
            supervisor_row("owner", "owner", "shutdown", &ended), supervisor_row("owner-2", "owner", "active", &now),
            supervisor_row("intruder", "intruder", "active", &now), worker_row("worker-a", "a"), worker_row("worker-b", "b")]})))
        .mount(&server).await;
    let claim_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let active = claim_active.clone();
    let claim = serde_json::json!({"id":"claim", "task_id":crate::cloud::peer_claims::claim_key(REPO, "cas-park-b"),
        "agent_id":"worker-b", "status":"active", "expires_at":(chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339(),
        "renewed_at":now, "renewal_count":1, "epoch":1});
    Mock::given(method("GET")).and(path("/api/agents/locks"))
        .respond_with(move |_: &wiremock::Request| {
            let locks = if active.load(std::sync::atomic::Ordering::SeqCst) { vec![claim.clone()] } else { Vec::new() };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"status":"ok", "locks":locks}))
        }).mount(&server).await;
    let host_agents = open_agent_store(&host.cas).unwrap();
    for (id, worker, name, _) in &deliveries {
        host.register(worker, name, AgentRole::Worker, "owner-session");
        let mut agent = host_agents.get(worker).unwrap();
        agent.machine_id = Some("prowl".into()); agent.parent_id = Some("owner".into());
        agent.metadata.insert("train".into(), train.id.clone());
        agent.metadata.insert("train_owner".into(), "owner".into());
        agent.metadata.insert("train_owner_generation".into(), generation.clone());
        host_agents.update(&agent).unwrap();
        host_agents.try_claim(id, worker, 1800, None).unwrap();
        host_agents.release_lease_for_task(id, "parked fixture").unwrap();
    }
    owner.register("owner-2", "owner", AgentRole::Supervisor, "owner-session");
    let owner_agents = open_agent_store(&owner.cas).unwrap();
    let mut successor = owner_agents.get("owner-2").unwrap();
    successor.machine_id = Some("soundwave".into());
    owner_agents.update(&successor).unwrap();
    let mut metadata = FactoryTestHost::create_metadata("owner-session", 0, "owner", &["a".into(), "b".into()],
        Some(&train.id), Some(host._dir.path().to_str().unwrap()));
    metadata.worker_host = Some(crate::factory_session_scope::WorkerHost { train:train.id.clone(), owner:"owner".into(),
        generation:generation.clone(), name:"owner".into(), session:"owner-session".into(), machine:"soundwave".into(), predecessor:None });
    let metadata_file = cas_runtime::factory_session::metadata_path("owner-session");
    std::fs::create_dir_all(metadata_file.parent().unwrap()).unwrap();
    std::fs::write(metadata_file, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let publish = |task: &str, worker: &str| {
        let (root, task, worker) = (host.cas.clone(), host_tasks.get(task).unwrap(), host_agents.get(worker).unwrap());
        tokio::task::spawn_blocking(move || train_parks::publish_ready(&root, &task, &worker))
    };
    let reseal = || { let root = host.cas.clone(); tokio::task::spawn_blocking(move || train_parks::reseal_adopted(&root)) };
    let sealed_on_host = |id: &str| train_parks::parked(&host_tasks.get(id).unwrap()).unwrap();
    let sync = |id: &str| { owner_tasks.update(&host_tasks.get(id).unwrap()).unwrap(); };
    let history = |id: &str| host_agents.get_lease_history(id, None).unwrap().len();
    let host_db = rusqlite::Connection::open(host.cas.join("cas.db")).unwrap();
    let outbox = || {
        let mut rows = host_db.prepare("SELECT payload FROM peer_message_outbox ORDER BY id").unwrap();
        let sends = rows.query_map([], |row| row.get::<_, String>(0)).unwrap()
            .map(|payload| serde_json::from_str::<PeerSend>(&payload.unwrap()).unwrap())
            .map(|sent| (sent.sender_agent_id, sent.recipient_agent_id)).collect::<Vec<_>>();
        sends
    };
    let ready = |id: &str, park: &Park| {
        let mut mail = message(id, "owner-2", REPO, &format!("{}{}", train_parks::TAG,
            serde_json::to_string(&TrainMail::Ready { park:park.clone() }).unwrap()));
        mail.sender_agent_id = park.worker.clone(); mail.sender_name = park.name.clone();
        mail.sender_machine_id = Some("prowl".into()); mail.sender_session = Some("owner-session".into());
        let root = owner.cas.clone();
        tokio::task::spawn_blocking(move || deliver_train_mail(&root, "soundwave:owner-session", "owner-2", mail))
    };

    // Before the restart: A is sealed for the original owner and synced.
    assert!(publish("cas-park-a", "worker-a").await.unwrap().unwrap().is_some());
    let sealed = sealed_on_host("cas-park-a").unwrap();
    assert_eq!((sealed.owner.as_str(), sealed.generation.as_str()), ("owner", generation.as_str()));
    sync("cas-park-a");

    // An unrelated live supervisor taking the train is not the owner's restart.
    let mut taken = host_tasks.get("cas-train").unwrap();
    taken.epic_verification_owner = Some("intruder".into());
    host_tasks.update(&taken).unwrap();
    assert!(publish("cas-park-b", "worker-b").await.unwrap().is_err());
    let refused = reseal().await.unwrap();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(sealed_on_host("cas-park-a"), Some(sealed.clone()));

    // The owner's own restart adopts the train. The seal the original owner
    // received is stale, so the delivery is held: the reported G-113 failure.
    for tasks in [&host_tasks, &owner_tasks] {
        let mut adopted = tasks.get("cas-train").unwrap();
        adopted.epic_verification_owner = Some("owner-2".into());
        tasks.update(&adopted).unwrap();
    }
    let (stale, ack) = ready("stale-seal", &sealed).await.unwrap();
    assert_eq!((stale.delivered, stale.rejected), (0, 1), "{stale:?}");
    assert!(matches!(ack.as_slice(), [(_, PeerAckOutcome::Rejected)]));
    assert!(train_parks::require_admitted(&owner.cas, &owner_tasks.get("cas-park-a").unwrap()).unwrap_err().contains("G-113"));

    // Changed evidence is another delivery, never a re-seal.
    let parked_a = host_tasks.get("cas-park-a").unwrap();
    let mut changed = parked_a.clone();
    changed.notes.push_str(&format!("\nEVIDENCE_SYNC: {}", serde_json::json!({"machine_id":"prowl", "root":"/worker/changed", "strict":false, "files":[]})));
    host_tasks.update(&changed).unwrap();
    let refused = reseal().await.unwrap();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(sealed_on_host("cas-park-a"), Some(sealed.clone()));
    // Restore on a fresh row: a stale-clock write merges the changed notes back.
    let mut restored = host_tasks.get("cas-park-a").unwrap();
    restored.notes = parked_a.notes.clone();
    host_tasks.update(&restored).unwrap();
    assert_eq!(train_parks::evidence_key(&host_tasks.get("cas-park-a").unwrap()).unwrap(), sealed.evidence);

    // A failed outbox write (no close journal backs a re-seal) commits no seal,
    // so the next heartbeat retries it instead of skipping a silent seal.
    host_db.execute_batch("CREATE TRIGGER lost_ready BEFORE INSERT ON peer_message_outbox BEGIN SELECT RAISE(ABORT, 'injected'); END;").unwrap();
    let refused = reseal().await.unwrap();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(sealed_on_host("cas-park-a"), Some(sealed.clone()));
    host_db.execute_batch("DROP TRIGGER lost_ready;").unwrap();

    // The host re-seals A for the successor with only the owner binding changed,
    // and the close journal publishes B once; repeats add nothing.
    let leases = (history("cas-park-a"), history("cas-park-b"));
    let errors = reseal().await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let resealed = sealed_on_host("cas-park-a").unwrap();
    let successor_generation = crate::factory_session_scope::owner_generation("cas-train", "owner-2");
    assert_eq!((resealed.owner.as_str(), resealed.generation.as_str()), ("owner-2", successor_generation.as_str()));
    assert_eq!(Park { owner:"owner".into(), generation:generation.clone(), ..resealed.clone() }, sealed, "tip, evidence, epoch and cycle are unchanged");
    assert!(publish("cas-park-b", "worker-b").await.unwrap().unwrap().is_some());
    let journalled = sealed_on_host("cas-park-b").unwrap();
    assert_eq!((journalled.owner.as_str(), journalled.tip.as_str()), ("owner-2", deliveries[1].3.as_str()));
    let errors = reseal().await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(outbox(), [("worker-a", "owner"), ("worker-a", "owner-2"), ("worker-b", "owner-2")].map(|(from, to)| (from.to_string(), to.to_string())));
    assert_eq!((history("cas-park-a"), history("cas-park-b")), leases, "no lease churn");
    assert!(host_agents.get_lease("cas-park-a").unwrap().is_none() && host_agents.get_lease("cas-park-b").unwrap().is_none());
    assert_eq!(host_agents.list(None).unwrap().len(), 2, "no respawn");

    // The successor admits each delivery once through ordinary review.
    let (early, ack) = ready("before-sync", &resealed).await.unwrap();
    assert!(ack.is_empty() && early.errors.iter().any(|error| error.contains("TRAIN_PARK_RESEAL_PENDING")), "{early:?}");
    sync("cas-park-a");
    sync("cas-park-b");
    let (held, ack) = ready("claimed", &journalled).await.unwrap();
    assert!(ack.is_empty() && held.errors.iter().any(|error| error.contains("TRAIN_PARK_CLAIM_ACTIVE")), "{held:?}");
    claim_active.store(false, std::sync::atomic::Ordering::SeqCst);
    for (id, park) in [("ready-a", &resealed), ("ready-b", &journalled)] {
        let (report, _) = ready(id, park).await.unwrap();
        assert_eq!((report.delivered, report.errors.len()), (1, 0), "{report:?}");
        let task = owner_tasks.get(&park.task).unwrap();
        assert!(train_parks::admitted(&owner.cas, &task, &park.branch, &park.tip));
        train_parks::require_admitted(&owner.cas, &task).unwrap();
    }
    let (duplicate, _) = ready("ready-a-again", &resealed).await.unwrap();
    assert_eq!((duplicate.delivered, duplicate.duplicates), (0, 1));
    assert_eq!(owner.rows().len(), 2);
    let errors = reseal().await.unwrap();
    assert!(errors.is_empty() && outbox().len() == 3, "later heartbeats send nothing: {errors:?}");

    // Review results reach the worker: the successor requests changes on A.
    let mut changes = host_tasks.get("cas-park-a").unwrap();
    changes.status = crate::types::TaskStatus::Open;
    changes.deliverables.historical_factory_branch_anchors.push(resealed.tip.clone());
    changes.deliverables.factory_branch_anchor = None;
    changes.deliverables.parked_branch = None;
    host_tasks.update(&changes).unwrap();
    let (root, notice) = (owner.cas.clone(), host_tasks.get("cas-park-a").unwrap());
    let notification = tokio::task::spawn_blocking(move || crate::mcp::tools::core::task::lifecycle::supervisor_push::queue_request_changes_notice(
        &root, &notice, "repair fixture", "retain branch")).await.unwrap().unwrap();
    let payload: String = rusqlite::Connection::open(owner.cas.join("cas.db")).unwrap()
        .query_row("SELECT payload FROM peer_message_outbox WHERE id=?1", [notification], |row| row.get(0)).unwrap();
    let sent: PeerSend = serde_json::from_str(&payload).unwrap();
    assert_eq!((sent.sender_agent_id.as_str(), sent.recipient_agent_id.as_str()), ("owner-2", "worker-a"));
    let mut correction = message("correction", "worker-a", REPO, &sent.body);
    correction.sender_agent_id = "owner-2".into(); correction.sender_name = "owner".into();
    correction.sender_machine_id = Some("soundwave".into()); correction.sender_session = Some("owner-session".into());
    let root = host.cas.clone();
    let (corrected, _) = tokio::task::spawn_blocking(move || deliver_train_mail(&root, "prowl:owner-session", "worker-a", correction)).await.unwrap();
    assert_eq!(corrected.delivered, 1, "{corrected:?}");

    // cas-a142: the owner returns A and a worker of the owner's own host
    // redelivers it. The returned remote park must not hold that delivery,
    // but only this host's claim history proves where it was parked.
    cas_store::request_changes_for_parked_delivery(&owner.cas, "cas-park-a", "owner-2", "redeliver locally").unwrap();
    owner.register("local-worker", "local", AgentRole::Worker, "owner-session");
    let mut worker = owner_agents.get("local-worker").unwrap();
    worker.machine_id = Some(Agent::get_or_generate_machine_id());
    owner_agents.update(&worker).unwrap();
    let mut local = owner_tasks.get("cas-park-a").unwrap();
    assert!(resealed.cycle < local.deliverables.delivery_cycle);
    local.status = crate::types::TaskStatus::AwaitingMerge;
    local.assignee = Some("local".into());
    local.deliverables.parked_branch = Some("factory/local".into());
    local.deliverables.factory_branch_anchor = Some("c".repeat(40));
    local.notes.push_str(&format!("\n\n{}", crate::mcp::tools::core::task::audit::parked_note(chrono::Utc::now(), "MERGE REQUIRED")));
    let held = |task: &crate::types::Task| train_parks::require_admitted(&owner.cas, task).unwrap_err().contains("G-113");
    assert!(held(&local), "a synced CAS_PARK without a claim of this host");
    owner_agents.try_claim("cas-park-a", "local-worker", 1800, None).unwrap();
    assert!(held(&local), "an active claim is not a park");
    owner_tasks.update(&local).unwrap();
    owner_agents.release_lease_for_task("cas-park-a", "MERGE REQUIRED: parked awaiting_merge").unwrap();
    let local = owner_tasks.get("cas-park-a").unwrap();
    train_parks::require_admitted(&owner.cas, &local).unwrap();
    // Every remote delivery still needs its admitted park.
    let mut remote = local.clone();
    remote.assignee = Some("a".into());
    remote.deliverables.parked_branch = Some("factory/a".into());
    remote.deliverables.factory_branch_anchor = Some("d".repeat(40));
    assert!(held(&remote), "a remote redelivery without a TRAIN_PARK");
    let mut same_cycle = local.clone();
    let current = Park { cycle:local.deliverables.delivery_cycle, ..resealed.clone() };
    same_cycle.notes.push_str(&format!("\n{}{}", train_parks::NOTE, serde_json::to_string(&current).unwrap()));
    assert!(held(&same_cycle), "an unadmitted remote park of the current cycle");
    for field in ["machine", "train_owner", "name"] {
        let (mut foreign, mut task) = (worker.clone(), local.clone());
        match field {
            "machine" => foreign.machine_id = Some(format!("{}-peer", Agent::get_or_generate_machine_id())),
            "train_owner" => { foreign.metadata.insert(field.into(), "owner-2".into()); }
            _ => { foreign.name = "a".into(); task.assignee = Some("a".into()); }
        }
        owner_agents.update(&foreign).unwrap();
        assert!(held(&task), "{field}: not this host's own redelivery");
    }
    owner_agents.update(&worker).unwrap();
    train_parks::require_admitted(&owner.cas, &local).unwrap();
}

/// cas-cd0f review: a peer send whose Cloud attempt fails after its outbox row
/// is persisted still delivers (the daemon retries the row), so its request
/// receipt records the write and a late outcome never says "safe to resend".
/// A permanently refused row is abandoned and records nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persisted_peer_send_records_its_write_even_when_the_attempt_fails_cas_cd0f() {
    use crate::mcp::tools::service::mutation_receipt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (status, delivers) in [(503, true), (400, false)] {
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(status)).mount(&server).await;
        let machine = Machine::new();
        crate::cloud::set_canonical_id_in_config_toml(&machine.cas, REPO).unwrap();
        crate::cloud::CloudConfig { endpoint: server.uri(), token: Some("test-token".into()), ..Default::default() }
            .save_to_cas_dir(&machine.cas).unwrap();
        machine.register("sender", "sender", AgentRole::Supervisor, "factory-a");
        let receipt = mutation_receipt::Receipt::new("coordination", "message", None);
        let root = machine.cas.clone();
        let sent = mutation_receipt::scope(receipt.clone(), async move {
            mutation_receipt::spawn_blocking(move || send_raw(&root, "sender", "peer", "body", None, None, "peer@box")).await.unwrap()
        }).await;
        assert!(sent.is_err(), "the Cloud attempt fails with {status}");
        assert_eq!(receipt.commit.get().is_some(), delivers, "status {status}");
    }
}
