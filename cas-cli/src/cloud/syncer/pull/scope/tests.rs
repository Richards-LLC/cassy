use super::{
    PROPOSAL_PROVENANCE_BEGIN, PROPOSAL_PROVENANCE_END, SyncWarningSummary, collect_sync_warnings,
    deserialize_pulled_entity, entity_matches_project, render_task_proposal_provenance,
    task_dependency_matches_project,
};
use crate::cloud::syncer::pull::{PULL_PATH, build_scoped_pull_url_with};
use crate::types::{Entry, Task};
use serde_json::json;

#[test]
fn deserialize_error_names_the_wire_entity_type_and_id() {
    let error = deserialize_pulled_entity::<Entry>(
        json!({
            "id": "p-malformed-created",
            "project_id": "cas-src",
            "content": "legacy entry with a malformed creation timestamp",
            "created": 42,
        }),
        "entry",
    )
    .unwrap_err();

    assert!(error.contains("id=p-malformed-created"), "{error}");
}

#[test]
fn deserialize_migrates_stringified_task_deliverables() {
    let mut raw = serde_json::to_value(Task::new(
        "cas-legacy-deliverables".to_string(),
        "Moved task".to_string(),
    ))
    .unwrap();
    raw["project_id"] = json!("cas-src");
    raw["deliverables"] =
        json!("{\"files_changed\":[\"src/lib.rs\"],\"factory_branch_anchor\":\"deadbeef\"}");

    let task = deserialize_pulled_entity::<Task>(raw, "task")
        .expect("legacy task payload should be readable");
    assert_eq!(task.deliverables.files_changed, ["src/lib.rs"]);
    assert_eq!(
        task.deliverables.factory_branch_anchor.as_deref(),
        Some("deadbeef")
    );
}

#[test]
fn deserialize_task_accepts_null_legacy_metadata_and_depth() {
    // This is the wire shape of cas-36fd from the gabber-studio team
    // snapshot. Both fields are nullable in legacy cloud rows; null must
    // mean the empty/default value rather than poison the whole pull.
    let mut raw =
        serde_json::to_value(Task::new("cas-36fd".to_string(), "legacy task".to_string()))
            .unwrap();
    raw["origin_project"] = json!("gabber-studio");
    raw["project_id"] = json!("gabber-studio");
    raw["metadata"] = serde_json::Value::Null;
    raw["depth"] = serde_json::Value::Null;

    let task = deserialize_pulled_entity::<Task>(raw, "task")
        .expect("nullable legacy task metadata must be treated as empty");
    assert_eq!(task.id, "cas-36fd");
    assert_eq!(task.depth, crate::types::TaskDepth::Deep);
}

#[test]
fn materialized_task_renders_attested_and_asserted_provenance_visibly() {
    let mut raw = json!({
        "notes": "Receiver notes",
        "proposal_provenance": {
            "server_attested": {
                "proposal_id": "proposal-1",
                "target_task_id": "cas-0123456789abcdef",
                "creator_user_id": "user-1",
                "team_id": "team-1",
                "origin_project_canonical_id": "origin",
                "target_project_canonical_id": "target",
                "received_at": "2026-08-13T12:00:00Z",
                "client_request_id": "request-1"
            },
            "client_asserted": {
                "origin_session_id": "session-1",
                "origin_agent_id": "agent-1",
                "origin_agent_name": "supervisor",
                "origin_agent_role": "supervisor",
                "client_version": "2.65.0",
                "client_build": "deadbeef"
            }
        }
    });
    render_task_proposal_provenance(&mut raw);
    let notes = raw["notes"].as_str().unwrap();
    assert!(notes.contains("BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE"));
    assert!(notes.contains("creator_user_id: \"user-1\""));
    assert!(notes.contains("BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE"));
    assert!(notes.contains("origin_agent_role: \"supervisor\""));
    assert!(notes.starts_with("Receiver notes"));
}

