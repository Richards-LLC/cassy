use super::*;
use crate::bounded_process::Command;
use tempfile::TempDir;

/// Six lines of genuinely commented-out *executable* code — the shape
/// Check 3 exists to catch.
///
/// cas-d0c0: these fixtures used to be placeholder prose (`// line 1`,
/// `// b1`, `// disabled line 1`). That was fine when the check flagged
/// any run of `//`, but it meant the suite never actually distinguished
/// dead code from documentation — the two cases it now has to tell apart.
/// Placeholder prose is, correctly, no longer a violation, so every
/// fixture asserting a violation was rewritten to contain real code.
const COMMENTED_OUT_CODE_6: &str = "// let mut total = 0;\n\
         // for item in items {\n\
         //     total += item.weight();\n\
         // }\n\
         // tracing::debug!(\"total={}\", total);\n\
         // return Ok(total);\n";

/// Five lines of the same, for the below-threshold case.
const COMMENTED_OUT_CODE_5: &str = "// let mut total = 0;\n\
         // for item in items {\n\
         //     total += item.weight();\n\
         // }\n\
         // return Ok(total);\n";

fn init_repo_with_diff(added_lines: &str) -> TempDir {
    init_repo_with_diff_for_file("changed.rs", added_lines)
}

/// Like `init_repo_with_diff` but lets the caller choose the filename
/// (and therefore the extension) of the file being changed. This is used
/// to exercise the language-aware lint checks (e.g. Rust macros must not
/// fire for `.ts` / `.js` / `.py` changes).
fn init_repo_with_diff_for_file(filename: &str, added_lines: &str) -> TempDir {
    init_repo_with_diffs(&[(filename, added_lines)])
}

fn init_repo_with_diffs(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    std::fs::write(dir.path().join("base.rs"), "fn main() {}\n").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    for (filename, added_lines) in files {
        let changed_path = dir.path().join(filename);
        if let Some(parent) = changed_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&changed_path, added_lines).unwrap();
    }
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .output()
        .unwrap();
    dir
}

fn init_repo_with_multihunk_comment_diff() -> TempDir {
    let dir = TempDir::new().unwrap();
    Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let original = (1..=40)
        .map(|i| format!("pub fn line_{i}() -> u32 {{ {i} }}\n"))
        .collect::<String>();
    std::fs::write(dir.path().join("changed.rs"), original).unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .output()
        .unwrap();
    Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let mut modified = String::new();
    for i in 1..=40 {
        modified.push_str(&format!("pub fn line_{i}() -> u32 {{ {i} }}\n"));
        if i == 2 || i == 30 {
            modified.push_str("// disabled line 1\n");
            modified.push_str("// disabled line 2\n");
            modified.push_str("// disabled line 3\n");
        }
    }
    std::fs::write(dir.path().join("changed.rs"), modified).unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .output()
        .unwrap();
    dir
}

#[test]
fn lint_passes_for_clean_code() {
    let dir = init_repo_with_diff("fn foo() { 42 }\n");
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "clean code should pass lint"
    );
}

#[test]
fn lint_catches_unimplemented() {
    let dir = init_repo_with_diff("fn foo() { unimplemented!() }\n");
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("changed.rs line +1"),
                "unimplemented!() finding must identify the file-local line: {msg}"
            );
            assert!(
                msg.contains("canonical merge-time diff review")
                    && !msg.contains("full cas-code-review skill"),
                "lint rejection must describe merge-time review ownership: {msg}"
            );
        }
        other => panic!("unimplemented!() should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_catches_todo() {
    let dir = init_repo_with_diff("fn bar() { todo!(\"later\") }\n");
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("changed.rs line +1"),
                "todo!() finding must identify the file-local line: {msg}"
            );
        }
        other => panic!("todo!() should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_catches_dbg_with_space() {
    // "let x = dbg!(foo)" — space before dbg
    let dir = init_repo_with_diff("let x = dbg!(foo);\n");
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("changed.rs line +1"),
                "dbg!() finding must identify the file-local line: {msg}"
            );
        }
        other => panic!("dbg!() with space before it should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_catches_dbg_bare() {
    // "dbg!(foo)" — bare at start of expression
    let dir = init_repo_with_diff("dbg!(foo);\n");
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("changed.rs line +1"),
                "bare dbg!() finding must identify the file-local line: {msg}"
            );
        }
        other => panic!("bare dbg!() should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_catches_dbg_no_space_after_equals() {
    // "let x=dbg!(foo)" — no space between = and dbg
    let dir = init_repo_with_diff("let x=dbg!(foo);\n");
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("changed.rs line +1"),
                "dbg!() finding must identify the file-local line: {msg}"
            );
        }
        other => panic!("dbg!() with no space after '=' should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_catches_dbg_embedded_in_expression() {
    // "return self.compute(=dbg!(val))" — dbg! embedded in a call-site expression
    let dir = init_repo_with_diff("return self.compute(=dbg!(val));\n");
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("changed.rs line +1"),
                "dbg!() finding must identify the file-local line: {msg}"
            );
        }
        other => panic!("dbg!() embedded in expression should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_catches_large_commented_block() {
    let code = COMMENTED_OUT_CODE_6;
    let dir = init_repo_with_diff(code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Fail(_)),
        "6-line comment block should fail lint"
    );
}

