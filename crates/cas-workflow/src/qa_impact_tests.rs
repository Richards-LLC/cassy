use super::*;
use crate::bounded_process::Command;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "impact fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "impact fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn write(repo: &Path, path: &str, body: &str) {
    let path = repo.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q", "-b", "main"]);
    repo
}

fn commit(repo: &Path) -> String {
    git(repo, &["add", "."]);
    git(
        repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"],
    );
    git(repo, &["rev-parse", "HEAD"])
}

fn commander_delivery_impact(selection: &str, paths: &[&str]) -> (Impact, crate::qa_pass::QaEligibility) {
    let temp = repo();
    let repo = temp.path();
    write(
        repo,
        "scripts/journeys-for-diff.py",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/journeys-for-diff.py"
        )),
    );
    write(
        repo,
        "docs/qa/journeys.md",
        "## hub-web\n\n### HUB-J1 · Reply\n\n- **Entry:** `/commander/`\n- **Touches:** `hub-web/src/reply.ts`\n- **Suite:** `hub-web/e2e/reply.journey.ts`\n",
    );
    write(
        repo,
        crate::qa_registry::DEFAULT_PATH,
        &"version: 1\nupdated: '2026-10-30'\nselection: legacy_catalog\nsurfaces: ['hub-web/**']\ninvariants:\n  INV: {statement: Arrived, check: Read state}\njourneys:\n  - id: HUB-J1\n    status: live\n    entry: {url: /commander/, trigger: Open}\n    steps: [Arrive]\n    owners: ['hub-web/**']\n    invariants: [INV]\n".replace("selection: legacy_catalog", &format!("selection: {selection}")),
    );
    write(repo, "hub-web/src/reply.ts", "export const reply = true;");
    write(
        repo,
        "hub-web/e2e/reply.journey.ts",
        "test('HUB-J1 reply', () => {});",
    );
    for path in paths {
        write(repo, path, "{}");
    }
    let head = commit(repo);
    let qa = QaConfig::default();
    let report = analyze(
        repo,
        &qa,
        &paths
            .iter()
            .map(|path| Change::modified(*path))
            .collect::<Vec<_>>(),
        None,
        Some(&head),
    )
    .unwrap();
    assert!(report.registry.valid, "{:?}", report.warnings);
    let files = paths
        .iter()
        .map(|path| (*path).to_owned())
        .collect::<Vec<_>>();
    let journeys = report
        .journeys
        .iter()
        .map(|journey| journey.id.clone())
        .collect::<Vec<_>>();
    let eligibility = crate::qa_pass::user_facing_reasons(
        &crate::types::Task::new("cas-fixture".into(), "Delivery".into()),
        &qa,
        Some(&files),
        &journeys,
    );
    (report, eligibility)
}

#[test]
fn qa_impact_test_only_delivery_is_not_user_facing_cas_63e9() {
    for selection in ["legacy_catalog", "globs"] {
        let (report, eligibility) = commander_delivery_impact(selection, &[
            "hub-web/test-fixtures/vitest-stability/package.json",
            "hub-web/test-fixtures/vitest-stability/package-lock.json",
            "hub-web/test-fixtures/vitest-stability/reply.test.mjs",
            "hub-web/e2e/fixtures/reply.json",
        ]);
        assert!(report.journeys.is_empty(), "{selection}: {:?}", report.journeys);
        assert!(report.unowned.iter().all(|file| !file.surface), "{:?}", report.unowned);
        assert!(!eligibility.is_eligible(), "{eligibility:?}");
    }
}

#[test]
fn qa_impact_product_source_delivery_is_user_facing_cas_63e9() {
    for selection in ["legacy_catalog", "globs"] {
        let (report, eligibility) = commander_delivery_impact(selection, &["hub-web/src/new-view.ts"]);
        assert_eq!(report.journeys.iter().map(|journey| journey.id.as_str()).collect::<Vec<_>>(), ["HUB-J1"], "{selection}");
        assert!(eligibility.is_eligible(), "{eligibility:?}");
    }
}

#[test]
fn qa_impact_marks_a_planned_spec_as_planned_not_reviewable() {
    let temp = repo();
    let repo = temp.path();
    write(repo, "src/deals.ts", "deals");
    write(
        repo,
        crate::qa_registry::DEFAULT_PATH,
        "version: 1\nupdated: '2026-10-22'\ninvariants:\n  INV: {statement: Saved, check: Read state}\njourneys:\n  - id: deals\n    status: live\n    entry: {url: /deals, trigger: Open}\n    steps: [Arrive]\n    owners: ['src/**']\n    invariants: [INV]\n    spec: tests/deals.spec.ts\n    spec_status: planned\n",
    );
    let head = commit(repo);
    let report = analyze(
        repo,
        &QaConfig::default(),
        &[Change::modified("src/deals.ts")],
        None,
        Some(&head),
    )
    .unwrap();
    let journey = &report.journeys[0];
    assert_eq!(journey.spec, None);
}

