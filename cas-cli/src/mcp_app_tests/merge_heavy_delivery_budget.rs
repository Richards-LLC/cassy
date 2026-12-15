//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests.rs` that need the `cas` application.

use crate::bounded_process::Command;
use crate::delivery_identity::ContentBoundary;
use crate::mcp::tools::core::task::lifecycle::close_ops::content_presence::delivery_content_presence_on_target_for_paths;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    git, head_sha, init_factory_repo,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence, delivery_content_presence_on_target,
};

/// cas-bdd2: the cas-cee5 cost shape. A four-path delivery is followed by
/// a long merge-heavy history: every merge rewrites a line beside each
/// delivered line, so each path's ownership walk takes `merge-base --all`
/// and two union diffs at every merge. Count real merge-base commands
/// across paths instead of asserting elapsed time on a loaded runner.
#[test]
fn multi_path_delivery_across_a_merge_heavy_history_fits_a_tight_budget_cas_bdd2() {
    const TRACE: &str = "CAS_TEST_BDD2_GIT_TRACE";
    const MERGES: usize = 150;
    let Some(trace) = std::env::var_os(TRACE) else {
        // Git tracing is confined to this child, not the parallel suite's
        // process environment. Reuse this case rather than add a helper test.
        let capture = tempfile::tempdir().unwrap();
        let trace = capture.path().join("git-trace.jsonl");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mcp_app_tests::merge_heavy_delivery_budget::multi_path_delivery_across_a_merge_heavy_history_fits_a_tight_budget_cas_bdd2",
                "--nocapture",
            ])
            .env(TRACE, &trace)
            .env("GIT_TRACE2_EVENT", &trace)
            .output().unwrap();
        assert!(child.status.success(), "{}\n{}",
            String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
        // The child truncates the trace just before its measured section,
        // so a merge-base event proves the filter matched and the body ran.
        let events = std::fs::read_to_string(&trace).expect("child must execute the regression");
        assert!(events.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("Git Trace2 JSON")["argv"][1] == "merge-base"
        }), "child must execute the regression");
        return;
    };
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let files = ["a.rs", "b.rs", "c.rs", "d.rs"];
    // The counter line predates the delivery; the delivery owns only the
    // line it adds, which every later merge leaves in place.
    for file in files {
        std::fs::write(p.join(file), "counter = 0;\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "baseline counters"]);
    for file in files {
        std::fs::write(p.join(file), format!("delivered_{file}();\ncounter = 0;\n")).unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: four-path delivery"]);
    let delivery = head_sha(p);
    let mut stream = String::new();
    let mut mark = 1;
    let mut mainline = delivery.clone();
    let blob = |file: &str, counter: usize| format!("delivered_{file}();\ncounter = {counter};\n");
    for index in 0..MERGES {
        let side = mark;
        stream.push_str(&format!("commit refs/heads/side\nmark :{side}\n"));
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        let message = format!("side {index}\n");
        stream.push_str(&format!("data {}\n{message}from {mainline}\n", message.len()));
        for file in files {
            let content = blob(file, index + 1);
            stream.push_str(&format!("M 100644 inline {file}\ndata {}\n{content}\n", content.len()));
        }
        let merge = mark + 1;
        stream.push_str(&format!("commit refs/heads/merge-heavy\nmark :{merge}\n"));
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        let message = format!("merge side {index}\n");
        stream.push_str(&format!("data {}\n{message}from {mainline}\nmerge :{side}\n", message.len()));
        for file in files {
            let content = blob(file, index + 1);
            stream.push_str(&format!("M 100644 inline {file}\ndata {}\n{content}\n", content.len()));
        }
        mainline = format!(":{merge}");
        mark += 2;
    }
    let mut import = crate::bounded_process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        import.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    }
    assert!(import.wait().unwrap().success(), "fast-import failed");
    // Exclude fixture setup. Seed one path so concurrent cache misses in
    // the subsequent four-path call cannot change the operation count.
    // Without the cas-bdd2 memo, each remaining path repeats every merge.
    std::fs::write(&trace, "").unwrap();
    let first_path = vec![files[0].to_string()];
    assert_eq!(
        delivery_content_presence_on_target_for_paths(p, &delivery, "merge-heavy", Some(&first_path), false, &[], ContentBoundary::Delivery),
        DeliveryContentPresence::Present { paths: first_path },
    );
    let presence = delivery_content_presence_on_target(p, &delivery, "merge-heavy");
    assert_eq!(
        presence,
        DeliveryContentPresence::Present {
            paths: files.iter().map(|file| file.to_string()).collect()
        }
    );
    let events = std::fs::read_to_string(trace).unwrap();
    let merge_bases = events.lines().map(|line| {
        serde_json::from_str::<serde_json::Value>(line).expect("Git Trace2 JSON")
    }).filter(|event| {
        event["event"] == "start"
            && event["argv"][1] == "merge-base" && event["argv"][2] == "--all"
    }).count();
    assert!((1..=MERGES).contains(&merge_bases),
        "{merge_bases} merge-base calls for {MERGES} merges across {} paths; expected shared memoization",
        files.len());
}
