use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;

use super::collect::{
    OTHER_AREA, area_counts, changelog_changes, classify_area, closure_window, collect_files,
    collect_pr_issue_references, extract_issue_numbers, find_release_evidence,
    find_release_evidence_under, gather_closures, parse_changelog_section, parse_issues,
    parse_key_values, parse_release_metadata, parse_release_note_draft, select_release_pr,
    stage_trend,
};
use super::render::{
    assemble_markdown, eastern_date_time, eastern_date_time_text, format_publication_line,
    pipeline_latency_section, receipt_reference_line, render_human_output, report_link_hrefs,
    was_now_sections,
};
use super::{
    AcquiredSources, ClosureWindow, LessonRecurrence, ReleaseEvidence, ReportResult, eastern_time,
    heading_from_entry, normalize_version, parse_utc, project_name,
};

/// cas-692a: Chromium prints a relative link as a file:// URL into the
/// generating checkout, so a report names its source and print edition
/// by their GitHub URLs on main, where the post-release report is committed.
#[test]
fn report_links_name_the_main_github_files_not_the_checkout_cas_692a() {
    let (source, pdf) = report_link_hrefs(
        Some("o/r"),
        "main",
        "docs/release-reports/v9.99.1.md",
        "docs/release-reports/v9.99.1.pdf",
    );
    // pin: the exact URL is the link a reader of the published PDF follows.
    assert_eq!(source, "https://github.com/o/r/blob/main/docs/release-reports/v9.99.1.md");
    assert_eq!(pdf, "https://github.com/o/r/blob/main/docs/release-reports/v9.99.1.pdf");
}