#[test]
fn qa_impact_legacy_catalog_preserves_qa_pass_selection_at_head() {
    let temp = repo();
    let repo = temp.path();
    write(
        repo,
        "scripts/journeys-for-diff.py",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/journeys-for-diff.py"
        )),
    );
    write(
        repo,
        "docs/qa/journeys.md",
        "## hub-web\n\n- **Surface-wide:** `hub-web/src/*`\n\n### HUB-J1 · Reply\n\n- **Entry:** `/commander/`\n- **Touches:** `hub-web/src/reply.ts`\n- **Suite:** `hub-web/e2e/reply.journey.ts`\n\n### HUB-J2 · Theme\n\n- **Entry:** `/commander/`\n- **Touches:** `hub-web/src/theme.ts`\n- **Suite:** `hub-web/e2e/theme.journey.ts`\n",
    );
    for name in ["reply", "theme"] {
        write(
            repo,
            &format!("hub-web/src/{name}.ts"),
            "export const value = 'ok';",
        );
        write(
            repo,
            &format!("hub-web/e2e/{name}.journey.ts"),
            &format!(
                "test('HUB-J{} {name}', () => {{}});",
                if name == "reply" { 1 } else { 2 }
            ),
        );
    }
    let head = commit(repo);
    let paths = vec!["hub-web/src/reply.ts".to_owned()];
    let expected = crate::qa_pass::catalog_journeys_for(repo, Some(&head), &paths);
    assert_eq!(expected, ["HUB-J1"]);
    // The physical checkout's files must not override a delivered revision.
    write(repo, crate::qa_registry::DEFAULT_PATH, "invalid: [");
    write(repo, "docs/qa/journeys.md", "old checkout");
    let report = analyze(
        repo,
        &QaConfig::default(),
        &[Change::modified(&paths[0])],
        None,
        Some(&head),
    )
    .unwrap();
    assert_eq!(report.source, "legacy_catalog");
    assert_eq!(
        report
            .journeys
            .iter()
            .map(|j| j.id.clone())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(report.journeys[0].name, "Reply");
    assert_eq!(
        report.journeys[0].spec.as_deref(),
        Some("hub-web/e2e/reply.journey.ts")
    );
}

#[test]
fn qa_impact_registry_preserves_catalog_imports_and_css_hunks() {
    let temp = repo();
    let repo = temp.path();
    write(
        repo,
        "scripts/journeys-for-diff.py",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/journeys-for-diff.py"
        )),
    );
    let mut catalog =
        String::from("## hub-web\n\n- **Surface-wide:** `hub-web/src/styles.css`\n\n");
    let daemon = "cas-cli/src/ui/factory/daemon/runtime/queue_and_events.rs";
    let mut yaml = format!(
        "version: 1\nupdated: '2026-10-21'\nselection: legacy_catalog\nowner_groups:\n  runtime: {{description: Shared daemon, globs: ['{daemon}']}}\ninvariants:\n  INV: {{statement: Arrived, check: Read state}}\njourneys:\n",
    );
    for (id, name) in [("HUB-J1", "reply"), ("HUB-J2", "theme")] {
        catalog.push_str(&format!("### {id} · {name}\n\n- **Entry:** `/commander/`\n- **Touches:** `hub-web/src/{name}.ts`\n- **Suite:** `hub-web/e2e/{name}.journey.ts`\n\n"));
        yaml.push_str(&format!("  - id: {id}\n    name: Curated {name}\n    status: live\n    entry: {{url: /commander/, trigger: Open}}\n    steps: [Arrive]\n    owners: ['hub-web/src/{name}.ts', 'hub-web/src/styles.css']\n    owner_groups: [runtime]\n    invariants: [INV]\n    traffic: {{share_pct: null}}\n    spec: hub-web/e2e/{name}.journey.ts\n"));
        write(
            repo,
            &format!("hub-web/src/{name}.ts"),
            &format!("export const value = '<div class=\"{name}-card\">ok</div>';"),
        );
        write(
            repo,
            &format!("hub-web/e2e/{name}.journey.ts"),
            &format!("test('{id} {name}', () => {{}});"),
        );
    }
    write(repo, "docs/qa/journeys.md", &catalog);
    write(repo, crate::qa_registry::DEFAULT_PATH, &yaml);
    write(repo, daemon, "fn run_reminder_scan() {}\n");
    write(repo, "hub-web/src/leaf.ts", "export const leaf = 1;");
    write(
        repo,
        "hub-web/src/reply.ts",
        "import './leaf'; export const value = '<div class=\"reply-card\">ok</div>';",
    );
    write(
        repo,
        "hub-web/src/styles.css",
        ".reply-card { color: blue; }\n.theme-card { color: green; }\n",
    );
    let base = commit(repo);
    write(
        repo,
        "hub-web/src/styles.css",
        ".reply-card { color: red; }\n.theme-card { color: green; }\n",
    );
    write(repo, daemon, "fn run_reminder_scan() { reconcile(); }\n");
    let head = commit(repo);
    // Both the selector and its data must come from the reviewed head.
    write(
        repo,
        "scripts/journeys-for-diff.py",
        "raise Exception('checkout drift')",
    );
    for (path, expected) in [
        ("hub-web/src/styles.css", &["HUB-J1"][..]),
        ("hub-web/src/leaf.ts", &["HUB-J1"][..]),
        (daemon, &[][..]),
    ] {
        let report = analyze(
            repo,
            &QaConfig::default(),
            &[Change::modified(path)],
            Some(&base),
            Some(&head),
        )
        .unwrap();
        assert_eq!(report.source, "registry");
        assert!(report.registry.valid);
        assert_eq!(
            report
                .journeys
                .iter()
                .map(|j| j.id.as_str())
                .collect::<Vec<_>>(),
            expected,
            "{path}"
        );
        if let Some(journey) = report.journeys.first() {
            assert_eq!(journey.name, "Curated reply");
            assert_eq!(journey.invariants[0].id, "INV");
        } else {
            // cas-3b77: registry ownership must not hide a changed daemon
            // file when the semantic selector excludes all of its journeys.
            assert_eq!(report.unowned.iter().map(|file| file.file.as_str()).collect::<Vec<_>>(), [daemon]);
            let json = serde_json::to_value(&report).unwrap();
            assert_eq!(json["unowned"][0]["file"], daemon);
        }
    }
}

