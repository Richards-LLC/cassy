//! Artifact proof publication, peer evidence and park tests, moved from
//! `cas_factory_ops::artifacts::proof`: they resolve evidence directories,
//! build routes and premerge verification through the application host.

use std::path::{Path, PathBuf};

use cas_store::{PublishedArtifact, SqliteArtifactStore};
use cas_types::ArtifactRef;

use crate::artifacts::proof::manifest::*;
use crate::artifacts::proof::*;
use crate::artifacts::{Application, ArtifactPolicy, digest_file};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};

/// GH #2292: file-count growth belongs in an artifact, never a task row.
/// Both the full manifest and optional failures retain their detail while
/// the synced summary stays bounded and the peer restores the last file.
#[tokio::test(flavor = "multi_thread")]
async fn evidence_sync_notes_stay_bounded_over_5000_files_cas_591f() {
    use wiremock::matchers::body_partial_json;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for optional_failures in [false, true] {
        let server = MockServer::start().await;
        let uploaded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        Mock::given(method("POST")).and(path("/api/artifacts/begin"))
            .and(body_partial_json(serde_json::json!({"name":"evidence-sync-report.json"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "artifact_id":"cloud-report", "upload_url":format!("{}/report",server.uri()),
                "required_headers":{},
            }))).mount(&server).await;
        let captured = uploaded.clone();
        Mock::given(method("PUT")).and(path("/report"))
            .respond_with(move |request: &wiremock::Request| {
                *captured.lock().unwrap() = request.body.clone();
                ResponseTemplate::new(200)
            }).mount(&server).await;
        Mock::given(method("POST")).and(path("/api/artifacts/cloud-report/complete"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url":null})))
            .mount(&server).await;
        Mock::given(method("GET")).and(path("/api/artifacts/cloud-report/url"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id":"cloud-report", "url":format!("{}/report",server.uri()),
            }))).mount(&server).await;
        let captured = uploaded.clone();
        Mock::given(method("GET")).and(path("/report"))
            .respond_with(move |_: &wiremock::Request| {
                ResponseTemplate::new(200).set_body_bytes(captured.lock().unwrap().clone())
            }).mount(&server).await;
        let mut task = cas_types::Task::new("cas-591f-fixture".into(), "large evidence tree".into());
        if !optional_failures {
            task.notes = format!("BUILD_ROUTE: {}", serde_json::json!({
                "source_machine_id":"peer-fixture", "key":"large-evidence", "sender_agent_id":"sup",
                "recipient_agent_id":"worker", "recipient":"worker", "free_slots":1, "load_per_cpu":null,
            }));
        }
        let parking = PeerReviewer::new(&server.uri(), task);
        env.set("CAS_ROOT", &parking.root);
        let dir = parking.evidence_dir();
        std::fs::create_dir_all(dir.join("captures")).unwrap();
        std::fs::create_dir_all(dir.join("srt/node_modules/dependency")).unwrap();
        for index in 0..5000 {
            std::fs::write(dir.join(format!("captures/{index:04}.txt")), b"").unwrap();
        }
        for index in 0..100 {
            std::fs::write(dir.join(format!("srt/node_modules/dependency/{index}.js")), b"").unwrap();
        }
        if optional_failures {
            for index in 0..96 {
                std::fs::write(dir.join(format!("optional-{index:03}-{}.log", "x".repeat(180))), b"not uploaded").unwrap();
            }
        }
        let (parked, report) = tokio::task::spawn_blocking(move || {
            publish_routed_evidence(&parking.root, &parking.task, &parking.repo).unwrap();
            let parked = crate::store::open_task_store(&parking.root).unwrap().get(&parking.task.id).unwrap();
            assert!(parked.notes.len() < 16 * 1024,
                "evidence sync appended {} bytes for 5,000 files", parked.notes.len());
            let report: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.join("evidence-sync-report.json")).unwrap()).unwrap();
            (parked, report)
        }).await.unwrap();
        assert_eq!(report["manifest"]["files"].as_array().unwrap().len(), 5000);
        assert_eq!(report["skipped"].as_array().unwrap().len(), if optional_failures { 96 } else { 0 });
        assert_eq!(report["excluded"].as_array().unwrap().len(), 1);
        let owner = PeerReviewer::new(&server.uri(), parked);
        env.set("CAS_ROOT", &owner.root);
        tokio::task::spawn_blocking(move || {
            materialize_peer_evidence(&owner.root, &owner.task).unwrap();
            assert_eq!(std::fs::read(owner.evidence_dir().join("captures/4999.txt")).unwrap(), b"");
            assert!(!owner.evidence_dir().join("srt/node_modules").exists());
        }).await.unwrap();
    }
}

