use crate::mcp::tools::core::task::lifecycle::close_ops::no_code_close_tests::*;

async fn fixture_cloud(f: &Fixture) -> wiremock::MockServer {
    let cloud = wiremock::MockServer::start().await;
    std::fs::write(f.cas_dir().join("cloud.json"), serde_json::json!({
        "endpoint": cloud.uri(), "token": "fixture-token"
    }).to_string()).unwrap();
    cloud
}

async fn publish_report(f: &Fixture, cloud: &wiremock::MockServer, task_id: &str, body: &str) -> cas_store::PublishedArtifact {
    let publish = stage_report(f, cloud, task_id, body).await;
    tokio::task::spawn_blocking(publish).await.unwrap()
}

async fn stage_report(
    f: &Fixture, cloud: &wiremock::MockServer, task_id: &str, body: &str,
) -> Box<dyn FnOnce() -> cas_store::PublishedArtifact + Send> {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let cloud_id = format!("cloud-{}", cloud.received_requests().await.unwrap().len());
    Mock::given(method("POST")).and(path("/api/artifacts/begin"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "artifact_id": cloud_id, "upload_url": format!("{}/blob/{cloud_id}", cloud.uri()), "required_headers": {}
        }))).up_to_n_times(1).mount(cloud).await;
    Mock::given(method("PUT")).and(path(format!("/blob/{cloud_id}")))
        .respond_with(ResponseTemplate::new(200)).mount(cloud).await;
    Mock::given(method("GET")).and(path(format!("/api/artifacts/{cloud_id}/url")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "artifact_id": cloud_id, "url": format!("{}/blob/{cloud_id}", cloud.uri()), "size_bytes": body.len()
        }))).mount(cloud).await;
    Mock::given(method("GET")).and(path(format!("/blob/{cloud_id}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body.as_bytes().to_vec())).mount(cloud).await;
    Mock::given(method("POST")).and(path(format!("/api/artifacts/{cloud_id}/complete")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null})))
        .mount(cloud).await;
    let root = f.cas_dir();
    let report = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(&root, &f.task(task_id))
        .unwrap().join("report.md");
    let (task_id, body) = (task_id.to_string(), body.to_string());
    Box::new(move || {
        std::fs::create_dir_all(report.parent().unwrap()).unwrap();
        std::fs::write(&report, body).unwrap();
        let config = crate::config::Config::load(&root).unwrap_or_default();
        let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
        let store = cas_store::SqliteArtifactStore::open(&root).unwrap();
        let context = crate::artifacts::PublishContext {
            store: &store,
            roots: crate::artifacts::paths::PublishRoots::new(&root, &base, &task_id),
            task_id: task_id.clone(), cloud: crate::artifacts::cloud_client(&root),
        };
        let artifact = crate::artifacts::publish(&context, &report).unwrap().artifact;
        assert_eq!(artifact.status, "committed");
        artifact
    })
}

fn open_rapid_window(f: &Fixture, id: &str) {
    assert!(!crate::rapid_response::verification_sampled(id));
    let tasks = open_task_store(&f.cas_dir()).unwrap();
    let mut epic = Task::new("cas-0ff6-rapid".into(), "Rapid-response epic".into());
    epic.task_type = TaskType::Epic;
    tasks.add(&epic).unwrap();
    tasks.add_dependency(&Dependency::new(id.into(), epic.id.clone(), DependencyType::ParentChild)).unwrap();
    crate::rapid_response::enable(
        &f.cas_dir(), tasks.as_ref(), &epic.id, chrono::Duration::hours(1), "Incident", "Revert the release",
        chrono::Utc::now(),
    ).unwrap();
    assert!(crate::rapid_response::active_for_task_at(&f.cas_dir(), &f.task(id), None).is_some());
}