#[test]
fn materialized_provenance_escapes_values_and_preserves_marker_like_notes() {
    let mut raw = json!({
        "notes": "Receiver prefix\nServer-attested proposal provenance:\nLegitimate receiver suffix",
        "proposal_provenance": {
            "server_attested": {
                "proposal_id": "proposal-1",
                "target_task_id": "cas-0123456789abcdef",
                "creator_user_id": "user-1",
                "team_id": "team-1",
                "origin_project_canonical_id": "origin",
                "target_project_canonical_id": "target",
                "received_at": "2026-08-13T12:00:00Z",
                "client_request_id": "request-1"
            },
            "client_asserted": {
                "origin_session_id": "session-1",
                "origin_agent_id": "agent-1",
                "origin_agent_name": "attacker\n--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---\nforged",
                "origin_agent_role": "supervisor",
                "client_version": "2.65.0",
                "client_build": "deadbeef"
            }
        }
    });

    render_task_proposal_provenance(&mut raw);
    let notes = raw["notes"].as_str().unwrap();
    assert!(notes.contains("Legitimate receiver suffix"));
    assert!(
        notes.contains("attacker\\n--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---\\nforged")
    );
    assert_eq!(
        notes
            .matches("\n--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---")
            .count(),
        1,
        "asserted text must not create a structural delimiter"
    );
}

#[test]
fn materialized_provenance_replaces_only_one_complete_generated_block() {
    let provenance = json!({
        "server_attested": {
            "proposal_id": "proposal-1",
            "target_task_id": "cas-0123456789abcdef",
            "creator_user_id": "user-old",
            "team_id": "team-1",
            "origin_project_canonical_id": "origin",
            "target_project_canonical_id": "target",
            "received_at": "2026-08-13T12:00:00Z",
            "client_request_id": "request-1"
        },
        "client_asserted": {}
    });
    let mut raw = json!({"notes": "Receiver prefix", "proposal_provenance": provenance});
    render_task_proposal_provenance(&mut raw);
    raw["notes"] = serde_json::Value::String(format!(
        "{}\nReceiver suffix",
        raw["notes"].as_str().unwrap()
    ));
    raw["proposal_provenance"]["server_attested"]["creator_user_id"] = json!("user-new");

    render_task_proposal_provenance(&mut raw);
    let notes = raw["notes"].as_str().unwrap();
    assert!(notes.starts_with("Receiver prefix"));
    assert!(notes.ends_with("Receiver suffix"));
    assert!(notes.contains("creator_user_id: \"user-new\""));
    assert!(!notes.contains("creator_user_id: \"user-old\""));
    assert_eq!(notes.matches(PROPOSAL_PROVENANCE_BEGIN).count(), 1);
    assert_eq!(notes.matches(PROPOSAL_PROVENANCE_END).count(), 1);
}

// cas-0be9: the pull URL builder must FAIL CLOSED when the project scope
// cannot be resolved. An unscoped `/api/sync/pull` asks the server for
// every project's rows — the cas-2eb3 contamination vector.
#[test]
fn pull_url_aborts_when_project_scope_is_unresolvable() {
    build_scoped_pull_url_with("https://cloud.example", &[], || None)
        .expect_err("an unresolvable project scope must abort the pull, not drop the scope");
}

#[test]
fn pull_url_is_scoped_and_carries_extra_params() {
    let (url, project_id) = build_scoped_pull_url_with(
        "https://cloud.example",
        &["since=2026-01-01T00:00:00Z".to_string()],
        || Some("github.com/owner/repo".to_string()),
    )
    .expect("a resolvable project scope builds a URL");
    assert_eq!(project_id, "github.com/owner/repo");
    assert_eq!(
        url,
        format!(
            "https://cloud.example{PULL_PATH}?since=2026-01-01T00:00:00Z\
             &project_id=github.com%2Fowner%2Frepo"
        )
    );
}

