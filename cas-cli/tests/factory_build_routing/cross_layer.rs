    #[tokio::test(flavor = "multi_thread")]
    async fn receiver_that_cannot_staff_refuses_and_sender_staffs_the_routed_recipe_locally() {
        use crate::cloud::peer_mailbox::{PeerAckOutcome, PeerSend, PeerScope, ClaimedPeerMessage, build_routes};
        for (case, other_queued) in [
            ("start_gate", false), ("unsynced", true), ("unsynced", false), ("spawn_refused", false), ("provision_failed", false),
        ] {
            let server = MockServer::start().await;
            let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
            env.set("CAS_FACTORY_BUILD_GUARD", "off");
            let project = env.home().join("sender");
            std::fs::create_dir_all(&project).unwrap();
            let (root, mut sender) = failed_route_fixture(&server, &project).await;
            sender.machine_id = Some("sender-machine".into());
            let ask = accept_route(&server, &root, &sender, "original-42950a15", sonnet_high()).await;

            let receiver_project = env.home().join("receiver");
            std::fs::create_dir_all(&receiver_project).unwrap();
            let receiver_root = crate::store::init_cas_dir(&receiver_project).unwrap();
            let mut receiver = cas_types::Agent::new("best".into(), "best".into());
            receiver.role = cas_types::AgentRole::Supervisor;
            crate::store::open_agent_store(&receiver_root).unwrap().register(&receiver).unwrap();
            let claimed = |body: String, sender: &str, in_reply_to: Option<&str>| ClaimedPeerMessage {
                id: "original-42950a15".into(), project_id: REPO.into(), recipient_agent_id: String::new(),
                sender_agent_id: sender.into(), sender_name: sender.into(), sender_machine_id: None, sender_session: None,
                body, summary: None, in_reply_to: in_reply_to.map(Into::into), created_at: Utc::now().to_rfc3339(),
                attempts: 0, sender_label: None, sender_user: None, sender_own: None, scope: PeerScope::Project,
            };
            if !matches!(case, "unsynced" | "start_gate") {
                // The receiver holds the task, but staffing it fails here.
                let task = crate::store::open_task_store(&root).unwrap().get("cas-retry").unwrap();
                crate::store::open_task_store(&receiver_root).unwrap().add(&task).unwrap();
                crate::store::open_prompt_queue_store(&receiver_root).unwrap().enqueue_idempotent(
                    "peer:local-sup@sender-machine", "best",
                    &crate::cloud::peer_mailbox::render_prompt(&claimed(ask.body.clone(), &sender.id, None)),
                    Some("receiver-factory"), None, None, "peer:original-42950a15",
                    Some(&cas_store::QueueOrigin::Daemon),
                ).unwrap();
            }
            if case == "provision_failed" {
                // The daemon accepted the spawn, then provisioning failed.
                let request = crate::store::open_spawn_queue_store(&receiver_root).unwrap()
                    .enqueue_spawn(1, &[], true, None, Some("receiver-factory"), Some("cas-retry")).unwrap();
                crate::ui::factory::daemon::runtime::queue_and_events::report_provision_failure(
                    &receiver_root, "receiver-factory", "best", Some(request), "quiet-otter-7", None, "worktree base missing",
                );
            } else if case == "spawn_refused" {
                // The spawn itself fails on the routed recipe.
                let core = crate::mcp::CasCore::with_daemon(receiver_root.clone(), None, None);
                #[cfg(feature = "mcp-proxy")]
                let service = crate::mcp::CasService::new(core, None);
                #[cfg(not(feature = "mcp-proxy"))]
                let service = crate::mcp::CasService::new(core);
                let request = serde_json::json!({"action":"spawn_workers", "task_id":"cas-retry", "model":"claude-opus-4-8"});
                let error = service.factory_spawn_workers_in(
                    &crate::ops::fleet::FleetContext::operator("receiver-factory"),
                    serde_json::from_value(request).unwrap(),
                ).await.unwrap_err();
                assert_eq!(error.data.unwrap()["code"], RecipeMismatch::CODE);
            } else {
                // The receiver has not synced the task: it refuses at ingest.
                let outcome = build_routes::ingest(&receiver_root, "receiver", &receiver, &claimed(ask.body.clone(), &sender.id, None)).unwrap();
                assert_eq!(outcome, Some(PeerAckOutcome::Rejected));
            }
            let refusal: String = rusqlite::Connection::open(receiver_root.join("cas.db")).unwrap()
                .query_row("SELECT payload FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
            let refusal: PeerSend = serde_json::from_str(&refusal).unwrap();
            assert_eq!(
                (refusal.recipient_agent_id.as_str(), refusal.in_reply_to.as_deref()),
                (sender.id.as_str(), Some("original-42950a15")),
                "{case}",
            );

            // A refusal from anyone but the routed peer is ignored.
            let ingest = |from: &str| build_routes::ingest(
                &root, "local", &sender, &claimed(refusal.body.clone(), from, refusal.in_reply_to.as_deref())).unwrap();
            assert_eq!(ingest("impostor"), Some(PeerAckOutcome::Delivered));
            assert_eq!(spawn_session(&root, "cas-retry"), None);
            assert!(crate::cloud::peer_mailbox::build_route_ownership(&root, &ask.dedupe_key).unwrap().is_some());
            // One local reservation leaves room for exactly one more worker unless
            // another project's queue has already reserved the last machine slot.
            let user = env.home().join(".cas");
            std::fs::create_dir_all(&user).unwrap();
            std::fs::write(user.join("config.toml"), "[factory]\nmax_workers = 2\n").unwrap();
            crate::store::open_spawn_queue_store(&root).unwrap()
                .enqueue_spawn(1, &[], true, None, Some("local"), Some("cas-local")).unwrap();
            if other_queued {
                use crate::ui::factory::{SessionManager, create_metadata};
                let other = env.home().join("other");
                std::fs::create_dir_all(&other).unwrap();
                let other_root = crate::store::init_cas_dir(&other).unwrap();
                SessionManager::new().save_metadata(&create_metadata(
                    "other", 0, "supervisor", &[], None, other.to_str(), None,
                )).unwrap();
                crate::store::open_spawn_queue_store(&other_root).unwrap()
                    .enqueue_spawn(1, &[], true, None, Some("other"), None).unwrap();
                assert_eq!(live_workers(&root).unwrap().total(), 2);
            }
            if case == "start_gate" {
                let tasks = crate::store::open_task_store(&root).unwrap();
                tasks.add(&cas_types::Task::new("cas-before".into(), "Start prerequisite".into())).unwrap();
                tasks.add_dependency(&cas_types::Dependency::new("cas-retry".into(), "cas-before".into(),
                    cas_types::DependencyType::RequiresStart)).unwrap();
                assert_eq!(tasks.get("cas-retry").unwrap().status, cas_types::TaskStatus::Open);
            }
            // The sender settles the routed peer's refusal mechanically, with
            // the routed recipe rather than the session default.
            assert_eq!(ingest("best"), Some(PeerAckOutcome::Delivered));
            assert!(crate::cloud::peer_mailbox::build_route_ownership(&root, &ask.dedupe_key).unwrap().is_none());
            if other_queued || case == "start_gate" {
                assert_eq!(spawn_session(&root, "cas-retry"), None);
                continue;
            }
            assert_eq!(spawn_session(&root, "cas-retry").as_deref(), Some("local"));
            let spec: String = rusqlite::Connection::open(root.join("cas.db")).unwrap()
                .query_row("SELECT worker_spec FROM spawn_queue WHERE task_id='cas-retry'", [], |row| row.get(0)).unwrap();
            let spec: cas_mux::WorkerSpec = serde_json::from_str(&spec).unwrap();
            assert_eq!((spec.model.as_deref(), spec.effort), (Some("claude-sonnet-5-5"), Some(cas_mux::Effort::High)));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_d1fe_only_spawn_routes_and_receiver_preserves_spawn_recipe_gh_2419() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        if std::env::var_os("ROUTED_RECIPE_CHILD").is_none() {
            let bin = tempfile::tempdir().unwrap();
            let claude = bin.path().join("claude");
            std::fs::write(&claude, "#!/bin/sh\nprintf '%s\\n' '{\"loggedIn\":true}'\n").unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
            let paths = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
            let name = "workflow_app_tests::factory_build_routing::cas_d1fe_only_spawn_routes_and_receiver_preserves_spawn_recipe_gh_2419";
            let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env("PATH", paths).env("ROUTED_RECIPE_CHILD", "1").output().unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr));
            crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), name);
            return;
        }
        use crate::mcp::tools::{TaskCreateRequest, TaskUpdateRequest};
        use crate::mcp::{CasCore, CasService};
        use cas_mcp::FactoryRequest;
        use rmcp::handler::server::wrapper::Parameters;
        use rmcp::model::ErrorCode;
        let server = MockServer::start().await;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
        env.set("CAS_FACTORY_BUILD_GUARD", "on");
        env.set("CAS_FACTORY_MODE", "1");
        let repo = env.home().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--initial-branch=main"]);
        git(&["config", "user.name", "Routing fixture"]);
        git(&["config", "user.email", "routing@example.test"]);
        std::fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        git(&["add", "tracked.txt"]);
        git(&["commit", "-m", "base"]);
        git(&["branch", "factory/idle"]);
        std::fs::write(repo.join("tracked.txt"), "new main\n").unwrap();
        git(&["commit", "-am", "advance target"]);
        git(&["checkout", "factory/idle"]);
        let root = crate::store::init_cas_dir(&repo).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
        let mut config = crate::config::Config::load(&root).unwrap();
        config.set("factory.max_concurrent_builders", "1").unwrap();
        config.set("factory.stale_threshold_commits", "1").unwrap();
        config.save(&root).unwrap();
        let slots = root.join("worker-check-slots");
        std::fs::create_dir_all(&slots).unwrap();
        let occupied = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(slots.join("slot-0.lock"))
            .unwrap();
        fs2::FileExt::lock_exclusive(&occupied).unwrap();
        crate::cloud::CloudConfig {
            endpoint: server.uri(),
            token: Some("synthetic-test-token".into()),
            ..Default::default()
        }
        .save_to_cas_dir(&root)
        .unwrap();
        let linux = peer_on_platform("best", 3, 4.0, 0, Some("linux"));
        let unknown = peer("unknown", 2, 3.0, 0);
        let mac_available = Arc::new(AtomicBool::new(false));
        let directory_has_mac = mac_available.clone();
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(move |_: &wiremock::Request| {
                let mut peers = vec![linux.clone(), unknown.clone()];
                if directory_has_mac.load(Ordering::Relaxed) {
                    peers.push(peer_on_platform("mac", 1, 6.0, 0, Some("macos")));
                }
                ResponseTemplate::new(200).set_body_json(directory(peers))
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/peer-messages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"id":"route-receipt", "status":"queued"})),
            )
            .mount(&server)
            .await;
        let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
        sender.role = cas_types::AgentRole::Supervisor;
        sender.factory_session = Some("local-factory".into());
        sender.machine_id = Some("sender-machine".into());
        let mut worker = cas_types::Agent::new("idle-worker".into(), "idle".into());
        worker.role = cas_types::AgentRole::Worker;
        worker.status = cas_types::AgentStatus::Idle;
        worker.factory_session = sender.factory_session.clone();
        worker
            .metadata
            .insert("clone_path".into(), repo.to_string_lossy().into_owned());
        let agents = crate::store::open_agent_store(&root).unwrap();
        agents.register(&sender).unwrap();
        agents.register(&worker).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing(sender.id.clone());
        let tasks = core.open_task_store().unwrap();
        for action in ["update", "create", "mac-unavailable", "wrong-local", "mac-peer", "spawn"] {
            mac_available.store(action == "mac-peer", Ordering::Relaxed);
            // On macOS a busy builder alone still leaves a local implementation slot.
            let _host = (action == "mac-unavailable").then(|| {
                std::fs::write(root.join("loadavg"), "1000000").unwrap();
                crate::factory_build_guard::host_fixture::HostFixture::new(&root, &root)
            });
            let id = format!("cas-{action}");
            let title = match action {
                "mac-unavailable" | "mac-peer" => "macOS: peer mailbox test fails (/var vs /private/var)".to_string(),
                "wrong-local" if cfg!(target_os = "macos") => "Linux-only: worker spawn".to_string(),
                "wrong-local" => "macOS-only: worker spawn".to_string(),
                _ => format!("Overflow {action}"),
            };
            if action != "create" {
                let mut task = cas_types::Task::new(id.clone(), title.clone());
                task.risk = vec![cas_types::TaskRisk::Platform];
                task.deliverables.work_target = Some(cas_types::WorkTarget {
                    repo_selector: format!("project:{REPO}"),
                    target_branch: "main".into(),
                });
                tasks.add(&task).unwrap();
                synced(&root, &id);
            }
            let result = match action {
                "update" => {
                    let req: TaskUpdateRequest =
                        serde_json::from_value(serde_json::json!({"id":id, "assignee":"idle"}))
                            .unwrap();
                    core.cas_task_update(Parameters(req)).await
                }
                "create" => {
                    // Public create has no explicit target; use a current
                    // checkout. The update row exercises the stale idle
                    // worker with its declared main target unchanged.
                    git(&["checkout", "main"]);
                    let req: TaskCreateRequest = serde_json::from_value(serde_json::json!({"title":"Overflow create", "assignee":"idle", "risk":"none"})).unwrap();
                    core.cas_task_create(Parameters(req)).await
                }
                _ => {
                    #[cfg(feature = "mcp-proxy")]
                    let service = CasService::new(core.clone(), None);
                    #[cfg(not(feature = "mcp-proxy"))]
                    let service = CasService::new(core.clone());
                    let ctx = crate::ops::fleet::FleetContext {
                        factory_session: sender.factory_session.clone(),
                        owned_workers: None,
                        supervisor_authorized: true,
                        requester_from_env: true,
                    };
                    let req: FactoryRequest = serde_json::from_value(
                        serde_json::json!({"action":"spawn_workers", "task_id":id,
                            "force":action == "wrong-local",
                            "cli":"claude", "model":"claude-sonnet-5-5", "effort":"high"}),
                    )
                    .unwrap();
                    service.factory_spawn_workers_in(&ctx, req).await
                }
            };
            if matches!(action, "mac-unavailable" | "wrong-local") {
                assert_eq!(result.unwrap_err().code, ErrorCode::INVALID_REQUEST, "{action}");
                let refused = tasks.get(&id).unwrap();
                assert!(refused.assignee.is_none() && !has_route(&refused), "{action}");
                tasks.delete(&id).unwrap();
                continue;
            }
            if action == "mac-peer" {
                result.unwrap();
                assert!(tasks.get(&id).unwrap().assignee.is_none());
                tasks.delete(&id).unwrap();
                continue;
            }
            result.unwrap();
            let routed = tasks
                .list(None)
                .unwrap()
                .into_iter()
                .find(|task| task.title == title)
                .unwrap();
            assert_eq!(
                routed.assignee.as_deref(),
                if action == "spawn" {
                    None
                } else {
                    Some("idle")
                },
                "{action}"
            );
            assert_eq!(has_route(&routed), action == "spawn");
            if action == "spawn" {
                let plan = routed.notes.lines().find_map(|line| {
                    serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
                }).unwrap();
                assert_eq!(plan.recipe, sonnet_high());
                env.set("CAS_FACTORY_BUILD_GUARD", "off");
                let receiver_repo = env.home().join("receiver");
                std::fs::create_dir_all(&receiver_repo).unwrap();
                let receiver_root = crate::store::init_cas_dir(&receiver_repo).unwrap();
                let mut config = crate::config::Config::load(&receiver_root).unwrap();
                config.set("llm.worker.harness", "claude").unwrap();
                config.set("llm.worker.model", "claude-opus-4-8").unwrap();
                config.save(&receiver_root).unwrap();
                crate::store::open_task_store(&receiver_root).unwrap().add(&routed).unwrap();
                let receiver = CasCore::with_daemon(receiver_root.clone(), None, None);
                #[cfg(feature = "mcp-proxy")]
                let service = CasService::new(receiver, None);
                #[cfg(not(feature = "mcp-proxy"))]
                let service = CasService::new(receiver);
                let ctx = crate::ops::fleet::FleetContext::operator("receiver-factory");
                let queue = crate::store::open_spawn_queue_store(&receiver_root).unwrap();
                for overrides in [serde_json::json!({"model":"claude-opus-4-8"}),
                    serde_json::json!({"workers":r#"[{"effort":"low"}]"#})] {
                    let mut request = serde_json::json!({"action":"spawn_workers", "task_id":id});
                    request.as_object_mut().unwrap().extend(overrides.as_object().unwrap().clone());
                    let error = service.factory_spawn_workers_in(&ctx,
                        serde_json::from_value(request).unwrap()).await.unwrap_err();
                    assert_eq!(error.data.unwrap()["code"], RecipeMismatch::CODE);
                    assert_eq!(queue.pending_count().unwrap(), 0);
                }
                service.factory_spawn_workers_in(&ctx, serde_json::from_value(
                    serde_json::json!({"action":"spawn_workers", "task_id":id})).unwrap()).await.unwrap();
                let rows = queue.peek(10).unwrap();
                assert_eq!(rows.len(), 1);
                let spec: cas_mux::WorkerSpec = serde_json::from_str(
                    rows[0].worker_spec.as_deref().unwrap()).unwrap();
                assert_eq!(spec.cli, cas_mux::SupervisorCli::Claude);
                assert_eq!(spec.model.as_deref(), Some("claude-sonnet-5-5"));
                assert_eq!(spec.effort, Some(cas_mux::Effort::High));
                assert_eq!(rows[0].task_id.as_deref(), Some(id.as_str()));
            }
            tasks.delete(&routed.id).unwrap();
        }
        assert_eq!(
            crate::store::open_spawn_queue_store(&root)
                .unwrap()
                .pending_count()
                .unwrap(),
            0
        );
        let sends = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages")
            .map(|r| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["recipient_agent_id"].clone())
            .collect::<Vec<_>>();
        assert_eq!(sends, ["mac", "best"]);
    }