#[tokio::test]
async fn supervisor_close_of_parked_no_code_spike_needs_a_current_verdict_gh2417() {
    use cas_store::VerificationStore;
    let mut env = TestEnvGuard::temp_home();
    let mut wrong = Vec::new();
    for prior in [
        "never-verified", "light-depth", "rejected-earlier-report", "approval-unreadable",
        "legacy-approved", "legacy-skipped", "legacy-approved-update-route",
        "inventory-unreadable", "rapid-unsampled", "release-tagged", "opencode-worker",
    ] {
        let f = fixture(&mut env, "main");
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        env.set("CAS_AGENT_ROLE", "supervisor");
        if prior == "opencode-worker" {
            env.set("CAS_FACTORY_WORKER_CLI", "opencode");
        }
        let id = "cas-2417";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        std::fs::create_dir_all(checkout.join("docs")).unwrap();
        std::fs::write(checkout.join("docs/spike-report.md"), "# Spike report\n").unwrap();
        git(&checkout, &["add", "docs/spike-report.md"]);
        git(&checkout, &["commit", "-qm", "docs(cas-2417): spike report"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        let anchor = git(&checkout, &["rev-parse", "HEAD"]);
        git(f.dir.path(), &["merge", "-q", "--ff-only", &lane]);
        git(f.dir.path(), &["push", "-q", "origin", "main"]);
        let mut spike = f.task(id);
        spike.task_type = TaskType::Spike;
        spike.execution_note = Some("no-code".into());
        spike.external_ref = Some(PR.into());
        spike.status = TaskStatus::AwaitingMerge;
        spike.deliverables.factory_branch_anchor = Some(anchor);
        spike.deliverables.parked_branch = Some(lane);
        if prior == "light-depth" {
            spike.depth = cas_types::TaskDepth::Light;
        }
        f.put(&spike);
        match prior {
            "inventory-unreadable" => {
                cas_store::SqliteArtifactStore::open(&f.cas_dir()).unwrap().record_local(&cas_store::NewArtifact {
                    id: "art-0ff6c0de".into(), task_id: id.into(), name: "report.md".into(),
                    mime: "text/markdown".into(), size_bytes: 9, sha256: "e".repeat(64),
                }).unwrap();
                rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap()
                    .execute("UPDATE artifacts SET size_bytes = 'unreadable'", []).unwrap();
            }
            "rapid-unsampled" => open_rapid_window(&f, id),
            "release-tagged" => {
                git(f.dir.path(), &["tag", "v1.0.0"]);
                git(f.dir.path(), &["push", "-q", "origin", "v1.0.0"]);
            }
            _ => {}
        }
        let mut seeded = None;
        if matches!(prior, "rejected-earlier-report" | "approval-unreadable") {
            let reviewed = (prior == "approval-unreadable").then(|| {
                let report = f.task(id);
                crate::mcp::tools::core::task::lifecycle::report_proof::require_report_verdict(
                    &f.cas_dir(), true, &report, &report,
                ).unwrap().proof_to_record().unwrap()
            });
            cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap();
            let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
            let dispatch = cas_store::create_verification_dispatch_reviewing_with_conn(
                &conn, id, "nocode-supervisor-session", "nocode-supervisor-session",
                &cas_types::VerificationProofBoundary::task(), reviewed.as_deref(),
                chrono::Utc::now() + chrono::Duration::minutes(10), false,
            ).unwrap();
            seeded = reviewed.map(|_| dispatch.id.clone());
            let mut verdict = cas_types::Verification::new("ver-2417-rejected".into(), id.into());
            verdict.status = if prior == "approval-unreadable" {
                cas_types::VerificationStatus::Approved
            } else {
                cas_types::VerificationStatus::Rejected
            };
            verdict.summary = "Earlier report version reviewed".into();
            verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
            verdict.agent_id = Some("nocode-supervisor-session".into());
            verdict.issuer_agent_id = verdict.agent_id.clone();
            verdict.dispatch_id = Some(dispatch.id.clone());
            cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&verdict).unwrap();
            cas_store::resolve_verification_dispatch_with_conn(
                &conn, &dispatch.id, "nocode-supervisor-session", None, true,
            ).unwrap();
            if prior == "approval-unreadable" {
                conn.execute("UPDATE verifications SET confidence = 'unreadable' WHERE id = ?1", [&verdict.id]).unwrap();
            }
        }
        if prior.starts_with("legacy-") {
            let mut without_dispatch = cas_types::Verification::new(format!("ver-2417-{prior}"), id.into());
            without_dispatch.status = if prior == "legacy-skipped" {
                cas_types::VerificationStatus::Skipped
            } else {
                cas_types::VerificationStatus::Approved
            };
            without_dispatch.summary = "No dispatch recorded".into();
            cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&without_dispatch).unwrap();
        }
        let by_update = prior == "legacy-approved-update-route";
        let response = call(&f.supervisor, if by_update {
            serde_json::json!({"action": "update", "id": id, "status": "closed"})
        } else {
            serde_json::json!({"action": "close", "id": id, "reason": "Report accepted"})
        }).await;
        let latest = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().map(|dispatch| dispatch.id);
        let dispatched = latest.is_some();
        if f.task(id).status == TaskStatus::Closed
            || (by_update || seeded.is_some() || prior == "inventory-unreadable") && !response.contains("G-68")
            || prior == "inventory-unreadable" && dispatched
            || seeded.is_some() && latest != seeded
        {
            wrong.push(format!("{prior}: dispatched={dispatched}: {response}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn premerge_approval_of_a_no_code_spike_covers_the_artifacts_it_reviewed_gh2417() {
    let mut env = TestEnvGuard::temp_home();
    let mut wrong = Vec::new();
    for case in [
        "unchanged", "light-depth", "rapid-unsampled", "release-tagged", "republished",
        "revoked-before-launch", "peer-report-revoked-before-launch", "bytes-changed-before-launch",
        "size-changed-before-launch", "cloud-unavailable-at-launch", "republished-while-merge-waits",
        "opencode-worker", "epic-report",
    ] {
        let f = fixture(&mut env, "main");
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        env.set("CAS_AGENT_ROLE", "worker");
        if case == "opencode-worker" {
            env.set("CAS_FACTORY_WORKER_CLI", "opencode");
        }
        let cloud = fixture_cloud(&f).await;
        let id = "cas-2418";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        let mut spike = f.task(id);
        spike.task_type = TaskType::Spike;
        spike.execution_note = Some("no-code".into());
        spike.external_ref = Some(PROOF.into());
        if case == "light-depth" {
            spike.depth = cas_types::TaskDepth::Light;
        }
        f.put(&spike);
        std::fs::create_dir_all(checkout.join("docs")).unwrap();
        std::fs::write(checkout.join("docs/spike-report.md"), "# Spike report\n").unwrap();
        git(&checkout, &["add", "docs/spike-report.md"]);
        git(&checkout, &["commit", "-qm", "docs(cas-2418): spike report"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        let published = if case == "peer-report-revoked-before-launch" {
            let peer_report = cas_store::PublishedArtifact {
                id: "art-0ff62418".into(), task_id: id.into(), name: "report.md".into(),
                mime: "text/markdown".into(), size_bytes: 12, sha256: "c".repeat(64),
                cloud_artifact_id: Some("cloud-peer".into()), status: "committed".into(),
                cloud_url: None, slack_permalink: None, created_at: chrono::Utc::now().to_rfc3339(),
                revocation: None,
            };
            crate::artifacts::proof::record_published(&f.cas_dir(), &peer_report).unwrap();
            peer_report
        } else {
            publish_report(&f, &cloud, id, "report v1\n").await
        };
        let parked = call(&f.worker, serde_json::json!({"action": "close", "id": id, "reason": "Report published"})).await;
        assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{case}: {parked}");
        match case {
            "rapid-unsampled" => open_rapid_window(&f, id),
            "release-tagged" => {
                git(&checkout, &["tag", "v1.0.0"]);
                git(&checkout, &["push", "-q", "origin", "v1.0.0"]);
            }
            "epic-report" => {
                let mut epic = f.task(id);
                epic.task_type = TaskType::Epic;
                epic.demo_statement = "Operators read the published report".into();
                f.put(&epic);
                let dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(&f.cas_dir(), &epic).unwrap();
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("LEDGER.md"), "# Report notes\n").unwrap();
            }
            _ => {}
        }

        let repo = f.dir.path();
        git(repo, &["config", "user.name", "CAS Test"]);
        git(repo, &["config", "user.email", "cas@example.test"]);
        env.set("CAS_AGENT_ROLE", "supervisor");
        let train_owner = CasCore::with_daemon(f.cas_dir(), None, None);
        train_owner.set_agent_id_for_testing("nocode-supervisor-session".into());
        let held = train_owner.prepare_premerge_verification(&f.task(id), repo, &lane, "main");
        let Some(reviewed) = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap()
            .filter(|_| held.is_err())
        else {
            wrong.push(format!("{case}: no review requested before the merge: {held:?}"));
            continue;
        };
        if case == "epic-report" {
            let proof = crate::mcp::tools::core::task::lifecycle::report_proof::ReportProof::recorded(&f.cas_dir(), &reviewed.id).unwrap();
            if proof.is_none() {
                wrong.push(format!("{case}: the review does not record the report it covers"));
            }
            continue;
        }
        if case.ends_with("-launch") {
            use cas_types::VerificationDispatchState::{Invalidated, Pending};
            use wiremock::matchers::{any, method, path};
            use wiremock::{Mock, ResponseTemplate};
            let cloud_id = published.cloud_artifact_id.clone().unwrap();
            let view = format!("/api/artifacts/{cloud_id}/url");
            cloud.reset().await;
            match case {
                "cloud-unavailable-at-launch" => {
                    Mock::given(any()).respond_with(ResponseTemplate::new(503)).mount(&cloud).await;
                }
                "bytes-changed-before-launch" | "size-changed-before-launch" => {
                    let served: &[u8] = if case == "size-changed-before-launch" { b"report v10\n" } else { b"report v9\n" };
                    Mock::given(method("GET")).and(path(view.clone()))
                        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                            "artifact_id": cloud_id, "url": format!("{}/blob/{cloud_id}", cloud.uri()),
                            "size_bytes": published.size_bytes,
                        }))).mount(&cloud).await;
                    Mock::given(method("GET")).and(path(format!("/blob/{cloud_id}")))
                        .respond_with(ResponseTemplate::new(200).set_body_bytes(served.to_vec()))
                        .mount(&cloud).await;
                }
                _ => {
                    Mock::given(method("GET")).and(path(view.clone()))
                        .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
                            "error": "artifact_revoked",
                        }))).mount(&cloud).await;
                }
            }
            let (core, task, dispatch) = (train_owner.clone(), f.task(id), reviewed.clone());
            let output = f.cas_dir().join("fixture-verdict.json");
            tokio::task::spawn_blocking(move || {
                crate::mcp::tools::core::workflow::premerge_verification::launch_verifier_with(
                    &core, &task, &dispatch, output, |_| Err("stop before the fixture verifier".into()),
                ).unwrap().unwrap().join().unwrap()
            }).await.unwrap();
            let asked = cloud.received_requests().await.unwrap().iter().any(|request| request.url.path() == view);
            let launched = cas_store::get_verification_dispatch(&f.cas_dir(), &reviewed.id).unwrap().state;
            let retried = (case != "cloud-unavailable-at-launch")
                .then(|| train_owner.prepare_premerge_verification(&f.task(id), repo, &lane, "main"));
            let latest = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap();
            let recorded = crate::mcp::tools::core::task::lifecycle::report_proof::ReportProof::recorded(
                &f.cas_dir(), &latest.id,
            ).unwrap();
            let replaced = launched == Invalidated && latest.id != reviewed.id && latest.state == Pending;
            let expected = asked && match case {
                "cloud-unavailable-at-launch" => launched == Pending && latest.id == reviewed.id,
                "bytes-changed-before-launch" | "size-changed-before-launch" => replaced,
                _ => replaced && recorded.as_ref().is_some_and(|proof| {
                    proof.artifacts.iter().all(|(artifact, _)| artifact != &published.id)
                }),
            };
            if !expected {
                wrong.push(format!(
                    "{case}: Cloud asked={asked}; launched dispatch is {launched:?}; latest {latest:?} records {recorded:?}; retry {retried:?}",
                ));
            }
            continue;
        }
        f.supervisor.verification(Parameters(serde_json::from_value(serde_json::json!({
            "action": "add", "task_id": id, "dispatch_id": reviewed.id,
            "status": "approved", "summary": "Report reviewed", "confidence": 1.0,
        })).unwrap())).await.unwrap();
        if case == "republished-while-merge-waits" {
            let approval = match train_owner.prepare_premerge_verification(&f.task(id), repo, &lane, "main") {
                Ok(Some(approval)) => approval,
                other => {
                    wrong.push(format!("{case}: no approval to admit: {other:?}"));
                    continue;
                }
            };
            let before = approval.validate_for_merge(&f.cas_dir(), &f.task(id));
            publish_report(&f, &cloud, id, "report v2\n").await;
            let after = approval.validate_for_merge(&f.cas_dir(), &f.task(id));
            if before.is_err() || after.is_ok() {
                wrong.push(format!("{case}: admitted before republication {before:?}, after {after:?}"));
            }
            continue;
        }
        git(repo, &["merge", "-q", "--ff-only", &lane]);
        git(repo, &["push", "-q", "origin", "main"]);
        if case == "republished" {
            publish_report(&f, &cloud, id, "report v2\n").await;
        }
        let response = call(&f.supervisor, serde_json::json!({
            "action": "close", "id": id, "reason": "Report accepted",
        })).await;
        let closed = f.task(id).status == TaskStatus::Closed;
        if closed == (case == "republished")
            || case == "republished" && (!response.contains("G-70") || response.contains("supervisor_override=true"))
        {
            wrong.push(format!("{case}: closed={closed}: {response}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn revised_no_code_report_needs_a_new_verdict_before_close_gh2417() {
    use cas_store::VerificationStore;
    let mut env = TestEnvGuard::temp_home();
    let mut wrong = Vec::new();
    for (case, task_type) in [
        ("unchanged", TaskType::Spike), ("unpublished-draft", TaskType::Spike),
        ("peer-report-imported", TaskType::Spike), ("approved", TaskType::Spike),
        ("rejected", TaskType::Spike), ("chore", TaskType::Chore), ("demo-feature", TaskType::Feature),
        ("report-republished", TaskType::Spike), ("notes-marker", TaskType::Spike),
        ("published-before-launch", TaskType::Spike), ("peer-report-importing", TaskType::Spike),
        ("report-revoked", TaskType::Spike), ("reference-revised-before-launch", TaskType::Spike),
        ("active-dispatch-without-recorded-proof", TaskType::Spike), ("legacy-mcp-close", TaskType::Spike),
        ("update-route", TaskType::Spike),
        ("reference-revised-during-close", TaskType::Spike), ("republished-during-final-write", TaskType::Spike),
        ("revoked-during-update-close", TaskType::Spike), ("withdrawn-after-close-then-replayed", TaskType::Spike),
        ("revoked-at-final-cas-close", TaskType::Spike), ("revoked-at-final-cas-update", TaskType::Spike),
    ] {
        let f = fixture(&mut env, "main");
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let cloud = fixture_cloud(&f).await;
        let id = "cas-2372";
        let mut spike = assigned(id, task_type, "main");
        spike.execution_note = Some("no-code".into());
        spike.external_ref = Some(PROOF.into());
        if case == "demo-feature" {
            spike.demo_statement = "Operators read the published report".into();
        }
        f.put(&spike);
        claim(&f, id);
        if case == "demo-feature" {
            let dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
                &f.cas_dir(), &f.task(id),
            ).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            let audit_ledger_without_qa_matrix = "# Report notes\n";
            std::fs::write(dir.join("LEDGER.md"), audit_ledger_without_qa_matrix).unwrap();
        }
        let peer_report = cas_store::PublishedArtifact {
            id: "art-0ff62372".into(), task_id: id.into(), name: "report.md".into(),
            mime: "text/markdown".into(), size_bytes: 12, sha256: "c".repeat(64),
            cloud_artifact_id: Some("cloud-peer".into()), status: "committed".into(),
            cloud_url: None, slack_permalink: None, created_at: chrono::Utc::now().to_rfc3339(),
            revocation: None,
        };
        let published = if case.starts_with("peer-report-import") {
            crate::artifacts::proof::record_published(&f.cas_dir(), &peer_report).unwrap();
            peer_report.clone()
        } else {
            publish_report(&f, &cloud, id, "report v1\n").await
        };
        let unrecorded = matches!(case, "active-dispatch-without-recorded-proof" | "legacy-mcp-close").then(|| {
            cas_store::create_verification_dispatch_bound(
                &f.cas_dir(), id, "nocode-supervisor-session", "nocode-supervisor-session",
                &cas_types::VerificationProofBoundary::task(),
                chrono::Utc::now() + chrono::Duration::minutes(10), false,
            ).unwrap()
        });
        if case == "legacy-mcp-close" {
            let (core, task, dispatch) = (CasCore::with_daemon(f.cas_dir(), None, None), f.task(id), unrecorded.clone().unwrap());
            let output = f.cas_dir().join("legacy-verdict.json");
            tokio::task::spawn_blocking(move || {
                crate::mcp::tools::core::workflow::premerge_verification::launch_verifier_with(
                    &core, &task, &dispatch, output, |_| panic!("proofless dispatch reached verifier preparation"),
                ).unwrap().unwrap().join().unwrap();
            }).await.unwrap();
            let queue = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap();
            let notices = queue.peek_all(50).unwrap();
            if !notices.iter().any(|row| row.prompt.contains("verifier_dispatch_report_proof_missing:")) {
                wrong.push(format!("{case}: missing recovery code in {} notice(s)", notices.len()));
            }
            let legacy_id = &unrecorded.as_ref().unwrap().id;
            assert_eq!(
                cas_store::get_verification_dispatch(&f.cas_dir(), legacy_id).unwrap().state,
                cas_types::VerificationDispatchState::Invalidated,
            );
            assert!(cas_store::get_verification_for_dispatch(&f.cas_dir(), legacy_id).unwrap().is_none());
        }
        let request = serde_json::json!({"action": "close", "id": id, "reason": "Report published"});
        let pending = call(&f.worker, request.clone()).await;
        let reviewed = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap()
            .unwrap_or_else(|| panic!("{case}: {pending}"));
        if let Some(unrecorded) = unrecorded {
            let retired = cas_store::get_verification_dispatch(&f.cas_dir(), &unrecorded.id).unwrap().state;
            let recorded = crate::mcp::tools::core::task::lifecycle::report_proof::ReportProof::recorded(
                &f.cas_dir(), &reviewed.id,
            ).unwrap();
            let expected = crate::mcp::tools::core::task::lifecycle::report_proof::ReportProof {
                external_ref: Some(PROOF.into()), artifacts: vec![(published.id.clone(), published.sha256.clone())],
            };
            if retired != cas_types::VerificationDispatchState::Invalidated
                || reviewed.id == unrecorded.id || reviewed.state != cas_types::VerificationDispatchState::Pending
                || recorded.as_ref() != Some(&expected) || !pending.contains("G-68")
            {
                wrong.push(format!(
                    "{case}: unrecorded dispatch is {retired:?}; review {} records {recorded:?}: {pending}", reviewed.id,
                ));
                continue;
            }
        }
        if case == "reference-revised-before-launch" {
            let mut revised = f.task(id);
            revised.external_ref = Some("https://example.test/deploys/revised".into());
            f.put(&revised);
        }
        if matches!(case, "published-before-launch" | "reference-revised-before-launch" | "legacy-mcp-close") {
            let later = if case == "published-before-launch" {
                publish_report(&f, &cloud, id, "report v2\n").await.id
            } else {
                String::new()
            };
            let (core, task, dispatch) = (CasCore::with_daemon(f.cas_dir(), None, None), f.task(id), reviewed.clone());
            let input = tokio::task::spawn_blocking(move || {
                crate::mcp::tools::core::workflow::premerge_verification::verifier_prompt(&core, &task, &dispatch)
            }).await.unwrap().unwrap_or_else(|error| panic!("{case}: {error}"));
            let inputs: serde_json::Value = input.lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .find(|value: &serde_json::Value| value.get("artifacts").is_some()).unwrap();
            let shown: Vec<_> = inputs["artifacts"].as_array().unwrap().iter()
                .filter_map(|artifact| artifact["artifact_id"].as_str()).collect();
            if shown != [published.id.as_str()] || inputs["task"]["external_ref"] != PROOF {
                wrong.push(format!(
                    "{case}: verifier shown {shown:?} at {}, dispatched {} at {PROOF} (later {later})",
                    inputs["task"]["external_ref"], published.id,
                ));
            }
        }
        let mut verdict = cas_types::Verification::new(format!("ver-2372-{case}"), id.into());
        verdict.status = if case == "rejected" {
            cas_types::VerificationStatus::Rejected
        } else {
            cas_types::VerificationStatus::Approved
        };
        verdict.summary = "Original report reviewed".into();
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("nocode-supervisor-session".into());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(reviewed.id.clone());
        cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&verdict).unwrap();
        let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(
            &conn, &reviewed.id, "nocode-supervisor-session", None, true,
        ).unwrap();
        let artifacts = cas_store::SqliteArtifactStore::open(&f.cas_dir()).unwrap();
        match case {
            "unpublished-draft" => {
                artifacts.record_local(&cas_store::NewArtifact {
                    id: "art-0ff6d4af".into(), task_id: id.into(), name: "draft.md".into(),
                    mime: "text/markdown".into(), size_bytes: 9, sha256: "d".repeat(64),
                }).unwrap();
            }
            "peer-report-imported" | "peer-report-importing" => {
                artifacts.record_local(&cas_store::NewArtifact {
                    id: peer_report.id.clone(), task_id: id.into(), name: peer_report.name.clone(),
                    mime: peer_report.mime.clone(), size_bytes: peer_report.size_bytes, sha256: peer_report.sha256.clone(),
                }).unwrap();
                if case == "peer-report-imported" {
                    artifacts.mark_uploaded(&peer_report.id, "cloud-peer").unwrap();
                    artifacts.mark_committed(&peer_report.id, None).unwrap();
                }
            }
            "report-revoked" => {
                artifacts.revoke(&published.id, "nocode-supervisor-session", "Report withdrawn").unwrap();
            }
            "report-republished" | "notes-marker" => {
                let republished = publish_report(&f, &cloud, id, "report v2\n").await;
                if case == "notes-marker" {
                    let marker = format!(
                        "NO-CODE REVIEW BOUND dispatch {}: {PROOF} artifacts={}:{}",
                        reviewed.id, republished.id, republished.sha256,
                    );
                    let noted = call(&f.worker, serde_json::json!({
                        "action": "notes", "id": id, "note_type": "progress", "notes": marker,
                    })).await;
                    assert!(f.task(id).notes.contains(&marker), "{case}: {noted}");
                }
            }
            _ => {}
        }
        let revised = "https://example.test/deploys/revised";
        let root = f.cas_dir();
        match case {
            "reference-revised-during-close" => lifecycle_race_hook::before_terminal_write(id, move || {
                let store = open_task_store(&root).unwrap();
                let loaded = store.get(id).unwrap();
                let mut edited = loaded.clone();
                edited.external_ref = Some(revised.into());
                store.update_if_current(&edited, &loaded).unwrap();
            }),
            "republished-during-final-write" => {
                let republish = stage_report(&f, &cloud, id, "report v2\n").await;
                lifecycle_race_hook::before_terminal_cas(id, move || { republish(); });
            }
            "revoked-during-update-close" => {
                let report = published.id.clone();
                lifecycle_race_hook::before_terminal_write(id, move || {
                    cas_store::SqliteArtifactStore::open(&root).unwrap()
                        .revoke(&report, "nocode-supervisor-session", "Report withdrawn").unwrap();
                });
            }
            // Artifact-only: the task row is unchanged, so only the proof
            // recheck inside the Closed write's transaction can catch it.
            "revoked-at-final-cas-close" | "revoked-at-final-cas-update" => {
                let report = published.id.clone();
                lifecycle_race_hook::before_terminal_cas(id, move || {
                    cas_store::SqliteArtifactStore::open(&root).unwrap()
                        .revoke(&report, "nocode-supervisor-session", "Report withdrawn").unwrap();
                });
            }
            _ => {}
        }
        let raced = matches!(
            case, "reference-revised-during-close" | "republished-during-final-write" | "revoked-during-update-close"
                | "revoked-at-final-cas-close" | "revoked-at-final-cas-update"
        );
        let request = if matches!(case, "update-route" | "revoked-during-update-close" | "revoked-at-final-cas-update") {
            serde_json::json!({"action": "update", "id": id, "status": "closed"})
        } else {
            request
        };
        let proof_reference_revised = matches!(
            case, "approved" | "rejected" | "chore" | "demo-feature" | "reference-revised-before-launch"
        );
        let mut parked = f.task(id);
        if proof_reference_revised {
            parked.external_ref = Some("https://example.test/deploys/revised".into());
        }
        parked.status = TaskStatus::AwaitingMerge;
        f.put(&parked);
        let response = call(&f.supervisor, request).await;
        let closed = f.task(id).status == TaskStatus::Closed;
        let approval_still_covers = matches!(
            case, "unchanged" | "unpublished-draft" | "peer-report-imported" | "peer-report-importing" | "chore"
                | "active-dispatch-without-recorded-proof" | "legacy-mcp-close" | "update-route" | "withdrawn-after-close-then-replayed"
        );
        if closed != approval_still_covers {
            wrong.push(format!("{case}: closed={closed}: {response}"));
        } else if case == "reference-revised-during-close" && f.task(id).external_ref.as_deref() != Some(revised) {
            wrong.push(format!("{case}: the concurrent reference was overwritten: {response}"));
        } else if case == "withdrawn-after-close-then-replayed" {
            artifacts.revoke(&published.id, "nocode-supervisor-session", "Report withdrawn").unwrap();
            let replay = call(&f.supervisor, serde_json::json!({"action": "close", "id": id, "reason": "Report published"})).await;
            let review = cas_store::get_verification_dispatch(&f.cas_dir(), &reviewed.id).unwrap().state;
            if review != cas_types::VerificationDispatchState::Resolved || f.task(id).status != TaskStatus::Closed {
                wrong.push(format!("{case}: replay left the review {review:?}: {replay}"));
            }
        } else if !closed && !raced && case != "rejected"
            && cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap().id == reviewed.id
        {
            wrong.push(format!("{case}: no new review dispatched: {response}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// cas-b38a: a code methodology keeps the evidence measurement. A test-first
/// task with no commit of its own is not closed on evidence alone.
#[tokio::test]
async fn evidence_does_not_close_a_code_task_without_its_commits_cas_b38a() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-nc09";
    let mut task = parked_ops_task(id);
    task.execution_note = Some("test-first".into());
    f.put(&task);
    let proof = f.artifact(id);
    let response = call(
        &f.supervisor,
        serde_json::json!({
            "action": "close", "id": id, "reason": "Promotion merged and deployed",
            "evidence_only": true, "evidence_only_artifact_path": proof,
            "evidence_only_reference": PR,
        }),
    )
    .await;
    assert!(
        response.contains("EVIDENCE ONLY CLOSE REJECTED"),
        "{response}"
    );
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge);
}

/// Park accepts a pushed delivery without local fast-row receipts; CI owns
/// those checks. The normal merge requirement still applies.
#[tokio::test]
async fn park_accepts_delivery_without_fast_rows_receipt_cas_51ff() {
    for union_during_park in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        std::fs::create_dir_all(worker_path.join("scripts")).unwrap();
        std::fs::write(worker_path.join("scripts/fast-rows-pre-push.sh"), "exit 1\n").unwrap();
        std::fs::write(worker_path.join("feature.rs"), "pub fn feature() {}\n").unwrap();
        git(&worker_path, &["add", "."]);
        git(&worker_path, &["commit", "-q", "-m", "feat(cas-fr02): the feature"]);
        git(&worker_path, &["push", "-q", "--no-verify", "origin", LANE]);
        let id = "cas-fr02";
        let mut task = assigned(id, TaskType::Task, "main");
        task.notes = "Unstamped original context\n\n[2026-01-02 00:00] Worker progress".into();
        f.put(&task);
        claim(&f, id);
        if union_during_park {
            let root = f.cas_dir();
            lifecycle_race_hook::before_park(id, move || {
                let store = crate::store::open_task_store_local(&root).unwrap();
                let before = store.get(id).unwrap();
                let mut merged = before.clone();
                merged.notes = crate::cloud::syncer::pull::merge_task_notes(
                    &before.notes, "[2026-01-01 00:00] Receipt imported from another machine",
                );
                merged.updated_at = chrono::Utc::now();
                assert!(store.update_from_sync(&merged, &before).unwrap().is_some());
                let current = serde_json::to_value(store.get(id).unwrap()).unwrap();
                let before = serde_json::to_value(before).unwrap();
                let changed: Vec<_> = before.as_object().unwrap().iter()
                    .filter_map(|(key, value)| (current.get(key) != Some(value)).then_some(key.as_str()))
                    .collect();
                assert_eq!(changed, ["notes", "updated_at"], "audit the actual sync write");
            });
        }
        let close = serde_json::json!({"action": "close", "id": id, "reason": "Delivered"});

        let parked = call(&f.worker, close.clone()).await;
        assert!(parked.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parked}");
        assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{parked}");
        if union_during_park {
            assert!(f.task(id).notes.contains("Receipt imported from another machine"));
            assert!(f.task(id).notes.contains("Unstamped original context"));
        }

        let again = call(&f.worker, close).await;
        assert!(again.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "unmerged work must not close: {again}");
        assert_ne!(f.task(id).status, TaskStatus::Closed, "{again}");
    }
}

/// Release preparation used a suffixed promotion branch, while the worker's
/// plain lane still holds another task. The canonical task branch never existed.
fn promotion_receipt(f: &Fixture, id: &str) -> (String, String) {
    let mut task = assigned(id, TaskType::Chore, "main");
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PROOF.into());
    f.put(&task);
    claim(f, id);
    let promo = format!("{LANE}-{id}-promo");
    git(f.dir.path(), &["checkout", "-q", "-b", &promo, "main"]);
    std::fs::write(f.dir.path().join("release.md"), "promotion receipt\n").unwrap();
    git(f.dir.path(), &["add", "release.md"]);
    git(f.dir.path(), &["commit", "-q", "-m", &format!("chore({id}): prepare promotion")]);
    git(f.dir.path(), &["push", "-q", "origin", &promo]);
    let receipt = git(f.dir.path(), &["rev-parse", "HEAD"]);
    git(f.dir.path(), &["checkout", "-q", "main"]);
    git(f.dir.path(), &["merge", "-q", "--no-ff", &promo, "-m", &format!("Merge promotion {id}")]);
    git(f.dir.path(), &["push", "-q", "origin", "main"]);
    (receipt, promo)
}

#[tokio::test]
async fn merged_promotion_receipt_closes_without_canonical_branch_gh1202() {
    for remove_promo in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let id = "cas-b302";
        let (receipt, promo) = promotion_receipt(&f, id);
        if remove_promo {
            git(f.dir.path(), &["branch", "-D", &promo]);
            git(f.dir.path(), &["push", "-q", "origin", "--delete", &promo]);
        }
        let response = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Promotion shipped",
            "commit_receipt": receipt, "merged_into": "main", "external_ref": PROOF,
        })).await;
        assert_closed_without_lane(&f, id, &response);
        assert!(!f.task(id).deliverables.merge_conflicted, "{response}");
    }
}