/// cas-5f96: an older park must not revert a subsequently published ledger.
/// A sealed park refuses that revision; a newer park still replaces old bytes.
#[tokio::test(flavor = "multi_thread")]
async fn newer_published_ledger_survives_stale_manifest_cas_5f96() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let task = cas_types::Task::new("cas-5f96-fixture".into(), "ledger revisions".into());
    let old_bytes = b"build e5d559d1d4\n";
    let new_bytes = b"build 4e6f0d2695\n";
    let mut records = Vec::new();
    for (id, bytes, created_at) in [
        ("old", old_bytes.as_slice(), "2026-11-20T20:00:00-05:00"),
        ("new", new_bytes.as_slice(), "2026-11-21T01:30:00Z"),
    ] {
        let record = PublishedArtifact {
            id: format!("art-{id}"), task_id: task.id.clone(), name: "LEDGER.md".into(),
            mime: "text/markdown".into(), size_bytes: bytes.len() as u64,
            sha256: format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(bytes)),
            cloud_artifact_id: Some(format!("cloud-{id}")), status: "committed".into(),
            cloud_url: None, slack_permalink: None, created_at: created_at.into(), revocation: None,
        };
        Mock::given(method("GET")).and(path(format!("/api/artifacts/cloud-{id}/url")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": format!("cloud-{id}"), "url": format!("{}/blob/{id}", server.uri()),
                "size_bytes": bytes.len()})))
            .expect(2).mount(&server).await;
        Mock::given(method("GET")).and(path(format!("/blob/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec()))
            .expect(2).mount(&server).await;
        records.push(record);
    }
    let owner = PeerReviewer::new(&server.uri(), task);
    env.set("CAS_ROOT", &owner.root);
    tokio::task::spawn_blocking(move || {
        let ledger = owner.evidence_dir().join("LEDGER.md");
        std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        for strict in [false, true] {
            for (local, manifest_index, published_new, expected) in [
                (new_bytes.as_slice(), 0, true, new_bytes.as_slice()),
                (old_bytes.as_slice(), 1, true, new_bytes.as_slice()),
                (new_bytes.as_slice(), 0, false, old_bytes.as_slice()),
            ] {
                std::fs::write(&ledger, local).unwrap();
                let artifact = &records[manifest_index];
                let mut task = owner.task.clone();
                // Repeated older proof notes must not become newer revisions.
                task.notes = format!("{MARKER}{}\n{MARKER}{}\n{EVIDENCE_SYNC}{}",
                    serde_json::to_string(&records[usize::from(published_new)]).unwrap(),
                    serde_json::to_string(&records[0]).unwrap(),
                    serde_json::to_string(&EvidenceSync {
                        machine_id: "publisher".into(), root: "/publisher/evidence".into(), strict, local_only: false, report: None,
                        files: vec![SyncedFile { name: "LEDGER.md".into(),
                            sha256: artifact.sha256.clone(), artifact_id: Some(artifact.id.clone()) }],
                    }).unwrap());
                let result = materialize_peer_evidence(&owner.root, &task);
                assert_eq!(std::fs::read(&ledger).unwrap(), expected,
                    "strict={strict}, manifest={manifest_index}, published_new={published_new}");
                assert_eq!(result.is_err(), strict && manifest_index == 0 && published_new);
                if result.is_err() {
                    assert!(result.unwrap_err().contains(&records[1].id));
                }
            }
        }
    }).await.unwrap();
}

/// cas-5601: a LEDGER.md published on a peer machine and missing here is
/// restored by the real pre-merge preparation before its context digest,
/// so the first attempt reaches dispatch, and a retry fetches nothing.
#[tokio::test(flavor = "multi_thread")]
async fn peer_evidence_lands_in_the_verifier_evidence_dir_cas_5601() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let mut task = cas_types::Task::new("cas-peer".into(), "peer delivery".into());
    let bytes = crate::qa_ledger::scaffold(&task, &[], "0000000").into_bytes();
    let record = PublishedArtifact {
        id: "art-peer1".into(), task_id: "cas-peer".into(), name: "LEDGER.md".into(),
        mime: "text/markdown".into(), size_bytes: bytes.len() as u64,
        sha256: format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(&bytes)),
        cloud_artifact_id: Some("cloud-peer1".into()), status: "committed".into(),
        cloud_url: None, slack_permalink: None, created_at: "2026-11-12T03:00:00Z".into(),
        revocation: None,
    };
    task.notes = format!("[2026-11-12 03:00] Published artifact art-peer1\n{MARKER}{}",
        serde_json::to_string(&record).unwrap());
    Mock::given(method("GET")).and(path("/api/artifacts/cloud-peer1/url"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "artifact_id": "cloud-peer1", "url": format!("{}/blob", server.uri()),
            "size_bytes": bytes.len()})))
        .expect(1).mount(&server).await;
    Mock::given(method("GET")).and(path("/blob"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.clone()))
        .expect(1).mount(&server).await;
    let reviewer = PeerReviewer::new(&server.uri(), task);
    env.set("CAS_ROOT", &reviewer.root);
    env.set("CAS_AGENT_ROLE", "supervisor");

    let (first, second, evidence) = tokio::task::spawn_blocking(move || {
        (reviewer.attempt(), reviewer.attempt(), reviewer.evidence_dir())
    }).await.unwrap();
    let first = first.expect("first attempt reaches dispatch");
    assert_eq!(Ok(first), second, "the retry holds on the same dispatch");
    assert_eq!(std::fs::read(evidence.join("LEDGER.md")).unwrap(), bytes);
}
/// cas-dae1: ordinary parked deliveries carry their cited worktree logs,
/// without requiring a routed-build marker or a manual publish round trip.
/// cas-7c35: replays the evidence-family close reasons on a checkout
/// without `target` (GH #2371's pnpm repo). Only a concrete cited file is
/// required; prose, directories and illustrative paths never are. A
/// fetched `art-<id>-` copy is never republished, and every successful
/// retry replaces its evidence-sync note (GH #2322).
#[tokio::test(flavor = "multi_thread")]
async fn park_requires_only_cited_evidence_files_cas_7c35() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await; // no mocks: any upload fails
    let task = cas_types::Task::new("cas-7c35-fixture".into(), "evidence family".into());
    let owner = PeerReviewer::new(&server.uri(), task);
    env.set("CAS_ROOT", &owner.root);
    let dir = owner.evidence_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("HANDOFF.md"), b"").unwrap();
    std::fs::write(dir.join("art-1234abcd-art-5678abcd-HANDOFF.md"), b"fetched copy").unwrap();
    let d = dir.display();
    let cases: Vec<(&str, String, usize)> = vec![
        ("GH #2303", "PASS abc. Merged epic target 1234 into returned delivery 5678; both verified ancestors".into(), 0),
        ("GH #2305", format!("merged target preserving both changelog entries; logs {d}/{{a,b}}.log"), 0),
        ("GH #2337", "target already contains it; held on target.".into(), 0),
        ("cas-4b90", "Safety: writes under target/ci-impact only.".into(), 0),
        ("cas-6456", "Routed by the target/owner map (target/owner).".into(), 0),
        ("placeholder", format!("see {d}/<run>.log and {d}/\u{2026}/x.log and {d}/../escape.log"), 0),
        ("evidence dir", format!("evidence in {d} and {d}/"), 0),
        ("cited log", "Log target/runner.log, again (target/runner.log).".into(), 1),
        ("extensionless", format!("receipt {d}/RUN-OUTPUT"), 1),
    ];
    tokio::task::spawn_blocking(move || {
        for (case, reason, required) in cases {
            let mut parking = owner.task.clone();
            parking.deliverables.parked_close_reason = Some(reason);
            let outcome = publish_routed_evidence(&owner.root, &parking, &owner.repo);
            let report: EvidenceReport = serde_json::from_slice(
                &std::fs::read(dir.join(EVIDENCE_REPORT)).unwrap()).unwrap();
            assert_eq!(report.unpublished.len(), required, "{case}: {:?}", report.unpublished);
            assert_eq!(outcome.is_ok(), required == 0, "{case}: {outcome:?}");
            assert!(report.manifest.files.iter().map(|file| &file.name).chain(&report.skipped)
                .all(|name| !name.contains("art-1234abcd")), "{case}: fetched copy republished");
        }
        let notes = crate::store::open_task_store(&owner.root).unwrap().get(&owner.task.id).unwrap().notes;
        assert_eq!(notes.lines().filter(|line| line.starts_with(EVIDENCE_SYNC)).count(), 1, "{notes}");
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_park_publishes_cited_worktree_evidence_cas_dae1() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    // The second file is a literal name ending in prose punctuation, beside
    // a different file of the stripped name that must never be read.
    let cited: [(&str, &[u8]); 2] = [("runner.log", b"test: PASS fixture\n"), ("proof.log!", b"literal\n")];
    for (index, (leaf, bytes)) in cited.iter().enumerate() {
        Mock::given(method("POST")).and(path("/api/artifacts/begin"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({"name": leaf})))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "artifact_id": format!("cloud-{index}"), "upload_url": format!("{}/blob/{index}", server.uri()),
                "required_headers": {}
            }))).expect(1).mount(&server).await;
        Mock::given(method("PUT")).and(path(format!("/blob/{index}")))
            .and(wiremock::matchers::body_bytes(bytes.to_vec()))
            .respond_with(ResponseTemplate::new(200)).expect(1).mount(&server).await;
        Mock::given(method("POST")).and(path(format!("/api/artifacts/cloud-{index}/complete")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null})))
            .expect(1).mount(&server).await;
    }
    let task = cas_types::Task::new("cas-dae1-fixture".into(), "ordinary park".into());
    let mut owner = PeerReviewer::new(&server.uri(), task);
    env.set("CAS_ROOT", &owner.root);
    let log = owner.repo.join("target/runner.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    for (leaf, bytes) in cited.iter().chain([&("proof.log", b"sibling\n" as &[u8])]) {
        std::fs::write(owner.repo.join("target").join(leaf), bytes).unwrap();
    }
    std::fs::create_dir_all(owner.evidence_dir()).unwrap();
    // cas-df37: prose punctuation around a cited path is not part of it,
    // but a quoted path is verbatim and an existing exact path wins.
    // cas-dfc3: a `path:LINE[:COL]` citation reads the file it points into.
    owner.task.deliverables.parked_close_reason = Some(format!(
        "VERIFIED (target/runner.log). Log: {}. Also `target/proof.log!` and (target/proof.log!). \
         Pass at target/runner.log:1 and (target/runner.log:1:5).", log.display()));
    tokio::task::spawn_blocking(move || {
        publish_routed_evidence(&owner.root, &owner.task, &owner.repo).unwrap();
        let records = SqliteArtifactStore::open(&owner.root).unwrap().list_for_task(&owner.task.id).unwrap();
        let mut names: Vec<&str> = records.iter().map(|record| record.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["proof.log!", "runner.log"]);
        for record in &records {
            validate(record, &owner.task.id).unwrap();
            assert_eq!(record.sha256, digest_file(&owner.repo.join("target").join(&record.name)).unwrap().0);
        }
        let task = crate::store::open_task_store(&owner.root).unwrap().get(&owner.task.id).unwrap();
        assert!(records.iter().all(|record| from_notes(&task.notes, &record.id, &task.id).unwrap().is_some()));
        // Ordinary evidence is listed by task-relative path, but only a
        // routed build's manifest is strict: no new admission requirement.
        let manifest = task.notes.lines().find_map(|line| {
            serde_json::from_str::<EvidenceSync>(line.strip_prefix(EVIDENCE_SYNC)?).ok()
        }).expect("an ordinary park records its evidence manifest");
        assert!(!manifest.strict);
        // A line past the end of the cited file refuses the park.
        owner.task.deliverables.parked_close_reason = Some("Fails at target/runner.log:2".into());
        assert!(publish_routed_evidence(&owner.root, &owner.task, &owner.repo).is_err());
        let report: EvidenceReport = serde_json::from_slice(
            &std::fs::read(owner.evidence_dir().join(EVIDENCE_REPORT)).unwrap()).unwrap();
        assert_eq!(report.unpublished.len(), 1, "{:?}", report.unpublished);
    }).await.unwrap();
}

