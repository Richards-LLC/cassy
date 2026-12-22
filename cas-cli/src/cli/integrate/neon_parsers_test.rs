//! Legacy Neon JSON/MCP-envelope compatibility fixtures for parsers exposed by
//! [`super::neon`] (cas-1549).
//!
//! Each fixture lives under `cas-cli/src/cli/integrate/fixtures/neon/` and is
//! embedded via `include_str!` so the parsers run against canonical Neon MCP
//! envelopes without any live transport. Parser-only tests live here (rather
//! than inline inside `neon.rs`'s `mod tests`) so the test-first posture
//! invariant holds — a future regression to a parser is caught by a test in a
//! file whose name advertises its subject.
//!
//! LiveNeonClient uses neonctl; these fixtures preserve the pure parsers
//! without requiring any live endpoint or MCP registration.

#![cfg(test)]

use super::neon::{
    parse_list_organizations, parse_list_projects,
};

const FIXTURE_LIST_ORGS: &str = include_str!("fixtures/neon/list_organizations.json");
const FIXTURE_LIST_PROJECTS: &str = include_str!("fixtures/neon/list_projects.json");

fn parse_fixture(s: &str) -> serde_json::Value {
    serde_json::from_str(s).expect("fixture must be valid JSON")
}

// --- list_organizations -----------------------------------------------------

#[test]
fn parse_list_organizations_handles_canonical_envelope() {
    let v = parse_fixture(FIXTURE_LIST_ORGS);
    let orgs = parse_list_organizations(&v).unwrap();
    assert_eq!(orgs.len(), 2);
    assert_eq!(orgs[0].id, "org-2k3q");
    assert_eq!(orgs[0].name, "Petra Stella");
    assert_eq!(orgs[1].id, "org-9m5p");
}

#[test]
fn parse_list_organizations_handles_bare_array() {
    let v = serde_json::json!([
        {"id": "org-1", "name": "A"},
        {"id": "org-2", "name": "B"}
    ]);
    let orgs = parse_list_organizations(&v).unwrap();
    assert_eq!(orgs.len(), 2);
}

// (cas-36fd0 dropped the `orgs` alias — it was speculative tolerance
// added without a real fixture. The corresponding test is removed.)

#[test]
fn parse_list_organizations_propagates_is_error_envelope() {
    let v = serde_json::json!({
        "content": [{"type": "text", "text": "{}"}],
        "isError": true
    });
    let err = parse_list_organizations(&v).unwrap_err();
}

#[test]
fn parse_list_organizations_bails_on_unknown_wrapper_key() {
    // A future upstream shape drift to {"items": [...]} must NOT silently
    // masquerade as an empty org list.
    let v = serde_json::json!({"items": [{"id": "org-1", "name": "X"}]});
    let err = parse_list_organizations(&v).unwrap_err();
    let s = err.to_string();
    assert!(s.contains("no `organizations` array"), "got: {s}");
    // Bail message must include a recovery hint citing cas-36fd0.
    assert!(s.contains("cas-36fd0"), "missing recovery hint: {s}");
}

#[test]
fn parse_list_organizations_errors_on_malformed_text_envelope() {
    let v = serde_json::json!({
        "content": [{"type": "text", "text": "definitely not json {{}"}]
    });
    let err = parse_list_organizations(&v).unwrap_err();
}

// --- list_projects ----------------------------------------------------------

#[test]
fn parse_list_projects_handles_canonical_envelope() {
    let v = parse_fixture(FIXTURE_LIST_PROJECTS);
    let projects = parse_list_projects(&v).unwrap();
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0].id, "proj-cool-bird");
    assert_eq!(projects[0].name, "gabber-studio");
    assert_eq!(projects[1].name, "ozer-health");
}

// (cas-36fd0 dropped the `data` alias — speculative tolerance without a
// real fixture. The corresponding test is removed.)

#[test]
fn parse_list_projects_propagates_is_error_envelope() {
    let v = serde_json::json!({
        "content": [{"type": "text", "text": "{}"}],
        "isError": true
    });
    let err = parse_list_projects(&v).unwrap_err();
}

#[test]
fn parse_list_projects_bails_on_unknown_wrapper_key() {
    let v = serde_json::json!({"items": [{"id": "p1", "name": "x"}]});
    let err = parse_list_projects(&v).unwrap_err();
    let s = err.to_string();
    assert!(s.contains("no `projects` array"), "got: {s}");
    assert!(s.contains("cas-36fd0"), "missing recovery hint: {s}");
}