/// Starting read-only verification can allocate a task branch from a reused
/// lane. That branch still contains only another task's commits.
#[tokio::test]
async fn no_code_qa_on_foreign_task_branch_closes_on_portable_proof_gh1177() {
    for (target, reference, parked) in [
        ("main", PR, false),
        ("staging", "art-3ddfce77", false),
        ("staging", PR, true),
    ] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, target);
        let id = "cas-f177";
        let branch = format!("{LANE}-{id}");
        git(f.dir.path(), &["branch", &branch, LANE]);
        git(f.dir.path(), &["push", "-q", "origin", &branch]);
        let mut task = assigned(id, TaskType::Task, target);
        task.execution_note = Some("no-code".into());
        task.external_ref = Some(reference.into());
        if parked {
            task.status = TaskStatus::AwaitingMerge;
            task.deliverables.parked_branch = Some(branch);
            task.deliverables.factory_branch_anchor = Some(f.foreign_tip.clone());
            task.deliverables.merge_conflicted = true;
        }
        f.put(&task);
        claim(&f, id);
        let response = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Read-only functional verification passed",
        })).await;
        assert_closed_without_lane(&f, id, &response);
        let closed = f.task(id);
        assert_eq!(closed.external_ref.as_deref(), Some(reference), "{response}");
        assert!(!closed.deliverables.merge_conflicted, "{response}");
    }
}