/// cas-7860: issues are closed by hand minutes after the release PR
/// merges, so a report generated at merge+10s must still count the
/// issues that close at merge+30s, and must not recount an issue a
/// previous release already closed.
#[test]
fn release_closures_count_issues_closed_after_generation_starts() {
    let prs = serde_json::json!([
        {"number": 1226, "title": "Release v9.99.1: epic/burn-down-v43",
         "body": "### Fixed (#1225)", "url": "https://github.com/o/r/pull/1226",
         "createdAt": "2026-10-16T03:47:00Z", "mergedAt": "2026-10-16T05:04:14Z",
         "closingIssuesReferences": []},
        {"number": 1227, "title": "Release v9.99.2: epic/burn-down-v44",
         "body": "### Added — batch QA (#1203)\n### Fixed — a (#1204)\n### Fixed — b (#1205)\n### Fixed — c (#1225 follow-up)\n### Changed — d (#1211 in part)",
         "url": "https://github.com/o/r/pull/1227",
         "createdAt": "2026-10-16T08:56:17Z", "mergedAt": "2026-10-16T09:29:58Z",
         "closingIssuesReferences": []}
    ]);
    let pr = select_release_pr(&prs, "9.99.2").expect("release PR");
    assert_eq!(pr.number, 1227);
    let window = ClosureWindow {
        opened: pr.created_at,
        closes: pr.merged_at + closure_window(),
    };
    let issue = |number: u64, state: &str, closed: Option<&str>| {
        serde_json::json!({"number": number, "title": format!("Issue {number}"),
            "url": format!("https://github.com/o/r/issues/{number}"),
            "state": state, "closedAt": closed, "labels": []})
    };
    let merged = pr.merged_at;
    let closed_at = (merged + chrono::Duration::seconds(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let before = serde_json::json!([
        issue(1203, "OPEN", None), issue(1204, "OPEN", None), issue(1205, "OPEN", None),
        issue(1211, "OPEN", None), issue(1225, "CLOSED", Some("2026-10-16T05:11:00Z"))
    ]);
    let after = serde_json::json!([
        issue(1203, "CLOSED", Some(&closed_at)), issue(1204, "CLOSED", Some(&closed_at)),
        issue(1205, "CLOSED", Some(&closed_at)), issue(1211, "OPEN", None),
        issue(1225, "CLOSED", Some("2026-10-16T05:11:00Z"))
    ]);
    let clock = std::cell::Cell::new(merged + chrono::Duration::seconds(10));
    let snapshot = gather_closures(
        || {
            Ok(if clock.get() < merged + chrono::Duration::seconds(30) {
                before.clone()
            } else {
                after.clone()
            })
        },
        &pr.referenced,
        Some(&window),
        "o/r",
        || clock.get(),
        |pause| clock.set(clock.get() + chrono::Duration::from_std(pause).unwrap()),
    )
    .unwrap();
    let closed = snapshot
        .closed
        .iter()
        .map(|issue| issue.number)
        .collect::<Vec<_>>();
    assert_eq!(closed, vec![1203, 1204, 1205]);
    assert_eq!(snapshot.closed_outside, vec![1225]);
    assert_eq!(snapshot.still_open, vec![1211]);
}

/// cas-2bef: a release over a stage budget fails the latency section,
/// with every stage's earlier releases read from their receipts.
#[test]
fn pipeline_latency_section_fails_an_over_budget_stage_with_its_trend() {
    // cas-692a: with no latency receipt there is nothing it "records".
    let absent = pipeline_latency_section(&ReleaseEvidence::default());
    assert!(absent.contains("no latency receipt was found"), "{absent}");
    assert!(!absent.contains("records"), "{absent}");
    let root = tempfile::tempdir().unwrap();
    for (dir, receipt) in [
        (
            "v9.97.1-release",
            "TAG=v9.97.1\nSTAGE_SECS=gate:840,publish:600\n",
        ),
        (
            "v9.98.1-release",
            "TAG=v9.98.1\nSTAGE_SECS=gate:1797,publish:169\n",
        ),
        ("v9.99.1-release", "TAG=v9.99.1\nSTAGE_SECS=gate:300\n"),
        (
            "v9.99.0-release",
            "TAG=v9.99.0\nSTAGE_SECS=gate:3029,publish:1526\n",
        ),
    ] {
        fs::create_dir_all(root.path().join(dir)).unwrap();
        fs::write(
            root.path().join(dir).join("release-latency.receipt"),
            receipt,
        )
        .unwrap();
    }
    let mut files = Vec::new();
    collect_files(root.path(), &mut files);
    let mut evidence = ReleaseEvidence {
        stage_trend: stage_trend(&files, "v9.99.0", 5),
        ..ReleaseEvidence::default()
    };
    evidence.record_latency(&parse_key_values(
        "COMMIT_TO_MAIN=tasks:13,median:302911,worst:cas-462b:319886\n\
             STAGE_SECS=gate:3029,publish:1526,pr-body:0\n\
             STAGE_BUDGETS=gate:900,publish:1200\n\
             BUDGET_BREACHES=gate:3029/900,publish:1526/1200\n",
    ));
    let section = pipeline_latency_section(&evidence);
    assert!(
        section.contains("FAILED: 2 over budget. gate took 50m 29s against a 15m 0s budget; publish took 25m 26s against a 20m 0s budget."),
        "{section}"
    );
    assert!(
        section.contains(
            "- gate: 50m 29s (FAILED, budget 15m 0s); earlier releases, oldest first: v9.97.1 14m 0s · v9.98.1 29m 57s"
        ),
        "{section}"
    );
    assert!(
        section
            .contains("- pr-body: 0s (no budget); earlier releases, oldest first: unavailable"),
        "{section}"
    );
    assert!(
        section.contains("13 tasks, median 5048m 31s, worst cas-462b at 5331m 26s."),
        "{section}"
    );

    evidence.record_latency(&parse_key_values(
        "STAGE_SECS=gate:600\nSTAGE_BUDGETS=gate:900\nBUDGET_BREACHES=none\n",
    ));
    let section = pipeline_latency_section(&evidence);
    assert!(section.contains("Within budget: every measured stage"), "{section}");
    assert!(
        section.contains("- gate: 10m 0s (ok, budget 15m 0s);"),
        "{section}"
    );

    evidence.record_latency(&parse_key_values("PUBLISH_LATENCY_SECONDS=169\n"));
    assert!(pipeline_latency_section(&evidence).contains("Stage timings are unavailable"));
}

#[test]
fn publication_receipt_interventions_preserve_unknown_and_real_counts() {
    let mut evidence = ReleaseEvidence::default();
    for (value, expected) in [
        ("8", Some(8)),
        ("0", Some(0)),
        ("-1", None),
        ("", None),
        ("unknown", None),
    ] {
        evidence.record_latency(&parse_key_values(&format!("INTERVENTIONS={value}\n")));
        assert_eq!(evidence.interventions, expected);
    }
    evidence.record_latency(&HashMap::new());
    assert_eq!(evidence.interventions, None);
}

/// cas-a629: open blockers, a request time that fell back to the cut,
/// and a pre-event run with a count but no costs.
#[test]
fn end_to_end_release_metrics_render_each_blocker_with_its_cost() {
    let mut evidence = ReleaseEvidence::default();
    evidence.record_latency(&parse_key_values(
        "REQUEST_TO_PUBLISHED_SECS=3600\nREQUEST_SOURCE=cut-start\nCUT_TO_PUBLISHED_SECS=3600\n\
             BLOCKER_COUNT=3\nBLOCKER_COSTS=gate:600,pipeline:1700,receipts:100+\n",
    ));
    assert_eq!(evidence.request_to_published_seconds, Some(3600));
    assert_eq!(evidence.request_source.as_deref(), Some("cut-start"));
    assert_eq!(evidence.blocker_count, Some(3));
    assert_eq!(evidence.blocker_costs, vec![
        ("gate".into(), 600, true), ("pipeline".into(), 1700, true), ("receipts".into(), 100, false),
    ]);
    evidence.record_latency(&parse_key_values(
        "BLOCKER_COUNT=2\nBLOCKER_COSTS=unavailable\nCUT_TO_PUBLISHED_SECS=unavailable\n",
    ));
    assert_eq!(evidence.blocker_count, Some(2));
    assert!(evidence.blocker_costs.is_empty());
    assert_eq!(evidence.cut_to_published_seconds, None);
    assert_eq!(evidence.request_to_published_seconds, None);
    evidence.record_latency(&parse_key_values("BLOCKER_COUNT=0\nBLOCKER_COSTS=none\n"));
    assert_eq!(evidence.blocker_count, Some(0));
    assert!(evidence.blocker_costs.is_empty());
    evidence.record_latency(&HashMap::new());
    assert_eq!(evidence.blocker_count, None);
}

#[test]
fn publication_receipt_overrun_remains_visible_in_report_timing() {
    let mut evidence = ReleaseEvidence::default();
    for (seconds, within, budget) in [(908, false, Some(600)), (250, true, Some(600)), (908, true, None)] {
        evidence.record_latency(&parse_key_values(&format!(
            "PUBLISH_LATENCY_SECONDS={seconds}\nBUDGET_SECONDS=600\nWITHIN_BUDGET={within}\n"
        )));
        assert_eq!(evidence.publication_latency_seconds, Some(seconds));
        assert_eq!(evidence.publication_budget_seconds, budget);
    }
    evidence.record_latency(&parse_key_values("PUBLISH_LATENCY_SECONDS=-1\n"));
    assert_eq!(evidence.publication_latency_seconds, None);
    evidence.record_latency(&parse_key_values(
        "PUBLISH_START_KIND=main-landed\nPUBLISH_LATENCY_SECONDS=616\nBUDGET_SECONDS=600\nWITHIN_BUDGET=false\n",
    ));
    assert_eq!(evidence.publication_start_kind.as_deref(), Some("main-landed"));
    assert!(evidence.publication_endpoint().is_some());
}

/// cas-0dd1: with `[factory] artifacts_root` configured, the release
/// receipt is found under that root and named relative to it.
#[test]
fn release_receipt_is_found_and_named_under_the_configured_artifacts_root_cas_0dd1() {
    let artifacts = tempfile::tempdir().unwrap();
    let run = artifacts.path().join("release/v9.1.0-latency");
    fs::create_dir_all(&run).unwrap();
    fs::write(
        run.join("release-latency.receipt"),
        "TAG=v9.1.0\nPUBLISH_START_KIND=gate-green\nPUBLISH_LATENCY_SECONDS=300\nBUDGET_SECONDS=600\nWITHIN_BUDGET=true\nGATE_GREEN_EPOCH=1792079228\nPUBLISHED_AT=2026-10-15T15:52:08Z\n",
    )
    .unwrap();
    let configured = artifacts.path().display().to_string();
    let mut config = Config::default();
    let mut factory = config.factory();
    factory.artifacts_root = Some(configured.clone());
    config.factory = Some(factory);

    let evidence = find_release_evidence("v9.1.0", &None, None, &config);

    assert_eq!(evidence.green_to_published_seconds, Some(300));
    assert_eq!(
        receipt_reference_line(evidence.receipt_reference.as_ref()),
        format!(
            "Release receipt (relative to `{configured}`): `release/v9.1.0-latency/release-latency.receipt`.\n\n"
        )
    );
}

#[test]
fn main_push_receipts_report_green_or_main_fallback_without_unavailable_warning() {
    let green_root = tempfile::tempdir().unwrap();
    let green_dir = green_root.path().join("release/v3.55.0-latency");
    fs::create_dir_all(&green_dir).unwrap();
    fs::write(
        green_dir.join("release-latency.receipt"),
        "TAG=v3.55.0\nPUBLISH_START_KIND=gate-green\nPUBLISH_LATENCY_SECONDS=626\nBUDGET_SECONDS=600\nWITHIN_BUDGET=false\nGATE_GREEN_EPOCH=1792079228\nMAIN_LANDED_EPOCH=1792079238\nPUBLISHED_AT=2026-10-15T15:57:34Z\n",
    )
    .unwrap();
    let green = find_release_evidence_under("v3.55.0", &None, green_root.path());
    assert_eq!(green.green_to_published_seconds, Some(626));
    assert_eq!(green.main_to_published_seconds, Some(616));
    assert!(green.has_reportable_publication_timing());
    assert!(green.publication_endpoint().is_none());
    assert_eq!(green.publication_latency_seconds, Some(626));

    let fallback_root = tempfile::tempdir().unwrap();
    let fallback_dir = fallback_root.path().join("release/v3.55.0-latency");
    fs::create_dir_all(&fallback_dir).unwrap();
    fs::write(fallback_dir.join("gate.green.epoch"), "1792079228\n").unwrap();
    fs::write(fallback_dir.join("main.landed.epoch"), "1792079238\n").unwrap();
    fs::write(
        fallback_dir.join("release-latency.receipt"),
        "TAG=v3.55.0\nPUBLISH_START_KIND=main-landed\nPUBLISH_LATENCY_SECONDS=616\nBUDGET_SECONDS=600\nWITHIN_BUDGET=false\nMAIN_LANDED_EPOCH=1792079238\nPUBLISHED_AT=2026-10-15T15:57:34Z\n",
    )
    .unwrap();
    let fallback = find_release_evidence_under("v3.55.0", &None, fallback_root.path());
    assert_eq!(fallback.green_to_published_seconds, None);
    assert_eq!(fallback.main_to_published_seconds, Some(616));
    assert!(fallback.has_reportable_publication_timing());
    assert_eq!(fallback.publication_start_kind.as_deref(), Some("main-landed"));
    assert_eq!(
        ReleaseEvidence::default().has_reportable_publication_timing(),
        false
    );
}

#[test]
fn changelog_parser_selects_keep_a_changelog_section_and_entries() {
    let fixture = "# Changelog\n\n## [2.4.0] - 2026-09-01\n\n### Added\n- New thing (#12)\n\n### Fixed\n- Small fix\n\n## [2.3.0] - 2026-08-01\n- Older\n";
    let section = parse_changelog_section(fixture, "v2.4.0").expect("section");
    assert_eq!(section.date.as_deref(), Some("2026-09-01"));
    assert_eq!(section.entries.len(), 2);
    assert_eq!(section.entries[0].category, "Added");
    assert_eq!(section.entries[1].category, "Fixed");
    assert!(section.body.contains("New thing"));
}

#[test]
fn changelog_summarized_356_headings_count_changed_and_fixed_entries() {
    // These entries use the actual 3.56-style CHANGELOG summary headings.
    let fixture = "# Changelog\n\n## [9.99.1] - 2026-10-15\n\n### Fixed — the factory daemon loop no longer stalls on reminder probes (#1208, cas-a222)\n- External reminder probes (`branch_contained_in`, `tag_exists`, `ci_completed`) run off the daemon loop.\n\n### Changed — coordination and tools (#1188, #1197, #1207, cas-6853, cas-fa1c, cas-48e5, cas-b58a)\n- One `remind` refusal lists every missing requirement with an example.\n\n## [9.99.2] - 2026-10-15\n";
    let changelog = parse_changelog_section(fixture, "9.99.1").expect("section");
    assert_eq!(changelog.entries[0].category, "Fixed");
    assert_eq!(changelog.entries[1].category, "Changed");

    let sources = AcquiredSources {
        project: "fixture".to_string(),
        changes: changelog_changes(&changelog.body),
        release_pr: None,
        closure_window: None,
        issues_still_open: Vec::new(),
        issues_closed_outside: Vec::new(),
        changelog: Some(changelog),
        changelog_path: None,
        release_notes: None,
        release_note_articles: Vec::new(),
        release_note_user_punch: None,
        release: None,
        issues: Vec::new(),
        assets: Vec::new(),
        release_evidence: ReleaseEvidence::default(),
        github_repo: None,
        issue_count: 0,
        warnings: Vec::new(),
        retrieved_at: "2026-10-15T00:00:00Z".to_string(),
    };
    let report = assemble_markdown(Path::new("."), "9.99.1", "v9.99.1", &sources);

    assert_eq!(sources.changes.len(), 2);
    assert_eq!(sources.issue_count, 0);
    assert!(!sources.release_evidence.has_reportable_publication_timing());
}

#[test]
fn changelog_parser_joins_wrapped_entries_and_preserves_inline_code_heading() {
    let fixture = "# Changelog\n\n## [2.4.0] - 2026-09-01\n\n### Changed\n- `cas release report` assembles the\n  complete report from project sources.\n\n### Fixed\n- The report reports supervisor\n  delivery evidence without truncation.\n";
    let section = parse_changelog_section(fixture, "2.4.0").expect("section");

    assert_eq!(section.entries.len(), 2);
    assert_eq!(
        section.entries[0].text,
        "`cas release report` assembles the complete report from project sources."
    );
    assert_eq!(
        section.entries[1].text,
        "The report reports supervisor delivery evidence without truncation."
    );
    assert!(heading_from_entry(&section.entries[0].text).starts_with('`'));
}

/// GH #2328: an indented sub-bullet belongs to its parent entry. It is
/// neither counted nor charted, in an untitled or a grouped heading, and a
/// title keeps the case a product name was written in.
#[test]
fn indented_sub_bullets_are_not_separate_changes_gh_2328() {
    let section = parse_changelog_section(
        "## [9.99.4] - 2026-12-01\n\n### Fixed\n\n\
             - **macOS test fixtures stay private** — Was: shared. Now: per run.\n\
             - **A worker's sandbox covers only its own task** — Was: wide. Now:\n\
             \x20 narrow.\n\
             \x20 - Git paths are exact.\n\
             \x20 - `factory.claude.worker_sandbox=off` restores the old launch.\n\n\
             ### Added — Factory\n\n\
             - **Sandboxed workers** — Was: none. Now: sandboxed.\n\
             \x20 - Write and Edit stay guarded.\n\
             - **Task notes tail** — Was: lost. Now: kept.\n",
        "9.99.4",
    )
    .expect("section");

    let titles = changelog_changes(&section.body)
        .into_iter()
        .map(|change| change.title)
        .collect::<Vec<_>>();
    assert_eq!(
        titles,
        vec![
            "macOS test fixtures stay private",
            "A worker's sandbox covers only its own task",
            "Sandboxed workers",
            "Task notes tail",
        ]
    );
    assert_eq!(section.entries.len(), 4);
    assert!(section.entries[1].text.contains("Git paths are exact."));
}

#[test]
fn long_unicode_entry_heading_keeps_complete_chars_and_ellipsis_cas_8007() {
    let prefix = "a".repeat(96);
    for character in ["é", "—", "🌟"] {
        // Byte offset 97 lies inside this character, beyond the ASCII prefix.
        let entry = format!("{prefix}{character}{}", "z".repeat(12));
        assert_eq!(heading_from_entry(&entry), format!("{prefix}..."));
    }
    let short = "é".repeat(50);
    assert_eq!(heading_from_entry(&short), short);
    assert_eq!(heading_from_entry(&"a".repeat(101)), format!("{}...", "a".repeat(97)));
}

#[test]
fn release_note_articles_are_partitioned_into_user_and_developer_sections() {
    let draft = r#"User top-level

```text
*Live on production — User — Cassy v2.4.0*
Was: users had to assemble reports by hand. Now: one command builds the report.
```

User reply

```text
• *Readable report* — Was: the old report hid the evidence. Now: the report shows it.
```

Dev top-level

```text
*Live on production — Dev — Cassy v2.4.0*
Was: report sources were gathered manually. Now: the assembler gathers them.
```

Dev reply

```text
• *Assembler detail* — Was: the report omitted its inputs. Now: the assembler records them.
```
"#;
    let parsed = parse_release_note_draft(draft);
    let articles = parsed.articles;
    assert_eq!(
        parsed.user_punch.as_deref(),
        Some("one command builds the report.")
    );
    assert_eq!(articles.len(), 2);
    assert_eq!(
        articles
            .iter()
            .filter(|article| article.user_facing)
            .count(),
        1
    );
    assert_eq!(
        articles
            .iter()
            .filter(|article| !article.user_facing)
            .count(),
        1
    );
    assert_eq!(articles[0].was, "the old report hid the evidence.");
    assert_eq!(articles[0].title, "Readable report");
    assert_eq!(articles[1].now, "the assembler records them.");
    assert_eq!(articles[1].title, "Assembler detail");
    assert_eq!(articles[0].group, None);

    let mut sources = AcquiredSources {
        project: "fixture".to_string(),
        changes: Vec::new(),
        release_pr: None,
        closure_window: None,
        issues_still_open: Vec::new(),
        issues_closed_outside: Vec::new(),
        changelog: None,
        changelog_path: None,
        release_notes: None,
        release_note_articles: articles,
        release_note_user_punch: None,
        release: None,
        issues: Vec::new(),
        assets: Vec::new(),
        release_evidence: ReleaseEvidence::default(),
        github_repo: None,
        issue_count: 0,
        warnings: Vec::new(),
        retrieved_at: "2026-09-09T00:00:00Z".to_string(),
    };
    sources.release_evidence.record_latency(&parse_key_values(
        "PUBLISH_LATENCY_SECONDS=908\nBUDGET_SECONDS=600\nWITHIN_BUDGET=false\nINTERVENTIONS=8\n\
             REQUEST_TO_PUBLISHED_SECS=7200\nREQUEST_SOURCE=recorded\nCUT_TO_PUBLISHED_SECS=3600\n\
             BLOCKER_COUNT=2\nBLOCKER_COSTS=gate:600,pipeline:1700\nBLOCKED_SECS=2300\n",
    ));
    let report = assemble_markdown(Path::new("."), "2.4.0", "v2.4.0", &sources);

    // cas-a629: the whole wall clock and each blocker's cost.

    sources.release_evidence.record_latency(&parse_key_values(
        "PUBLISH_START_KIND=gate-green\nPUBLISH_LATENCY_SECONDS=626\nBUDGET_SECONDS=600\nWITHIN_BUDGET=false\n",
    ));
    sources.release_evidence.green_to_published_seconds = Some(626);
    let green_report = assemble_markdown(Path::new("."), "2.4.0", "v2.4.0", &sources);

    sources.release_evidence.record_latency(&parse_key_values(
        "PUBLISH_START_KIND=main-landed\nPUBLISH_LATENCY_SECONDS=616\nBUDGET_SECONDS=600\nWITHIN_BUDGET=false\n",
    ));
    sources.release_evidence.green_to_published_seconds = None;
    sources.release_evidence.main_to_published_seconds = Some(616);
    let main_landed_report = assemble_markdown(Path::new("."), "2.4.0", "v2.4.0", &sources);

    // cas-9734: the release's lesson recurrence rate.

    let recorded: LessonRecurrence = serde_json::from_str(
        r#"{"version":"9.98.0","rescues":4,"recurrences":2,"rate":0.5,"classes":["scratch-base","version-literals"]}"#,
    )
    .unwrap();
    sources.release_evidence.lesson_recurrence = Some(recorded.summary());
    let measured = assemble_markdown(Path::new("."), "2.4.0", "v2.4.0", &sources);

    sources.release_evidence.lesson_recurrence = None;
    sources.release_evidence.record_latency(&HashMap::new());
    let unavailable = assemble_markdown(Path::new("."), "2.4.0", "v2.4.0", &sources);

    let user = was_now_sections(&sources, true);
    let dev = was_now_sections(&sources, false);
    assert!(user.contains("Readable report"));
    assert!(!user.contains("report sources were gathered manually"));
    assert!(!dev.contains("report sources were gathered manually"));
    assert!(dev.contains("Assembler detail"));
    assert!(!dev.contains("Readable report"));
}

#[test]
fn release_note_groups_drive_verdict_and_titles() {
    let draft = r#"User top-level

```text
*Live on production — User — Cassy v2.4.0*
Was: the old release. Now: the release is ready to inspect.
```

User reply

```text
*Release reports*

• *Build the report* — Was: reports were manual. Now: one command builds them.

*Already live on hosts that updated from main*

• *Recall memory* — Was: recall could disappear. Now: memory stays visible.

• *Fair task closes* — Was: an old task could block a close. Now: verification checks the task's own range (#767).

• *Honest start-up line* — Was: worker identity was unclear. Now: the provider is named.
```

Dev reply

```text
*Release report command*

• *Assembler* — Was: sources were manual. Now: release reports are assembled.
```
"#;
    let parsed = parse_release_note_draft(draft);
    assert_eq!(
        parsed.user_punch.as_deref(),
        Some("the release is ready to inspect.")
    );
    assert_eq!(parsed.articles[0].group.as_deref(), Some("Release reports"));
    assert_eq!(
        parsed.articles[1].group.as_deref(),
        Some("Already live on hosts that updated from main")
    );
    assert_eq!(parsed.articles[2].title, "Fair task closes");

    assert_eq!(
        format_publication_line("2026-09-09T16:51:40Z"),
        "Published 9 September 2026 · 12:51 PM ET"
    );
}

#[test]
fn json_slack_draft_and_changelog_fallback_preserve_source_values_cas_0831() {
    let punch = "Report fixture 1893.";
    let title = "change-1893";
    let was = "before-1893";
    let now = "after-1893";
    let top = format!("*Live on production — User — Cassy v9.99.1*\nWas: {was} → Now: {punch}");
    let reply = format!("• *{title}*: Was: {was} → Now: {now}");
    let payload = serde_json::json!({
        "text": top, "blocks": [{"type": "section", "text": top}],
        "replies": [{"text": reply, "blocks": [{"type": "section", "text": reply}]}]
    });
    let text_draft = format!("## User thread\n\n```text\n{top}\n```\n\n```text\n{reply}\n```\n");
    let json_draft = format!("## User thread\n\n```json\n{}\n```\n", serde_json::to_string_pretty(&payload).unwrap());
    let mut sources = AcquiredSources {
        project: "fixture".into(), changes: Vec::new(), release_pr: None,
        closure_window: None, issues_still_open: Vec::new(), issues_closed_outside: Vec::new(),
        changelog: None, changelog_path: None, release_notes: None,
        release_note_articles: Vec::new(), release_note_user_punch: None,
        release: None, issues: Vec::new(), assets: Vec::new(),
        release_evidence: ReleaseEvidence::default(), github_repo: None,
        issue_count: 0, warnings: Vec::new(), retrieved_at: "2026-11-12T00:00:00Z".into(),
    };
    // Caller payload values are data; blocks repeat text and must not add articles.
    for draft in [&json_draft, &text_draft] {
        let parsed = parse_release_note_draft(draft);
        assert_eq!(parsed.user_punch.as_deref(), Some(punch));
        assert_eq!(parsed.articles.len(), 1);
        let article = &parsed.articles[0];
        assert_eq!((&article.title[..], &article.was[..], &article.now[..]), (title, was, now));
        sources.release_note_articles = parsed.articles;
        sources.release_note_user_punch = parsed.user_punch;
        let report = assemble_markdown(Path::new("."), "9.99.1", "v9.99.1", &sources);
        assert!(report.lines().any(|line| line == punch));
    }

    let detail = "detail-1893";
    let changelog = format!("## [9.99.1]\n\n### Fixed\n- **{title}** — Was: {was} Now: {now}\n\n### Documentation\n- **{detail}** — Was: {was} Now: {now}\n");
    sources.changelog = parse_changelog_section(&changelog, "9.99.1");
    sources.release_note_articles.clear();
    sources.release_note_user_punch = None;
    let user = was_now_sections(&sources, true);
    let dev = was_now_sections(&sources, false);
    // The report renderer consumes these Markdown headings and Was/Now fields.
    for (heading, audience, other) in [(title, &user, &dev), (detail, &dev, &user)] {
        let expected = format!("#### {heading}\n\nWas: {was}\n\nNow: {now}\n");
        assert!(audience.contains(&expected), "{audience}");
        assert_eq!(other.matches(heading).count(), 0);
    }
}

#[test]
fn reply_was_now_headings_do_not_become_release_groups() {
    let draft = r#"## User thread

**Top-level:**

```text
*Live on production — User — Cassy v9.99.1*
Was: release notes had structural headings. Now: report headings describe changes.
```

**Reply (Was → Now):**

```text
• *Wait for results* — Was: checks could finish later. Now: the change waits for checks.
```

## Dev thread

**Top-level:**

```text
*Live on production — Dev — Cassy v9.99.1*
Was: reports lacked evidence. Now: reports include verification evidence.
```

**Reply (Was → Now):**

```text
• *Merge admission* — Was: pending checks were advisory. Now: merges wait for them.
```
"#;
    let parsed = parse_release_note_draft(draft);
    let sources = AcquiredSources {
        project: "fixture".to_string(),
        changes: Vec::new(),
        release_pr: None,
        closure_window: None,
        issues_still_open: Vec::new(),
        issues_closed_outside: Vec::new(),
        changelog: None,
        changelog_path: None,
        release_notes: Some((PathBuf::from("release-notes.md"), draft.to_string())),
        release_note_articles: parsed.articles,
        release_note_user_punch: parsed.user_punch,
        release: None,
        issues: Vec::new(),
        assets: Vec::new(),
        release_evidence: ReleaseEvidence::default(),
        github_repo: None,
        issue_count: 0,
        warnings: Vec::new(),
        retrieved_at: "2026-10-15T00:00:00Z".to_string(),
    };
    let user = was_now_sections(&sources, true);
    let dev = was_now_sections(&sources, false);
    assert!(!user.contains("### Reply (Was → Now)"), "{user}");
    assert!(!dev.contains("### Reply (Was → Now)"), "{dev}");
    assert!(!user.contains("### Top-level"), "{user}");
    assert!(!dev.contains("### Top-level"), "{dev}");
    assert!(user.contains("### Release changes"), "{user}");
    assert!(dev.contains("### Release changes"), "{dev}");
}

#[test]
fn release_pr_body_issue_references_are_collected() {
    let value = serde_json::json!([
        {"body": "Release closes #767", "closingIssuesReferences": []}
    ]);
    let mut referenced = BTreeSet::new();
    collect_pr_issue_references(&value, &mut referenced);
    assert_eq!(referenced.into_iter().collect::<Vec<_>>(), vec![767]);
}

#[test]
fn project_name_prefers_the_configured_canonical_id() {
    let config = Config {
        project: Some(crate::config::ProjectConfig {
            canonical_id: Some("configured-project".to_string()),
            display_name: None,
            aliases: Vec::new(),
        }),
        ..Config::default()
    };
    assert_eq!(
        project_name(&config, Path::new("/repo/worker-worktree")),
        "configured-project"
    );
}

#[test]
fn issue_fixture_parses_labels_and_assets_preserve_digests() {
    let issues = serde_json::json!([
        {"number": 12, "title": "Build worker", "url": "https://github.com/o/r/issues/12", "state": "CLOSED", "closedAt": "2026-09-01T01:02:03Z", "labels": [{"name": "factory"}], "body": "worker"},
        {"number": 13, "title": "Mysterious change", "url": "https://github.com/o/r/issues/13", "state": "CLOSED", "closedAt": null, "labels": []}
    ]);
    let references = [12_u64, 13].into_iter().collect();
    let parsed = parse_issues(&issues, &references, "o/r");
    assert_eq!(classify_area(&parsed[0].title, ""), "Sessions");
    assert_eq!(classify_area(&parsed[1].title, ""), OTHER_AREA);

    let release = parse_release_metadata(
        &serde_json::json!({
            "publishedAt": "2026-09-01T01:02:03Z",
            "assets": [{"name": "cas.tar.gz", "size": 42, "url": "https://example/a", "digest": "sha256:abc", "contentType": "application/gzip"}]
        }),
        "o/r",
    );
    assert_eq!(release.assets[0].digest.as_deref(), Some("sha256:abc"));
    assert_eq!(release.assets[0].size, Some(42));
}

#[test]
fn version_parser_rejects_path_traversal_and_normalizes_tag() {
    assert_eq!(normalize_version("v3.20.0").unwrap(), "3.20.0");
    assert!(normalize_version("../secret").is_err());
    assert!(normalize_version("v").is_err());
}

/// cas-5389: human-facing times are Eastern 12-hour, EDT in October and
/// EST in January, switching at 2:00 AM local on the US DST Sundays.
#[test]
fn eastern_times_follow_us_daylight_saving() {
    let at = |value: &str| parse_utc(Some(value)).expect("timestamp");
    assert_eq!(eastern_time(at("2026-10-16T05:04:14Z")), "1:04 AM ET");
    assert_eq!(eastern_time(at("2026-01-15T17:30:00Z")), "12:30 PM ET");
    assert_eq!(
        eastern_date_time(at("2027-01-05T03:15:00Z")),
        "4 January 2027 · 10:15 PM ET"
    );
    // The Eastern date can differ from the UTC date.
    assert_eq!(
        format_publication_line("2026-10-15T01:34:05Z"),
        "Published 14 October 2026 · 9:34 PM ET"
    );
    // 8 March 2026: 1:59 AM EST, then 3:00 AM EDT.
    assert_eq!(eastern_time(at("2026-03-08T06:59:00Z")), "1:59 AM ET");
    assert_eq!(eastern_time(at("2026-03-08T07:00:00Z")), "3:00 AM ET");
    // 1 November 2026: 1:59 AM EDT, then 1:00 AM EST.
    assert_eq!(eastern_time(at("2026-11-01T05:59:00Z")), "1:59 AM ET");
    assert_eq!(eastern_time(at("2026-11-01T06:00:00Z")), "1:00 AM ET");
    // Non-timestamp text passes through unchanged.
    assert_eq!(eastern_date_time_text("unavailable"), "unavailable");
}

/// cas-7860: page one counts shipped changes by area, in plain titles,
/// and never lists an area without a change.
#[test]
fn changelog_changes_group_by_area_without_zero_rows() {
    let section = parse_changelog_section(
        "## [9.99.2] - 2026-10-16\n\n\
             ### Added — a batch QA mode: one staging walk covers every task in a batch (#1203, cas-d697)\n\n\
             - With `qa.mode = \"batch\"`, one walk covers the batch.\n\n\
             ### Fixed — Commander renders its designed type on every machine (cas-4427)\n\n\
             - Commander bundles its fonts.\n\n\
             ### Fixed — after /clear the heartbeat stays with the new session (cas-9735)\n\n\
             - The new session keeps it.\n\n\
             ### Fixed — `cas serve` starts while another agent is creating a task (cas-30e3)\n\n\
             - Boot skips a retired intent.\n\n\
             ### Tests and docs\n\n\
             - Flaky daemon tests are deterministic (cas-a8dc).\n",
        "9.99.2",
    )
    .expect("section");
    let changes = changelog_changes(&section.body);
    assert_eq!(changes.len(), 4, "tests and docs are not counted: {changes:?}");
    assert_eq!(
        changes[0].title,
        "A batch QA mode: one staging walk covers every task in a batch"
    );
    assert!(changes.iter().all(|change| !change.title.contains("cas-")));
    let areas = area_counts(&changes);
    assert_eq!(
        areas
            .iter()
            .map(|area| (area.area.as_str(), area.changes))
            .collect::<Vec<_>>(),
        vec![("Commander", 1), ("Sessions", 2), ("Tasks", 1)]
    );
    assert!(areas.iter().all(|area| area.changes > 0));

    // Untitled headings: each bullet is a change, titled by its bold lead-in.
    let section = parse_changelog_section(
        "## [9.99.3] - 2026-10-16\n\n### Fixed\n\n\
             - **Typing during cleanup** — Was: slow. → Now: off the input loop.\n\
             - **Loaded-proof receipts** — Was: a number could be borrowed. → Now: fields own them.\n\n\
             ### Added\n\n- **Peer ownership board** — Was: little context. → Now: owners are shown.\n\n\
             ### Documentation\n\n- **9.99.2 release report** — committed.\n",
        "9.99.3",
    )
    .expect("section");
    let titles = changelog_changes(&section.body)
        .into_iter()
        .map(|change| change.title)
        .collect::<Vec<_>>();
    assert_eq!(
        titles,
        vec!["Typing during cleanup", "Loaded-proof receipts", "Peer ownership board"]
    );

    // cas-3388: published 3.84.0 ends with Upgrade notes, which instruct
    // readers about changes already counted above them.
    let section = parse_changelog_section(include_str!("../../../../CHANGELOG.md"), "3.84.0")
        .expect("published 3.84.0 section");
    let mut kinds = std::collections::BTreeMap::<String, usize>::new();
    for change in changelog_changes(&section.body) {
        *kinds.entry(change.kind).or_default() += 1;
    }
    assert_eq!(
        kinds.into_iter().collect::<Vec<_>>(),
        vec![("Added".into(), 8), ("Changed".into(), 3), ("Fixed".into(), 2)]
    );
}

#[test]
fn human_output_wraps_paths_and_remedies_to_the_terminal_width() {
    let result = ReportResult {
        version: "3.19.0".to_string(),
        tag: "v3.19.0".to_string(),
        project: "fixture".to_string(),
        source_path: "/home/pippenz/.cas/artifacts/cas-7dfa/reports/v3.19.0.md".to_string(),
        html_path: "/home/pippenz/.cas/artifacts/cas-7dfa/reports/v3.19.0.html".to_string(),
        pdf_path: Some(
            "/home/pippenz/.cas/artifacts/cas-7dfa/reports/v3.19.0.pdf".to_string(),
        ),
        source_written: false,
        html_written: true,
        pdf_written: true,
        issue_count: 2,
        asset_count: 1,
        change_count: 0,
        change_areas: Vec::new(),
        warnings: vec![
            "source preserved: /home/pippenz/.cas/artifacts/cas-7dfa/reports/v3.19.0.md is authoritative for v3.19.0".to_string(),
        ],
        retrieved_at: "2026-09-09T15:00:00Z".to_string(),
        github_repo: None,
        release_published_at: None,
        green_to_published_seconds: None,
        brand_source: "defaults".to_string(),
        design: None,
    };
    let mut output = Vec::new();
    {
        let mut fmt = crate::ui::components::Formatter::new(
            &mut output,
            crate::ui::components::OutputMode::Plain,
            crate::ui::theme::ActiveTheme::default(),
            80,
        );
        render_human_output(&mut fmt, &result).unwrap();
    }
    let output = String::from_utf8(output).unwrap();
    assert!(
        output.lines().all(|line| line.chars().count() <= 80),
        "human output overflowed:\n{output}"
    );
    assert!(output.contains("  Source: "));
    assert!(output.contains("  HTML:  "));
    assert!(output.contains("  PDF:   "));
    assert!(output.contains("  Remedy: "));
    assert!(
        output.lines().any(|line| line.starts_with("          ")),
        "expected indented continuation line:\n{output}"
    );
}

#[test]
fn human_output_uses_ascii_marks_for_c_locale() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("LC_ALL", "C");
    env.remove("LC_CTYPE");
    env.remove("LANG");
    let result = ReportResult {
        version: "3.19.0".to_string(),
        tag: "v3.19.0".to_string(),
        project: "fixture".to_string(),
        source_path: "docs/release-reports/v3.19.0.md".to_string(),
        html_path: "docs/release-reports/v3.19.0.html".to_string(),
        pdf_path: None,
        source_written: false,
        html_written: true,
        pdf_written: false,
        issue_count: 0,
        asset_count: 0,
        change_count: 0,
        change_areas: Vec::new(),
        warnings: vec!["source preserved: docs/release-reports/v3.19.0.md".to_string()],
        retrieved_at: "2026-09-09T15:00:00Z".to_string(),
        github_repo: None,
        release_published_at: None,
        green_to_published_seconds: None,
        brand_source: "defaults".to_string(),
        design: None,
    };
    let mut output = Vec::new();
    {
        let mut fmt = crate::ui::components::Formatter::new(
            &mut output,
            crate::ui::components::OutputMode::Styled,
            crate::ui::theme::ActiveTheme::default(),
            80,
        );
        render_human_output(&mut fmt, &result).unwrap();
    }
    let output = String::from_utf8(output).unwrap();
    let output = crate::ui::components::test_helpers::strip_ansi_codes(&output);
    assert!(output.contains("[WARN] report ready - v3.19.0"), "{output}");
    assert!(output.contains("  [WARN] source preserved"), "{output}");
    assert!(!output.contains('⚠'));
    assert!(!output.contains('·'));
}

#[test]
fn extract_issue_numbers_excludes_pull_request_references() {
    // PR references should be excluded
    let text_with_prs = "Merged PR #788 and PR #789 to address issues #790, #791";
    let issues = extract_issue_numbers(text_with_prs);
    assert_eq!(issues, vec![790, 791], "Should skip PR #788 and PR #789");

    // PRs (plural) should be excluded
    let text_with_prs_plural = "PRs #792, #793 were merged; closes #794";
    let issues = extract_issue_numbers(text_with_prs_plural);
    assert_eq!(issues, vec![794], "Should skip PRs #792 and #793");

    // pull request should be excluded (case-insensitive)
    let text_with_pull_request = "Pull request #795 fixes issues #796, #797";
    let issues = extract_issue_numbers(text_with_pull_request);
    assert_eq!(issues, vec![796, 797], "Should skip pull request #795");

    // Bare issue references should be kept
    let text_bare = "This fixes #800 and relates to #801";
    let issues = extract_issue_numbers(text_bare);
    assert_eq!(issues, vec![800, 801], "Should keep bare issue references");

    // Issue references in parentheses should be kept
    let text_paren = "Change (#802) was requested in #803";
    let issues = extract_issue_numbers(text_paren);
    assert_eq!(issues, vec![802, 803], "Should keep parenthesized issue references");

    // Real v3.22.1 release notes example
    let v3_22_1_dev_thread = "• Dev thread — PR #788, #789, #790, #791, #792, #794 deliver v3.22.1";
    let issues = extract_issue_numbers(v3_22_1_dev_thread);
    assert_eq!(issues, Vec::<u64>::new(), "Should skip all PRs in the release notes dev thread");

    // Mix of real issues and PR references
    let mixed = "closes #767; Merged via PR #786. Related: PR #788, #789, #790, #791, #792, #794";
    let issues = extract_issue_numbers(mixed);
    assert_eq!(
        issues,
        vec![767],
        "Should only extract the real issue reference #767"
    );
}
