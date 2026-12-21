use super::*;

fn parked_candidate(repo: &Path, source: &str, target: &str) -> Candidate {
    let source_sha = run(repo, &["rev-parse", source]);
    let tree = run(repo, &["merge-tree", "--write-tree", target, source])
        .lines().next().unwrap().to_string();
    Candidate {
        cas_root: repo.to_path_buf(), task_id: source.into(), repository: repo.to_path_buf(),
        source_branch: source.into(), source_sha, target_branch: "main".into(),
        target_sha: target.into(), tree, context_digest: String::new(),
        proof: RepositoryProofBoundary {
            peer_premerge: None, repository_root: String::new(), worktree_root: String::new(),
            head_commit: String::new(), state_digest: String::new(), target_branch: None,
            anchor_commits: Vec::new(),
        },
        inherited_supervisor_call: None,
        preparation_ms: 0,
    }
}

#[test]
fn expired_dead_claim_merge_retry_preserves_candidate_cas_de6d() {
    for case in ["dead", "timedout-dead", "timedout-unclaimed", "timedout-retired-owner", "live", "unreadable", "mismatch", "shutdown", "unknown", "foreign", "unexpired", "other-owner", "stale-heartbeat", "question-sibling"] {
        let mut env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "epic/train"]);
        run(repo, &["config", "user.useConfigOnly", "true"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        env.set("CAS_AGENT_ROLE", "supervisor");
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='dead-claim-fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\n").unwrap();
        commit_file(repo, "src/lib.rs", "base\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/worker"]);
        let source = commit_file(repo, "src/lib.rs", "delivery\n", "delivery");
        run(repo, &["checkout", "-q", "epic/train"]);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        if case == "question-sibling" { owner.factory_session = Some("ready-session".into()); }
        let agents = core.open_agent_store().unwrap();
        agents.register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut task = Task::new("cas-de6d-retry".into(), "Expired verifier retry".into());
        task.depth = cas_types::TaskDepth::Deep;
        task.assignee = Some("worker".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.factory_branch_anchor = Some(source);
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:dead-claim-fixture".into(), target_branch: "epic/train".into(),
        });
        core.open_task_store().unwrap().add(&task).unwrap();
        let first = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train");
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("candidate did not dispatch: {first:?}"));
        let mut child = cas_types::Agent::new_sub_agent("old-child".into(), "task-verifier".into(), owner.id.clone());
        child.machine_id = owner.machine_id.clone();
        // Reap a real subprocess before retry: no sleep or invented dead PID.
        let mut process = crate::bounded_process::Command::new("true").spawn().unwrap();
        child.pid = Some(process.id());
        process.wait().unwrap();
        if matches!(case, "live" | "unreadable" | "mismatch" | "shutdown" | "stale-heartbeat" | "question-sibling") {
            child.pid = Some(std::process::id());
            crate::mcp::daemon::stamp_pid_fingerprint(&mut child, std::process::id());
            if case == "mismatch" { child.pid_starttime = Some(child.pid_starttime.expect("readable fixture fingerprint") + 1); }
        }
        if case == "unknown" { child.pid = None; }
        if case == "foreign" { child.machine_id = Some("peer-machine".into()); }
        // GH #2492: an expired hold that never bound a verifier is the
        // state a close retry leaves behind; it has no capability to bind.
        let old_capability = (!matches!(case, "timedout-unclaimed" | "timedout-retired-owner")).then(|| cas_store::issue_and_bind_server_verifier_handoff(
            &root, &task.id, &dispatch.id, "old-attempt", &child,
        ).unwrap());
        if case == "stale-heartbeat" {
            let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            assert_eq!(before.state, cas_types::VerificationDispatchState::Claimed);
            let observed_owner = agents.get(&owner.id).unwrap();
            let observed_child = agents.get(&child.id).unwrap();
            agents.heartbeat(&child.id).unwrap();
            assert!(agents.get(&child.id).unwrap().last_heartbeat > observed_child.last_heartbeat);
            let fenced = cas_store::recover_expired_dead_verifier_dispatch(
                &root, &dispatch.id, &observed_owner, Some(&observed_child),
                before.deadline_at + chrono::Duration::seconds(1),
            ).unwrap();
            assert_eq!(serde_json::to_value(fenced).unwrap(), serde_json::to_value(before).unwrap(), "{case}");
            continue;
        }
        if case == "question-sibling" {
            // GH #2405: the verifier asked its question and exited, so the
            // expired claim holds a supervisor_call, not a verdict.
            let asker = CasCore::with_daemon(root.clone(), None, None);
            asker.bind_agent_identity(child.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            let request = serde_json::from_value(serde_json::json!({
                "task_id": task.id, "dispatch_id": dispatch.id,
                "status": "supervisor_call", "summary": "Is the deferred journey acceptable?",
            })).unwrap();
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
                .block_on(asker.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
        }
        if matches!(case, "shutdown" | "question-sibling") {
            child.status = cas_types::AgentStatus::Shutdown;
            agents.update(&child).unwrap();
        }
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        if case != "unexpired" {
            conn.execute("UPDATE verification_dispatches SET deadline_at=?2 WHERE id=?1",
                rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()]).unwrap();
        }
        if matches!(case, "timedout-dead" | "timedout-unclaimed" | "timedout-retired-owner") {
            cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
        }
        let mut expected_owner = owner.id.clone();
        let retry_core = if case == "other-owner" {
            let peer = cas_types::Agent::new_with_role("peer-owner".into(), "peer".into(), cas_types::AgentRole::Supervisor);
            agents.register(&peer).unwrap();
            let retry = CasCore::with_daemon(root.clone(), None, None);
            retry.bind_agent_identity(peer.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            retry
        } else if case == "question-sibling" {
            // The retry arrives on another live identity of the owner's session.
            // A distinct name: registering a same-named supervisor retires its predecessor.
            let mut sibling = cas_types::Agent::new_with_role("sibling-owner".into(), "sibling".into(), cas_types::AgentRole::Supervisor);
            sibling.machine_id = owner.machine_id.clone();
            sibling.factory_session = owner.factory_session.clone();
            agents.register(&sibling).unwrap();
            let retry = CasCore::with_daemon(root.clone(), None, None);
            retry.bind_agent_identity(sibling.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            retry
        } else if case == "timedout-retired-owner" {
            // GH #2363: the owner's session ended and a claimed local
            // successor retries; the retry adopts the expired hold.
            agents.unregister(&owner.id).unwrap();
            let mut next = cas_types::Agent::new_with_role("successor".into(), "successor".into(), cas_types::AgentRole::Supervisor);
            next.machine_id = owner.machine_id.clone();
            next.factory_session = Some("successor-session".into());
            agents.register(&next).unwrap();
            cas_store::SqliteAgentStore::open(&root).unwrap().claim_supervisor_handoffs(&next).unwrap();
            expected_owner = next.id.clone();
            let retry = CasCore::with_daemon(root.clone(), None, None);
            retry.bind_agent_identity(next.id, crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            retry
        } else { core.clone() };
        let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        if matches!(case, "dead" | "timedout-dead") {
            // A death observation cannot authorize a different registration
            // or a child whose typed/legacy process fingerprint changed.
            let mut stale_owner = owner.clone();
            stale_owner.registered_at -= chrono::Duration::seconds(1);
            let mut stale_child = child.clone();
            stale_child.pid_starttime = Some(123);
            let mut stale_legacy = child.clone();
            stale_legacy.metadata.insert("pid_starttime".into(), "456".into());
            for (observed_owner, observed_child) in [(&stale_owner, &child), (&owner, &stale_child), (&owner, &stale_legacy)] {
                let fenced = cas_store::recover_expired_dead_verifier_dispatch(&root, &dispatch.id,
                    observed_owner, Some(observed_child), chrono::Utc::now()).unwrap();
                assert_eq!(serde_json::to_value(fenced).unwrap(), serde_json::to_value(&before).unwrap());
            }
        }
        if case == "unreadable" {
            // Keep the consumer/store real; inject only a failed OS read
            // while its PID existence probe still observes the live process.
            let observed = automatic::recover_expired_claim_with_probes(&retry_core, &before,
                crate::mcp::daemon::pid_alive, |_| None).unwrap();
            assert_eq!(observed.state, before.state, "unreadable fingerprint must retain the live claim");
        }
        let held = retry_core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train");
        assert!(held.is_err(), "retry must still await an independent verdict");
        let current = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_eq!(current.id, dispatch.id, "{case}");
        assert_eq!(current.owner_agent_id, expected_owner, "{case}");
        assert_eq!(current.repository, dispatch.repository);
        assert_eq!(current.requested_at, dispatch.requested_at);
        assert_eq!(current.receipt_id, dispatch.receipt_id);
        assert_eq!(
            cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().map(|verdict| verdict.status),
            (case == "question-sibling").then_some(VerificationStatus::SupervisorCall), "{case}",
        );
        let recover = matches!(case, "dead" | "timedout-dead" | "timedout-unclaimed" | "timedout-retired-owner" | "mismatch" | "shutdown" | "question-sibling");
        let audit_code = if case == "timedout-retired-owner" { "verification_owner_adopted" } else { "expired_verifier_claim_recovered" };
        let audits: i64 = conn.query_row(
            "SELECT COUNT(*) FROM events WHERE json_extract(metadata,'$.code')=?2 AND json_extract(metadata,'$.dispatch_id')=?1",
            rusqlite::params![dispatch.id, audit_code], |row| row.get(0),
        ).unwrap();
        assert_eq!(audits, i64::from(recover), "{case}");
        if !recover {
            assert_eq!(serde_json::to_value(&current).unwrap(), serde_json::to_value(&before).unwrap(), "{case}");
            continue;
        }
        assert_eq!(current.state, cas_types::VerificationDispatchState::Pending, "{case}: {held:?}");
        assert!(current.deadline_at > chrono::Utc::now());
        assert!(current.verifier_agent_id.is_none() && current.capability_id.is_none());
        if let Some(old_capability) = &old_capability {
            let consumed: (Option<String>, String) = conn.query_row(
                "SELECT c.consumed_at,h.state FROM verification_capabilities c JOIN verification_handoffs h ON h.capability_id=c.id WHERE c.id=?1",
                [&old_capability.id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert!(consumed.0.is_some());
            assert_eq!(consumed.1, "consumed");
        }
        let replacement = cas_types::Agent::new_sub_agent("replacement".into(), "task-verifier".into(), current.owner_agent_id.clone());
        let new_capability = cas_store::issue_and_bind_server_verifier_handoff(&root, &task.id, &dispatch.id, "replacement-attempt", &replacement).unwrap();
        if let Some(old_capability) = &old_capability {
            assert_ne!(old_capability.id, new_capability.id);
            assert!(cas_store::resolve_verification_dispatch_with_conn(&conn, &dispatch.id, &child.id, Some(&old_capability.id), false).is_err());
        }
        retry_core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap_err();
        assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().verifier_agent_id.as_deref(), Some(replacement.id.as_str()));
    }
}

struct ProductionDelivery {
    _env: TestEnvGuard,
    dir: tempfile::TempDir,
    root: PathBuf,
    core: CasCore,
    task: Task,
    owner: cas_types::Agent,
}

fn production_delivery(file: &str) -> ProductionDelivery {
    let mut env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let base = commit_file(repo, ".gitignore", ".cas/\n", "base");
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    // The per-delivery walk under test; `qa.visual_gate=release` (the default) moves it to the release walk.
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='carry-production'\n[verification]\nenabled=true\n[qa]\nvisual_gate='delivery'\n").unwrap();
    let branch = "factory/worker";
    let checkout = root.join("worktrees/worker");
    run(repo, &["worktree", "add", "-qb", branch, checkout.to_str().unwrap(), "main"]);
    let source = commit_file(&checkout, file, "<h1>Delivery</h1>\n", "delivery");
    let core = CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    let owner = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    agents.register(&owner).unwrap();
    core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
    let mut worker = cas_types::Agent::new_with_role("worker".into(), "worker".into(), cas_types::AgentRole::Worker);
    worker.metadata.insert("clone_path".into(), checkout.to_string_lossy().into_owned());
    agents.register(&worker).unwrap();
    let mut task = Task::new("cas-cafe".into(), "Rendered delivery".into());
    task.origin_project = Some("carry-production".into());
    task.depth = cas_types::TaskDepth::Deep;
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some(worker.name);
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    let target = cas_types::WorkTarget { repo_selector: "project:carry-production".into(), target_branch: "main".into() };
    task.deliverables.work_target = Some(target.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: target, assignee: "worker".into(), branch: branch.into(), base_sha: base.clone(),
    });
    task.deliverables.record_park(Some(branch), Some(&source), Some("worker"));
    core.open_task_store().unwrap().add(&task).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &task.id, &source).unwrap();
    ProductionDelivery { _env: env, dir, root, core, task, owner }
}

#[tokio::test]
async fn carried_review_uses_the_live_production_qa_candidate() {
    let ProductionDelivery { _env, dir, root, core, task, owner } = production_delivery("index.html");
    let repo = dir.path();
    let branch = "factory/worker";
    let held = core.prepare_premerge_verification(&task, repo, branch, "main").unwrap_err();
    let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
        .unwrap_or_else(|| panic!("verification was not dispatched: {held:?}"));
    let initial = candidate_for_dispatch(&root, &dispatch).unwrap().unwrap();
    let batch_qa_at = |refusal: &str| -> Option<String> {
        let mut fields = refusal.split_ascii_whitespace();
        (fields.next() == Some("PRODUCTION_BATCH_QA_REQUIRED"))
            .then(|| fields.next()?.strip_prefix("candidate_sha=").map(str::to_owned)).flatten()
    };
    // GH #2837: the hold names the batch QA the approved merge will need.
    let forecast = held.data.as_ref().and_then(|data| data["production_batch_qa"].as_str());
    assert_eq!(forecast.and_then(batch_qa_at).as_deref(), Some(initial.proof.head_commit.as_str()), "{held:?}");
    rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
        "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
        rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
    ).unwrap();
    cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "task_id": task.id, "dispatch_id": dispatch.id, "status": "approved",
        "summary": "Reviewed the exact candidate", "issues": "[]",
    })).unwrap();
    let approved = core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
    assert_ne!(approved.is_error, Some(true), "{approved:?}");
    run(repo, &["commit", "--allow-empty", "-qm", "advance production"]);
    let moved = run(repo, &["rev-parse", "main"]);
    let fresh = core.build_verification_candidate_for_batch(&task, repo, branch, "main").unwrap();
    assert_ne!(fresh.proof.head_commit, initial.proof.head_commit);
    assert_eq!(fresh.target_sha, moved);
    let refused = core.worktree_merge(branch, false, Some(&task.id), true, Some(false), false, None).await.unwrap_err();
    assert_eq!(batch_qa_at(&*refused.message).as_deref(), Some(fresh.proof.head_commit.as_str()), "{refused:?}");
    // GH #2837: the merge an approval continues reports every refusal to
    // the supervisor as a merge_outcome, as a manual merge does.
    let refusals = || -> Vec<String> {
        crate::store::open_supervisor_queue_store(&root).unwrap().list_pending(&owner.id).unwrap().iter()
            .map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
            .filter(|notice| notice["kind"] == "merge_outcome")
            .filter_map(|notice| notice["context"]["refusal"].as_str().map(str::to_owned)).collect()
    };
    let dispatch = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    automatic::approved(&core, &dispatch).await.unwrap();
    let reported = refusals();
    assert_eq!(reported.iter().map(String::as_str).map(batch_qa_at).collect::<Vec<_>>(),
        [Some(fresh.proof.head_commit.clone())], "{reported:?}");
    std::fs::create_dir_all(root.join("operator")).unwrap();
    std::fs::write(root.join("operator/project-hold.json"), serde_json::json!({
        "active": {"reason": "Review the plan", "operator": "operator-fixture", "set_at": "2026-11-03T14:00:00Z"},
        "history": []
    }).to_string()).unwrap();
    automatic::approved(&core, &dispatch).await.unwrap();
    let reported = refusals();
    assert!(reported.iter().any(|refusal| crate::gates::codes_in(refusal).contains(&"G-92")), "{reported:?}");
    // qa.visual_gate=release: the same approved rendered delivery merges with no walk.
    std::fs::remove_file(root.join("operator/project-hold.json")).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='carry-production'\n[verification]\nenabled=true\n").unwrap();
    let merged = core.worktree_merge(branch, false, Some(&task.id), true, Some(false), false, None).await;
    assert!(matches!(&merged, Ok(result) if result.is_error != Some(true)), "{merged:?}");
}