/// GH #2247: a supplemental read-only wait must resume without replacing the
/// exact proof already submitted for the no-code delivery.
#[tokio::test]
async fn blocked_supplemental_work_resumes_without_invalidating_proof_gh2247() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.save(&f.cas_dir()).unwrap();
    let id = "cas-bd3d";
    let mut task = assigned(id, TaskType::Task, "main");
    task.priority = cas_types::Priority(0);
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PROOF.into());
    f.put(&task);
    claim(&f, id);
    call(&f.worker, serde_json::json!({
        "action":"close", "id":id, "reason":"Read-only delivery submitted for review",
    })).await;
    let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id)
        .unwrap().expect("close must submit an exact verification boundary");
    let delivery = cas_store::get_latest_worker_delivery(&f.cas_dir(), id).unwrap();
    let before = f.task(id);
    call(&f.worker, serde_json::json!({"action":"update", "id":id, "status":"blocked"})).await;
    assert_eq!(f.task(id).status, TaskStatus::Blocked);

    // An operational resume must not reopen or change the reviewed scope.
    for update in [
        serde_json::json!({"action":"update", "id":id, "status":"open"}),
        serde_json::json!({"action":"update", "id":id, "status":"blocked", "title":"New scope"}),
    ] {
        let error = f.worker.task(Parameters(serde_json::from_value(update).unwrap())).await.unwrap_err();
        assert!(error.message.contains("[G-29]"), "{error:?}");
        assert_eq!(f.task(id).status, TaskStatus::Blocked);
    }
    // After the supervisor approves supplemental work, start resumes it
    // directly; findings stay in notes rather than replacing the proof.
    call(&f.supervisor, serde_json::json!({
        "action":"notes", "id":id, "note_type":"decision",
        "notes":"Supplemental read-only fixture approved within the existing scope",
    })).await;
    call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    let resumed = f.task(id);
    assert_eq!(resumed.status, TaskStatus::InProgress);
    assert_eq!(resumed.external_ref, before.external_ref);
    assert_eq!(resumed.title, before.title);
    assert_eq!(serde_json::to_value(resumed.deliverables).unwrap(),
        serde_json::to_value(before.deliverables).unwrap());
    assert_eq!(serde_json::to_value(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap()).unwrap(),
        serde_json::to_value(Some(dispatch)).unwrap());
    assert_eq!(serde_json::to_value(cas_store::get_latest_worker_delivery(&f.cas_dir(), id).unwrap()).unwrap(),
        serde_json::to_value(delivery).unwrap());
}

