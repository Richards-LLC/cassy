use super::*;
use crate::mcp::CasCore;
use crate::store::open_task_store;
use crate::test_support::TestEnvGuard;

use super::super::blast_radius_park_tests::{ID, fixture, git};

/// cas-cd84: a worker assigned to refresh CODEMAP and PRODUCT_OVERVIEW was told
/// at start never to edit them. Each row is one task through the real start
/// checks; only a refresh task loses the ban.
#[tokio::test]
async fn start_checks_ban_generated_doc_edits_except_for_a_refresh_task_cas_cd84() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    std::fs::create_dir_all(f.worker_path.join("docs/product-overview.d")).unwrap();
    std::fs::write(f.worker_path.join("docs/product-overview.d/README.md"), "Fragments\n").unwrap();
    git(&f.worker_path, &["add", "docs"]);
    git(&f.worker_path, &["commit", "-qm", "fragments"]);
    let cas_dir = f.dir.path().join(".cas");
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    let assigned = open_task_store(&cas_dir).unwrap().get(ID).unwrap();

    let rows = [
        // The incident's own words mention both files but are not a refresh.
        ("turn the gear", "", true),
        (
            "Start close check tells a worker \"never edit CODEMAP/PRODUCT_OVERVIEW\" even when its assigned task is to refresh exactly those docs",
            "A worker whose task was a CODEMAP and PRODUCT_OVERVIEW refresh got the generic line; release prep regenerates them.",
            true,
        ),
        ("Refresh CODEMAP and PRODUCT_OVERVIEW", "", false),
        ("Docs pass for v4.81", "Regenerate .claude/CODEMAP.md from the current tree.", false),
    ];
    for (title, description, banned) in rows {
        let mut task = assigned.clone();
        task.title = title.into();
        task.description = description.into();
        let checks = core.close_requirements(&task);
        assert!(checks.contains("Docs:"), "{title}: {checks}");
        assert_eq!(
            checks.contains("never edit .claude/CODEMAP.md or docs/PRODUCT_OVERVIEW.md"),
            banned,
            "{title}: {checks}"
        );
    }
}
