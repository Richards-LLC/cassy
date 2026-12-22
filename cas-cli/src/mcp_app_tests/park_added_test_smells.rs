//! Park refuses a fixed wait the delivery adds to a test, through the real worker close.
use crate::mcp::tools::core::task::lifecycle::close_ops::blast_radius_park_tests::{ID, LANE, call, fixture, git};
use crate::store::open_task_store;
use crate::test_env_guard::TestEnvGuard;
use cas_types::TaskStatus;
use std::path::Path;

const SPEC: &str = "hub-web/e2e/seat.spec.ts";
const OLD: &str = "test('old', async ({ page }) => {\n  await page.waitForTimeout(100);\n});\n";

fn commit(repo: &Path, files: &[(&str, &str)], message: &str) {
    for (path, body) in files {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", message]);
}

/// Closes a delivery that `deliver` commits on a target holding `OLD`.
async fn park(deliver: impl FnOnce(&Path, &Path)) -> (String, TaskStatus, String) {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    commit(repo, &[(SPEC, OLD)], "seed spec");
    git(repo, &["push", "-q", "origin", "main"]);
    git(&f.worker_path, &["merge", "-q", "--no-edit", "main"]);
    deliver(&f.worker_path, repo);
    git(&f.worker_path, &["push", "-q", "origin", LANE]);
    let reply = call(&f.worker, serde_json::json!({"action": "close", "id": ID, "reason": "seat waits"})).await;
    let task = open_task_store(&repo.join(".cas")).unwrap().get(ID).unwrap();
    (reply, task.status, task.notes)
}

fn message() -> String {
    format!("test({ID}): seat spec")
}

#[tokio::test]
async fn an_added_wait_without_a_reason_refuses_park_and_names_every_line() {
    let new = format!(
        "{OLD}test('new', async ({{ page }}) => {{\n  await page.goto('/', {{ waitUntil: 'networkidle' }});\n  await page.waitForTimeout(500); // cas-allow-wait:\n}});\n"
    );
    let (reply, status, _) = park(|lane, _| commit(lane, &[(SPEC, &new)], &message())).await;
    assert_ne!(status, TaskStatus::AwaitingMerge, "{reply}");
    assert!(crate::gates::codes_in(&reply).contains(&"G-180"), "{reply}");
    let listed: Vec<&str> = reply.lines().filter(|line| line.starts_with("- hub-web/")).collect();
    assert_eq!(listed.len(), 2, "{reply}");
    assert!(listed[0].starts_with(&format!("- {SPEC}:5 networkidle")), "{reply}");
    assert!(listed[1].starts_with(&format!("- {SPEC}:6 waitForTimeout")), "{reply}");
    assert!(reply.contains("// cas-allow-wait: <reason>"), "{reply}");
}

#[tokio::test]
async fn a_reasoned_wait_and_a_long_literal_park_with_a_note_for_the_reviewer() {
    let new = format!(
        "{OLD}test('new', async ({{ page }}) => {{\n  await page.waitForTimeout(500); // cas-allow-wait: the drain runs on wall time\n  await expect(page.locator('p')).toHaveText('Your statement is ready and was sent to the client');\n}});\n"
    );
    let (reply, status, notes) = park(|lane, _| commit(lane, &[(SPEC, &new)], &message())).await;
    assert_eq!(status, TaskStatus::AwaitingMerge, "{reply}");
    for text in [&reply, &notes] {
        assert!(text.contains(&format!("- {SPEC}:5 waitForTimeout: the drain runs on wall time")), "{text}");
        assert!(text.contains(&format!("- {SPEC}:6 long literal assertion")), "{text}");
    }
}

#[tokio::test]
async fn waits_that_moved_or_came_with_a_merged_main_do_not_block() {
    let (reply, status, notes) = park(|lane, repo| {
        git(lane, &["mv", SPEC, "hub-web/e2e/chair.spec.ts"]);
        commit(lane, &[("hub-web/e2e/chair.spec.ts", &format!("// chair\n{OLD}"))], &message());
        commit(repo, &[("hub-web/e2e/main.spec.ts", OLD)], "main adds a wait");
        git(lane, &["merge", "-q", "--no-edit", "main"]);
    })
    .await;
    assert_eq!(status, TaskStatus::AwaitingMerge, "{reply}");
    assert!(!notes.contains("[G-180]"), "{notes}");
}
