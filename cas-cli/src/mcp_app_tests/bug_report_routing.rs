//! MCP tests from `crates/cas-mcp-server/src/tools/service/agent_search_system/system.rs` that need the `cas` application.

use crate::mcp::tools::service::agent_search_system::system::bug_filing_fakes::FakeTransport;

fn report_service(root: &std::path::Path) -> crate::mcp::CasService {
    let core = crate::mcp::server::CasCore::with_daemon(root.to_path_buf(), None, None);
    crate::mcp::CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    )
}

fn report_request(home: &std::path::Path) -> crate::mcp::tools::service::SystemRequest {
    serde_json::from_value(serde_json::json!({
        "action": "report_cas_bug",
        "title": format!("Cassy failure in {}", home.display()),
        "description": "Reproducer with ghp_private-token-value",
        "expected": "successful routing",
        "actual": "report routed to the wrong tracker"
    }))
    .unwrap()
}

fn response_text(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn recording_transport() -> FakeTransport {
    FakeTransport {
        label_result: Ok(()),
        issue_url: "https://github.com/example/cassy/issues/1".into(),
        labels_seen: Default::default(),
        repos_seen: Default::default(),
        reports_seen: Default::default(),
        comments_seen: Default::default(),
    }
}

#[tokio::test]
async fn configured_issue_repo_routes_report_through_transport() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("GH_TOKEN", "ghp_private-token-value");
    for (project, component, expected) in [
        (
            Some("example/project"),
            Some(" example/cassy "),
            "example/cassy",
        ),
        (
            Some("Richards-LLC/petra-stella-cloud"),
            None,
            "Richards-LLC/cassy",
        ),
        (Some("example/project"), Some("   "), "example/project"),
        (None, Some("example/cassy"), "example/cassy"),
        (None, None, "Richards-LLC/cassy"),
        (
            Some("invalid/project/extra"),
            Some("example/cassy"),
            "example/cassy",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        if let Some(repo) = project {
            // Seed legacy raw configuration; config set now rejects malformed slugs.
            config.issues.get_or_insert_with(Default::default).repo = Some(repo.to_owned());
        }
        if let Some(repo) = component {
            // Raw TOML can retain an explicit blank legacy opt-out;
            // config set with blank clears the override instead.
            config
                .issues
                .get_or_insert_with(Default::default)
                .components
                .get_or_insert_with(Default::default)
                .cassy = Some(repo.to_owned());
        }
        config.save(temp.path()).unwrap();
        if component.is_none() {
            assert_eq!(
                crate::config::Config::load(temp.path())
                    .unwrap()
                    .get("issues.components.cassy"),
                Some(expected.to_owned())
            );
        }
        let transport = recording_transport();
        let result = report_service(temp.path())
            .report_cas_bug_with_transport(report_request(env.home()), &transport, None)
            .await
            .unwrap();
        assert!(response_text(&result).contains("Bug report created:"));
        assert_eq!(
            &*transport.repos_seen.borrow(),
            &[expected, expected],
            "both label and issue destinations for project={project:?}, component={component:?}"
        );
        let reports = transport.reports_seen.borrow();
        assert_eq!(reports.len(), 1);
        assert!(reports[0].0.contains('~'));
        assert!(!reports[0].0.contains(&env.home().display().to_string()));
        assert!(!reports[0].1.contains("ghp_private-token-value"));
        assert!(reports[0].1.contains("successful routing"));
        assert!(reports[0].1.contains("wrong tracker"));
    }
}

/// GH #1970, #1974, #1980, #1984, #1991: five agents reported one
/// verifier-launch refusal, each in its own words.
#[tokio::test]
async fn replayed_verifier_launch_duplicates_file_one_issue_and_four_evidence_comments() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let service = report_service(temp.path());
    let transport = recording_transport();
    let launch = "verifier_factory_launch: verifier_factory_owner: live registered supervisor required";
    for (title, refusal) in [
        ("Pre-merge daemon verifier fails to launch: \"live registered supervisor required\" while supervisor is live", launch.to_string()),
        ("Pre-merge verifier dispatch fails 'verifier_factory_owner: live registered supervisor required' while the supervisor is live and registered", launch.to_string()),
        ("Pre-merge verifier launch fails \"live registered supervisor required\" while supervisor is live", launch.to_string()),
        ("Daemon verifier launch fails 'verifier_factory_owner: live registered supervisor required' while the owning supervisor is live", format!("premerge_verification vdispatch-9f1c2 {launch}")),
        ("Daemon verifier launch refused with \"live registered supervisor required\" while the supervisor was live", launch.to_string()),
    ] {
        let request = serde_json::from_value(serde_json::json!({
            "action": "report_cas_bug",
            "title": title,
            "description": "A live registered supervisor's dispatch never gets a verifier.",
            "actual": format!("{refusal}\n\nLaunch refused claiming no live registered supervisor."),
        }))
        .unwrap();
        service
            .report_cas_bug_with_transport(request, &transport, None)
            .await
            .unwrap();
    }
    // A report with no key is refused, never filed unmatched.
    let keyless = serde_json::from_value(serde_json::json!({
        "action": "report_cas_bug",
        "title": "Verifier never starts",
        "description": "No refusal captured.",
        "actual": "hangs",
    }))
    .unwrap();
    assert!(service.report_cas_bug_with_transport(keyless, &transport, None).await.is_err());
    assert_eq!(transport.reports_seen.borrow().len(), 1);
    let comments = transport.comments_seen.borrow();
    assert_eq!(comments.len(), 4);
    assert!(comments.iter().all(|(url, body)| url == &transport.issue_url && body.contains(launch)));
}