const CLEAN_REGISTRY: &str = "version: 1\nupdated: '2026-10-22'\ninvariants:\n  INV: {statement: Saved, check: Read state}\njourneys:\n  - id: deals\n    status: live\n    entry: {url: /deals, trigger: Open}\n    steps: [Arrive]\n    owners: ['src/**']\n    invariants: [INV]\n";

fn registry_warnings(repo: &Path, head: Option<&str>) -> Vec<String> {
    analyze(
        repo,
        &QaConfig::default(),
        &[Change::modified("src/deals.ts")],
        None,
        head,
    )
    .unwrap()
    .warnings
}

#[test]
fn qa_impact_names_bug_family_files_instead_of_blaming_the_journey_registry() {
    let temp = repo();
    let repo = temp.path();
    write(repo, "src/deals.ts", "deals");
    write(repo, crate::qa_registry::DEFAULT_PATH, CLEAN_REGISTRY);
    write(
        repo,
        "docs/qa/bug-families/stale.yaml",
        "title: Stale\ninvariants: [GONE]\njourneys: [gone]\n",
    );
    let head = commit(repo);
    for head in [Some(head.as_str()), None] {
        let warnings = registry_warnings(repo, head);
        assert!(
            !warnings
                .iter()
                .any(|w| w.starts_with("Journey registry has")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("2 validation problem(s)")
                    && w.contains("docs/qa/bug-families/stale.yaml")),
            "{warnings:?}"
        );
    }
}

#[test]
fn qa_impact_still_warns_when_journeys_yaml_itself_is_broken() {
    let temp = repo();
    let repo = temp.path();
    write(repo, "src/deals.ts", "deals");
    write(
        repo,
        crate::qa_registry::DEFAULT_PATH,
        // A dotted id that spells a family subject must still count as a journey problem.
        &CLEAN_REGISTRY
            .replace("id: deals", "id: bug_families.stale")
            .replace("invariants: [INV]", "invariants: [GONE]"),
    );
    write(
        repo,
        "docs/qa/bug-families/stale.yaml",
        "title: Stale\njourneys: [gone]\n",
    );
    let head = commit(repo);
    let warnings = registry_warnings(repo, Some(&head));
    assert!(
        warnings
            .iter()
            .any(|w| w.starts_with("Journey registry has 1 validation problem(s)")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.starts_with("Bug family files have 1 validation problem(s)")
            && w.contains("docs/qa/bug-families/stale.yaml")),
        "{warnings:?}"
    );
}

/// Backdate one required fixture path, as if written ten seconds ago.
fn settle(path: &Path) {
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
    std::fs::File::open(path)
        .unwrap_or_else(|err| panic!("open {}: {err}", path.display()))
        .set_modified(past)
        .unwrap();
}

