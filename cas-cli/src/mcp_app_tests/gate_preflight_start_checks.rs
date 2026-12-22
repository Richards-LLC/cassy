//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/gate_preflight_tests.rs` that need the `cas` application.
use crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::cut_to_fit;
use crate::mcp::CasCore;
use crate::store::open_task_store;
use crate::test_env_guard::TestEnvGuard;

use crate::mcp::tools::core::task::lifecycle::close_ops::blast_radius_park_tests::{ID, fixture, git};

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

    // C-42's test reads the same table (scripts/test-doc-fragments.py).
    let mut rows = vec![("Docs pass for v4.81", "Regenerate .claude/CODEMAP.md from the current tree.", false)];
    for line in include_str!("../../../scripts/generated-docs-refresh.examples.tsv").lines() {
        let (refresh, title) = line.split_once('\t').expect("yes or no, tab, text");
        rows.push((title, "", refresh == "no"));
    }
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

/// The brief start response must hold the checks that can refuse a park. A full
/// response cuts the test principle first and says so, then every other close
/// check from the last up, so one very long line (a wide task's proof targets)
/// never pushes the whole advisory out of the response.
#[tokio::test]
async fn start_advisory_cuts_the_lowest_value_line_first_and_names_it() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let cas_dir = f.dir.path().join(".cas");
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    let task = open_task_store(&cas_dir).unwrap().get(ID).unwrap();
    let advisory = format!("{}\n\n🧪 {}", core.close_requirements(&task), crate::task_assignment::TEST_PRINCIPLE);

    assert_eq!(cut_to_fit(&advisory, advisory.len()).as_deref(), Some(advisory.as_str()));
    let cut = cut_to_fit(&advisory, advisory.len() - 1).expect("one cut fits");
    assert!(cut.len() < advisory.len(), "{cut}");
    assert!(!cut.contains('🧪') && cut.contains("- Branch:"), "{cut}");
    assert!(cut.ends_with("Cut for length, saved in full: test principle."), "{cut}");
    assert!(cut_to_fit(&advisory, 50).is_none());

    // Where the lane script exists the review waits for its set, so a cut
    // response still names the command.
    let lane = "`python3 scripts/ci-test-impact.py lane --base-sha origin/main`";
    assert!(advisory.contains("- Proof: ") && !advisory.contains(lane), "{advisory}");
    std::fs::create_dir_all(f.worker_path.join("scripts")).unwrap();
    std::fs::write(f.worker_path.join("scripts/ci-test-impact.py"), "").unwrap();
    git(&f.worker_path, &["add", "scripts"]);
    git(&f.worker_path, &["commit", "-qm", "lane script"]);

    let mut wide = task.clone();
    wide.proof_targets = (0..60).map(|i| format!("cas-cli mcp::tools::core::task::lifecycle::close_ops::target_{i:03}")).collect();
    let wide_advisory = format!("{}\n\n🧪 {}", core.close_requirements(&wide), crate::task_assignment::TEST_PRINCIPLE);
    assert!(wide_advisory.contains("target_059") && wide_advisory.len() > 4000, "{wide_advisory}");
    for limit in [1400, 900, 500] {
        let fit = cut_to_fit(&wide_advisory, limit).unwrap_or_else(|| panic!("nothing fits {limit} bytes"));
        assert!(fit.len() <= limit && !fit.contains("target_059"), "{limit}: {fit}");
        assert!(limit < 900 || fit.contains(lane), "{limit}: {fit}");
        assert!(fit.contains("saved in full:") && fit.contains("Proof targets"), "{limit}: {fit}");
    }
}