#[test]
fn lint_comment_block_finding_names_file() {
    let code = COMMENTED_OUT_CODE_6;
    let dir = init_repo_with_diff_for_file("src/legacy.rs", code);
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("src/legacy.rs lines +1–+6"),
                "comment-block finding must identify the file-local line range: {msg}"
            );
        }
        other => panic!("6-line comment block should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_does_not_merge_comment_runs_across_files() {
    let a = "// a1\n// a2\n// a3\n";
    let b = "// b1\n// b2\n// b3\n";
    let dir = init_repo_with_diffs(&[("src/a.rs", a), ("src/b.rs", b)]);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "separate 3-line runs in separate files must not merge: {outcome:?}"
    );
}

#[test]
fn lint_reports_real_multifile_comment_run_with_file_local_lines() {
    let a = "// a1\n// a2\n// a3\n";
    let b = format!("pub fn before() {{}}\n{COMMENTED_OUT_CODE_6}");
    let b = b.as_str();
    let dir = init_repo_with_diffs(&[("src/a.rs", a), ("src/b.rs", b)]);
    let outcome = run_lightweight_structural_lint(dir.path());
    match outcome {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("src/b.rs lines +2–+7"),
                "finding must name the violating file and B-local lines: {msg}"
            );
            assert!(
                !msg.contains("src/a.rs"),
                "non-violating file must not appear in the finding: {msg}"
            );
        }
        other => panic!("real 6-line block in file B should fail lint, got {other:?}"),
    }
}

#[test]
fn lint_does_not_merge_comment_runs_across_hunks() {
    let dir = init_repo_with_multihunk_comment_diff();
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "separate same-file 3-line runs in separate hunks must not merge: {outcome:?}"
    );
}

#[test]
fn lint_allows_xml_block_doc_header() {
    let xml = "\
<!--
  Android colors for the feature.
  Kept verbose on purpose so this reproduces the ozer-style
  resource header that used to be confused with commented-out code.
  XML has block comments only.
  This is documentation, not disabled code.
-->
<resources>
  <color name=\"brand\">#123456</color>
</resources>
";
    let dir = init_repo_with_diff_for_file("res/values/colors.xml", xml);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "XML block doc headers must not trip // commented-out-code lint: {outcome:?}"
    );
}

#[test]
fn lint_allows_five_line_comment_block() {
    let code = COMMENTED_OUT_CODE_5;
    let dir = init_repo_with_diff(code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "5-line comment block should pass lint (threshold is >5)"
    );
}

#[test]
fn lint_passes_on_empty_repo() {
    let dir = TempDir::new().unwrap();
    // no git init at all — graceful degradation
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "no-git directory should pass (graceful degradation)"
    );
}

// NOTE: test strings below are built via format!() so that the Rust macro
// patterns (todo!, unimplemented!, dbg!) do NOT appear as bare literals in
// this source file and do not self-trip the very lint they test.

#[test]
fn lint_ignores_todo_macro_in_ts_file() {
    // A TypeScript file may contain `todo!()` as a literal string in a
    // comment or error message without it being an incomplete Rust stub.
    let code = format!("// NOTE: {}(\"not done\") later\n", "todo!");
    let dir = init_repo_with_diff_for_file("component.ts", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "todo!() pattern in a .ts file must not trigger Rust-macro lint"
    );
}

#[test]
fn lint_ignores_unimplemented_macro_in_ts_file() {
    let code = format!("throw new Error('{}');\n", "unimplemented!()");
    let dir = init_repo_with_diff_for_file("service.ts", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "unimplemented!() pattern in a .ts file must not trigger Rust-macro lint"
    );
}

#[test]
fn lint_ignores_dbg_macro_in_ts_file() {
    let code = format!("const x = {}value);\n", "dbg!(");
    let dir = init_repo_with_diff_for_file("utils.ts", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "dbg!() pattern in a .ts file must not trigger Rust-macro lint"
    );
}

#[test]
fn lint_ignores_todo_macro_in_js_file() {
    let code = format!("// {}(\"later\")\n", "todo!");
    let dir = init_repo_with_diff_for_file("index.js", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "todo!() pattern in a .js file must not trigger Rust-macro lint"
    );
}

#[test]
fn lint_ignores_todo_macro_in_python_file() {
    let code = format!("# {}(\"later\")\n", "todo!");
    let dir = init_repo_with_diff_for_file("app.py", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Pass),
        "todo!() pattern in a .py file must not trigger Rust-macro lint"
    );
}