#[tokio::test]
async fn no_code_qa_evidence_on_foreign_task_branch_measures_no_code_paths_gh1177() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "staging");
    let id = "cas-f178";
    let branch = format!("{LANE}-{id}");
    git(f.dir.path(), &["branch", &branch, LANE]);
    let mut task = assigned(id, TaskType::Task, "staging");
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PR.into());
    f.put(&task);
    let proof = f.artifact(id);
    let response = call(&f.supervisor, serde_json::json!({
        "action": "close", "id": id, "reason": "Read-only diagnosis retained as an artifact",
        "evidence_only": true, "evidence_only_artifact_path": proof,
        "evidence_only_reference": PR,
    })).await;
    assert_closed_without_lane(&f, id, &response);
    let evidence = f.task(id).deliverables.evidence_only.expect("evidence recorded");
    assert!(evidence.paths.is_empty(), "{:?}", evidence.paths);
}

#[tokio::test]
async fn no_code_task_with_own_task_branch_commit_still_refuses_gh1177() {
    for subject in ["fix(cas-f179): own delivery", "unnamed worker change"] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let id = "cas-f179";
        let branch = format!("{LANE}-{id}");
        git(f.dir.path(), &["checkout", "-q", "-b", &branch, LANE]);
        std::fs::write(f.dir.path().join("own.rs"), "pub fn own() {}\n").unwrap();
        git(f.dir.path(), &["add", "own.rs"]);
        git(f.dir.path(), &["commit", "-q", "-m", subject]);
        git(f.dir.path(), &["push", "-q", "origin", &branch]);
        git(f.dir.path(), &["checkout", "-q", "main"]);
        let mut task = assigned(id, TaskType::Task, "main");
        task.execution_note = Some("no-code".into());
        task.external_ref = Some(PR.into());
        f.put(&task);
        claim(&f, id);
        let response = call(&f.worker, serde_json::json!({
            "action": "close", "id": id, "reason": "Claims read-only verification",
        })).await;
        assert_ne!(f.task(id).status, TaskStatus::Closed, "{subject}: {response}");
        assert!(response.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{subject}: {response}");
    }
}