#[test]
fn finished_candidate_forecasts_the_production_walk_its_merge_will_need_cas_64a0() {
    for (file, rendered) in [("index.html", true), ("engine.rs", false)] {
        let ProductionDelivery { _env, dir, root, core, task, owner } = production_delivery(file);
        let repo = dir.path();
        let candidate = core.build_verification_candidate(&task, repo, "factory/worker", "main",
            context_digest(&root, &task).unwrap(), None).unwrap();
        candidate_preparation_notice(&core, &task, "factory/worker", "cas-64a0", &Ok(candidate.clone()));
        assert!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().is_some(), "{file}");
        let forecasts: Vec<String> = crate::store::open_supervisor_queue_store(&root).unwrap()
            .list_pending(&owner.id).unwrap().iter()
            .map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
            .filter(|notice| notice["kind"] == "production_walk_forecast")
            .filter_map(|notice| notice["detail"].as_str().map(str::to_owned)).collect();
        if !rendered {
            assert!(forecasts.is_empty(), "{file}: {forecasts:?}");
            continue;
        }
        let [forecast] = forecasts.as_slice() else { panic!("{file}: {forecasts:?}") };
        let head = &candidate.proof.head_commit;
        let tokens: Vec<&str> = forecast.split_ascii_whitespace().collect();
        assert!(tokens.contains(&format!("candidate_sha={head}").as_str()), "{forecast}");
        assert!(tokens.contains(&format!("walk_build={head}").as_str()), "{forecast}");
        assert!(tokens.iter().any(|token| token.starts_with("walk_sweep=")), "{forecast}");
        assert!(tokens.iter().any(|token| token.starts_with("walk_journeys=")), "{forecast}");
        let refusal = crate::qa_batch::production::admit(&root, repo, "main",
            &cas_store::ProductionCandidate { source_sha: candidate.source_sha.clone(),
                base_sha: candidate.target_sha.clone(), tree: candidate.tree.clone() },
            Some(head), Some(&task.id)).unwrap_err();
        assert!(forecast.contains(&refusal), "{forecast}");
    }
}