#[test]
fn lint_still_catches_todo_in_rs_file() {
    // Confirm existing Rust behaviour is preserved after the language-aware change.
    let code = format!("fn stub() {{ {}(\"implement\") }}\n", "todo!");
    let dir = init_repo_with_diff_for_file("lib.rs", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Fail(_)),
        "todo!() in a .rs file must still fail lint"
    );
}

#[test]
fn lint_still_catches_unimplemented_in_rs_file() {
    let code = format!("fn stub() {{ {}() }}\n", "unimplemented!");
    let dir = init_repo_with_diff_for_file("lib.rs", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Fail(_)),
        "unimplemented!() in a .rs file must still fail lint"
    );
}

#[test]
fn lint_still_catches_dbg_in_rs_file() {
    let code = format!("let x = {}value);\n", "dbg!(");
    let dir = init_repo_with_diff_for_file("lib.rs", &code);
    let outcome = run_lightweight_structural_lint(dir.path());
    assert!(
        matches!(outcome, LightweightLintOutcome::Fail(_)),
        "dbg!() in a .rs file must still fail lint"
    );
}

/// Commit the staged change of an `init_repo_with_diff` fixture on a
/// worker branch, leaving `main` at the base commit.
fn commit_all_dc5d(dir: &std::path::Path, message: &str) {
    git_dc5d(dir, &["checkout", "-q", "-b", "factory/worker"]);
    git_dc5d(dir, &["commit", "-q", "-m", message]);
}

fn git_dc5d(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

/// Reproduces BUG-factory-close-lightweight-lint-wrong-project-root:
/// main checkout has a dirty tracked file with >5 consecutive `//`
/// lines; worker worktree has a clean committed task diff. Scoped
/// lint (worker + merge-base..HEAD) must Pass; unscoped lint on main
/// would Fail (precondition).
#[test]
fn lint_scoped_to_worker_range_ignores_main_checkout_wip() {
    let main = TempDir::new().unwrap();
    let p = main.path();
    git_dc5d(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("base.rs"), "fn main() {}\n").unwrap();
    git_dc5d(p, &["add", "base.rs"]);
    git_dc5d(p, &["commit", "-q", "-m", "init"]);

    // Isolated worker worktree with clean committed feature (no lint hit).
    let worker = p.join("worktrees").join("worker");
    std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
    git_dc5d(
        p,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/worker",
            worker.to_str().unwrap(),
        ],
    );
    std::fs::write(
        worker.join("feature.rs"),
        "pub fn feature() -> u32 { 42 }\n",
    )
    .unwrap();
    git_dc5d(&worker, &["add", "feature.rs"]);
    git_dc5d(&worker, &["commit", "-q", "-m", "feat: clean worker task"]);

    // Unrelated dirty *tracked* main-checkout WIP with 7 consecutive //
    // lines (must be tracked so `git diff HEAD` sees it).
    std::fs::write(p.join("wip.rs"), "fn leftover() {}\n").unwrap();
    git_dc5d(p, &["add", "wip.rs"]);
    git_dc5d(p, &["commit", "-q", "-m", "track wip placeholder"]);
    let dirty_comments = "\
// let mut leftover_total = 0;
// for row in rows {
//     leftover_total += row.len();
// }
// tracing::debug!(\"leftover={}\", leftover_total);
// return Ok(leftover_total);
// unreachable!();
fn leftover() {}\n";
    std::fs::write(p.join("wip.rs"), dirty_comments).unwrap();

    // Precondition: unscoped lint on main would see the dirty WIP.
    let main_unscoped = run_lightweight_structural_lint(p);
    assert!(
        matches!(main_unscoped, LightweightLintOutcome::Fail(_)),
        "precondition: unscoped lint on dirty main must Fail, got {main_unscoped:?}"
    );

    // Worker-scoped committed-range lint must ignore main WIP.
    let scoped = run_lightweight_structural_lint_with_scope(&worker, Some("main"));
    assert!(
        matches!(scoped, LightweightLintOutcome::Pass),
        "worker committed-range lint must Pass despite dirty main, got {scoped:?}"
    );
}

/// Real violation in the worker's committed task range still fails
/// when lint is scoped to merge-base..HEAD (not only working-tree).
#[test]
fn lint_scoped_to_worker_range_fails_on_committed_todo() {
    let main = TempDir::new().unwrap();
    let p = main.path();
    git_dc5d(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("base.rs"), "fn main() {}\n").unwrap();
    git_dc5d(p, &["add", "base.rs"]);
    git_dc5d(p, &["commit", "-q", "-m", "init"]);

    let worker = p.join("worktrees").join("worker");
    std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
    git_dc5d(
        p,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/worker",
            worker.to_str().unwrap(),
        ],
    );
    std::fs::write(
        worker.join("bad.rs"),
        "pub fn bad() { todo!(\"not done\"); }\n",
    )
    .unwrap();
    git_dc5d(&worker, &["add", "bad.rs"]);
    git_dc5d(&worker, &["commit", "-q", "-m", "feat: incomplete"]);

    // Working tree clean — unscoped `git diff HEAD` would Pass wrongly.
    let unscoped = run_lightweight_structural_lint(&worker);
    assert!(
        matches!(unscoped, LightweightLintOutcome::Pass),
        "precondition: clean working tree makes unscoped HEAD-diff Pass"
    );

    let scoped = run_lightweight_structural_lint_with_scope(&worker, Some("main"));
    assert!(
        matches!(scoped, LightweightLintOutcome::Fail(_)),
        "committed todo!() in worker range must Fail scoped lint, got {scoped:?}"
    );
}