#[tokio::test]
async fn pending_close_dispatch_suppresses_only_its_watchdog_relay_cas_31d9d() {
    const SESSION: &str = "pending-close-31d9d";
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    env.set("CAS_FACTORY_SESSION", SESSION);
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.save(&f.cas_dir()).unwrap();
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    for id in ["nocode-worker-session", "nocode-supervisor-session"] {
        let mut agent = agents.get(id).unwrap();
        agent.factory_session = Some(SESSION.into());
        agents.update(&agent).unwrap();
    }
    let mut task = assigned("cas-31d9d-pending", TaskType::Spike, "main");
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PROOF.into());
    f.put(&task);
    claim(&f, &task.id);
    let pending = call(&f.worker, serde_json::json!({
        "action":"close", "id":task.id, "reason":"Read-only investigation complete",
    })).await;
    let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), &task.id)
        .unwrap().unwrap_or_else(|| panic!("{pending}"));
    assert_eq!(dispatch.state, cas_types::VerificationDispatchState::Pending);
    assert!(crate::mcp::tools::core::task::close_refusal::current(
        open_task_store(&f.cas_dir()).unwrap().as_ref(), &f.task(&task.id),
    ).unwrap().is_some());

    let mut epic = assigned("cas-31d9d-other-gate", TaskType::Epic, "main");
    epic.assignee = Some("supervisor".into());
    epic.deliverables.phase_outcome = Some(serde_json::json!({
        "target":{"completed":{"min":1}}, "evidence":null,
    }));
    f.put(&epic);
    let refused = call(&f.supervisor, serde_json::json!({
        "action":"close", "id":epic.id, "reason":"Delivered work is ready",
    })).await;
    let refusal = crate::mcp::tools::core::task::close_refusal::current(
        open_task_store(&f.cas_dir()).unwrap().as_ref(), &f.task(&epic.id),
    ).unwrap().unwrap_or_else(|| panic!("{refused}"));
    assert_eq!(refusal.code, "phase_outcome_gate");
    let journals = f.cas_dir().join("close-continuations");
    std::fs::create_dir_all(&journals).unwrap();
    std::fs::write(journals.join("late-31d9d.json"), serde_json::json!({
        "id": "late-31d9d", "task_id": epic.id, "owner": null, "session": SESSION, "failed": true,
        "note": format!("A close answered IN_PROGRESS before its handler finished. Result: refused: {refused}"),
    }).to_string()).unwrap();
    crate::mcp::tools::service::close_continuation::recover(&f.cas_dir());
    assert!(f.task(&epic.id).notes.contains("CLOSE_OUTCOME: continuation=late-31d9d"));
    assert!(crate::store::open_supervisor_queue_store(&f.cas_dir()).unwrap().list_pending(SESSION).unwrap().iter()
        .all(|notice| !notice.payload.contains("close_continuation_failed")));
    let queue = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap();
    let sweep = |at| crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&f.cas_dir(), SESSION, at);
    let relays = || queue.peek_all(100).unwrap().into_iter()
        .filter(|row| row.prompt.contains("progress_close_refused")).collect::<Vec<_>>();
    for minutes in [0, 45, 90] {
        sweep(dispatch.requested_at + chrono::Duration::minutes(minutes));
    }
    let rows = relays();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].target, "supervisor");
    assert!(rows[0].prompt.contains(&epic.id));
    assert!(queue.peek_all(100).unwrap().iter().all(|row| row.target != "operator"));

    cas_store::timeout_verification_dispatch(&f.cas_dir(), &task.id, dispatch.deadline_at).unwrap();
    sweep(dispatch.deadline_at);
    let rows = relays();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows.iter().filter(|row| row.prompt.contains(&task.id)).count(), 1);
}

