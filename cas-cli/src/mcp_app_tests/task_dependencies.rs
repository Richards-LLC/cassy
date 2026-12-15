//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/dependencies.rs` that need the `cas` application.

use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ErrorCode;

use crate::mcp::CasCore;
use crate::mcp::tools::types::DependencyRequest;

#[tokio::test]
async fn parent_link_persists_live_epic_target_without_overwriting_explicit_lane_cas_edba() {
    use cas_types::WorkTarget;
    use tempfile::TempDir;

    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();

    let mut epic = Task::new("cas-edba-epic".into(), "target epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/live-target".into());
    epic.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-edba".into(),
        target_branch: "main".into(),
    });
    store.add(&epic).unwrap();

    let mut inherited = Task::new("cas-edba-inherit".into(), "trunk child".into());
    inherited.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-edba".into(),
        target_branch: "main".into(),
    });
    store.add(&inherited).unwrap();

    core.cas_task_dep_add(Parameters(DependencyRequest {
        from_id: inherited.id.clone(),
        to_id: epic.id.clone(),
        dep_type: "parent".into(),
    }))
    .await
    .expect("link trunk child to epic");
    assert_eq!(
        store
            .get(&inherited.id)
            .unwrap()
            .deliverables
            .work_target
            .unwrap()
            .target_branch,
        "epic/live-target",
        "the persisted close target must equal the branch merge selected"
    );

    let mut explicit = Task::new("cas-edba-explicit".into(), "release child".into());
    explicit.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-edba".into(),
        target_branch: "release/operator-selected".into(),
    });
    store.add(&explicit).unwrap();
    core.cas_task_dep_add(Parameters(DependencyRequest {
        from_id: explicit.id.clone(),
        to_id: epic.id,
        dep_type: "parent".into(),
    }))
    .await
    .expect("link explicit child to epic");
    assert_eq!(
        store
            .get(&explicit.id)
            .unwrap()
            .deliverables
            .work_target
            .unwrap()
            .target_branch,
        "release/operator-selected",
        "an explicit non-default target remains task authority"
    );
}

/// cas-96ab: `dep_add` and `dep_remove` read `dep_type` the same way.
/// `dep_add` used to coerce `extracted` (and the hyphenated spellings
/// `dep_remove` accepts) to Blocks, so the edge it wrote was not the one
/// a matching `dep_remove` looked for.
#[tokio::test]
async fn dep_add_and_dep_remove_accept_the_same_dep_type_spellings_cas_96ab() {
    use tempfile::TempDir;

    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    for (spelling, expected) in [
        ("extracted", DependencyType::ExtractedFrom),
        ("extractedfrom", DependencyType::ExtractedFrom),
        ("extracted-from", DependencyType::ExtractedFrom),
        ("extracted_from", DependencyType::ExtractedFrom),
        ("parent-child", DependencyType::ParentChild),
        ("discovered-from", DependencyType::DiscoveredFrom),
        ("requires_start", DependencyType::RequiresStart),
        ("related", DependencyType::Related),
        ("blocks", DependencyType::Blocks),
    ] {
        let from = format!("cas-96ab-from-{spelling}");
        let to = format!("cas-96ab-to-{spelling}");
        store.add(&Task::new(from.clone(), "from".into())).unwrap();
        store.add(&Task::new(to.clone(), "to".into())).unwrap();
        core.cas_task_dep_add(Parameters(DependencyRequest {
            from_id: from.clone(),
            to_id: to.clone(),
            dep_type: spelling.into(),
        }))
        .await
        .unwrap_or_else(|error| panic!("dep_add {spelling}: {error:?}"));
        let stored: Vec<DependencyType> = store
            .get_dependencies(&from)
            .unwrap()
            .into_iter()
            .map(|dep| dep.dep_type)
            .collect();
        assert_eq!(stored, vec![expected], "dep_add dep_type={spelling}");
        let removed = core.cas_task_dep_remove(Parameters(DependencyRequest {
            from_id: from.clone(),
            to_id: to.clone(),
            dep_type: spelling.into(),
        }))
        .await
        .unwrap_or_else(|error| panic!("dep_remove {spelling}: {error:?}"));
        assert_eq!(
            removed.structured_content,
            Some(serde_json::json!({
                "removed_dependency": { "from_id": from, "to_id": to, "dep_type": expected }
            })),
            "the removal receipt identifies the removed edge and type"
        );
        assert!(
            store.get_dependencies(&from).unwrap().is_empty(),
            "dep_remove dep_type={spelling} removes the edge dep_add wrote"
        );
    }
    for (index, invalid) in ["duplicate", "not-a-dependency", ""].into_iter().enumerate() {
        let from = format!("cas-e659-from-{index}");
        let to = format!("cas-e659-to-{index}");
        store.add(&Task::new(from.clone(), "from".into())).unwrap();
        store.add(&Task::new(to.clone(), "to".into())).unwrap();
        let request = || Parameters(DependencyRequest {
            from_id: from.clone(), to_id: to.clone(), dep_type: invalid.into(),
        });
        let error = core.cas_task_dep_add(request()).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(error.data.as_ref().unwrap()["valid_values"], serde_json::json!([
            "blocks", "requires_start", "related", "parent", "discovered", "extracted"
        ]));
        assert!(store.get_dependencies(&from).unwrap().is_empty());
        assert_eq!(store.get(&from).unwrap().status, TaskStatus::Open);

        store.add_dependency(&Dependency::new(from.clone(), to.clone(), DependencyType::Blocks)).unwrap();
        let error = core.cas_task_dep_remove(request()).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let remaining = store.get_dependencies(&from).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].dep_type, DependencyType::Blocks);
    }
}