/// cas-6de2 / close-gate false positive addendum: lint must evaluate the
/// cumulative worker range at the branch tip, not a single earlier task-
/// tagged commit. A bad comment block added in commit 1 and removed in
/// commit 2 must clear.
#[test]
fn lint_scoped_to_worker_range_followup_commit_clears_comment_finding() {
    let main = TempDir::new().unwrap();
    let p = main.path();
    git_dc5d(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("base.rs"), "fn main() {}\n").unwrap();
    git_dc5d(p, &["add", "base.rs"]);
    git_dc5d(p, &["commit", "-q", "-m", "init"]);

    let worker = p.join("worktrees").join("worker");
    std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
    git_dc5d(
        p,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/worker",
            worker.to_str().unwrap(),
        ],
    );
    let bad = "\
// let mut disabled = 0;
// for row in rows {
//     disabled += row.len();
// }
// tracing::debug!(\"disabled={}\", disabled);
// return Ok(disabled);
pub fn feature() -> u32 { 1 }
";
    std::fs::write(worker.join("feature.rs"), bad).unwrap();
    git_dc5d(&worker, &["add", "feature.rs"]);
    git_dc5d(&worker, &["commit", "-q", "-m", "feat: add bad comments"]);

    let fixed = "pub fn feature() -> u32 { 1 }\n";
    std::fs::write(worker.join("feature.rs"), fixed).unwrap();
    git_dc5d(&worker, &["add", "feature.rs"]);
    git_dc5d(&worker, &["commit", "-q", "-m", "fix: remove bad comments"]);

    let scoped = run_lightweight_structural_lint_with_scope(&worker, Some("main"));
    assert!(
        matches!(scoped, LightweightLintOutcome::Pass),
        "follow-up fix at branch tip must clear earlier comment finding; got {scoped:?}"
    );
}

/// cas-dc5d P1: when the real integration parent is `epic/x` (diverged
/// from `main`), scoping against `main` falsely includes epic-branch
/// comment blocks in the lint range; scoping against `epic/x` does not.
#[test]
fn lint_scoped_parent_must_be_epic_not_main_when_they_diverge() {
    let main = TempDir::new().unwrap();
    let p = main.path();
    git_dc5d(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("base.rs"), "fn main() {}\n").unwrap();
    git_dc5d(p, &["add", "base.rs"]);
    git_dc5d(p, &["commit", "-q", "-m", "init"]);

    // Epic diverges from main with a large // comment block (would Fail
    // lint if incorrectly included in the worker's range vs main).
    git_dc5d(p, &["checkout", "-q", "-b", "epic/x"]);
    let epic_comments = "\
// let mut epic_total = 0;
// for row in rows {
//     epic_total += row.len();
// }
// tracing::debug!(\"epic={}\", epic_total);
// return Ok(epic_total);
// unreachable!();
pub fn epic_only() {}\n";
    std::fs::write(p.join("epic.rs"), epic_comments).unwrap();
    git_dc5d(p, &["add", "epic.rs"]);
    git_dc5d(
        p,
        &["commit", "-q", "-m", "epic clean-ish but comment-heavy"],
    );

    // Worker branches from epic with a clean feature.
    let worker = p.join("worktrees").join("worker");
    std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
    git_dc5d(
        p,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/worker",
            worker.to_str().unwrap(),
        ],
    );
    std::fs::write(worker.join("feature.rs"), "pub fn feature() -> u32 { 1 }\n").unwrap();
    git_dc5d(&worker, &["add", "feature.rs"]);
    git_dc5d(&worker, &["commit", "-q", "-m", "feat: worker task"]);

    // Wrong parent (main): range includes epic comment block → Fail.
    let vs_main = run_lightweight_structural_lint_with_scope(&worker, Some("main"));
    assert!(
        matches!(vs_main, LightweightLintOutcome::Fail(_)),
        "wrong parent=main must include epic comments and Fail, got {vs_main:?}"
    );

    // Correct parent (epic/x): only clean feature → Pass.
    let vs_epic = run_lightweight_structural_lint_with_scope(&worker, Some("epic/x"));
    assert!(
        matches!(vs_epic, LightweightLintOutcome::Pass),
        "parent=epic/x must Pass for clean worker feature, got {vs_epic:?}"
    );
}