#[tokio::test]
async fn approved_blocked_no_code_update_guides_supervisor_close_gh1710() {
    use cas_store::VerificationStore;
    use cas_types::{Verification, VerificationDispatchState, VerificationProvenance};

    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let cas_dir = f.cas_dir();
    let mut config = crate::config::Config::load(&cas_dir).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.save(&cas_dir).unwrap();
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    let id = "cas-bcf8";
    let mut task = assigned(id, TaskType::Spike, "main");
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PROOF.into());
    f.put(&task);
    claim(&f, id);
    let pending = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Investigation complete",
    })).await;
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, id)
        .unwrap().unwrap_or_else(|| panic!("{pending}"));
    assert_eq!(dispatch.state, VerificationDispatchState::Pending);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let blocked = call(&f.supervisor, serde_json::json!({
        "action": "update", "id": id, "status": "blocked", "reason": "Waiting for review",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::Blocked, "{blocked}");

    let supervisor = "nocode-supervisor-session";
    let mut verdict = Verification::approved("ver-1710".into(), id.into(), "Report reviewed".into());
    verdict.provenance = VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some(supervisor.into());
    verdict.issuer_agent_id = verdict.agent_id.clone();
    verdict.dispatch_id = Some(dispatch.id.clone());
    cas_store::SqliteVerificationStore::open(&cas_dir).unwrap().add(&verdict).unwrap();
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    cas_store::resolve_verification_dispatch_with_conn(&conn, &dispatch.id, supervisor, None, true).unwrap();

    let resume = serde_json::json!({
        "action": "update", "id": id, "status": "in_progress", "state_patch": {"blocked_hold": null},
    });
    let mut rework = resume.clone();
    rework["title"] = "Change reviewed scope".into();
    let rework = f.supervisor.task(Parameters(serde_json::from_value(rework).unwrap()))
        .await.expect_err("rework requires a fresh proof cycle");
    assert!(crate::gates::codes_in(&rework.message).contains(&"G-29"));
    assert!(rework.message.split_whitespace().any(|parameter| parameter == "action=reopen"));
    assert_eq!(f.task(id).title, task.title);

    let refusal = f.supervisor.task(Parameters(serde_json::from_value(resume).unwrap()))
        .await.expect_err("approved proof still locks the status update");
    assert!(crate::gates::codes_in(&refusal.message).contains(&"G-29"));
    assert_eq!(f.task(id).status, TaskStatus::Blocked);
    let request = refusal.message.split('`')
        .filter_map(|span| span.split_once("task "))
        .find_map(|(_, payload)| serde_json::from_str(payload).ok())
        .unwrap_or_else(|| panic!("missing recovery payload: {refusal:?}"));
    let closed = call(&f.supervisor, request).await;
    assert_eq!(f.task(id).status, TaskStatus::Closed, "{closed}");
    assert_eq!(cas_store::get_latest_verification_dispatch(&cas_dir, id).unwrap().unwrap().id, dispatch.id);
    assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &dispatch.id).unwrap().state, VerificationDispatchState::Resolved);
}

/// GH #1930: the real close dispatch's approved verdict must release the
/// no-code worker without a second close or a supervisor recovery turn.
#[tokio::test]
async fn approved_no_code_dispatch_closes_and_releases_claim_gh1930() {
    let mut env = TestEnvGuard::temp_home();
    for case in ["approved", "inline", "rejected", "foreign", "stale", "changed-proof", "respawned", "reclaimed", "blocked"] {
        let f = fixture(&mut env, "main");
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let id = "cas-ea5d";
        let mut task = assigned(id, TaskType::Spike, "main");
        if case != "inline" {
            task.execution_note = Some("no-code".into());
            task.external_ref = Some(PROOF.into());
        }
        f.put(&task);
        claim(&f, id);
        let cloud = fixture_cloud(&f).await;
        let artifact = if case == "approved" {
            let artifact = publish_report(&f, &cloud, id, "QA report approved for closure\n").await;
            let mut task = f.task(id);
            task.external_ref = Some(format!("artifact:{}", artifact.id));
            f.put(&task);
            Some(artifact)
        } else { None };
        let mut request = serde_json::json!({
            "action":"close", "id":id, "reason":"Portable investigation report published",
        });
        if case == "inline" {
            request["execution_note"] = "no-code".into();
            request["external_ref"] = PROOF.into();
        }
        let pending = call(&f.worker, request.clone()).await;
        let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id)
            .unwrap().unwrap_or_else(|| panic!("{case}: {pending}"));
        if let Some(artifact) = artifact {
            let proof = super::super::super::report_proof::ReportProof::recorded(&f.cas_dir(), &dispatch.id)
                .unwrap().unwrap();
            assert_eq!(proof.external_ref, f.task(id).external_ref);
            assert_eq!(proof.artifacts, vec![(artifact.id, artifact.sha256)]);
        }
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{case}: {pending}");
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        assert!(agents.get_lease(id).unwrap().is_some());
        let foreign = assigned("cas-other", TaskType::Spike, "main");
        f.put(&foreign);
        let foreign = f.task(&foreign.id);
        if case == "stale" {
            cas_store::timeout_verification_dispatch(&f.cas_dir(), id, dispatch.deadline_at).unwrap();
            let renewed = call(&f.worker, request).await;
            assert_ne!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap().id,
                dispatch.id, "{renewed}");
        } else if case == "changed-proof" {
            let mut changed = f.task(id);
            changed.external_ref = Some("artifact:replacement-report".into());
            f.put(&changed);
        }
        if case == "blocked" {
            let mut blocked = f.task(id);
            blocked.status = TaskStatus::Blocked;
            blocked.notes.push_str(&format!("\n[{}] 🚫 BLOCKER Waiting on the operator's scope decision", chrono::Utc::now().format("%Y-%m-%d %H:%M")));
            f.put(&blocked);
        }
        if matches!(case, "respawned" | "reclaimed") {
            let mut retired = agents.get("nocode-worker-session").unwrap();
            retired.status = cas_types::AgentStatus::Shutdown;
            agents.update(&retired).unwrap();
            let (session, name) = if case == "respawned" { ("nocode-worker-session-2", WORKER) } else { ("other-worker-session", "other-worker") };
            agents.register(&Agent::new_with_role(session.into(), name.into(), AgentRole::Worker)).unwrap();
            if case == "reclaimed" {
                agents.release_lease_for_task(id, "reclaimed by another worker").unwrap();
            }
            let claimed = agents.try_claim(id, session, 1800, Some("respawn")).unwrap();
            assert!(matches!(claimed, cas_types::ClaimResult::Success(_)), "{case}: {claimed:?}");
        }
        let latest = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap();
        let approval = serde_json::json!({
            "action":"add", "task_id":if case == "foreign" { "cas-other" } else { id },
            "dispatch_id":dispatch.id,
            "status":if case == "rejected" { "rejected" } else { "approved" },
            "summary":"Portable report reviewed",
        });
        let result = f.supervisor.verification(Parameters(serde_json::from_value(approval.clone()).unwrap())).await;
        let closed = f.task(id);
        if case == "foreign" {
            assert!(result.is_err() || result.as_ref().unwrap().is_error == Some(true), "{case}: {result:?}");
        } else {
            assert!(!result.as_ref().unwrap().is_error.unwrap_or(false), "{case}: {result:?}");
        }
        if matches!(case, "foreign" | "stale") {
            assert_eq!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap(), latest);
            assert!(closed.pending_verification);
            if case == "stale" {
                // Historical review remains auditable without spending the
                // newer dispatch, clearing its pending flag or closing its task.
                let historical = cas_store::get_verification_for_dispatch(&f.cas_dir(), &dispatch.id).unwrap().unwrap();
                assert_eq!(historical.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
                assert_eq!(historical.status, cas_types::VerificationStatus::Approved);
            }
        }
        if matches!(case, "approved" | "inline" | "respawned") {
            assert_eq!(closed.status, TaskStatus::Closed, "{case}: {result:?}");
            assert!(!closed.pending_verification);
            assert!(agents.get_lease(id).unwrap().is_none());
            assert!(closed.deliverables.no_delivery_close_intent.is_none());
            let history = agents.get_lease_history(id, None).unwrap();
            let queue = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap();
            assert!(queue.peek_for_targets(&[WORKER], None, 50).unwrap().is_empty());
            let notices = queue.peek_all(50).unwrap().len();
            f.supervisor.verification(Parameters(serde_json::from_value(approval.clone()).unwrap())).await.unwrap();
            assert_eq!(f.task(id).closed_at, closed.closed_at);
            assert_eq!(agents.get_lease_history(id, None).unwrap().len(), history.len());
            assert_eq!(queue.peek_all(50).unwrap().len(), notices);
        } else {
            assert_ne!(closed.status, TaskStatus::Closed, "{case}: {result:?}");
            assert!(agents.get_lease(id).unwrap().is_some());
        }
        if matches!(case, "reclaimed" | "blocked") {
            let queue = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap();
            let wakes = |queue: &dyn cas_store::PromptQueueStore| queue.peek_all(50).unwrap().into_iter()
                .filter(|row| row.prompt.contains("close stranded") && row.prompt.contains(id))
                .map(|row| row.target).collect::<Vec<_>>();
            assert_eq!(wakes(queue.as_ref()), vec!["supervisor".to_string()], "{result:?}");
            f.supervisor.verification(Parameters(serde_json::from_value(approval.clone()).unwrap())).await.unwrap();
            assert_eq!(wakes(queue.as_ref()).len(), 1, "a retried verdict does not wake twice");
        }
        assert!(closed.deliverables.factory_branch_anchor.is_none());
        assert_eq!(serde_json::to_value(f.task("cas-other")).unwrap(), serde_json::to_value(&foreign).unwrap());
        assert_eq!(git(f.dir.path(), &["rev-parse", LANE]), f.foreign_tip);
    }
}

