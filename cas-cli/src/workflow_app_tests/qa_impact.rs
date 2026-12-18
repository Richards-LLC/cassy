//! `qa_impact` through the `cas` application: CODEMAP freshness, the impact
//! note and the `cas qa` CLI come from the application.

use crate::bounded_process::Command;
use crate::config::QaConfig;
use crate::hooks::handlers::handlers_events::{codemap, docs_freshness::Measurement};
use crate::qa_impact::*;
use std::path::Path;

/// The CODEMAP freshness `cas codemap status` and `cas qa journeys --status`
/// report for `repo`.
fn codemap_counts(repo: &Path, store: &Path) -> (Option<usize>, Option<usize>) {
    use crate::hooks::handlers::handlers_events::docs_freshness::UpkeepReport;
    let status = match codemap::evaluate_codemap_freshness_at(&Measurement::at(repo, store))
        .unwrap()
        .staleness
    {
        None => Some(0),
        Some(codemap::CodemapStaleness::Stale { total_changes, .. }) => Some(total_changes),
        other => panic!("unexpected status {other:?}"),
    };
    let journeys = UpkeepReport::at(
        &Measurement::integration_at(repo, store),
        &cas_runtime::config::QaConfig::default(),
    )
    .codemap
    .drift_count;
    (status, journeys)
}

/// The task note an impact report renders to.
fn render_impact(report: &serde_json::Value) -> String {
    crate::mcp::tools::core::task::lifecycle::qa_impact::render(report)
}

/// Whether `args` parse as a `cas qa` command, and whether `--json` was set.
fn parse_qa(args: &[&str]) -> (bool, bool) {
    use clap::Parser;
    let cli = crate::cli::Cli::try_parse_from(args.iter().copied()).unwrap();
    (
        matches!(cli.command, Some(crate::cli::Commands::Qa(_))),
        cli.json,
    )
}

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

#[test]
fn qa_impact_orders_status_share_id_and_ignores_paths() {
    let (is_qa, json) = parse_qa(&[
        "cas",
        "qa",
        "impact",
        "--files",
        "src/flow.ts",
        "--json",
    ]);
    assert!(json && is_qa);
    let (is_qa, _) = parse_qa(&[
        "cas",
        "qa",
        "post-release",
        "status",
        "--epic",
        "cas-1234",
    ]);
    assert!(is_qa);
    let temp = repo();
    let repo = temp.path();
    write(repo, "src/flow.ts", "flow");
    write(repo, "src/flow.test.ts", "test");
    let mut yaml = String::from(
        "version: 1\nupdated: '2026-10-21'\nignore: ['**/*.test.ts']\nowner_groups:\n  core: {description: Core, globs: ['src/**']}\ninvariants:\n  INV: {statement: Arrived, check: Read state}\njourneys:\n",
    );
    for (id, status, share, owner) in [
        ("L-z", "live", "null", "owners: ['src/flow.ts']"),
        ("X-dead", "dead", "100", "owners: ['src/flow.ts']"),
        ("L-cold", "live", "10", "owners: ['src/flow.ts']"),
        ("L-hot", "live", "90", "owner_groups: [core]"),
        ("D-dark", "dark", "99", "owners: ['src/flow.ts']"),
        ("L-a", "live", "null", "owners: ['src/flow.ts']"),
        (
            "Only-ignored",
            "live",
            "100",
            "owners: ['src/flow.test.ts']",
        ),
    ] {
        yaml.push_str(&format!("  - id: {id}\n    status: {status}\n    status_reason: Flagged or historical\n    entry: {{url: /flow, trigger: Open}}\n    steps: [Arrive]\n    {owner}\n    invariants: [INV]\n    traffic: {{share_pct: {share}, basis: New accounts}}\n"));
    }
    write(repo, crate::qa_registry::DEFAULT_PATH, &yaml);
    let head = commit(repo);
    let report = analyze(
        repo,
        &QaConfig::default(),
        &[
            Change::modified("src/flow.ts"),
            Change::modified("src/flow.test.ts"),
        ],
        None,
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
        ["L-hot", "L-cold", "L-a", "L-z", "D-dark", "X-dead"]
    );
    assert_eq!(report.ignored, ["src/flow.test.ts"]);
    let first = &report.journeys[0];
    assert_eq!(
        (
            &*first.matches[0].file,
            &*first.matches[0].glob,
            &*first.matches[0].via
        ),
        ("src/flow.ts", "src/**", "owner_groups.core")
    );
    assert_eq!(
        first.evidence_required,
        "walk /flow on staging with a fresh persona; read back INV from the system of record; fixtures: none declared"
    );
    assert_eq!(
        report.journeys[4].evidence_required,
        "prove it stays unreachable"
    );
    assert_eq!(report.journeys[5].evidence_required, "none (NOT A ROUTE)");
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["journeys"][0]["invariants"][0]["check"], "Read state");
}

