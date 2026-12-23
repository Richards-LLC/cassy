//! `qa_impact` tests that need nothing from the `cas` application.

use crate::config::QaConfig;
use crate::qa_impact::*;
use crate::test_fixtures::qa_impact::*;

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