#[test]
fn hunk_header_new_start_is_parsed() {
    assert_eq!(parse_hunk_new_start("@@ -1,3 +40,7 @@"), Some(40));
    // Single-line hunk: the count is omitted.
    assert_eq!(parse_hunk_new_start("@@ -0,0 +255 @@"), Some(255));
    // git appends the enclosing section; a '+' inside it must not be read
    // as the range.
    assert_eq!(
        parse_hunk_new_start("@@ -12,0 +13,4 @@ fn add(a: u32) -> u32 { a + 1 }"),
        Some(13)
    );
    assert_eq!(parse_hunk_new_start("not a hunk header"), None);
}

/// Mechanism (1), real root cause: findings cited "nth added line in the
/// file" instead of the file line, so readers resolved them against
/// unrelated code. cas-a337's "doc comments flagged" report was this bug —
/// the numbers pointed at a doc-comment region that was never flagged.
#[test]
fn lint_finding_cites_real_file_line_not_added_line_ordinal() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git_dc5d(p, &["init", "-q", "-b", "main"]);
    // 200 lines of ordinary code, then the offending block far down the
    // file. The old counter would call the first added line "+1".
    let base: String = (1..=200)
        .map(|i| format!("pub fn line_{i}() -> u32 {{ {i} }}\n"))
        .collect();
    std::fs::write(p.join("deep.rs"), &base).unwrap();
    git_dc5d(p, &["add", "deep.rs"]);
    git_dc5d(p, &["commit", "-q", "-m", "init"]);

    std::fs::write(p.join("deep.rs"), format!("{base}{COMMENTED_OUT_CODE_6}")).unwrap();
    git_dc5d(p, &["add", "deep.rs"]);

    match run_lightweight_structural_lint(p) {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("deep.rs lines +201–+206"),
                "finding must cite true file lines 201-206, not added-line \
                     ordinals 1-6: {msg}"
            );
        }
        other => panic!("commented-out code block should fail lint, got {other:?}"),
    }
}

/// AC3: `///` and `//!` runs are never counted, at any length. This has
/// always been true (close_ops.rs `is_code_comment`); pinned here so the
/// cas-a337 misdiagnosis cannot be "fixed" by someone deleting the guard.
#[test]
fn lint_never_flags_doc_comment_runs() {
    let doc = "\
/// Computes the weighted total for a batch.
///
/// The weighting is deliberately non-linear so that a single outlier cannot
/// dominate the result; see the design note for the derivation and the
/// rationale for the clamping behaviour at the tails.
///
/// # Panics
/// Never — the clamp guarantees a finite result.
pub fn total() -> u32 { 0 }
";
    let dir = init_repo_with_diff_for_file("src/doc.rs", doc);
    assert!(
        matches!(
            run_lightweight_structural_lint(dir.path()),
            LightweightLintOutcome::Pass
        ),
        "/// doc-comment runs must never be flagged"
    );

    let inner = "\
//! Module-level documentation for the batching layer.
//!
//! This module owns the batch envelope and its watermarks. It deliberately
//! does not own transport concerns; those live one layer up so that the
//! retry policy can be swapped without touching serialization.
//!
//! See ARCHITECTURE.md for the boundary statement.
pub fn batch() {}
";
    let dir = init_repo_with_diff_for_file("src/inner.rs", inner);
    assert!(
        matches!(
            run_lightweight_structural_lint(dir.path()),
            LightweightLintOutcome::Pass
        ),
        "//! doc-comment runs must never be flagged"
    );
}

#[test]
fn lint_does_not_flag_section_banner_comment() {
    let banner = "\
// ============================================================================
// Distilled-knowledge index injection (EPIC cas-7d31 / cas-86b2)
//
// SessionStart injects the knowledge *index* and toolizes the body: page
// titles + snippets + ids go into the prompt, prose does not. These tests pin
// the three properties that make that shape safe — no bodies, bounded size,
// and byte-stability for prompt caching.
// ============================================================================
pub fn tests_go_here() {}
";
    let dir = init_repo_with_diff_for_file("src/banner.rs", banner);
    assert!(
        matches!(
            run_lightweight_structural_lint(dir.path()),
            LightweightLintOutcome::Pass
        ),
        "a section banner is documentation, not commented-out code"
    );
}

/// Mechanism (3), prose without any banner rules — a long explanatory
/// comment is still not dead code.
#[test]
fn lint_does_not_flag_long_prose_comment() {
    let prose = "\
// The retry budget is deliberately generous here. Upstream returns a 503 for
// the first few seconds after a deploy, and callers of this path are batch
// jobs with no user waiting on them, so trading latency for a much lower
// failure rate is the right call. If that assumption ever stops holding,
// the budget should shrink rather than the backoff growing, because a long
// backoff interacts badly with the outer scheduler's own timeout.
pub fn retry() {}
";
    let dir = init_repo_with_diff_for_file("src/prose.rs", prose);
    assert!(
        matches!(
            run_lightweight_structural_lint(dir.path()),
            LightweightLintOutcome::Pass
        ),
        "long explanatory prose must not be flagged as commented-out code"
    );
}

