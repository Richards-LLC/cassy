use super::*;

/// cas-0e29e: the v4.29 cut preview spent its time in `advance`, which
/// re-tokenized every (owned line, added line) pair of a changed hunk for each
/// of the hunk's owners: O(owners x added) tokenizations per edge. A later
/// commit replacing all of a delivery's lines must tokenize each hunk line once.
#[test]
fn ownership_walk_tokenizes_each_hunk_line_once_cas_0e29e() {
    const LINES: usize = 200;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("tokenize");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let write = |body: &dyn Fn(usize) -> String| {
        let text: String = (0..LINES).map(|i| body(i) + "\n").collect();
        std::fs::write(repo.join("owned.rs"), text).unwrap();
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    write(&|i| format!("let value_{i} = base({i});"));
    git(&["add", "owned.rs"]);
    git(&["commit", "-qm", "base"]);
    let parent = git(&["rev-parse", "HEAD"]);
    write(&|i| format!("let value_{i} = delivered_{i}(input);"));
    git(&["commit", "-qam", "fix(cas-0e29e): deliver"]);
    let delivery = git(&["rev-parse", "HEAD"]);
    write(&|i| format!("let value_{i} = replaced_{i}(input, extra);"));
    git(&["commit", "-qam", "later rewrite of every delivered line"]);
    TOKENIZED_LINES.with(|count| count.set(0));
    let presence = line_content_presence(&repo, &parent, &delivery, "HEAD", "owned.rs").unwrap();
    assert!(presence.is_some());
    let tokenized = TOKENIZED_LINES.with(std::cell::Cell::get);
    eprintln!("TOKENIZATION lines={LINES} operations={tokenized}");
    assert!(tokenized > 0, "the ownership walk must run");
    assert!(tokenized <= 2 * LINES, "tokenized {tokenized} lines for one {LINES}-line hunk");
}

#[test]
fn repeated_immutable_delivery_proof_avoids_git_spawns_cas_ac43() {
    use super::super::{DeliveryContentPresence, delivery_content_presence_on_target_for_paths};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("memoized-proof");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    std::fs::write(repo.join("owned.rs"), "fn value() { base() }\n").unwrap();
    git(&["add", "owned.rs"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.join("owned.rs"), "fn value() { delivered() }\n").unwrap();
    git(&["commit", "-qam", "fix(cas-ac43): delivery"]);
    let anchor = git(&["rev-parse", "HEAD"]);
    let proof = |target: &str| delivery_content_presence_on_target_for_paths(
        &repo, &anchor, target, None, false, &["cas-ac43"], super::super::ContentBoundary::Recorded(base.clone()));
    let trace = repo.join("git.jsonl");
    env.set("GIT_TRACE2_EVENT", &trace);
    let first = proof(&anchor);
    let count = || std::fs::read_to_string(&trace).unwrap().lines().filter(|line|
        serde_json::from_str::<serde_json::Value>(line).unwrap()["event"] == "start").count();
    let before = count();
    let repeated = proof(&anchor);
    let extra = count() - before;
    env.remove("GIT_TRACE2_EVENT");
    assert_eq!(first, repeated);
    assert!(before > 0);
    assert_eq!(extra, 0, "immutable repeated proof spawned {extra} Git children");
    // Advancing the target must not reuse the old answer.
    git(&["revert", "--no-edit", &anchor]);
    let reverted = git(&["rev-parse", "HEAD"]);
    assert!(matches!(proof(&reverted), DeliveryContentPresence::Dropped { .. }));
    assert_ne!(proof(&reverted), first);
}

/// cas-afbc (G-56): a deletion-only delivery has no added lines to follow, so its effect is judged
/// on the lines it removed. A later rewrite of the lines beside them leaves it standing; putting
/// the removed lines back does not.
#[test]
fn deletion_only_effect_stands_beside_a_later_rewrite_until_reverted_cas_afbc() {
    use super::super::{DeliveryContentPresence, delivery_content_presence_on_target_for_paths};
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("effect-stands");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    let file = |render: &str, comments: &str| format!("function open() {{\n  start();\n{comments}{render}}}\n");
    let comments = "  // binds the tab list\n  // to the panel\n";
    std::fs::write(repo.join("launch.ts"), file("  render();\n", comments)).unwrap();
    git(&["add", "launch.ts"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.join("launch.ts"), file("  render();\n", "")).unwrap();
    git(&["commit", "-qam", "fix(cas-afbc): drop the stale comments"]);
    let anchor = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.join("launch.ts"), file("  render(panel);\n  announce();\n", "")).unwrap();
    git(&["commit", "-qam", "rewrite the lines beside the deletion"]);
    let rewritten = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.join("launch.ts"), file("  render(panel);\n  announce();\n", comments)).unwrap();
    git(&["commit", "-qam", "put the comments back"]);
    let restored = git(&["rev-parse", "HEAD"]);
    let proof = |target: &str| delivery_content_presence_on_target_for_paths(
        &repo, &anchor, target, None, false, &["cas-afbc"], super::super::ContentBoundary::Recorded(base.clone()));
    assert!(matches!(proof(&rewritten), DeliveryContentPresence::Present { .. }), "{:?}", proof(&rewritten));
    assert!(matches!(proof(&restored), DeliveryContentPresence::Dropped { .. }), "{:?}", proof(&restored));
}