#[test]
fn cas_da35c_expired_supervisor_approval_reuses_only_unchanged_candidate() {
    // A terminal close consumes the delivery cycle. Keep source-change
    // and final-close scenarios on independent real fixtures in this test.
    for close_delivery in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "epic/train"]);
        // Candidate commit-tree must use explicit fixture identity, never the
        // host's platform-dependent author/email auto-detection.
        run(repo, &["config", "user.useConfigOnly", "true"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        env.set("CAS_AGENT_ROLE", "supervisor");
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='reuse-fixture'\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n").unwrap();
        commit_file(repo, "src/lib.rs", "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
        run(repo, &["checkout", "-q", "-b", "factory/worker"]);
        let source = commit_file(repo, "src/lib.rs", "delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
        run(repo, &["checkout", "-q", "epic/train"]);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let owner = cas_types::Agent::new_with_role(
            "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut task = Task::new("cas-da35c-reuse".into(), "Review approval reuse".into());
        task.depth = cas_types::TaskDepth::Deep;
        task.assignee = Some("worker".into());
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:reuse-fixture".into(), target_branch: "epic/train".into(),
        });
        task.deliverables.factory_branch_anchor = Some(source);
        core.open_task_store().unwrap().add(&task).unwrap();
        let held = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("candidate never reached dispatch creation: {held:?}"));
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
            "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
            rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
        ).unwrap();
        let expired = cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
        assert_eq!(expired.state, cas_types::VerificationDispatchState::TimedOut);
        let request = serde_json::from_value(serde_json::json!({
            "task_id": task.id, "dispatch_id": dispatch.id, "status": "approved",
            "summary": "Supervisor reviewed the expired exact candidate", "issues": "[]",
        })).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let response = runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
        assert!(record_queued_merge(&root, &dispatch.id));
        assert_eq!(approved_queued_dispatch(&root, &dispatch.id).map(|approved| approved.id), Some(dispatch.id.clone()),
            "an approval recorded before the merge queued is found, so that merge lands it at once");
        let approval = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap().unwrap();
        assert_eq!(approval.dispatch_id, dispatch.id);
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
        // A repeated park and accumulated notes change no delivered tree.
        core.open_task_store().unwrap().append_note(&task.id, "Another park with the same evidence").unwrap();
        let reparked = core.open_task_store().unwrap().get(&task.id).unwrap();
        let reused = core.prepare_premerge_verification(&reparked, repo, "factory/worker", "epic/train").unwrap().unwrap();
        assert_eq!(reused.dispatch_id, dispatch.id);
        reused.validate_for_merge(&root, &reparked).unwrap();
        // GH #2170: the administrative target correction invalidates the
        // old cycle, but merging only the new train changes no reviewed patch.
        run(repo, &["checkout", "-q", "-b", "epic/next"]);
        commit_file(repo, "src/sibling.rs", "sibling train work\n", "successor train");
        let service = crate::mcp::CasService::new(core.clone(), None);
        let correction = serde_json::from_value(serde_json::json!({
            "action":"update", "id":task.id, "proof_scope_fix":true,
            "target_branch":"epic/next", "reason":"carry approved delivery to successor train",
        })).unwrap();
        let corrected = runtime.block_on(service.task(rmcp::handler::server::wrapper::Parameters(correction))).unwrap();
        assert_ne!(corrected.is_error, Some(true), "{corrected:?}");
        run(repo, &["checkout", "-q", "factory/worker"]);
        run(repo, &["merge", "-q", "--no-ff", "epic/next", "-m", "merge successor only"]);
        let store = core.open_task_store().unwrap();
        task = store.get(&task.id).unwrap();
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "epic/next"]);
        let dispatch_count = || rusqlite::Connection::open(root.join("cas.db")).unwrap()
            .query_row("SELECT COUNT(*) FROM verification_dispatches WHERE task_id=?1", [&task.id], |row| row.get::<_, i64>(0)).unwrap();
        let before = dispatch_count();
        let carried = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next");
        assert_eq!(dispatch_count(), before);
        let carried = carried.unwrap().unwrap();
        assert_eq!(carried.dispatch_id, dispatch.id);
        assert_eq!(carried.verdict_id, approval.verdict_id);
        carried.validate_for_merge(&root, &task).unwrap();
        let repeated = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next").unwrap().unwrap();
        assert_eq!(repeated.verdict_id, approval.verdict_id);
        assert_eq!(dispatch_count(), before);

        // The carried identity must also authorize publication and close.
        run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "publish carried delivery"]);
        let landed = run(repo, &["rev-parse", "HEAD"]);
        carried.promote(&landed).unwrap();
        core.verify_premerge_promotion(&task, &dispatch, &approval.verdict_id, repo, "epic/next").unwrap();
        assert!(cycle::approved(&root, repo, &task, task.deliverables.factory_branch_anchor.as_deref().unwrap(), &landed).unwrap().is_some());
        if close_delivery {
            // Promotion alone missed the final close's ReviewedDelivery projection:
            // it must consume the derived proof while retaining the original verdict.
            let original_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap();
            let close = serde_json::from_value(serde_json::json!({
                "id":task.id, "commit_receipt":landed, "supervisor_override":true,
                "reason":"Reviewed carried merge; scoped proof deferred to fixture assembly",
            })).unwrap();
            let closed = runtime.block_on(core.cas_task_close(rmcp::handler::server::wrapper::Parameters(close)));
            assert_eq!(store.get(&task.id).unwrap().status, cas_types::TaskStatus::Closed, "{closed:?}");
            assert_eq!(dispatch_count(), before);
            assert_eq!(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap().id, approval.verdict_id);
            assert_eq!(serde_json::to_value(cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap()).unwrap(), serde_json::to_value(original_verdict).unwrap());
            assert_eq!(serde_json::to_value(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().repository).unwrap(), serde_json::to_value(&dispatch.repository).unwrap());
            continue;
        }

        // A new commit in reviewed code still needs a real new review.
        run(repo, &["checkout", "-q", "factory/worker"]);
        let changed = commit_file(repo, "src/lib.rs", "new delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "change reviewed source");
        task.deliverables.factory_branch_anchor = Some(changed);
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "epic/next"]);
        let changed_review = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next");
        assert!(changed_review.is_err());
        let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_ne!(replacement.id, dispatch.id, "{changed_review:?}");
        let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
            "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, ?2) > 0 AND instr(prompt, 'queued merge was dropped') > 0 AND instr(prompt, 'kind=\"merge_outcome\"') > 0",
            [&dispatch.id, &replacement.id], |row| row.get(0)).unwrap();
        assert_eq!(told, 1, "a replaced queued review drops its merge with one merge_outcome wake naming its successor");
        let approve_changed = serde_json::from_value(serde_json::json!({
            "task_id":task.id, "dispatch_id":replacement.id, "status":"approved",
            "summary":"Reviewed the changed source", "issues":"[]",
        })).unwrap();
        assert_ne!(runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(approve_changed))).unwrap().is_error, Some(true));
        // The original guard also holds a target edit in a reviewed file.
        // Resolving its actual merge conflict creates unreviewed content.
        commit_file(repo, "src/lib.rs", "target edit\nsecond\nthird\nfourth\nfifth\nlast\n", "target moved");
        run(repo, &["checkout", "-q", "factory/worker"]);
        let conflict = Command::new("git").current_dir(repo)
            .args(["merge", "--no-ff", "epic/next", "-m", "merge with resolution"]).output().unwrap();
        assert_eq!(conflict.status.code(), Some(1));
        std::fs::write(repo.join("src/lib.rs"), "resolved delivery\nsecond\nthird\nfourth\nfifth\nlast\n").unwrap();
        run(repo, &["add", "src/lib.rs"]);
        run(repo, &["commit", "-qm", "resolve reviewed content conflict"]);
        task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
        store.update(&task).unwrap();
        run(repo, &["checkout", "-q", "epic/next"]);
        assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/next").is_err());
        let resolved = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_ne!(resolved.id, replacement.id);
    }
}

