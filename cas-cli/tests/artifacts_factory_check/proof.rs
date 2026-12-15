impl PeerReviewer {
    /// One merge attempt: the verification dispatch it held on, or its refusal.
    pub(crate) fn attempt(&self) -> Result<String, String> {
        let core = crate::mcp::CasCore::with_daemon(self.root.clone(), None, None);
        core.set_agent_id_for_testing("owner".into());
        core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
            "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor)).unwrap();
        let held = core.prepare_premerge_verification(&self.task, &self.repo, "factory/w", "main");
        assert!(held.is_err(), "an unreviewed delivery cannot merge");
        match cas_store::get_latest_verification_dispatch(&self.root, &self.task.id).unwrap() {
            Some(dispatch) => Ok(dispatch.id),
            None => Err(format!("{:?}", held.err())),
        }
    }
}

    /// cas-e556: a ledger parked on one machine cites two same-named captures
    /// in different directories. The merge machine holds only the fetched
    /// artifacts (flat `art-<id>-<leaf>`), yet `cas qa ledger check` and the
    /// close-time ledger gate admit it with no manual copy, and each capture
    /// keeps its own bytes. The publishing machine gets no such help: a capture
    /// deleted there stays refused (the negative control).
    #[tokio::test(flavor = "multi_thread")]
    async fn fetched_ledger_evidence_resolves_at_cited_paths_on_the_merge_machine_cas_e556() {
        use wiremock::matchers::body_partial_json;
        const A: &[u8] = b"{\"base\":\"a\"}";
        const B: &[u8] = b"{\"base\":\"b\"}";
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let server = MockServer::start().await;
        let task = cas_types::Task::new("cas-e556-fixture".into(), "parked elsewhere".into());
        let publisher = PeerReviewer::new(&server.uri(), task);
        let row = |id: &str, cited: &str| format!(
            "| {id} | home | ok [source: a.rs:1] | visible: ok | PASS | fixture | {cited} | - |\n");
        let ledger = format!("schema: 2\ncovers: cas-e556-fixture\n\
            cells=2; PASS=2; FAIL=0; NOT EXERCISED=0; NOT A ROUTE=0\nlabels: fixture=2\n\n\
            | id | cell | expected | observed | verdict | label | evidence path | defect task |\n\
            | --- | --- | --- | --- | --- | --- | --- | --- |\n{}{}",
            row("M01", "bases/a/baseline.json"), row("M02", "bases/b/baseline.json"));
        let evidence: [(&str, &[u8]); 3] = [
            ("LEDGER.md", ledger.as_bytes()), ("bases/a/baseline.json", A), ("bases/b/baseline.json", B)];
        for (index, (name, bytes)) in evidence.iter().enumerate() {
            let leaf = Path::new(name).file_name().unwrap().to_str().unwrap();
            Mock::given(method("POST")).and(path("/api/artifacts/begin"))
                .and(body_partial_json(serde_json::json!({"name": leaf, "sha256": format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(bytes))})))
                .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "artifact_id": format!("cloud-{index}"),
                    "upload_url": format!("{}/blob/{index}", server.uri()), "required_headers": {}})))
                .mount(&server).await;
            Mock::given(method("PUT")).and(path(format!("/blob/{index}")))
                .respond_with(ResponseTemplate::new(200)).mount(&server).await;
            Mock::given(method("POST")).and(path(format!("/api/artifacts/cloud-{index}/complete")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null})))
                .mount(&server).await;
            Mock::given(method("GET")).and(path(format!("/api/artifacts/cloud-{index}/url")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "artifact_id": format!("cloud-{index}"),
                    "url": format!("{}/blob/{index}", server.uri()), "size_bytes": bytes.len()})))
                .mount(&server).await;
            Mock::given(method("GET")).and(path(format!("/blob/{index}")))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec()))
                .mount(&server).await;
        }
        env.set("CAS_ROOT", &publisher.root);
        for (name, bytes) in &evidence {
            let file = publisher.evidence_dir().join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        }
        let checked = crate::qa_ledger::check(&publisher.evidence_dir().join("LEDGER.md"), 1);
        assert!(checked.ok, "{:?}", checked.diagnostics);
        let (parked, publisher) = tokio::task::spawn_blocking(move || {
            publish_routed_evidence(&publisher.root, &publisher.task, &publisher.repo).unwrap();
            let parked = crate::store::open_task_store(&publisher.root).unwrap().get(&publisher.task.id).unwrap();
            (parked, publisher)
        }).await.unwrap();
        let manifest = parked.notes.lines().find_map(|line| {
            serde_json::from_str::<EvidenceSync>(line.strip_prefix(EVIDENCE_SYNC)?).ok()
        }).expect("the park records its manifest");
        let published: Vec<(String, String)> = manifest.files.iter()
            .map(|file| (file.name.clone(), file.artifact_id.clone().expect("every capture is published"))).collect();
        assert_eq!(published.len(), evidence.len());

        // The merge machine: `artifact action=fetch` for each id, nothing else.
        let owner = PeerReviewer::new(&server.uri(), parked.clone());
        // A synced store keeps proof references as trusted notes only.
        {
            let owner_tasks = crate::store::open_task_store(&owner.root).unwrap();
            for line in parked.notes.lines().filter(|line| line.starts_with(MARKER)) {
                owner_tasks.append_trusted_note(&owner.task.id, line).unwrap();
            }
        }
        let owner_dir = owner.evidence_dir();
        assert_ne!(owner_dir, publisher.evidence_dir());
        env.set("CAS_ROOT", &owner.root);
        let (owner_root, owner_task) = (owner.root.clone(), owner.task.clone());
        let ledger_copy = tokio::task::spawn_blocking({
            let owner_dir = owner_dir.clone();
            move || {
                let mut ledger_copy = None;
                for (name, id) in &published {
                    let (_, flat) = fetch_task(&owner_root, &owner_task.id, id).unwrap();
                    assert_eq!(flat.parent(), Some(owner_dir.as_path()), "{name}");
                    if name == "LEDGER.md" { ledger_copy = Some(flat); }
                }
                let ledger_copy = ledger_copy.expect("the ledger was fetched");
                assert!(!owner_dir.join("bases").exists() && !owner_dir.join("LEDGER.md").exists());
                // Before the fix, the cited paths held nothing and the ledger was refused.
                let before = crate::qa_ledger::check(&ledger_copy, 1);
                assert!(before.diagnostics.iter().any(|d| d.code == "capture"), "{:?}", before.diagnostics);

                let report = crate::cli::qa_ledger::check_task(&owner_root, &ledger_copy, &owner_task);
                assert!(report.ok, "{:?}", report.diagnostics);
                for (name, bytes) in [("bases/a/baseline.json", A), ("bases/b/baseline.json", B)] {
                    assert_eq!(std::fs::read(owner_dir.join(name)).unwrap(), bytes, "{name}");
                }

                // The merge gate reads the ledger at its canonical path.
                std::fs::remove_dir_all(owner_dir.join("bases")).unwrap();
                let gate = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::ledger_preflight(
                    &owner_root, &owner_task, true);
                assert!(gate.is_ok(), "{gate:?}");
                assert!(owner_dir.join("LEDGER.md").is_file());
                for (name, bytes) in [("bases/a/baseline.json", A), ("bases/b/baseline.json", B)] {
                    assert_eq!(std::fs::read(owner_dir.join(name)).unwrap(), bytes, "{name}");
                }
                ledger_copy
            }
        }).await.unwrap();
        assert!(ledger_copy.is_file());

        // Negative control: the publisher's own missing capture is the ledger's
        // refusal, never revived from the park's manifest.
        env.set("CAS_ROOT", &publisher.root);
        let publisher_root = publisher.root.clone();
        let missing = publisher.evidence_dir().join("bases/a/baseline.json");
        tokio::task::spawn_blocking(move || {
            std::fs::remove_file(&missing).unwrap();
            let refused = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::ledger_preflight(
                &publisher_root, &parked, true).unwrap_err();
            assert!(crate::gates::codes_in(&refused).contains(&"G-52"), "{refused}");
            assert!(!missing.exists());
        }).await.unwrap();
    }