/// AC2: genuine commented-out executable code still trips the gate. The
/// prose exemption must not become a blanket amnesty.
#[test]
fn lint_still_catches_genuine_commented_out_code() {
    let dir = init_repo_with_diff_for_file("src/dead.rs", COMMENTED_OUT_CODE_6);
    assert!(
        matches!(
            run_lightweight_structural_lint(dir.path()),
            LightweightLintOutcome::Fail(_)
        ),
        "a real commented-out code block must still fail lint"
    );
}

#[test]
fn lint_ignores_prose_and_literal_macro_examples_but_flags_real_calls() {
    let examples = r###"fn render_template() {
    // The cas:full_name tag goes through `super::md::emit_cas_full_name_tag`
    // so a value containing literal `-->` / CR / LF is sanitized before it
    // can corrupt the surrounding <!-- keep github-repo --> markers.
    // Plain string substitutions (OWNER / REPO / FULL_NAME) appear inside
    // markdown table cells where backtick-quoting is sufficient; if the
    // future RepoRef::from_owner_slash_repo loosens, revisit.
    let inline = "todo!() and dbg!(x)"; // not unimplemented!()
    /* dbg!(
       todo!() */
    let fixture = r#"
fn stub() { unimplemented!() }
    "#;
}
"###;
    let calls = "fn real() {\n    \
        let url = \"// todo!()\"; dbg!(url);\n    \
        assert!(ready, \"dbg!()\", todo!());\n    \
        /* note */ unimplemented!(\"later\")\n}\n";

    let dir = init_repo_with_diffs(&[("examples.rs", examples), ("calls.rs", calls)]);
    git_dc5d(dir.path(), &["checkout", "-b", "task"]);
    commit_all_dc5d(dir.path(), "examples and calls");
    std::fs::remove_file(dir.path().join("examples.rs")).unwrap();

    let LightweightLintOutcome::Fail(message) =
        run_lightweight_structural_lint_with_scope(dir.path(), Some("main"))
    else {
        panic!("executable macros must fail lint");
    };
    assert!(!message.contains("examples.rs"), "{message}");
    assert!(message.contains("found 3 violation(s)"), "{message}");
    for finding in [
        "calls.rs line +2: `dbg!()`",
        "calls.rs line +3: `todo!()`",
        "calls.rs line +4: `unimplemented!()`",
    ] {
        assert!(message.contains(finding), "missing {finding}: {message}");
    }
}

#[test]
fn comment_run_classifier_separates_code_from_prose() {
    let code: Vec<String> = COMMENTED_OUT_CODE_6
        .lines()
        .map(|l| l.trim().to_string())
        .collect();
    assert!(
        comment_run_is_commented_out_code(&code),
        "executable statements must classify as code"
    );

    let banner: Vec<String> = vec![
        "// =========================".to_string(),
        "// Section: batching".to_string(),
        "//".to_string(),
        "// Explains why the batch envelope owns watermarks and the".to_string(),
        "// transport layer does not.".to_string(),
        "// =========================".to_string(),
    ];
    assert!(
        !comment_run_is_commented_out_code(&banner),
        "a banner must classify as prose"
    );

    // Pure box art carries no signal at all → prose by definition.
    let rules: Vec<String> = vec!["// -----".to_string(); 6];
    assert!(
        !comment_run_is_commented_out_code(&rules),
        "rule lines alone must classify as prose"
    );
}

/// AC1 + mechanism (2): merging released main into the branch must not
/// bill main's history to this task. Local `main` is left stale on
/// purpose — that is the repo-wide condition that rejected cas-7d8e.
#[test]
fn lint_merge_of_released_main_passes_when_authored_delta_is_clean() {
    let origin_dir = TempDir::new().unwrap();
    let origin = origin_dir.path();
    git_dc5d(origin, &["init", "-q", "-b", "main"]);
    std::fs::write(origin.join("base.rs"), "fn main() {}\n").unwrap();
    git_dc5d(origin, &["add", "base.rs"]);
    git_dc5d(origin, &["commit", "-q", "-m", "init"]);

    let clone_dir = TempDir::new().unwrap();
    let repo = clone_dir.path().join("repo");
    git_dc5d(
        clone_dir.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ],
    );
    git_dc5d(&repo, &["config", "user.email", "t@t.com"]);
    git_dc5d(&repo, &["config", "user.name", "T"]);

    // Another lane lands a commented-out block on main upstream. This is
    // released history: it is emphatically not this task's work.
    std::fs::write(origin.join("other_lane.rs"), COMMENTED_OUT_CODE_6).unwrap();
    git_dc5d(origin, &["add", "other_lane.rs"]);
    git_dc5d(origin, &["commit", "-q", "-m", "other lane"]);

    git_dc5d(&repo, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(repo.join("feature.rs"), "pub fn feature() -> u32 { 1 }\n").unwrap();
    git_dc5d(&repo, &["add", "feature.rs"]);
    git_dc5d(&repo, &["commit", "-q", "-m", "feat: clean work"]);

    git_dc5d(&repo, &["fetch", "-q", "origin"]);
    git_dc5d(&repo, &["merge", "-q", "--no-edit", "origin/main"]);

    assert!(
        matches!(
            run_lightweight_structural_lint_with_scope(&repo, Some("main")),
            LightweightLintOutcome::Pass
        ),
        "merging released main must not bill another lane's commented-out \
             code to this task"
    );
}