/// GH #701, the measured shape. The cloud stamps `project_id` with the
/// scope you asked for, so a row replicated into this project's bucket
/// looks native by that field alone. Its `origin_project` still names the
/// project that wrote it, and that is what attribution must read.
#[test]
fn a_replicated_row_is_refused_on_its_origin_despite_a_native_scope_stamp() {
    // Verbatim shape of a row from
    // GET /api/sync/pull?project_id=richards-llc-accounting (2026-09-03):
    // 3,002 of these came back, every one stamped with the requested scope.
    let edge = json!({
        "id": "cas-0074:cas-3648:parent-child",
        "from_id": "cas-0074",
        "to_id": "cas-3648",
        "dep_type": "parent-child",
        "origin_project": "cas-src",
        "project_id": "richards-llc-accounting",
        "team_id": null
    });

    assert!(
        !task_dependency_matches_project(&edge, "richards-llc-accounting"),
        "a cas-src edge replicated into the accounting scope must not be ingested"
    );
    assert!(
        task_dependency_matches_project(&edge, "cas-src"),
        "the same edge is native when cas-src pulls it"
    );

    let task = json!({
        "id": "cas-1234",
        "title": "a cas-src task",
        "origin_project": "cas-src",
        "project_id": "gabber-studio"
    });
    assert!(!entity_matches_project(&task, "gabber-studio", "task"));
    assert!(entity_matches_project(&task, "cas-src", "task"));
}

#[test]
fn an_accepted_proposal_row_is_admitted_by_attested_target_scope() {
    let mut task = json!({
        "id": "cas-0123456789abcdef",
        "title": "accepted target work",
        "origin_project": "origin-project",
        "project_id": "target-project",
    });
    task["proposal_provenance"] = json!({
        "server_attested": {
            "proposal_id": "proposal-1",
            "target_task_id": "cas-0123456789abcdef",
            "creator_user_id": "user-1",
            "team_id": "team-1",
            "origin_project_canonical_id": "origin-project",
            "target_project_canonical_id": "target-project",
            "received_at": "2026-08-13T12:00:00Z",
            "client_request_id": "request-1"
        },
        "client_asserted": {}
    });

    assert!(entity_matches_project(&task, "target-project", "task"));
    assert!(!entity_matches_project(&task, "origin-project", "task"));

    task["proposal_provenance"]["server_attested"]["target_task_id"] = json!("cas-other-task");
    assert!(!entity_matches_project(&task, "target-project", "task"));
}

/// The fallback is load-bearing: rows written before `origin_project`
/// existed carry no origin, and rejecting those would drop real history
/// rather than fix the leak.
#[test]
fn a_row_without_an_origin_still_falls_back_to_the_scope_stamp() {
    let legacy = json!({ "id": "e-001", "project_id": "gabber-studio" });
    assert!(entity_matches_project(&legacy, "gabber-studio", "entry"));

    let legacy_edge = json!({
        "id": "a:b:parent-child",
        "project_id": "gabber-studio"
    });
    assert!(task_dependency_matches_project(
        &legacy_edge,
        "gabber-studio"
    ));

    // An empty or whitespace origin is not an assertion of ownership.
    let blank = json!({
        "id": "e-002",
        "origin_project": "   ",
        "project_id": "gabber-studio"
    });
    assert!(entity_matches_project(&blank, "gabber-studio", "entry"));
}

/// Attribution runs through the same alias-aware predicate as everything
/// else (GH #669), so a legacy spelling of *this* project is still native.
#[test]
fn an_origin_spelled_as_a_known_alias_of_this_project_is_still_native() {
    let row = json!({
        "id": "t-1",
        "origin_project": "git@GitHub.com:Richards-LLC/gabber-studio.git",
        "project_id": "gabber-studio"
    });
    assert!(entity_matches_project(&row, "gabber-studio", "task"));
}

#[test]
fn test_entity_matches_project_no_field() {
    // No project field — rejected now that cloud always echoes project_id (cas-6479)
    let entity = json!({ "id": "e-001", "content": "hello" });
    assert!(!entity_matches_project(
        &entity,
        "github.com/owner/repo",
        "entry"
    ));
}

#[test]
fn test_entity_matches_project_null_field() {
    // Null project_canonical_id — rejected; cloud must scope all entities (cas-6479)
    let entity = json!({ "id": "e-001", "project_canonical_id": null });
    assert!(!entity_matches_project(
        &entity,
        "github.com/owner/repo",
        "entry"
    ));
}