/// GH #2256: a peer review keeps its original empty source when a new
/// supervisor owns the Open task. Approval never erases reachable delivery.
#[tokio::test]
async fn approved_peer_review_no_delivery_missing_supervisor_lane_cas_e0ee() {
    let mut env = TestEnvGuard::temp_home();
    for case in ["unchanged", "missing", "foreign-tip", "remote-own", "bound-own"] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let id = "cas-e0ee";
        let source = if case == "foreign-tip" {
            "factory/nocode-worker-cas-e0ee"
        } else { "factory/peer-reviewer" };
        let side = "factory/earlier-review-work";
        let base = git(repo, &["rev-parse", "main"]);
        if case == "foreign-tip" {
            // cas-f8f8: the per-task source is gone, while the reusable
            // worker lane belongs to another task and must remain untouched.
            assert!(git(repo, &["for-each-ref", "--format=%(refname)",
                &format!("refs/heads/{source}"), &format!("refs/remotes/origin/{source}")]).is_empty());
            assert_eq!(git(repo, &["log", "-1", "--format=%s", LANE]), OTHER);
        } else {
            git(repo, &["branch", source, "main"]);
        }
        let own = if case.ends_with("own") {
            let checkout = f.cas_dir().join("worktrees").join(WORKER);
            git(&checkout, &["checkout", "-q", "-b", side, "main"]);
            git(&checkout, &["commit", "-q", "--allow-empty", "-m", "fix(cas-e0ee): earlier delivery"]);
            let own = git(&checkout, &["rev-parse", "HEAD"]);
            git(&checkout, &["push", "-q", "origin", side]);
            git(&checkout, &["checkout", "-q", LANE]);
            git(repo, &["branch", "-D", side]);
            Some(own)
        } else { None };
        if case == "missing" {
            git(repo, &["branch", "-D", source]);
        }
        let mut task = assigned(id, TaskType::Task, "main");
        task.status = TaskStatus::Open;
        let source_assignee = if case == "foreign-tip" { WORKER } else { "peer-reviewer" };
        task.assignee = Some(if case == "foreign-tip" { WORKER } else { "nocode-supervisor-session" }.into());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(),
            assignee: source_assignee.into(), branch: source.into(), base_sha: base,
        });
        let original_start = task.deliverables.factory_branch_start.clone();
        f.put(&task);
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        config.set("verification.enabled", "true").unwrap();
        config.save(&f.cas_dir()).unwrap();
        let boundary = if case == "bound-own" {
            cas_types::VerificationProofBoundary::task_at(
                super::super::super::repository_proof::capture_repository_proof_with_anchors(
                    repo, repo, vec![own.clone().unwrap()],
                ).unwrap(),
            )
        } else { cas_types::VerificationProofBoundary::task() };
        let dispatch = cas_store::create_verification_dispatch_bound(
            &f.cas_dir(), id, "nocode-supervisor-session", "nocode-supervisor-session",
            &boundary, chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let mut verdict = cas_types::Verification::approved(
            format!("ver-review-{case}"), id.into(), "Read-only review approved".into(),
        );
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("nocode-supervisor-session".into());
        verdict.issuer_agent_id = verdict.agent_id.clone();
        verdict.dispatch_id = Some(dispatch.id.clone());
        use cas_store::VerificationStore;
        cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&verdict).unwrap();
        let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(
            &conn, &dispatch.id, "nocode-supervisor-session", None, true,
        ).unwrap();
        let response = call(&f.supervisor, serde_json::json!({
            "action":"close", "id":id, "no_delivery":true,
            "reason":"Peer review completed without code delivery",
        })).await;
        if let Some(own) = own {
            assert_eq!(f.task(id).status, TaskStatus::Open, "{case}: {response}");
            assert!(response.contains("G-47"), "{case}: {response}");
            // SHA and ref are actionable delivery data, independent of prose.
            assert!(response.contains(&own), "{case}: {response}");
            assert!(response.contains(&format!("refs/remotes/origin/{side}")), "{case}: {response}");
        } else {
            assert_closed_without_lane(&f, id, &response);
            assert_eq!(f.task(id).deliverables.factory_branch_start, original_start);
            assert!(f.task(id).deliverables.factory_branch_anchor.is_none());
            if case == "foreign-tip" {
                assert_eq!(git(repo, &["rev-parse", LANE]), f.foreign_tip);
                assert_eq!(git(repo, &["rev-parse", &format!("origin/{LANE}")]), f.foreign_tip);
            }
        }
    }
}