/// The remote-tracking preference must not blind the lint to work that
/// only exists locally: if local `main` is AHEAD of `origin/main`, the
/// local ref is the better parent and must win.
#[test]
fn lint_uses_local_parent_when_it_is_ahead_of_remote() {
    let origin_dir = TempDir::new().unwrap();
    let origin = origin_dir.path();
    git_dc5d(origin, &["init", "-q", "-b", "main"]);
    std::fs::write(origin.join("base.rs"), "fn main() {}\n").unwrap();
    git_dc5d(origin, &["add", "base.rs"]);
    git_dc5d(origin, &["commit", "-q", "-m", "init"]);

    let clone_dir = TempDir::new().unwrap();
    let repo = clone_dir.path().join("repo");
    git_dc5d(
        clone_dir.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ],
    );
    git_dc5d(&repo, &["config", "user.email", "t@t.com"]);
    git_dc5d(&repo, &["config", "user.name", "T"]);

    // Local main advances past origin/main (merged but not yet pushed).
    std::fs::write(repo.join("landed.rs"), "pub fn landed() {}\n").unwrap();
    git_dc5d(&repo, &["add", "landed.rs"]);
    git_dc5d(&repo, &["commit", "-q", "-m", "landed locally"]);

    // Worker branches off that local tip and commits dead code.
    git_dc5d(&repo, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(repo.join("dead.rs"), COMMENTED_OUT_CODE_6).unwrap();
    git_dc5d(&repo, &["add", "dead.rs"]);
    git_dc5d(&repo, &["commit", "-q", "-m", "feat: with dead code"]);

    assert!(
        matches!(
            run_lightweight_structural_lint_with_scope(&repo, Some("main")),
            LightweightLintOutcome::Fail(_)
        ),
        "local main ahead of origin/main must still be used as the parent, \
             so the worker's own dead code is caught"
    );
}

/// A worktree that only ever fetched has no local `main`; the lint must
/// scope against `origin/main` rather than failing closed on a ref the
/// worktree had no reason to hold.
#[test]
fn lint_scopes_against_remote_parent_when_local_branch_is_absent() {
    let origin_dir = TempDir::new().unwrap();
    let origin = origin_dir.path();
    git_dc5d(origin, &["init", "-q", "-b", "main"]);
    std::fs::write(origin.join("base.rs"), "fn main() {}\n").unwrap();
    git_dc5d(origin, &["add", "base.rs"]);
    git_dc5d(origin, &["commit", "-q", "-m", "init"]);

    let clone_dir = TempDir::new().unwrap();
    let repo = clone_dir.path().join("repo");
    git_dc5d(
        clone_dir.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ],
    );
    git_dc5d(&repo, &["config", "user.email", "t@t.com"]);
    git_dc5d(&repo, &["config", "user.name", "T"]);
    git_dc5d(&repo, &["checkout", "-q", "-b", "factory/worker"]);
    git_dc5d(&repo, &["branch", "-q", "-D", "main"]);
    std::fs::write(repo.join("dead.rs"), COMMENTED_OUT_CODE_6).unwrap();
    git_dc5d(&repo, &["add", "dead.rs"]);
    git_dc5d(&repo, &["commit", "-q", "-m", "feat: with dead code"]);

    // Must fail on the DEAD CODE, not on an inability to scope — the old
    // behaviour bailed out with "parent does not resolve", which is a
    // different (and unactionable) rejection.
    match run_lightweight_structural_lint_with_scope(&repo, Some("main")) {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("dead.rs") && msg.contains("commented-out"),
                "absent local main must fall back to origin/main and lint the \
                     real diff, not fail closed on scoping: {msg}"
            );
            assert!(
                !msg.contains("Cannot scope"),
                "must not be a scoping failure: {msg}"
            );
        }
        other => panic!("dead code must still be caught, got {other:?}"),
    }
}