/// cas-8018 (GH #2268): a routed park parks when an uncited top-level
/// file's upload fails; the ledger and the files it cites are published,
/// the failed file is listed as unpublished, and its upload is retried
/// once. cas-fd1c (GH #2155, #2203): a nested source snapshot copied into
/// the evidence directory is listed and never uploaded.
#[tokio::test(flavor = "multi_thread")]
async fn routed_park_publishes_cited_evidence_when_an_uncited_copy_fails_gh2268() {
    use wiremock::matchers::body_partial_json;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // Delayed begin/PUT and a stalled complete reproduce an operation
    // chain that previously received a fresh timeout at every stage.
    for stalled in [true, false] {
        let server = MockServer::start().await;
        let ledger = "schema: 2\ncovers: cas-2268-fixture\n\n\
            | id | cell | expected | observed | verdict | label | evidence path | defect task |\n\
            | --- | --- | --- | --- | --- | --- | --- | --- |\n\
            | M01 | probe | ok [source: a.rs:1] | terminal: ok | PASS | fixture | green.log | - |\n";
        let evidence: [(&str, &[u8]); 4] = [
            ("LEDGER.md", ledger.as_bytes()), ("green.log", b"test: PASS\n"),
            ("brand-default-develop-light-desktop.png", b"\x89PNG old capture"),
            ("decided-before-source/apps/backend/.env.graphiti", b"NOT=evidence\n"),
        ];
        for (index, (name, _)) in evidence.iter().enumerate() {
            if name.contains('/') { continue; }
            let leaf = Path::new(name).file_name().unwrap().to_str().unwrap();
            let optional = leaf.ends_with(".png");
            if optional && !stalled {
                Mock::given(method("POST")).and(path("/api/artifacts/begin"))
                    .and(body_partial_json(serde_json::json!({"name": leaf})))
                    .respond_with(ResponseTemplate::new(503)).expect(2).mount(&server).await;
                continue;
            }
            let delay = if optional { std::time::Duration::from_secs(3) } else { std::time::Duration::ZERO };
            Mock::given(method("POST")).and(path("/api/artifacts/begin"))
                .and(body_partial_json(serde_json::json!({"name": leaf})))
                .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "artifact_id": format!("cloud-{index}"),
                    "upload_url": format!("{}/blob/{index}", server.uri()), "required_headers": {}}))
                    .set_delay(delay))
                .mount(&server).await;
            Mock::given(method("PUT")).and(path(format!("/blob/{index}")))
                .respond_with(ResponseTemplate::new(200).set_delay(delay)).mount(&server).await;
            Mock::given(method("POST")).and(path(format!("/api/artifacts/cloud-{index}/complete")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null}))
                    .set_delay(if optional { std::time::Duration::from_secs(30) } else { std::time::Duration::ZERO }))
                .mount(&server).await;
        }
        let mut task = cas_types::Task::new("cas-2268-fixture".into(), "approved routed delivery".into());
        task.notes = format!("BUILD_ROUTE: {}", serde_json::json!({
            "key": "route-1", "source_machine_id": "prowl-fixture", "sender_agent_id": "sup",
            "recipient_agent_id": "worker", "recipient": "worker", "free_slots": 1, "load_per_cpu": null}));
        let mut parking = PeerReviewer::new(&server.uri(), task);
        env.set("CAS_ROOT", &parking.root);
        for (name, bytes) in &evidence {
            let file = parking.evidence_dir().join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        }
        // GH #2203: a close that cites artifact ids and named evidence in
        // prose, beside a `--cas-root` command, reads no checkout file. The
        // citation scan admits only target/, the evidence directory and
        // artifacts paths, and skips directories.
        for name in ["Cargo.toml", "README.md", "Dockerfile", "schema.sql", ".prettierrc"] {
            std::fs::write(parking.repo.join(name), "checkout file\n").unwrap();
        }
        parking.task.deliverables.parked_close_reason = Some(format!(
            "PASS: art-0123abcd green.log Cargo.toml; cas factory worker-check --cas-root {}/.cas -- nextest run -p cas --lib",
            parking.repo.display()));
        tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            publish_routed_evidence(&parking.root, &parking.task, &parking.repo).unwrap();
            let elapsed = started.elapsed();
            eprintln!("GH2268 stalled={stalled}: publication completed in {elapsed:?}");
            assert!(elapsed <= PUBLISH_BUDGET + std::time::Duration::from_secs(5), "publication took {elapsed:?}");
            let task = crate::store::open_task_store(&parking.root).unwrap().get(&parking.task.id).unwrap();
            let manifest = task.notes.lines().find_map(|line| {
                serde_json::from_str::<EvidenceSync>(line.strip_prefix(EVIDENCE_SYNC)?).ok()
            }).expect("the park records its manifest");
            assert!(manifest.strict);
            let names: Vec<&str> = manifest.files.iter().map(|file| file.name.as_str()).collect();
            assert_eq!(names, ["LEDGER.md", "green.log"]);
            assert!(task.notes.contains("brand-default-develop-light-desktop.png"), "{}", task.notes);
            assert!(task.notes.contains("decided-before-source/apps/backend/.env.graphiti"), "{}", task.notes);
            for checkout in ["Cargo.toml", "Dockerfile", "schema.sql", ".prettierrc"] {
                assert!(!task.notes.contains(checkout), "{checkout} swept: {}", task.notes);
            }
        }).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let begins: Vec<serde_json::Value> = requests.iter()
            .filter(|request| request.url.path() == "/api/artifacts/begin")
            .map(|request| serde_json::from_slice(&request.body).unwrap()).collect();
        assert_eq!(begins[0]["name"], "LEDGER.md");
        assert_eq!(begins[1]["name"], "green.log");
        assert_eq!(begins.len(), 4, "one retry for the optional file, no upload of the source copy");
        if stalled {
            assert_eq!(requests.iter().filter(|request| request.url.path() == "/api/artifacts/cloud-2/complete").count(), 1);
        }
    }
}