/// 189 of 221 open issues were agent-filed. An agent's report is a local
/// ledger row; GitHub sees it on the fifth report of one refusal inside the
/// window, once. The operator files at once.
#[tokio::test]
async fn agent_reports_reach_github_only_when_the_refusal_recurs_five_times() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let service = report_service(temp.path());
    let transport = recording_transport();
    let refusal = "verifier_factory_launch: verifier_factory_owner: live registered supervisor required";
    let report = |actual: &str| -> crate::mcp::tools::service::SystemRequest {
        serde_json::from_value(serde_json::json!({
            "action": "report_cas_bug", "title": "Verifier launch refused", "description": "d", "actual": actual,
        }))
        .unwrap()
    };
    // Rows older than the window do not count toward the threshold.
    let key = crate::issue_intake::RefusalFingerprint::of(refusal).unwrap();
    for _ in 0..4 {
        let old = chrono::Utc::now() - chrono::Duration::days(8);
        crate::issue_intake::record_report(temp.path(), &key, "worker-old", "cas-1", "old", old).unwrap();
    }

    for report_number in 1..=4 {
        let result = service
            .report_cas_bug_with_transport(report(refusal), &transport, Some("worker-1"))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        assert!(transport.repos_seen.borrow().is_empty(), "report {report_number} reached GitHub");
    }
    service.report_cas_bug_with_transport(report(refusal), &transport, Some("worker-1")).await.unwrap();
    assert_eq!(transport.reports_seen.borrow().len(), 1);

    // Past the threshold the open issue gets a +1, not a second issue.
    service.report_cas_bug_with_transport(report(refusal), &transport, Some("worker-2")).await.unwrap();
    assert_eq!(transport.reports_seen.borrow().len(), 1);
    assert_eq!(transport.comments_seen.borrow().len(), 1);

    // The operator files a new refusal at once.
    let operator = "dispatch refused for lack of capacity while workers sit idle";
    service.report_cas_bug_with_transport(report(operator), &transport, None).await.unwrap();
    assert_eq!(transport.reports_seen.borrow().len(), 2);

    let rows: Vec<serde_json::Value> = std::fs::read_to_string(temp.path().join("bug-reports.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let by = |actor: &str| rows.iter().filter(|row| row["actor"] == actor).count();
    assert_eq!((by("worker-old"), by("worker-1"), by("worker-2"), by("operator")), (4, 5, 1, 1));
}

/// Component reports deduplicate only against tasks owned by that component.
#[tokio::test]
async fn refusal_tracked_by_an_open_task_adds_evidence_to_that_task() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (project_repo, source, origin, target, dedup) in [
        (Some("example/product"), false, "product", None, false),
        (Some("example/component"), false, "component", None, true),
        (None, true, "component", None, true),
        (None, true, "foreign", None, false),
        (Some("example/product"), false, "foreign", Some("remote:github.com/example/component"), true),
        (Some("example/product"), false, "foreign", Some("remote:git@github.com:Example/Component.git"), true),
        (Some("example/component"), false, "component", Some("remote:github.com/example/product"), false),
        (Some("example/component"), false, "component", Some("project:component"), true),
        (Some("example/component"), false, "component", Some("project:product"), false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".cas");
        std::fs::create_dir(&root).unwrap();
        let project = if source || project_repo == Some("example/component") { "component" } else { "product" };
        let tracker = project_repo.map(|repo| format!("[issues]\nrepo='{repo}'\n")).unwrap_or_default();
        std::fs::write(root.join("config.toml"), format!(
            "[project]\ncanonical_id='{project}'\n{tracker}[issues.components]\ncassy='example/component'\n"
        )).unwrap();
        if source {
            std::fs::create_dir(temp.path().join("cas-cli")).unwrap();
            std::fs::write(temp.path().join("cas-cli/Cargo.toml"), "name = \"cas\"\n").unwrap();
        }
        let service = report_service(&root);
        let store = service.inner.open_task_store().unwrap();
        let refusal = "Refusal: [G-104] merge held on verification dispatch vdispatch-1; automatic verifier startup is scheduled";
        let mut task = crate::types::Task::new("cas-candidate".into(), "Fix the reported failure".into());
        task.notes = refusal.into();
        task.origin_project = Some(origin.into());
        task.deliverables.work_target = target.map(|selector| cas_types::WorkTarget {
            repo_selector: selector.into(), target_branch: "main".into(),
        });
        store.add(&task).unwrap();
        // An unrelated earlier match must not hide a genuine component task.
        let mut decoy = crate::types::Task::new("cas-product".into(), "Product work".into());
        decoy.notes = refusal.into();
        decoy.origin_project = Some("foreign-product".into());
        decoy.priority = cas_types::Priority(0);
        decoy.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "remote:github.com/example/product".into(), target_branch: "main".into(),
        });
        store.add(&decoy).unwrap();
        let mut transport = recording_transport();
        transport.issue_url = "https://github.com/example/component/issues/1".into();
        let actual = "merge held on verification dispatch vdispatch-77aa; automatic verifier startup is scheduled\n\n[G-104]";
        let request = serde_json::from_value(serde_json::json!({
            "action": "report_cas_bug", "title": "Merge stays held after the verifier is scheduled",
            "description": "A product task encounters a Cassy close refusal.", "actual": actual,
        })).unwrap();
        let result = service.report_cas_bug_with_transport(request, &transport, None).await.unwrap();
        assert_eq!(result.is_error, Some(false));
        assert_eq!(transport.reports_seen.borrow().len(), usize::from(!dedup), "{project_repo:?}/{source}/{origin}/{target:?}");
        assert!(transport.comments_seen.borrow().is_empty());
        assert_eq!(store.get(&decoy.id).unwrap().notes, decoy.notes);
        let updated = store.get(&task.id).unwrap();
        if dedup {
            assert_eq!(updated.notes.matches(actual).count(), 1); // exact caller payload
            assert!(transport.repos_seen.borrow().is_empty());
        } else {
            assert_eq!(updated.notes, task.notes);
            assert_eq!(&*transport.repos_seen.borrow(), &["example/component", "example/component"]);
            assert!(transport.reports_seen.borrow()[0].1.contains(actual)); // exact caller payload
        }
    }
}