/// GH #1171: the close path names the verdict owner with the same
/// resolution as `target=supervisor`. A worker whose live supervisor's row
/// carries no factory session used to own its own verification dispatch,
/// while a second session's supervisor shared the clone.
#[test]
fn verification_dispatch_owner_is_the_workers_own_supervisor_gh_1171() {
    use cas_types::{Agent, AgentRole};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let core = crate::server::CasCore::with_daemon(cas_root, None, None);
    let agents = core.open_agent_store().expect("agent store");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    agents.register(&worker).unwrap();
    let mut supervisor_a = Agent::new("supervisor-a-id".to_string(), "supervisor-a".to_string());
    supervisor_a.role = AgentRole::Supervisor;
    agents.register(&supervisor_a).unwrap();
    let mut supervisor_b = Agent::new("supervisor-b-id".to_string(), "supervisor-b".to_string());
    supervisor_b.role = AgentRole::Supervisor;
    supervisor_b.factory_session = Some("factory-b".to_string());
    agents.register(&supervisor_b).unwrap();

    assert_eq!(
        core.verification_dispatch_owner("worker-id").expect("owner"),
        "supervisor-a-id",
        "the dispatch belongs to the worker's live supervisor, not the worker"
    );
    worker.metadata.insert("train_owner".into(), "remote-owner-id".into());
    agents.update(&worker).unwrap();
    assert!(core.verification_dispatch_owner("worker-id").is_err());

}

/// GH #1171: a task whose parent epic branch was deleted (merged and
/// pruned on origin) could not close: the scoped lint failed with "parent
/// branch does not resolve". It now lints against the repository's
/// default branch and says so, so the lint still runs (never a silent
/// pass) and still catches findings.
#[test]
fn lint_scoped_falls_back_to_the_default_branch_when_the_parent_is_gone_gh_1171() {
    let dir = init_repo_with_diff("fn ok() {}\n");
    let head = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let default_branch = String::from_utf8(head.stdout).unwrap().trim().to_string();
    commit_all_dc5d(dir.path(), "feat: clean change");
    match run_lightweight_structural_lint_with_scope(dir.path(), Some("epic/does-not-exist")) {
        LightweightLintOutcome::PassWithFallback(warning) => {
            assert!(warning.contains("epic/does-not-exist"), "{warning}");
            assert!(warning.contains(&format!("`{default_branch}`")), "{warning}");
        }
        other => panic!("a missing parent must fall back to main, got {other:?}"),
    }

    let dirty = init_repo_with_diff(COMMENTED_OUT_CODE_6);
    commit_all_dc5d(dirty.path(), "feat: with dead code");
    match run_lightweight_structural_lint_with_scope(dirty.path(), Some("epic/does-not-exist")) {
        LightweightLintOutcome::Fail(msg) => {
            assert!(msg.contains("commented-out"), "the fallback still lints: {msg}");
        }
        other => panic!("findings must still fail after the fallback, got {other:?}"),
    }
}

/// cas-dc5d P2 still holds when nothing can scope the lint: no parent and
/// no default branch fails closed with actionable text.
#[test]
fn lint_scoped_fails_closed_when_neither_parent_nor_default_branch_resolves() {
    let dir = init_repo_with_diff("fn ok() {}\n");
    commit_all_dc5d(dir.path(), "feat: clean change");
    git_dc5d(dir.path(), &["branch", "-q", "-D", "main"]);
    match run_lightweight_structural_lint_with_scope(dir.path(), Some("epic/does-not-exist")) {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("does not resolve") || msg.contains("Cannot scope"),
                "must be actionable, got: {msg}"
            );
        }
        other => panic!("nothing to scope against must Fail closed, got {other:?}"),
    }
}

#[test]
fn lint_scoped_fails_closed_on_unsafe_parent() {
    let dir = init_repo_with_diff("fn ok() {}\n");
    let out =
        run_lightweight_structural_lint_with_scope(dir.path(), Some("-oProxyCommand=evil"));
    match out {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("not a safe git") || msg.contains("Cannot scope"),
                "must mention unsafe ref, got: {msg}"
            );
        }
        other => panic!("unsafe parent must Fail closed, got {other:?}"),
    }
}

#[test]
fn lint_scoped_fails_closed_on_merge_base_failure() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git_dc5d(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git_dc5d(p, &["add", "seed.txt"]);
    git_dc5d(p, &["commit", "-q", "-m", "seed"]);

    git_dc5d(p, &["checkout", "-q", "--orphan", "factory/worker"]);
    let _ = Command::new("git")
        .args(["rm", "-rf", "--cached", "."])
        .current_dir(p)
        .output();
    std::fs::write(p.join("orphan.txt"), "orphan\n").unwrap();
    git_dc5d(p, &["add", "orphan.txt"]);
    git_dc5d(p, &["commit", "-q", "-m", "orphan"]);

    let out = run_lightweight_structural_lint_with_scope(p, Some("main"));
    match out {
        LightweightLintOutcome::Fail(msg) => {
            assert!(
                msg.contains("merge-base") || msg.contains("Cannot scope"),
                "must mention merge-base failure, got: {msg}"
            );
        }
        other => panic!("failed merge-base must Fail closed, got {other:?}"),
    }
}