#[test]
fn clean_main_catch_up_keeps_approval() {
    check_main_catch_up("clean");
}

#[test]
fn changed_or_conflicted_main_catch_up_requires_fresh_review() {
    for change in ["changed", "conflict", "disabled"] {
        check_main_catch_up(change);
    }
}

fn check_main_catch_up(change: &str) {
    let mut env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    run(repo, &["config", "user.useConfigOnly", "true"]);
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='reuse-fixture'\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n").unwrap();
    commit_file(repo, "src/lib.rs", "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
    commit_file(repo, "hub-web/dist/app.js", "base output\n", "base output");
    run(repo, &["checkout", "-q", "-b", "factory/worker"]);
    commit_file(repo, "src/lib.rs", "delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
    let source = commit_file(repo, "hub-web/dist/app.js", "worker output\n", "worker output");
    run(repo, &["checkout", "-q", "main"]);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
    let mut task = Task::new("cas-d8cd5-merge-only".into(), "Merge-only re-park".into());
    task.depth = cas_types::TaskDepth::Deep;
    task.assignee = Some("worker".into());
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:reuse-fixture".into(), target_branch: "main".into(),
    });
    task.deliverables.factory_branch_anchor = Some(source.clone());
    let store = core.open_task_store().unwrap();
    store.add(&task).unwrap();
    let task_id = task.id.clone();
    let dispatch_count = || rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .query_row("SELECT COUNT(*) FROM verification_dispatches WHERE task_id=?1", [&task_id], |row| row.get::<_, i64>(0)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let approve = |dispatch_id: &str, summary: &str| {
        let request = serde_json::from_value(serde_json::json!({
            "task_id": task_id, "dispatch_id": dispatch_id, "status": "approved",
            "summary": summary, "issues": "[]",
        })).unwrap();
        let response = runtime.block_on(core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
    };

    let prepare = |task: &Task| core.prepare_premerge_verification(task, repo, "factory/worker", "main");
    let held = prepare(&task).unwrap_err();
    let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
        .unwrap_or_else(|| panic!("candidate never reached dispatch creation: {held:?}"));
    rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
        "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
        rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
    ).unwrap();
    cas_store::timeout_verification_dispatch(&root, &task.id, chrono::Utc::now()).unwrap().unwrap();
    approve(&dispatch.id, "Supervisor reviewed the exact candidate");
    let approval = prepare(&task).unwrap().unwrap();
    assert_eq!(approval.dispatch_id, dispatch.id);

    commit_file(repo, "src/sibling.rs", "target work\n", "target moves");
    if change == "conflict" {
        commit_file(repo, "hub-web/dist/app.js", "main output\n", "main output");
    }
    run(repo, &["checkout", "-q", "factory/worker"]);
    if change == "conflict" {
        let merge = Command::new("git").current_dir(repo)
            .args(["merge", "--no-ff", "main", "-m", "merge main"]).output().unwrap();
        assert_eq!(merge.status.code(), Some(1));
        run(repo, &["checkout", "--theirs", "--", "hub-web/dist/app.js"]);
        run(repo, &["add", "hub-web/dist/app.js"]);
        run(repo, &["commit", "-qm", "resolve generated output conflict"]);
    } else {
        run(repo, &["merge", "-q", "--no-ff", "main", "-m", "merge main"]);
    }
    let tip = if change == "changed" {
        commit_file(repo, "src/lib.rs", "new delivery\nsecond\nthird\nfourth\nfifth\nlast\n", "change reviewed source")
    } else {
        commit_file(repo, "hub-web/dist/app.js", "rebuilt\n", "build(hub-web): regenerate dist")
    };
    let quality_rows = |check: &str| {
        cas_store::quality_events_for_task(&root, &task_id).unwrap().into_iter()
            .filter(|row| matches!(&row.payload, cas_store::QualityPayload::CheckRun { check_id, .. } if check_id == check))
            .collect::<Vec<_>>()
    };
    if change != "changed" {
        let reviewed = crate::qa_pass::source_patch_id(repo, &source, "main").unwrap();
        assert_eq!(crate::qa_pass::source_patch_id(repo, &tip, "main").as_deref(), Some(reviewed.as_str()));
    }
    if change == "disabled" {
        let path = root.join("config.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, format!("{config}carry_target_catch_up = false\n")).unwrap();
    }
    task = store.get(&task.id).unwrap();
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    store.update(&task).unwrap();
    run(repo, &["checkout", "-q", "main"]);
    let before = dispatch_count();
    let reviewed = prepare(&task);
    if change == "clean" {
        assert_eq!(dispatch_count(), before, "{reviewed:?}");
        let carried = reviewed.unwrap().unwrap();
        assert_eq!((carried.dispatch_id.as_str(), carried.verdict_id.as_str()), (dispatch.id.as_str(), approval.verdict_id.as_str()));
        assert_eq!(carried.candidate.source_sha, tip);
        carried.validate_for_merge(&root, &task).unwrap();
        assert_eq!(candidate_for_dispatch(&root, &dispatch).unwrap().unwrap().source_sha, tip);
        assert_eq!(prepare(&task).unwrap().unwrap().verdict_id, carried.verdict_id);
        assert_eq!(quality_rows("verifier_approval_inherited").len(), 1);

        run(repo, &["merge", "-q", "--no-ff", "factory/worker", "-m", "publish carried delivery"]);
        carried.promote(&run(repo, &["rev-parse", "HEAD"])).unwrap();
        let landed = quality_rows("inherited_approval_merge").pop().unwrap();
        let red = commit_file(repo, "src/red.rs", "regression\n", "main regression");
        let record_failure = |id, hours| crate::quality_ledger::main_breakage_after_inheritance(
            &root, repo, &red, id, "https://github.test/runs/failure", landed.occurred_at + chrono::Duration::hours(hours),
        );
        record_failure(1, 1);
        record_failure(1, 1);
        record_failure(2, 25);
        assert_eq!(quality_rows("main_breakage_after_inherited_approval").len(), 1);
        return;
    }
    assert!(reviewed.is_err(), "{change}");
    assert_eq!(dispatch_count(), before + 1, "{change}: {reviewed:?}");
    assert_eq!(
        cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
        cas_types::VerificationDispatchState::Invalidated,
    );
    assert!(quality_rows("verifier_approval_inherited").is_empty());
    let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
    assert_ne!(replacement.id, dispatch.id);
    // A supervisor verdict may end a running verifier only on a merge-only tip.
    assert!(!carryover::merges_target_only(&core, &task, &replacement));
    if change != "changed" { return; }
    approve(&replacement.id, "Reviewed the changed source");
    commit_file(repo, "src/other.rs", "more target work\n", "target moves again");
    run(repo, &["checkout", "-q", "factory/worker"]);
    run(repo, &["merge", "-q", "--no-ff", "main", "-m", "merge target again"]);
    task = store.get(&task.id).unwrap();
    task.deliverables.factory_branch_anchor = Some(run(repo, &["rev-parse", "HEAD"]));
    store.update(&task).unwrap();
    run(repo, &["checkout", "-q", "main"]);
    let merged = core.build_verification_candidate_for_batch(&task, repo, "factory/worker", "main").unwrap();
    let running = cas_store::create_verification_dispatch_reviewing_with_conn(
        &rusqlite::Connection::open(root.join("cas.db")).unwrap(), &task.id, "owner", "owner",
        &cycle::boundary(&root, &task, merged.proof.clone()).unwrap(), None,
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    assert!(carryover::merges_target_only(&core, &task, &running));
}

#[test]
fn shared_upkeep_keeps_back_to_back_candidate_approvals_cas_e79d() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    let body = (0..24).map(|n| format!("section {n}\n")).collect::<String>();
    for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
        "cas-cli/src/builtins/reference-history.json"]
    {
        commit_file(repo, path, &body, "base upkeep");
    }
    let base = run(repo, &["rev-parse", "HEAD"]);
    for (branch, marker) in [("factory/a", 2), ("factory/b", 20)] {
        run(repo, &["checkout", "-q", "-b", branch, &base]);
        for path in [".claude/CODEMAP.md", "docs/PRODUCT_OVERVIEW.md",
            "cas-cli/src/builtins/reference-history.json"]
        {
            let edited = body.replace(&format!("section {marker}\n"),
                &format!("section {marker}\nadded by {branch}\n"));
            commit_file(repo, path, &edited, "delivery upkeep");
        }
    }
    let first = parked_candidate(repo, "factory/a", &base);
    let second = parked_candidate(repo, "factory/b", &base);
    run(repo, &["checkout", "-q", "main"]);
    for candidate in [&first, &second] {
        let target = run(repo, &["rev-parse", "main"]);
        let tree = candidate.tree_on(&target).expect("unchanged reviewed doc hunks keep approval");
        run(repo, &["merge", "-q", "--no-ff", &candidate.source_branch, "-m", "land delivery"]);
        let landed = run(repo, &["rev-parse", "main"]);
        assert_eq!(run(repo, &["rev-parse", "main^{tree}"]), tree);
        assert_eq!(candidate.verify_landing(&landed), Ok(()));
    }
    let overview = std::fs::read_to_string(repo.join("docs/PRODUCT_OVERVIEW.md")).unwrap();
    assert!(overview.contains("added by factory/a") && overview.contains("added by factory/b"));
}

#[test]
fn overlapping_code_still_holds_candidate_cas_e79d() {
  for path in ["src/lib.rs", "docs/PRODUCT_OVERVIEW.md"] {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    run(repo, &["init", "-q", "-b", "main"]);
    let base = commit_file(repo, path, "first\nsecond\nthird\nfourth\nfifth\nlast\n", "base");
    run(repo, &["checkout", "-q", "-b", "factory/a"]);
    commit_file(repo, path, "delivered\nsecond\nthird\nfourth\nfifth\nlast\n", "delivery");
    let candidate = parked_candidate(repo, "factory/a", &base);
    run(repo, &["checkout", "-q", "main"]);
    let target = commit_file(repo, path, "first\nsecond\nthird\nchanged\nfifth\nlast\n", "sibling edit");
    assert!(git(repo, &["merge-tree", "--write-tree", &target, &candidate.source_sha]).is_ok(),
        "the review guard must hold even a clean merge when reviewed context changed");
    assert!(candidate.tree_on(&target).is_err());
    assert_eq!(run(repo, &["rev-parse", "main"]), target);
  }
}

/// cas-bfa8: a train created on another machine exists only on origin
/// until the first merge into it. Its first candidate must resolve.
#[test]
fn origin_only_train_resolves_on_the_first_candidate_cas_bfa8() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.git");
    let seed = dir.path().join("seed");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&seed).unwrap();
    run(&seed, &["init", "-q", "-b", "main"]);
    commit_file(&seed, "README.md", "base\n", "base");
    run(&seed, &["clone", "-q", "--bare", seed.to_str().unwrap(), origin.to_str().unwrap()]);
    run(&seed, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
    // The other machine creates the train after this clone was made.
    run(&seed, &["remote", "add", "origin", origin.to_str().unwrap()]);
    let train = commit_file(&seed, "train.md", "train\n", "train");
    run(&seed, &["push", "-q", "origin", "HEAD:refs/heads/epic/train"]);
    refresh_review_target(&repo, "epic/train").unwrap();
    assert_eq!(review_target(&repo, "epic/train").unwrap(), train);
    // A local train that diverged from origin is still refused.
    run(&repo, &["switch", "-q", "-c", "epic/train", "main"]);
    commit_file(&repo, "local.md", "local\n", "local");
    let refused = refresh_review_target(&repo, "epic/train").unwrap_err();
    assert!(refused.message.starts_with("TARGET_DIVERGED_FROM_ORIGIN"), "{refused}");
    assert_eq!(crate::gates::codes_in(&refused.message), ["G-110"]);
}