#[tokio::test]
async fn invalid_selected_issue_repo_stages_report_without_transport() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (project, component, selected_key) in [
        (
            "example/project",
            Some("bad/repo/extra"),
            "issues.components.cassy",
        ),
        ("bad --repo injected/name", Some("   "), "issues.repo"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        // Keep the filing safeguard exercised for malformed raw TOML,
        // independently of set-time validation (cas-d3e9).
        config.issues.get_or_insert_with(Default::default).repo = Some(project.to_owned());
        if let Some(repo) = component {
            // Raw TOML can retain an explicit blank legacy opt-out;
            // config set with blank clears the override instead.
            config
                .issues
                .get_or_insert_with(Default::default)
                .components
                .get_or_insert_with(Default::default)
                .cassy = Some(repo.to_owned());
        }
        config
            .set(
                "factory.artifacts_root",
                temp.path().join("artifacts").to_str().unwrap(),
            )
            .unwrap();
        config.save(temp.path()).unwrap();
        let transport = recording_transport();
        let result = report_service(temp.path())
            .report_cas_bug_with_transport(report_request(env.home()), &transport, None)
            .await
            .unwrap();
        let text = response_text(&result);
        assert!(text.contains("Bug report was not filed."), "{text}");
        assert!(
            text.contains(&format!("cas config set {selected_key} owner/name")),
            "{text}"
        );
        assert!(
            transport.repos_seen.borrow().is_empty(),
            "invalid destination must never reach GitHub"
        );
        let path = text
            .lines()
            .find_map(|line| line.strip_prefix("Staged report: "))
            .unwrap();
        assert!(std::path::Path::new(path).starts_with(temp.path()));
        let staged = std::fs::read_to_string(path).unwrap();
        assert!(staged.contains("automatic GitHub filing did not complete"));
        assert!(staged.contains(selected_key));
        assert!(staged.contains("Cassy failure in ~"));
    }
}
