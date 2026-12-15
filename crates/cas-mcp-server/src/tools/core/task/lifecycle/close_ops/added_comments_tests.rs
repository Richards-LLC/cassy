use super::*;
use crate::store::open_task_store;
use crate::test_env_guard::TestEnvGuard;
use cas_types::TaskStatus;

use super::super::blast_radius_park_tests::{ID, LANE, call, fixture, git};

const GEAR: &str = "crates/widget/src/gear.rs";

const STYLES: &str = "diff --git a/tool.py b/tool.py
--- a/tool.py
+++ b/tool.py
@@ -0,0 +1,3 @@
+#!/usr/bin/env python3
+# bump the counter
+print(1)
diff --git a/web.ts b/web.ts
--- a/web.ts
+++ b/web.ts
@@ -0,0 +1,5 @@
+/* first
+ * second */
+export const a = 1;
+// third
+export const b = 2;
";

async fn park_notes(gear: &str) -> String {
    park_notes_of(&[(GEAR, gear)]).await
}

pub(in super::super) async fn park_notes_of(files: &[(&str, &str)]) -> String {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let cas_dir = f.dir.path().join(".cas");
    for (path, text) in files {
        let path = f.worker_path.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git(&f.worker_path, &["add", "-A"]);
    git(
        &f.worker_path,
        &["commit", "-q", "-m", &format!("fix({ID}): reword the gear")],
    );
    git(&f.worker_path, &["push", "-q", "origin", LANE]);
    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    crate::factory_worker_check::record_passing_test_for_tests(
        &cas_dir,
        &f.worker_path,
        &tip,
        "widget",
        "test(gear)",
    );
    let reply = call(
        &f.worker,
        serde_json::json!({"action": "close", "id": ID, "reason": "gear turns"}),
    )
    .await;
    let task = open_task_store(&cas_dir).unwrap().get(ID).unwrap();
    assert_eq!(task.status, TaskStatus::AwaitingMerge, "{reply}");
    task.notes
}

#[tokio::test]
async fn park_lists_added_comments_outside_the_keep_list_and_never_refuses() {
    let cases: [(&str, &str, &[&str]); 4] = [
        (
            "narration",
            "pub fn turn() { let _ = 1; }\n// bump the counter before the loop starts\npub fn spin() {}\n",
            &["crates/widget/src/gear.rs:2"],
        ),
        (
            "keep_list",
            "// Copyright 2026 Example Corp\npub fn turn() { let _ = 1; }\n// SAFETY: the pointer outlives the call\npub fn spin() {}\n// https://example.test/rfc retry rules\npub fn grind() {}\n// prettier-ignore\npub fn polish() {}\n// gate[G-176 notice]: Example title\npub fn press() {}\n",
            &[],
        ),
        (
            "public_doc_kept_private_doc_listed",
            "/// turns the gear\npub fn turn() { let _ = 1; }\n/// spins the gear\nfn spin() {}\n",
            &["crates/widget/src/gear.rs:3"],
        ),
        (
            "no_comments",
            "pub fn turn() { let _ = 1; }\npub fn spin() {}\n",
            &[],
        ),
    ];
    for (case, gear, expected) in cases {
        let notes = park_notes(gear).await;
        let listed: Vec<&str> = notes
            .lines()
            .filter_map(|line| line.strip_prefix("- crates/").map(|_| &line[2..]))
            .collect();
        assert_eq!(listed, expected, "{case}: {notes}");
        assert_eq!(
            notes.matches("[G-176]").count(),
            usize::from(!expected.is_empty()),
            "{case}: {notes}"
        );
    }
}

#[test]
fn comment_runs_follow_each_language_style() {
    let all = runs(STYLES);
    let found: Vec<(&str, usize, usize)> = all
        .iter()
        .map(|run| (run.path.as_str(), run.first, run.last))
        .collect();
    assert_eq!(
        found,
        [("tool.py", 2, 2), ("web.ts", 1, 2), ("web.ts", 4, 4)]
    );
}