#[test]
fn qa_impact_fixture_only_safety_never_sends_qa_to_staging() {
    let temp = repo();
    let repo = temp.path();
    write(repo, "src/deals.ts", "deals");
    write(
        repo,
        crate::qa_registry::DEFAULT_PATH,
        "version: 1\nupdated: '2026-10-22'\nsafety: {mode: fixture-only, forbidden_hosts: [quickbooks.api.intuit.com], protected_credentials: [QBO_REFRESH_TOKEN]}\ninvariants:\n  INV: {statement: Saved, check: Read state}\njourneys:\n  - id: deals\n    status: live\n    entry: {url: /deals, trigger: Open}\n    steps: [Arrive]\n    owners: ['src/**']\n    invariants: [INV]\n    traffic: {share_pct: null, basis: New accounts}\n",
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
    assert!(report.registry.valid, "{:?}", report.warnings);
    let note = render_impact(
        &serde_json::to_value(&report).unwrap(),
    );
    assert!(
        note.contains("walk /deals against stubs; prove zero non-loopback requests"),
        "{note}"
    );
    assert!(
        note.contains("quickbooks.api.intuit.com") && note.contains("QBO_REFRESH_TOKEN"),
        "{note}"
    );
    assert!(
        !note.contains("staging") && !note.contains("system of record"),
        "{note}"
    );
}

#[test]
fn qa_impact_labels_unowned_with_longest_codemap_and_falls_back() {
    let temp = repo();
    let repo = temp.path();
    write(
        repo,
        ".claude/CODEMAP.md",
        "- `src/` - Broad area\n- `src/deep/` — Specific area\n",
    );
    commit(repo);
    for path in [
        "src/deep/page.vue",
        "src/deep/other.ts",
        "outside.txt",
        "src/owned.ts",
    ] {
        write(repo, path, "file");
    }
    commit(repo);
    let changes = [
        Change::modified("src/deep/page.vue"),
        Change::modified("src/deep/other.ts"),
        Change::modified("outside.txt"),
    ];
    let report = analyze(repo, &QaConfig::default(), &changes, None, None).unwrap();
    assert_eq!(report.source, "codemap_fallback");
    assert!(report.journeys.is_empty());
    assert_eq!(report.areas[0].prefix, "src/deep");
    assert_eq!(report.areas[0].files.len(), 2);
    assert_eq!(report.warnings.len(), 3);
    assert!(
        report.warnings.iter().any(|w| w.starts_with("CODEMAP is stale (")),
        "negative control: no-registry repo must keep stale CODEMAP warning: {:?}",
        report.warnings
    );
    let fallback_note = render_impact(&serde_json::to_value(&report).unwrap());
    assert!(fallback_note.contains("> WARNING: CODEMAP is stale ("), "{fallback_note}");

    write(
        repo,
        crate::qa_registry::DEFAULT_PATH,
        "version: 1\nupdated: '2026-10-21'\njourneys:\n  - id: owned\n    status: live\n    seeded: true\n    entry: {url: /, trigger: Open}\n    owners: ['src/owned.ts']\n",
    );
    let report = analyze(repo, &QaConfig::default(), &changes, None, None).unwrap();
    assert_eq!(report.source, "registry");
    assert!(report.areas.is_empty());
    assert!(
        !report.warnings.iter().any(|w| w.contains("CODEMAP")),
        "journey registry must suppress stale CODEMAP warnings: {:?}",
        report.warnings
    );
    let registry_note = render_impact(&serde_json::to_value(&report).unwrap());
    assert!(!registry_note.contains("CODEMAP is stale"), "{registry_note}");
    let page = report
        .unowned
        .iter()
        .find(|p| p.file == "src/deep/page.vue")
        .unwrap();
    assert!(page.surface);
    assert_eq!(
        page.codemap.as_ref().unwrap(),
        &CodemapLabel {
            prefix: "src/deep".into(),
            summary: "Specific area".into()
        }
    );
    assert!(
        report
            .unowned
            .iter()
            .find(|p| p.file == "outside.txt")
            .unwrap()
            .codemap
            .is_none()
    );
}

#[test]
fn qa_impact_commander_registry_matches_recent_merge_catalog_selection() {
    let source_root = crate::test_paths::workspace_root();
    let root = source_root.as_path();
    if !root.join(".git").exists() || !root.join("cas-cli/Cargo.toml").is_file() {
        eprintln!(
            "SKIP Commander registry parity: source checkout unavailable in this test archive"
        );
        return;
    }
    // Grow the catalog without refreshing the historical merge captures.
    // Keep the mutation in a private repository, including the selector's inputs.
    let snapshot = tempfile::tempdir().unwrap();
    git(
        root,
        &[
            "clone",
            "--quiet",
            "--shared",
            "--no-checkout",
            ".",
            snapshot.path().to_str().unwrap(),
        ],
    );
    let root = snapshot.path();
    // Only the catalog and registry need working files. Keep the full index
    // for registry validation; both selectors read other inputs from Git HEAD.
    git(root, &["sparse-checkout", "set", "--no-cone", "/docs/qa/"]);
    git(root, &["checkout", "--quiet", "HEAD"]);
    let catalog = std::fs::read_to_string(root.join("docs/qa/journeys.md")).unwrap();
    let (_, template) = catalog.rsplit_once("\n### ").unwrap();
    let template_id = template.split(" · ").next().unwrap();
    let added_id = "HUB-J9999";
    write(
        root,
        "docs/qa/journeys.md",
        &format!("{catalog}\n### {}", template.replace(template_id, added_id)),
    );
    // Edit only the main file; the combined loader also includes family files
    // that must remain in their own files when this fixture writes the registry.
    let mut registry = crate::qa_registry::parse(
        &std::fs::read_to_string(root.join(crate::qa_registry::DEFAULT_PATH)).unwrap(),
    ).unwrap();
    let mut added = registry
        .journeys
        .iter()
        .find(|j| j.id == template_id)
        .unwrap()
        .clone();
    added.id = added_id.into();
    registry.journeys.push(added);
    write(
        root,
        crate::qa_registry::DEFAULT_PATH,
        &serde_yaml::to_string(&registry).unwrap(),
    );
    let head = commit(root);
    let validation =
        crate::qa_registry::check(root, Path::new(crate::qa_registry::DEFAULT_PATH)).unwrap();
    assert!(validation.problems.is_empty(), "{:?}", validation.problems);
    let registry = crate::qa_registry::load(&root.join(crate::qa_registry::DEFAULT_PATH)).unwrap();
    // pin: cas-src's enforcement must travel with its tracked registry.
    assert_eq!(
        registry.enforce,
        Some(crate::config::RegistryEnforcement::Enforce)
    );
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/commander-merge-diffs.json")).unwrap();
    let mut selected_source_merges = 0;
    let mut selected_added_journey = false;
    let mut selections = std::collections::BTreeMap::new();
    for diff in fixture["diffs"].as_array().unwrap() {
        // Replay real merge path sets against the migrated catalog at this head.
        // Original revisions are provenance, not a dependency on deep CI history.
        // Captured IDs are historical; the current catalog supplies expectations.
        let files = diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        // Reuse the independent oracle/report pair for duplicate inputs at
        // this immutable head, while keeping every historical merge assertion.
        let (legacy, report) = selections.entry(files.clone()).or_insert_with(|| {
            let legacy =
                crate::qa_evidence::journeys::journeys_for_paths_at(root, &head, &files).unwrap();
            let report = analyze(
                root,
                &QaConfig::default(),
                &files.iter().map(Change::modified).collect::<Vec<_>>(),
                None,
                Some(&head),
            )
            .unwrap();
            (legacy, report)
        });
        assert_eq!(report.source, "registry");
        assert!(report.registry.valid);
        let ids = report
            .journeys
            .iter()
            .map(|j| j.id.as_str())
            .collect::<Vec<_>>();
        selected_added_journey |= ids.contains(&added_id);
        if !ids.is_empty()
            && files
                .iter()
                .any(|file| file.starts_with("hub-web/src/") && !file.ends_with(".test.ts"))
        {
            selected_source_merges += 1;
        }
        assert_eq!(ids, *legacy, "merge {}", diff["head"]);
    }
    assert!(
        selected_source_merges > 0,
        "parity needs a production source merge that selects journeys"
    );
    assert!(
        selected_added_journey,
        "parity must exercise catalog growth"
    );
    let secondary_suite = analyze(
        root,
        &QaConfig::default(),
        &[Change::modified("hub-web/e2e/journeys/phone-host-line.journey.ts")],
        None,
        Some(&head),
    ).unwrap();
    assert_eq!(
        secondary_suite.journeys.iter().map(|journey| journey.id.as_str()).collect::<Vec<_>>(),
        ["HUB-J3"],
        "additional_specs suites retain their registered journey selection"
    );
}

/// GH #1340: qa impact, `cas codemap status` and `cas qa journeys --status`
/// share one CODEMAP freshness source. A regen commit that also adds files,
/// plus untracked checkout debris, is fresh in all three; a later structural
/// commit makes all three stale.
#[test]
fn codemap_freshness_agrees_across_qa_impact_status_and_journeys_gh_1340() {
    let temp = repo();
    let repo = temp.path();
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(
        repo,
        &["remote", "add", "origin", &origin.path().to_string_lossy()],
    );
    write(repo, ".claude/CODEMAP.md", "- `src/` - Source\n");
    commit(repo);
    write(
        repo,
        ".claude/CODEMAP.md",
        "- `src/` - Source\n- `docs/` - Docs\n",
    );
    write(repo, "docs/PRODUCT_OVERVIEW.md", "overview");
    write(repo, "docs/qa/notes.md", "notes");
    commit(repo);
    let publish = || {
        git(repo, &["push", "-q", "origin", "main"]);
        git(repo, &["fetch", "-q", "origin"]);
        git(repo, &["remote", "set-head", "origin", "main"]);
    };
    publish();
    write(repo, ".playwright-mcp/page.yml", "untracked debris");
    let store = repo.join(".cas");
    let counts = || {
        let impact = analyze(
            repo,
            &QaConfig::default(),
            &[Change::modified("src/a.ts")],
            None,
            None,
        )
        .unwrap()
        .warnings
        .iter()
        .find_map(|w| {
            w.strip_prefix("CODEMAP is stale (")
                .map(|rest| rest.split(' ').next().unwrap().to_owned())
        });
        let (status, journeys) = codemap_counts(repo, &store);
        (impact, status, journeys)
    };
    assert_eq!(counts(), (None, Some(0), Some(0)));
    // `commit` stages everything; drop the debris so only src/new.ts lands.
    std::fs::remove_dir_all(repo.join(".playwright-mcp")).unwrap();
    write(repo, "src/new.ts", "new");
    commit(repo);
    publish();
    assert_eq!(counts(), (Some("1".to_owned()), Some(1), Some(1)));

    // Adding a journey registry suppresses qa_impact stale-CODEMAP warnings
    // (for both working-tree and committed-head snapshots) while `cas codemap status`
    // and `cas qa journeys --status` continue reporting real drift.
    write(
        repo,
        crate::qa_registry::DEFAULT_PATH,
        "version: 1\nupdated: '2026-12-18'\njourneys:\n  - id: core\n    status: live\n    seeded: true\n    entry: {url: /, trigger: Open}\n    owners: ['src/a.ts']\n",
    );
    let head = commit(repo);
    publish();
    assert_eq!(counts(), (None, Some(2), Some(2)));
    let delivered = analyze(
        repo,
        &QaConfig::default(),
        &[Change::modified("src/a.ts")],
        None,
        Some(&head),
    )
    .unwrap();
    assert!(
        !delivered.warnings.iter().any(|w| w.contains("CODEMAP")),
        "delivered QA impact must suppress stale CODEMAP warning when registry exists: {:?}",
        delivered.warnings
    );
}