#[test]
fn predicted_impact_is_reused_until_task_tree_registry_or_head_changes_cas_3a2b() {
    let temp = repo();
    let repo = temp.path();
    write(
        repo,
        "scripts/journeys-for-diff.py",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/journeys-for-diff.py"
        )),
    );
    let mut catalog = String::from("## hub-web\n\n");
    let mut yaml = String::from(
        "version: 1\nupdated: '2026-12-11'\nselection: legacy_catalog\ninvariants:\n  INV: {statement: Arrived, check: Read state}\njourneys:\n",
    );
    for (id, name) in [("HUB-J1", "reply"), ("HUB-J2", "theme")] {
        catalog.push_str(&format!("### {id} · {name}\n\n- **Entry:** `/commander/`\n- **Touches:** `hub-web/src/{name}.ts`\n- **Suite:** `hub-web/e2e/{name}.journey.ts`\n\n"));
        yaml.push_str(&format!("  - id: {id}\n    status: live\n    entry: {{url: /commander/, trigger: Open}}\n    steps: [Arrive]\n    owners: ['hub-web/src/{name}.ts']\n    invariants: [INV]\n    spec: hub-web/e2e/{name}.journey.ts\n"));
        write(
            repo,
            &format!("hub-web/src/{name}.ts"),
            "export const value = 1;",
        );
        write(
            repo,
            &format!("hub-web/e2e/{name}.journey.ts"),
            &format!("test('{id} {name}', () => {{}});"),
        );
    }
    write(repo, "docs/qa/journeys.md", &catalog);
    write(repo, crate::qa_registry::DEFAULT_PATH, &yaml);
    write(repo, "hub-web/src/leaf.ts", "export const leaf = 1;");
    write(
        repo,
        "hub-web/src/reply.ts",
        "import './leaf'; export const value = 1;",
    );
    commit(repo);
    // A stale path inside .git must stay outside the fixture's settling scope.
    std::os::unix::fs::symlink("missing", repo.join(".git/unused-link")).unwrap();
    let qa = QaConfig::default();
    let settle_inputs = || {
        for path in io::prediction_inputs(repo, &qa.registry.path).unwrap() {
            // Absent optional inputs already have a settled stamp. Leave older
            // inputs alone so backdating itself does not invalidate the cache.
            if cas_types::fs_stamp::settled(&path).is_none() {
                settle(&path);
            }
        }
    };
    let mut task = cas_types::Task::new("cas-fixture".into(), "Cache fixture".into());
    task.description = "Edit hub-web/src/leaf.ts".into();
    let computed = std::cell::Cell::new(0);
    let predict = |task: &cas_types::Task| {
        let impact = cached_prediction(repo, &qa, task, |scope, tracked| {
            computed.set(computed.get() + 1);
            predict_uncached(repo, &qa, scope, tracked)
        })
        .unwrap();
        let journeys: Vec<String> = impact.journeys.into_iter().map(|j| j.id).collect();
        (journeys, computed.get())
    };
    let reply = || vec!["HUB-J1".to_owned()];
    let both = || vec!["HUB-J1".to_owned(), "HUB-J2".to_owned()];
    // The worktree contains only tracked fixture files and their directories.
    for file in git(repo, &["ls-files"]).lines() {
        for path in Path::new(file).ancestors() {
            settle(&repo.join(path));
        }
    }
    settle_inputs();
    assert_eq!(predict(&task), (reply(), 1));
    assert_eq!(predict(&task), (reply(), 1), "an unchanged read is a hit");
    let mut scoped = task.clone();
    scoped.description.push_str(" and hub-web/src/theme.ts");
    assert_eq!(predict(&scoped), (both(), 2), "task scope changed");
    let mut retargeted = task.clone();
    retargeted.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "release".into(),
    });
    assert_eq!(predict(&retargeted), (reply(), 3), "target branch changed");

    // An unstaged import changes the legacy selector's graph but leaves HEAD,
    // the index and every QA metadata file as they were.
    write(
        repo,
        "hub-web/src/theme.ts",
        "import './leaf'; export const value = 1;",
    );
    settle(&repo.join("hub-web/src/theme.ts"));
    assert_eq!(predict(&task), (both(), 4), "working tree changed");

    write(
        repo,
        crate::qa_registry::DEFAULT_PATH,
        &yaml.replace(
            "journeys:\n",
            "ignore: ['hub-web/src/leaf.ts']\njourneys:\n",
        ),
    );
    settle(&repo.join(crate::qa_registry::DEFAULT_PATH));
    assert_eq!(predict(&task), (vec![], 5), "registry changed");
    // Delivered impact reads the committed head, never the warm working-tree prediction.
    let delivered = analyze(
        repo,
        &qa,
        &[Change::modified("hub-web/src/leaf.ts")],
        None,
        Some("HEAD"),
    )
    .unwrap();
    assert_eq!(
        delivered
            .journeys
            .iter()
            .map(|j| j.id.as_str())
            .collect::<Vec<_>>(),
        ["HUB-J1"]
    );

    git(
        repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "head moves",
        ],
    );
    settle_inputs();
    assert_eq!(predict(&task).1, 6, "HEAD moved");
}