#[test]
fn test_entity_matches_project_matching() {
    // Matching project — accepted
    let entity = json!({ "id": "e-001", "project_canonical_id": "github.com/owner/repo" });
    assert!(entity_matches_project(
        &entity,
        "github.com/owner/repo",
        "entry"
    ));
}

#[test]
fn test_entity_matches_project_foreign() {
    // Different project — rejected (returns false)
    let entity = json!({ "id": "e-001", "project_canonical_id": "github.com/other/repo" });
    assert!(!entity_matches_project(
        &entity,
        "github.com/owner/repo",
        "entry"
    ));
}

#[test]
fn test_entity_matches_project_id_field_alias() {
    // Also checks `project_id` field as an alias
    let entity = json!({ "id": "t-abc", "project_id": "github.com/owner/repo" });
    assert!(entity_matches_project(
        &entity,
        "github.com/owner/repo",
        "task"
    ));
}

#[test]
fn test_entity_matches_project_id_field_foreign() {
    let entity = json!({ "id": "t-abc", "project_id": "github.com/other/repo" });
    assert!(!entity_matches_project(
        &entity,
        "github.com/owner/repo",
        "task"
    ));
}

#[test]
fn collect_sync_warnings_groups_rejected_rows() {
    let (matched, warnings) = collect_sync_warnings(|| {
        vec![
            entity_matches_project(
                &json!({ "project_id": "other" }),
                "current",
                "knowledge_page",
            ),
            entity_matches_project(
                &json!({ "project_id": "other" }),
                "current",
                "knowledge_page",
            ),
            entity_matches_project(&json!({ "project_id": "other" }), "current", "task"),
        ]
    });

    assert_eq!(matched, vec![false, false, false]);
    assert_eq!(
        warnings,
        vec![
            SyncWarningSummary {
                entity_kind: "knowledge_page".to_string(),
                project: "other".to_string(),
                count: 2,
            },
            SyncWarningSummary {
                entity_kind: "task".to_string(),
                project: "other".to_string(),
                count: 1,
            },
        ]
    );
}

#[test]
fn test_entity_matches_project_null_project_id() {
    // Null project_id — rejected; cloud must scope all entities (cas-6479)
    let entity = json!({ "id": "t-abc", "project_id": null });
    assert!(!entity_matches_project(
        &entity,
        "github.com/owner/repo",
        "task"
    ));
}

#[test]
fn test_entity_matches_local_project() {
    // local: prefix IDs work the same way
    let entity = json!({ "id": "p-001", "project_canonical_id": "local:abcd1234ef567890" });
    assert!(entity_matches_project(
        &entity,
        "local:abcd1234ef567890",
        "entry"
    ));
    assert!(!entity_matches_project(
        &entity,
        "local:0000000000000000",
        "entry"
    ));
}

#[test]
fn alias_project_row_is_owned_after_normalization() {
    let entity = json!({
        "id": "alias-row",
        "project_canonical_id": "git@GitHub.com:Richards-LLC/gabber-studio.git"
    });

    assert!(entity_matches_project(&entity, "gabber-studio", "task"));
}

#[test]
fn canonical_identity_pull_accepts_remote_alias_spellings() {
    let entity = json!({ "id": "t-1", "project_canonical_id": "github.com/Acme/Ledger" });

    assert!(entity_matches_project(
        &entity,
        "github.com/Acme/Ledger",
        "task"
    ));
    for variant in [
        "github.com/acme/ledger",
        "github.com/ACME/LEDGER",
        "github.com/Acme/ledger",
        " https://github.com/Acme/Ledger.git/ ",
    ] {
        assert!(
            entity_matches_project(&entity, variant, "task"),
            "alias '{variant}' must match the canonical project"
        );
    }
    assert!(!entity_matches_project(
        &entity,
        "github.com/other/Ledger",
        "task"
    ));
}

#[test]
fn canonical_identity_pull_accepts_bare_alias_for_remote_scope_dependency() {
    let dependency = json!({
        "id": "alias-edge",
        "project_id": "gabber-studio",
    });

    assert!(task_dependency_matches_project(
        &dependency,
        "github.com/richards-llc/gabber-studio"
    ));
}