/// cas-1797 (GH #2267): a routed delivery whose evidence a peer already
/// holds as committed, synced proof re-parks during a Cloud upload outage
/// by citing that exact proof. A required file with no such proof still
/// refuses the park.
#[tokio::test(flavor = "multi_thread")]
async fn routed_park_reuses_synced_peer_proof_during_an_upload_outage_gh2267() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/api/artifacts/begin"))
        .respond_with(ResponseTemplate::new(503)).mount(&server).await;
    let ledger = "schema: 2\ncovers: cas-2267-fixture\n\n\
        | id | cell | expected | observed | verdict | label | evidence path | defect task |\n\
        | --- | --- | --- | --- | --- | --- | --- | --- |\n\
        | M01 | home | ok [source: a.rs:1] | visible: ok | PASS | fixture | shots/home.png | - |\n";
    let evidence: [(&str, &[u8]); 2] = [("LEDGER.md", ledger.as_bytes()), ("shots/home.png", b"\x89PNG approved capture")];
    let mut task = cas_types::Task::new("cas-2267-fixture".into(), "approved routed delivery".into());
    task.notes = format!("BUILD_ROUTE: {}", serde_json::json!({
        "key": "route-1", "source_machine_id": "prowl-fixture", "sender_agent_id": "sup",
        "recipient_agent_id": "worker", "recipient": "worker", "free_slots": 1, "load_per_cpu": null}));
    // The proof the peer's earlier park published and its reviewer fetched.
    for (index, (name, bytes)) in evidence.iter().enumerate() {
        let record = PublishedArtifact {
            id: format!("art-peer{index}"), task_id: "cas-2267-fixture".into(),
            name: Path::new(name).file_name().unwrap().to_str().unwrap().into(),
            mime: "application/octet-stream".into(), size_bytes: bytes.len() as u64,
            sha256: format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(bytes)),
            cloud_artifact_id: Some(format!("cloud-peer{index}")), status: "committed".into(),
            cloud_url: None, slack_permalink: None, created_at: "2026-11-21T08:00:00Z".into(),
            revocation: None,
        };
        task.notes.push_str(&format!("\n{MARKER}{}", serde_json::to_string(&record).unwrap()));
    }
    let mut parking = PeerReviewer::new(&server.uri(), task);
    env.set("CAS_ROOT", &parking.root);
    for (name, bytes) in &evidence {
        let file = parking.evidence_dir().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }
    let unreviewed = parking.evidence_dir().join("shots/new.png");
    std::fs::write(&unreviewed, b"\x89PNG never published").unwrap();
    parking.task.deliverables.parked_close_reason = Some(format!("VERIFIED `{}`", unreviewed.display()));
    tokio::task::spawn_blocking(move || {
        let refused = publish_routed_evidence(&parking.root, &parking.task, &parking.repo).unwrap_err();
        assert!(refused.contains("new.png") && !refused.contains("home.png") && !refused.contains("LEDGER.md"), "{refused}");
        std::fs::remove_file(&unreviewed).unwrap();
        parking.task.deliverables.parked_close_reason = None;
        publish_routed_evidence(&parking.root, &parking.task, &parking.repo).unwrap();
        let task = crate::store::open_task_store(&parking.root).unwrap().get(&parking.task.id).unwrap();
        let manifest = task.notes.lines().find_map(|line| {
            serde_json::from_str::<EvidenceSync>(line.strip_prefix(EVIDENCE_SYNC)?).ok()
        }).expect("the park records its manifest");
        let files: Vec<(&str, Option<&str>)> = manifest.files.iter()
            .map(|file| (file.name.as_str(), file.artifact_id.as_deref())).collect();
        assert_eq!(files, [("LEDGER.md", Some("art-peer0")), ("shots/home.png", Some("art-peer1"))]);
    }).await.unwrap();
    // Only the unreviewed capture was attempted (once, plus one retry).
    let begins = server.received_requests().await.unwrap().iter()
        .filter(|request| request.url.path() == "/api/artifacts/begin").count();
    assert_eq!(begins, 2);
}

