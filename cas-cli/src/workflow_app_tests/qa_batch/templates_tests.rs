//! `qa_batch` message-template evidence through the `cas` application: the
//! batch receipt, visual evidence and delivery review of a template-only change.

use super::BatchTestEvidence;
use crate::qa_batch::integration::{Application, ReviewEvidence};
use crate::qa_batch::*;
use cas_types::{Agent, AgentRole, Task, TaskStatus};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn template_only_batch_receipt_counts_missing_and_stale_renders_in_both_registry_modes() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for selection in ["globs", "legacy_catalog"] {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path();
        env.set_current_dir(repo);
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "user.name", "Implementer"]);
        git(repo, &["config", "user.email", "worker@example.test"]);
        let write = |path: &str, body: &str| {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write(".gitignore", ".cas/\nvisual-qa/\nLEDGER.md\n");
        write(
            "scripts/journeys-for-diff.py",
            include_str!("../../../../scripts/journeys-for-diff.py"),
        );
        let mut registry = format!(
            "version: 1\nupdated: '2026-12-07'\nselection: {selection}\nkinds: [email, notification, web]\nsurfaces: ['templates/**']\ninvariants:\n  READ: {{statement: Read message, check: Visible message}}\njourneys:\n"
        );
        let mut catalog = "## templates\n".to_owned();
        let entries = [
            ("EMAIL-J1", "email", "en", "templates/email.hbs"),
            ("EMAIL-J2", "email", "de", "templates/email.hbs"),
            (
                "NOTICE-J1",
                "notification",
                "en",
                "templates/notification.hbs",
            ),
            (
                "NOTICE-J2",
                "notification",
                "de",
                "templates/notification.hbs",
            ),
        ];
        for (id, kind, locale, source) in entries {
            write(source, "<h1>Old message</h1>");
            let url = format!("/templates/{kind}/{locale}.html?locale={locale}");
            registry.push_str(&format!("  - id: {id}\n    status: live\n    kind: {kind}\n    entry: {{url: '{url}', trigger: Read message}}\n    steps: [Read]\n    owners: ['{source}']\n    invariants: [READ]\n"));
            catalog.push_str(&format!("\n### {id} · Read {kind} ({locale})\n\n- **Entry:** `{url}`\n- **Touches:** `{source}`\n"));
        }
        write("web/app.js", "app");
        registry.push_str("  - id: APP-J1\n    status: live\n    kind: web\n    entry: {url: /app, trigger: Open app}\n    steps: [Read]\n    owners: ['web/app.js']\n    invariants: [READ]\n  - id: DARK-J1\n    status: dark\n    status_reason: Not launched\n    kind: email\n    entry: {url: /dark, trigger: Read email}\n    steps: [Read]\n    owners: ['web/app.js']\n    invariants: [READ]\n");
        write("docs/qa/journeys.yaml", &registry);
        write("docs/qa/journeys.md", &catalog);
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", "base"]);
        let base = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-qb", "factory/worker"]);
        for source in ["templates/email.hbs", "templates/notification.hbs"] {
            write(source, "<h1>Changed message</h1>");
        }
        git(repo, &["add", "templates"]);
        git(
            repo,
            &[
                "commit",
                "-qm",
                "feat(cas-template): change only message templates",
            ],
        );
        let head = git(repo, &["rev-parse", "HEAD"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        std::fs::write(
            root.join("config.toml"),
            "[project]\ncanonical_id='template-fixture'\n",
        )
        .unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let recorder = Agent::new_with_role(
            "qa-supervisor".into(),
            "qa-supervisor".into(),
            AgentRole::Supervisor,
        );
        agents.register(&recorder).unwrap();
        agents
            .register(&Agent::new_with_role(
                "worker".into(),
                "worker".into(),
                AgentRole::Worker,
            ))
            .unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = Task::new("cas-template".into(), "Message templates".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("worker".into());
        task.origin_project = Some("template-fixture".into());
        let target = cas_types::WorkTarget {
            repo_selector: "project:template-fixture".into(),
            target_branch: "main".into(),
        };
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target,
            branch: "factory/worker".into(),
            assignee: "worker".into(),
            base_sha: base,
        });
        task.deliverables
            .record_park(Some("factory/worker"), Some(&head), Some("worker"));
        tasks.add(&task).unwrap();
        let mut owner = Task::new("cas-walk".into(), "Browser walk".into());
        owner.origin_project = task.origin_project.clone();
        owner.execution_note = Some("no-code".into());
        tasks.add(&owner).unwrap();
        cas_store::defer_qa_batch_evidence(&root, &task.id, &head).unwrap();
        assert_eq!(
            crate::qa_batch::production::rendered_journeys(&root, repo, &task, &head, "main", &head)
                .unwrap()
                .unwrap(),
            entries
                .iter()
                .map(|entry| (entry.0.to_owned(), 1))
                .collect::<Vec<_>>(),
            "{selection}"
        );

        let png = include_bytes!(
            "../../../../scripts/visual-qa-fixtures/batch-park/pass/127-0-0-1-52391-ranking-expanded-light-390x800.png"
        );
        let hash = format!("{:x}", Sha256::digest(png));
        let mut shots = Vec::new();
        let mut rows = String::new();
        for (id, kind, locale, source) in entries {
            let path = format!("/templates/{kind}/{locale}.html");
            for scheme in ["light", "dark"] {
                if id == "EMAIL-J2" && scheme == "dark" {
                    continue;
                }
                let file = format!("{id}-{scheme}.png");
                write(&format!("visual-qa/{file}"), "");
                std::fs::write(repo.join("visual-qa").join(&file), png).unwrap();
                shots.push(serde_json::json!({"path": file, "sha256": hash, "url": format!("http://127.0.0.1:3000{path}?locale={locale}"),
                    "scheme": scheme, "viewport": {"width":390,"height":800},
                    "templateBuild": {"revision": if id == "NOTICE-J1" && scheme == "light" { "old-build" } else { &head },
                        "path": path, "expected": "a".repeat(64), "observed": "a".repeat(64)}}));
                if scheme == "light" {
                    rows.push_str(&format!("| {id} | {path}?locale={locale} | Message visible ({source}:1) | visible: Message | PASS | fixture | visual-qa/{file} | - |\n"));
                }
            }
        }
        let run = serde_json::json!({"strict":true,"status":"PASS","generatedAt":chrono::Utc::now().to_rfc3339(),
            "urls":entries.iter().map(|(_,kind,locale,_)|format!("http://127.0.0.1:3000/templates/{kind}/{locale}.html")).collect::<Vec<_>>(),
            "schemes":["light","dark"],"viewports":[{"width":390,"height":800}],"screenshots":shots});
        write("visual-qa/visual-qa.json", &run.to_string());
        let ledger = repo.join("LEDGER.md");
        write(
            "LEDGER.md",
            &format!(
                "schema: 2\nbuild: {head}\ncovers: cas-template\ncells=4; PASS=4; FAIL=0; NOT EXERCISED=0; NOT A ROUTE=0\nlabels: fixture=4\n{}\n{rows}",
                crate::qa_ledger::HEADER
            ),
        );
        let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
        let context = crate::artifacts::PublishContext {
            store: &artifacts,
            roots: crate::artifacts::paths::PublishRoots::new(
                &root,
                &repo.join("artifacts"),
                &owner.id,
            ),
            task_id: owner.id.clone(),
            cloud: None,
        };
        let artifact = crate::artifacts::publish(&context, &ledger)
            .unwrap()
            .artifact;
        let receive = || {
            crate::qa_batch::prepare_receipt(
                &root,
                &recorder,
                "independent-reviewer",
                &[task.id.clone()],
                &head,
                &artifact.id,
                &ledger,
                cas_store::QA_BATCH_RECEIPT_SCHEMA,
            )
        };
        let mut app_shot = run["screenshots"][0].clone();
        app_shot.as_object_mut().unwrap().remove("templateBuild");
        app_shot["url"] = "http://127.0.0.1:3000/app".into();
        app_shot["path"] = "APP.png".into();
        std::fs::write(repo.join("visual-qa/APP.png"), png).unwrap();
        let mut app = run.clone();
        app["screenshots"] = serde_json::json!([app_shot.clone()]);
        app["urls"] = serde_json::json!(["http://127.0.0.1:3000/app"]);
        app["build"] = serde_json::json!({"revision":head,"sha256":"b".repeat(64),
            "assets":{"index":"c".repeat(64),"main":"d".repeat(64)}});
        app["observedAssets"] = app["build"]["assets"].clone();
        let mut mixed = app.clone();
        mixed["screenshots"] = run["screenshots"].clone();
        mixed["screenshots"].as_array_mut().unwrap().push(app_shot);
        mixed["urls"] = run["urls"].clone();
        mixed["urls"].as_array_mut().unwrap().push("http://127.0.0.1:3000/app".into());
        let attack = |source: &Value, url: &str, binding: Value| {
            let mut changed = source.clone();
            changed["screenshots"][0]["url"] = url.into();
            changed["screenshots"][0]["templateBuild"] = binding;
            changed
        };
        let undeclared = |source: &Value| attack(source, "http://127.0.0.1:3000/undeclared",
            serde_json::json!({"path":"/undeclared"}));
        let mismatch = |source: &Value| attack(source, "http://127.0.0.1:3000/templates/email/en.html",
            serde_json::json!({"path":"/different"}));
        let mut missing_app_build = app.clone();
        missing_app_build.as_object_mut().unwrap().remove("build");
        let mut stale_app_build = mixed.clone();
        stale_app_build["build"]["revision"] = "0".repeat(40).into();
        let mut wrong_assets = mixed.clone();
        wrong_assets["observedAssets"]["main"] = "0".repeat(64).into();
        for (case, variant, accepted, scope_valid) in [
            ("template-only", run.clone(), true, true),
            ("app-only", app, true, true),
            ("mixed", mixed.clone(), true, true),
            ("template-only undeclared", undeclared(&run), false, false),
            ("mixed undeclared", undeclared(&mixed), false, false),
            ("mixed app claims template", attack(&mixed, "http://127.0.0.1:3000/app", serde_json::json!({"path":"/app"})), false, false),
            ("mixed dark template", attack(&mixed, "http://127.0.0.1:3000/dark", serde_json::json!({"path":"/dark"})), false, false),
            ("template-only path mismatch", mismatch(&run), false, false),
            ("mixed path mismatch", mismatch(&mixed), false, false),
            ("mixed malformed metadata", attack(&mixed, "http://127.0.0.1:3000/templates/email/en.html", true.into()), false, false),
            ("app-only missing build", missing_app_build, false, true),
            ("mixed stale app build", stale_app_build.clone(), false, true),
            ("mixed wrong app assets", wrong_assets, false, true),
        ] {
            write("visual-qa/visual-qa.json", &variant.to_string());
            let result = crate::qa_evidence::batch_visual_evidence(repo,
                crate::qa_evidence::committer_time(repo, &head).unwrap(), &head, None,
                repo, "docs/qa/journeys.yaml");
            assert_eq!(result.is_ok(), accepted, "{selection}: {case}");
            assert_eq!(crate::qa_evidence::check_batch_template_scope(repo, &head, repo,
                "docs/qa/journeys.yaml").is_ok(), scope_valid, "{selection}: {case}: standalone scope");
        }
        let image_context = crate::artifacts::PublishContext {
            store: &artifacts,
            roots: crate::artifacts::paths::PublishRoots::new(&root, &repo.join("artifacts"), &task.id),
            task_id: task.id.clone(),
            cloud: None,
        };
        let image = crate::artifacts::publish(&image_context, &repo.join("visual-qa/APP.png")).unwrap().artifact;
        artifacts.mark_uploaded(&image.id, "template-image-fixture").unwrap();
        artifacts.mark_committed(&image.id, None).unwrap();
        let mut image_task = task.clone();
        image_task.notes = format!("{head} {}", image.id);
        write("visual-qa/visual-qa.json", &stale_app_build.to_string());
        assert!(Application.visual_evidence(
            &root, &image_task, repo, repo, &head, None).is_ok(), "{selection}: tip-bound image alternative");
        for optional in ["{", r#"{"screenshots": "unparseable"}"#] {
            write("visual-qa/visual-qa.json", optional);
            assert!(crate::qa_evidence::check_batch_template_scope(repo, &head, repo,
                "docs/qa/journeys.yaml").is_ok(), "{selection}: malformed optional report");
            assert!(Application.visual_evidence(
                &root, &image_task, repo, repo, &head, None).is_ok(), "{selection}: malformed report retains image alternative");
        }
        std::fs::remove_file(repo.join("visual-qa/visual-qa.json")).unwrap();
        std::fs::create_dir(repo.join("visual-qa/visual-qa.json")).unwrap();
        assert!(crate::qa_evidence::check_batch_template_scope(repo, &head, repo,
            "docs/qa/journeys.yaml").is_ok(), "{selection}: unreadable optional report");
        assert!(Application.visual_evidence(
            &root, &image_task, repo, repo, &head, None).is_ok(), "{selection}: unreadable report retains image alternative");
        std::fs::remove_dir(repo.join("visual-qa/visual-qa.json")).unwrap();
        write("visual-qa/visual-qa.json", &undeclared(&mixed).to_string());
        assert!(Application.visual_evidence(
            &root, &image_task, repo, repo, &head, None).is_err(), "{selection}: image alternative retains template scope");
        assert!(receive().is_err(), "{selection}: mixed undeclared");
        let connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let observations = || connection.query_row("SELECT count(*) FROM quality_events WHERE task_id='cas-template' AND local_note LIKE 'allowed:%'", [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(observations(), 0, "{selection}: rejected receipt");
        write("visual-qa/visual-qa.json", &run.to_string());
        let receipt = receive().unwrap();
        cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
        receive().unwrap();
        assert_eq!(
            observations(), 2,
            "{selection}: one missing combination and one stale render"
        );

        let cycle = cas_store::delivery_cycles(&root, &task.id)
            .unwrap()
            .pop()
            .unwrap();
        let proof = cas_types::RepositoryProofBoundary {
            peer_premerge: None,
            repository_root: repo.display().to_string(),
            worktree_root: repo.display().to_string(),
            head_commit: head.clone(),
            state_digest: String::new(),
            target_branch: None,
            anchor_commits: vec![],
        };
        let mut boundary = cas_types::VerificationProofBoundary::task_at(proof);
        boundary.receipt_id = Some(cycle.cycle_id.clone());
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root,
            &task.id,
            "worker",
            &recorder.id,
            &boundary,
            chrono::Utc::now() + chrono::Duration::hours(1),
            false,
        )
        .unwrap();
        connection
            .execute(
                "UPDATE verification_dispatches SET state='resolved' WHERE id=?1",
                [&dispatch.id],
            )
            .unwrap();
        let verdict = |id: &str, status: &str| {
            connection.execute(
            "INSERT INTO verifications (id,task_id,agent_id,verification_type,status,summary,files_reviewed,created_at,dispatch_id) VALUES (?1,?2,'independent-reviewer','task',?3,'Template frame review','[]',?4,?5)",
            rusqlite::params![id, task.id, status, chrono::Utc::now().to_rfc3339(), dispatch.id]).unwrap()
        };
        verdict("ver-approved", "approved");
        let stamp = serde_json::json!({"cycle_id":cycle.cycle_id,"approved_anchor":head,"dispatch_id":dispatch.id,"verdict_id":"ver-approved"});
        connection.execute("INSERT INTO events(event_type,entity_type,entity_id,summary,metadata) VALUES ('verification_added','verification','ver-approved','approval',?1)", [stamp.to_string()]).unwrap();
        let approved = || {
            Application.reviewed_delivery(
                &root, repo, &task, &head, &head,
            )
            .unwrap()
            .is_some()
        };
        assert!(
            approved(),
            "{selection}: R2 approval exists independently of the batch receipt"
        );
        verdict("ver-rejected", "rejected");
        assert!(
            !approved(),
            "{selection}: failed independent template review still blocks R2"
        );
    }
}