/// GH #2079: a delivery parked on one machine leaves nested captures
/// (`proof/`) and top-level logs in its task evidence directory. The merge
/// owner, holding only the synced task notes, restores each at the path the
/// ledger cites; an artifact it cannot fetch never blocks the dispatch.
/// cas-fd1c (GH #2212): a ledger citing nested captures the way the ledger
/// gate accepts (one path per cell: relative, absolute inside the
/// directory, or another machine's artifacts path) publishes and restores
/// them; an uncited terminal-qa receipt still travels and uncited raw
/// captures stay unpublished. Bundle-receipt reuse on a no-code close is
/// covered through the real close handler in `no_code_close_tests`.
#[tokio::test(flavor = "multi_thread")]
async fn ordinary_park_evidence_reaches_the_merge_owner_at_cited_paths_gh2079() {
    use wiremock::matchers::body_partial_json;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let task = cas_types::Task::new("cas-2079-fixture".into(), "parked elsewhere".into());
    let parking = PeerReviewer::new(&server.uri(), task);
    let absolute = parking.evidence_dir().join("proof/shot.png");
    let foreign = "/Users/other/.cas/artifacts/cassy-0123456789ab/cas-2079-fixture/proof/second.png";
    let row = |id: &str, cited: &str| format!(
        "| {id} | home | ok [source: a.rs:1] | visible: ok | PASS | fixture | {cited} | - |\n");
    let ledger = format!("schema: 2\ncovers: cas-2079-fixture\n\
        cells=3; PASS=3; FAIL=0; NOT EXERCISED=0; NOT A ROUTE=0\nlabels: fixture=3\n\n\
        | id | cell | expected | observed | verdict | label | evidence path | defect task |\n\
        | --- | --- | --- | --- | --- | --- | --- | --- |\n{}{}{}",
        row("M01", "web-green.log"), row("M02", &absolute.display().to_string()), row("M03", foreign));
    let tip_report = "visual-qa/visual-qa.json";
    let base_report = "visual-qa-baseline/visual-qa.json";
    let evidence: [(&str, &[u8]); 7] = [("proof/shot.png", b"\x89PNG capture"),
        ("proof/second.png", b"\x89PNG second"), ("web-green.log", b"web: PASS\n"),
        ("LEDGER.md", ledger.as_bytes()), ("terminal-qa/status/report.md", b"terminal-qa: PASS\n"),
        (tip_report, include_bytes!("../../../scripts/visual-qa-fixtures/batch-park/scoped-tip/visual-qa.json")),
        (base_report, include_bytes!("../../../scripts/visual-qa-fixtures/batch-park/scoped-base/visual-qa.json"))];
    let raw = "raw/requests/0001.json";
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
    env.set("CAS_ROOT", &parking.root);
    for (name, bytes) in evidence.iter().chain([&(raw, &b"{\"model\":\"raw\"}"[..])]) {
        let file = parking.evidence_dir().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }
    // The fixture ledger is one the gate itself accepts.
    let checked = crate::qa_ledger::check(&parking.evidence_dir().join("LEDGER.md"), 0);
    assert!(checked.ok, "{:?}", checked.diagnostics);
    let (parked, parking_dir) = tokio::task::spawn_blocking(move || {
        let required = [tip_report, base_report].map(|name| parking.evidence_dir().join(name).canonicalize().unwrap());
        publish_park_evidence(&parking.root, &parking.task, &parking.repo, &required).unwrap();
        let parked = crate::store::open_task_store(&parking.root).unwrap().get(&parking.task.id).unwrap();
        (parked, parking.evidence_dir())
    }).await.unwrap();
    std::fs::remove_dir_all(&parking_dir).unwrap();

    let owner = PeerReviewer::new(&server.uri(), parked);
    let owner_dir = owner.evidence_dir();
    let (owner_task, owner_root) = (owner.task.clone(), owner.root.clone());
    env.set("CAS_ROOT", &owner_root);
    tokio::task::spawn_blocking(move || {
        materialize_peer_evidence(&owner_root, &owner_task).unwrap();
    }).await.unwrap();
    for (name, bytes) in &evidence {
        assert_eq!(&std::fs::read(owner_dir.join(name)).unwrap(), bytes, "{name}");
    }
    assert!(!owner_dir.join(raw).exists());
    let begins = server.received_requests().await.unwrap().iter()
        .filter(|request| request.url.path() == "/api/artifacts/begin").count();
    assert_eq!(begins, evidence.len(), "only declared evidence is uploaded");
}

include!("../../tests/artifacts_factory_check/proof.rs");
