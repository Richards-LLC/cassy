use super::*;

/// AC3 (cas-844bf): collect_worker_git_status returns the correct branch
/// and HEAD SHA for a worktree that is on a real factory/<name> branch with
/// at least one commit.
///
/// FAILS with the stub (branch == "?", head_sha == "?").
/// PASSES once the real implementation runs git commands.
#[test]
fn collect_git_status_returns_correct_branch_and_sha() {
    let (tmp, expected_sha) = setup_git_repo_with_factory_branch("test-worker");
    let status = collect_worker_git_status(tmp.path());
    assert_eq!(
        status.branch, "factory/test-worker",
        "branch must be 'factory/test-worker', got '{}'",
        status.branch
    );
    assert_eq!(
        status.head_sha, expected_sha,
        "head_sha must match git rev-parse HEAD (full width, cas-ea51)"
    );
}

#[test]
fn worker_status_measures_bound_task_branch_instead_of_older_lane_gh_1040() {
    let (tmp, _) = setup_git_repo_with_factory_branch("worker");
    let repo = tmp.path();
    run_git_ok(repo, &["checkout", "main"]);
    run_git_ok(repo, &["checkout", "-b", "factory/worker-cas-next"]);
    std::fs::write(repo.join("next.py"), "print('next')\n").unwrap();
    run_git_ok(repo, &["add", "next.py"]);
    run_git_ok(repo, &["commit", "-m", "next task"]);
    let tip = run_git(repo, &["rev-parse", "HEAD"]).unwrap();
    run_git_ok(repo, &["checkout", "factory/worker"]);

    let mut task = cas_types::Task::new("cas-next".into(), "next".into());
    task.deliverables.parked_branch = Some("factory/worker-cas-next".into());
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    let mut status = collect_worker_git_status(repo);
    apply_task_delivery_git_status(repo, &task, "worker", &mut status);
    assert_eq!(status.branch, "factory/worker", "git: stays the real checkout (cas-2879)");
    let delivery = status.delivery.as_ref().expect("bound delivery measured");
    assert_eq!(delivery.branch, "factory/worker-cas-next");
    assert_eq!(delivery.tip, tip);
    assert_eq!((delivery.ahead, delivery.behind), (1, 0));
    assert!(
        format_worker_git_status(&status).contains("task delivery: factory/worker-cas-next"),
        "{}",
        format_worker_git_status(&status)
    );
}

/// cas-2879 (QA cas-881f): a commit made after parking must not render as
/// the parked anchor "[clean] [pushed]". HEAD, its unpushed count and the
/// stale anchor are all on the worker_status lines.
#[test]
fn worker_status_reports_real_head_and_unpushed_commit_past_parked_tip() {
    let (tmp, _) = setup_git_repo_with_factory_branch("worker");
    let repo = tmp.path();
    let origin = tempfile::TempDir::new().unwrap();
    run_git_ok(origin.path(), &["init", "--bare", "-b", "main"]);
    run_git_ok(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    run_git_ok(repo, &["push", "origin", "main", "factory/worker"]);
    let anchor = run_git(repo, &["rev-parse", "HEAD"]).unwrap();
    std::fs::write(repo.join("late.py"), "print('late')\n").unwrap();
    run_git_ok(repo, &["add", "late.py"]);
    run_git_ok(repo, &["commit", "-m", "after park"]);
    let head = run_git(repo, &["rev-parse", "HEAD"]).unwrap();

    std::fs::write(repo.join("work.rs"), "// stashed\n").unwrap();
    run_git_ok(repo, &["stash"]);

    let mut task = cas_types::Task::new("cas-park".into(), "parked".into());
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.deliverables.factory_branch_anchor = Some(anchor);
    let mut status = collect_worker_git_status(repo);
    apply_task_delivery_git_status(repo, &task, "worker", &mut status);
    let rendered = format_worker_git_status(&status);

    assert_eq!(status.head_sha, head, "{rendered}");
    assert!(rendered.contains("[NOT PUSHED: 1 commit(s) not on origin/factory/worker as of last fetch]"), "{rendered}");
    assert!(rendered.contains("HEAD has 1 commit(s) after the parked tip"), "{rendered}");
    assert!(rendered.contains("stash: 1 entry"), "{rendered}");

    run_git_ok(repo, &["push", "origin", "factory/worker"]);
    let mut status = collect_worker_git_status(repo);
    apply_task_delivery_git_status(repo, &task, "worker", &mut status);
    assert!(
        format_worker_git_status(&status).contains("[pushed: origin/factory/worker as of last fetch]"),
        "{}",
        format_worker_git_status(&status)
    );
}

/// cas-d04f: cleanly merged M2 paths are staged during a conflict, but are
/// not M1 drift. The status classifier must inspect M1's committed range.
#[test]
fn merge_head_scope_excludes_staged_incoming_paths() {
    let repo = setup_mid_merge_with_incoming_and_worker_contributions();
    let porcelain =
        run_git(repo.path(), &["status", "--porcelain"]).expect("read fixture porcelain");
    assert!(
        porcelain.contains("incoming-m2.rs"),
        "precondition: Git staged the clean incoming M2 file: {porcelain}"
    );

    let paths = worker_scope_paths(repo.path()).expect("scope paths");
    assert!(
        paths.iter().any(|path| path == "worker-only.rs"),
        "{paths:?}"
    );
    assert!(paths.iter().any(|path| path == "shared.txt"), "{paths:?}");
    assert!(
        !paths.iter().any(|path| path == "incoming-m2.rs"),
        "an incoming staged merge path is not a worker contribution: {paths:?}"
    );
}

/// The MERGE_HEAD exception must not turn into an all-clear: a real worker
/// contribution remains visible to worker-status even while the index is
/// full of another lane's cleanly merged files.
#[test]
fn merge_head_scope_keeps_genuine_worker_contribution_flagged() {
    let repo = setup_mid_merge_with_incoming_and_worker_contributions();
    let status = collect_worker_git_status(repo.path());
    assert!(
        status.dirty == Some(true),
        "worker-only.rs is a real factory/m1 contribution and must remain flagged"
    );
    assert!(
        worker_scope_paths(repo.path())
            .expect("scope paths")
            .iter()
            .any(|path| path == "worker-only.rs"),
        "the real worker contribution must remain in the contribution diff"
    );
}

/// AC1 (cas-ea51): the emitter stores a FULL 40-char SHA, not git's
/// dynamic `--short` abbreviation.
///
/// This is the regression guard for the defect the cas-7ad6 spec measured:
/// the live DB holds a mix of 7- and 8-char SHAs because `--short` width
/// grows with repo size, so any consumer slicing `sha[0..8]` silently
/// missed 60% of usable rows. Asserting the exact length (not just
/// "longer than 8") is what keeps a future `--short` from creeping back in.
#[test]
fn collect_git_status_head_sha_is_full_40_chars() {
    let (tmp, _) = setup_git_repo_with_factory_branch("test-worker");
    let status = collect_worker_git_status(tmp.path());
    assert_eq!(
        status.head_sha.len(),
        40,
        "head_sha must be a full 40-char SHA so it is an exact join key; got {} chars: '{}'",
        status.head_sha.len(),
        status.head_sha
    );
    assert!(
        status.head_sha.chars().all(|c| c.is_ascii_hexdigit()),
        "head_sha must be all hex digits, got '{}'",
        status.head_sha
    );
}

/// AC2 (cas-ea51): storage stays full-width while rendering truncates, and
/// the "?" error sentinel survives truncation rather than panicking on an
/// out-of-bounds slice.
#[test]
fn head_sha_for_display_truncates_and_is_length_safe() {
    let full = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(head_sha_for_display(full), "01234567");
    // The documented degradation sentinel is shorter than the display
    // width — it must pass through, not panic.
    assert_eq!(head_sha_for_display("?"), "?");
    assert_eq!(head_sha_for_display(""), "");
    // A legacy short SHA already in the DB renders unchanged.
    assert_eq!(head_sha_for_display("abc1234"), "abc1234");
}

/// AC1 (cas-844bf): format_worker_git_status output must contain the
/// structured fields the supervisor needs — branch, HEAD, ahead/behind,
/// dirty state, pushed ref, and PR URL.
///
/// FAILS with the stub (returns empty string).
/// PASSES once the real formatter produces the labelled output.
#[test]
fn format_git_status_contains_required_fields() {
    let gs = WorkerGitStatus {
        branch: "factory/myworker".to_string(),
        head_sha: "abc1234".to_string(),
        ahead: 3,
        behind: 0,
        base_branch: "origin/main".to_string(),
        dirty: Some(false),
        stash_count: Some(0),
        pushed_ref: "origin/factory/myworker".to_string(),
        upstream: Some((0, 0)),
        delivery: None,
        pr_url: WorkerPrUrl::Url("https://github.com/org/repo/pull/42".to_string()),
        is_shared_checkout: false,
    };
    let out = format_worker_git_status(&gs);
    assert!(
        !out.is_empty(),
        "format_worker_git_status must not return empty string"
    );
    assert!(
        out.contains("factory/myworker"),
        "must contain branch name: {out}"
    );
    assert!(out.contains("abc1234"), "must contain HEAD sha: {out}");
    assert!(out.contains("ahead"), "must contain 'ahead' label: {out}");
    assert!(out.contains("behind"), "must contain 'behind' label: {out}");
    assert!(out.contains("PR"), "must contain 'PR' label: {out}");
    assert!(
        out.contains("origin/factory/myworker"),
        "must contain pushed_ref: {out}"
    );
    assert!(
        out.contains("https://github.com"),
        "must contain PR URL: {out}"
    );
}

/// cas-ecf7 (GH #118): a worktree behind its base must say so in words, not
/// just as a number in a status line the supervisor scrolls past — the
/// reported incident ran three workers on 25-commit-old history because the
/// `behind:` count was the only signal.
#[test]
fn format_git_status_calls_out_a_stale_base_loudly() {
    let stale = WorkerGitStatus {
        branch: "factory/late".to_string(),
        head_sha: "0bd4a26".to_string(),
        ahead: 0,
        behind: 25,
        base_branch: "origin/main".to_string(),
        dirty: Some(false),
        stash_count: Some(0),
        pushed_ref: "none".to_string(),
        upstream: None,
        delivery: None,
        pr_url: WorkerPrUrl::None,
        is_shared_checkout: false,
    };
    let out = format_worker_git_status(&stale);
    assert!(
        out.contains("STALE BASE"),
        "a behind worktree must carry an explicit stale-base callout: {out}"
    );
    assert!(
        out.contains("25 commit(s) behind origin/main"),
        "the callout must quantify the gap and name the base: {out}"
    );

    let current = WorkerGitStatus { behind: 0, ..stale };
    assert!(
        !format_worker_git_status(&current).contains("STALE BASE"),
        "an up-to-date worktree must not be flagged"
    );
}

// ── cas-5bef (GH #120): shared checkout parked on factory/* ──────────

/// AC1 (cas-5bef): the shared primary checkout sitting on a `factory/*`
/// branch must be called out by name, with the trunk it is NOT on and the
/// remedy — the incident's `git merge --ff-only` / `git push origin main`
/// both reported success while landing nothing on main.
#[test]
fn format_git_status_calls_out_a_parked_shared_checkout_loudly() {
    let parked = WorkerGitStatus {
        branch: "factory/bright-eagle-91".to_string(),
        head_sha: "0bd4a26".to_string(),
        ahead: 1,
        behind: 0,
        base_branch: "origin/main{a,b}!e".to_string(),
        dirty: Some(false),
        stash_count: Some(0),
        pushed_ref: "none".to_string(),
        upstream: None,
        delivery: None,
        pr_url: WorkerPrUrl::None,
        is_shared_checkout: true,
    };
    let out = format_worker_git_status(&parked);
    assert!(
        out.contains("SHARED CHECKOUT PARKED"),
        "a parked shared checkout needs an explicit callout: {out}"
    );
    assert!(
        out.contains("factory/bright-eagle-91"),
        "the callout must name the parked branch: {out}"
    );
    assert!(
        out.contains("'main{a,b}!e'"),
        "the callout must name the trunk it is not on: {out}"
    );
    assert!(
        out.contains("git switch 'main{a,b}!e'"),
        "the callout must state the remedy: {out}"
    );
    assert!(
        out.contains("git worktree add"),
        "the callout must steer to a worktree instead of a branch in place: {out}"
    );
}

/// The warning is specific to the two conditions that produced GH #120 —
/// an isolated worktree on factory/* is the normal case and a shared
/// checkout on trunk is the healthy one; neither may be flagged, or the
/// callout becomes noise the supervisor scrolls past.
#[test]
fn parked_warning_only_fires_for_a_shared_checkout_on_a_factory_branch() {
    assert!(
        shared_checkout_parked_warning(true, "factory/bright-eagle-91", "origin/main")
            .is_some(),
        "shared checkout on factory/* is the GH #120 shape"
    );
    assert!(
        shared_checkout_parked_warning(false, "factory/bright-eagle-91", "origin/main")
            .is_none(),
        "an isolated worktree on its own factory branch is normal"
    );
    assert!(
        shared_checkout_parked_warning(true, "main", "origin/main").is_none(),
        "a shared checkout on trunk is the healthy state"
    );
    // Non-origin bases and bare trunk names both resolve to a usable
    // `git switch <trunk>` remedy.
    let staging =
        shared_checkout_parked_warning(true, "factory/w", "upstream/staging").expect("warn");
    assert!(
        staging.contains("git switch staging"),
        "remedy must name the actual trunk: {staging}"
    );
    let bare = shared_checkout_parked_warning(true, "factory/w", "main").expect("warn");
    assert!(
        bare.contains("git switch main"),
        "a bare base branch needs no stripping: {bare}"
    );
}

/// AC3 (cas-5bef): reproduce the GH #120 sequence against real git — a
/// worker creates `factory/*` IN the shared checkout and leaves it checked
/// out — and assert the supervisor-visible status carries the warning
/// BEFORE the merge/tag step could misfire. The linked worktree in the same
/// repo must stay quiet.
#[test]
fn collect_git_status_flags_the_gh120_shared_checkout_repro() {
    let tmp = make_git_repo_for_status();
    let shared = tmp.path().join("repo");
    let shared = shared.as_path();

    // The GH #120 escape: refused on main, the worker branches in place.
    run_git_ok(shared, &["checkout", "-b", "factory/bright-eagle-91"]);

    let shared_status = collect_worker_git_status(shared);
    assert!(
        shared_status.is_shared_checkout,
        "the primary checkout must be identified as shared, got branch {}",
        shared_status.branch
    );
    let rendered = format_worker_git_status(&shared_status);
    assert!(
        rendered.contains("SHARED CHECKOUT PARKED"),
        "worker_status must warn before the supervisor's merge/tag step: {rendered}"
    );
    assert!(
        rendered.contains("factory/bright-eagle-91"),
        "the warning must name the parked branch: {rendered}"
    );

    // A linked worktree on the very same factory branch shape is normal.
    let linked = tmp.path().join("linked-worktree");
    run_git_ok(
        shared,
        &[
            "worktree",
            "add",
            "-b",
            "factory/isolated-worker",
            &linked.to_string_lossy(),
        ],
    );
    let linked_status = collect_worker_git_status(&linked);
    assert!(
        !linked_status.is_shared_checkout,
        "a linked worktree must not be reported as the shared checkout"
    );
    assert!(
        !format_worker_git_status(&linked_status).contains("SHARED CHECKOUT PARKED"),
        "isolated workers must not be flagged"
    );
}

/// A missing `gh` lookup is not a successful no-PR result.  Keep the
/// pushed-ref short-circuit covered separately below, while this fixture
/// makes the branch look pushed and injects an absent executable.
#[test]
fn collect_git_status_reports_unknown_when_gh_is_unavailable() {
    let (tmp, _expected_sha) = setup_git_repo_with_factory_branch("test-worker");
    run_git_ok(
        tmp.path(),
        &[
            "update-ref",
            "refs/remotes/origin/factory/test-worker",
            "HEAD",
        ],
    );

    let missing_gh = tmp.path().join("gh-not-installed");
    let status = collect_worker_git_status_with_gh(tmp.path(), &missing_gh);
    assert_eq!(status.pr_url, WorkerPrUrl::Unknown("gh unavailable"));
    let rendered = format_worker_git_status(&status);
    assert!(
        rendered.contains("PR: unknown (gh unavailable)"),
        "failed gh lookup must be visible as unknown: {rendered}"
    );
    assert!(
        !rendered.contains("PR: none"),
        "failed gh lookup must not masquerade as no PR: {rendered}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn worker_status_git_collection_times_out_when_gh_stalls() {
    let tmp = setup_git_repo_with_pushed_factory_branch("slow-gh-worker");
    let gh = write_gh_stub(tmp.path(), "#!/bin/sh\nsleep 1\n");
    let mut agent = cas_types::Agent::new_with_role(
        "slow-gh-session".to_string(),
        "slow-gh-worker".to_string(),
        AgentRole::Worker,
    );
    agent.metadata.insert(
        "clone_path".to_string(),
        tmp.path().to_string_lossy().to_string(),
    );

    let started = std::time::Instant::now();
    let status = collect_worker_worktree_status_with_timeout(
        tmp.path(),
        &agent,
        None,
        std::time::Duration::from_millis(100),
        &gh,
    )
    .await;

    assert!(
        started.elapsed() < std::time::Duration::from_millis(750),
        "a slow gh subprocess must not hold up the worker_status poll: {:?}",
        started.elapsed()
    );
    assert_eq!(status.clone_path.as_deref(), Some(tmp.path().to_string_lossy().as_ref()));
    assert!(status.git_info.contains("status lookup timed out"), "{status:?}");
    assert!(
        status.git_info.contains("PR: unknown (status lookup timed out)"),
        "timeout must not claim a successful empty PR query: {status:?}"
    );
}

#[cfg(unix)]
#[test]
fn collect_git_status_reports_gh_failure_as_redacted_unknown() {
    let tmp = setup_git_repo_with_pushed_factory_branch("gh-failure-worker");
    let secret = "synthetic-gh-secret";
    let gh = write_gh_stub(
        tmp.path(),
        &format!(
            "#!/bin/sh\nprintf '%s' 'auth/network failure: {secret}' >&2\nexit 7\n"
        ),
    );

    let status = collect_worker_git_status_with_gh(tmp.path(), &gh);
    assert_eq!(status.pr_url, WorkerPrUrl::Unknown("gh lookup failed"));
    let rendered = format_worker_git_status(&status);
    assert!(
        rendered.contains("PR: unknown (gh lookup failed)"),
        "auth/network gh failure must render as unknown: {rendered}"
    );
    assert!(
        !rendered.contains("PR: none"),
        "auth/network gh failure must not masquerade as no PR: {rendered}"
    );
    assert!(
        !rendered.contains(secret),
        "gh stderr secrets must not leak into worker status: {rendered}"
    );
}

#[cfg(unix)]
#[test]
fn collect_git_status_reports_successful_empty_gh_as_definite_none() {
    let tmp = setup_git_repo_with_pushed_factory_branch("gh-empty-worker");
    let gh = write_gh_stub(tmp.path(), "#!/bin/sh\nexit 0\n");

    let status = collect_worker_git_status_with_gh(tmp.path(), &gh);
    assert_eq!(status.pr_url, WorkerPrUrl::None);
    let rendered = format_worker_git_status(&status);
    assert!(
        rendered.contains("PR: none"),
        "successful empty gh output must render as no PR: {rendered}"
    );
    assert!(
        !rendered.contains("PR: unknown"),
        "successful empty gh output must not render as unknown: {rendered}"
    );
}

#[cfg(unix)]
#[test]
fn collect_git_status_preserves_successful_gh_url() {
    let tmp = setup_git_repo_with_pushed_factory_branch("gh-url-worker");
    let expected_url = "https://github.com/org/repo/pull/99";
    let gh = write_gh_stub(
        tmp.path(),
        &format!("#!/bin/sh\nprintf '%s\\n' '{expected_url}'\n"),
    );

    let status = collect_worker_git_status_with_gh(tmp.path(), &gh);
    assert_eq!(status.pr_url, WorkerPrUrl::Url(expected_url.to_string()));
    let rendered = format_worker_git_status(&status);
    assert!(
        rendered.contains(&format!("PR: {expected_url}")),
        "successful gh URL must be preserved by the renderer: {rendered}"
    );
}

#[test]
fn collect_git_status_reports_unknown_when_branch_ref_is_unfetched() {
    let (tmp, _expected_sha) = setup_git_repo_with_factory_branch("unfetched-worker");
    let missing_gh = tmp.path().join("gh-not-installed");
    let status = collect_worker_git_status_with_gh(tmp.path(), &missing_gh);
    assert_eq!(
        status.pr_url,
        WorkerPrUrl::Unknown("branch not on origin locally")
    );
    let rendered = format_worker_git_status(&status);
    assert!(
        rendered.contains("PR: unknown (branch not on origin locally)"),
        "unfetched branch must be visible as unknown: {rendered}"
    );
    assert!(
        !rendered.contains("PR: none"),
        "unfetched branch must not masquerade as no PR: {rendered}"
    );
}

#[test]
fn collect_git_status_degrades_on_non_git_dir() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    // Plain dir with no git repo — all fields must be sentinels, no panic.
    let status = collect_worker_git_status(tmp.path());
    // branch and head_sha degrade to "?" (not empty, not a real branch name)
    assert!(
        status.branch == "?" || !status.branch.contains("fatal"),
        "non-git dir must not propagate git error messages: '{}'",
        status.branch
    );
    assert_eq!(status.pr_url, WorkerPrUrl::Unknown("branch unknown"));
    // No panics is the primary assertion — the above implicitly proves it.
}

/// AC1 (format): dirty/not-pushed state is conveyed clearly.
#[test]
fn format_git_status_dirty_not_pushed() {
    let gs = WorkerGitStatus {
        branch: "factory/dirty".to_string(),
        head_sha: "deadbee".to_string(),
        ahead: 0,
        behind: 2,
        base_branch: "origin/main".to_string(),
        dirty: Some(true),
        stash_count: Some(0),
        pushed_ref: "none".to_string(),
        upstream: None,
        delivery: None,
        pr_url: WorkerPrUrl::None,
        is_shared_checkout: false,
    };
    let out = format_worker_git_status(&gs);
    assert!(
        !out.is_empty(),
        "format must not return empty for dirty worker: {out}"
    );
    assert!(
        out.contains("dirty") || out.contains("[dirty]"),
        "dirty state must be visible in output: {out}"
    );
    assert!(
        out.contains("not pushed") || out.contains("none"),
        "unpushed state must be visible in output: {out}"
    );

    // cas-2879: an unanswered git status is unknown, never "[clean]",
    // and an unanswered stash list says so too.
    let unknown = WorkerGitStatus {
        dirty: None,
        stash_count: None,
        ..gs
    };
    let out = format_worker_git_status(&unknown);
    assert!(out.contains("[dirty state unknown]") && !out.contains("[clean]"), "{out}");
    assert!(out.contains("stash: unknown"), "{out}");
}

// --- cas-f53c: sync_all_workers clone_path resolution -----------------

#[test]
fn resolve_worker_clone_path_uses_convention_when_metadata_absent_and_worktree_exists() {
    let (_tmp, project) = setup_factory_project_with_worker_worktrees(&["recipes-fixer"]);
    let cas_root = project.join(".cas");
    let expected = cas_root.join("worktrees/recipes-fixer");
    let agent = cas_types::Agent::new_with_role(
        "session-1".to_string(),
        "recipes-fixer".to_string(),
        AgentRole::Worker,
    );
    // No clone_path metadata — the post-spawn race in the bug report.
    assert!(!agent.metadata.contains_key("clone_path"));

    match resolve_worker_clone_path(&cas_root, &agent) {
        WorkerClonePathResolve::Ready(path) => {
            assert_eq!(path, expected);
        }
        other => panic!("expected Ready(convention path), got {other:?}"),
    }
}

#[test]
fn resolve_worker_clone_path_prefers_existing_metadata_over_convention() {
    let (_tmp, project) = setup_factory_project_with_worker_worktrees(&["named-a", "named-b"]);
    let cas_root = project.join(".cas");
    let meta_path = cas_root.join("worktrees/named-b");
    let mut agent = cas_types::Agent::new_with_role(
        "session-1".to_string(),
        "named-a".to_string(),
        AgentRole::Worker,
    );
    agent.metadata.insert(
        "clone_path".to_string(),
        meta_path.to_string_lossy().to_string(),
    );

    match resolve_worker_clone_path(&cas_root, &agent) {
        WorkerClonePathResolve::Ready(path) => assert_eq!(path, meta_path),
        other => panic!("expected Ready(metadata path), got {other:?}"),
    }
}

#[test]
fn resolve_worker_clone_path_not_on_disk_when_neither_exists() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cas_root = tmp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let agent = cas_types::Agent::new_with_role(
        "session-1".to_string(),
        "ghost-worker".to_string(),
        AgentRole::Worker,
    );

    match resolve_worker_clone_path(&cas_root, &agent) {
        WorkerClonePathResolve::NotOnDisk {
            candidate,
            had_metadata,
        } => {
            assert!(!had_metadata);
            assert_eq!(candidate, cas_root.join("worktrees/ghost-worker"));
        }
        other => panic!("expected NotOnDisk, got {other:?}"),
    }
}

/// GH #255 round 2: a Codex edit can leave no WorkerFileEdited event at
/// all. The query-time snapshot is therefore an activity floor, not a
/// decoration for an already-live event row.
#[test]
fn worker_activity_dirty_worktree_floor_is_non_idle_without_events() {
    let (_tmp, project) = setup_factory_project_with_worker_worktrees(&["codex-editor"]);
    let cas_root = project.join(".cas");
    let worktree = cas_root.join("worktrees/codex-editor");
    std::fs::write(worktree.join("README"), "edited without an event\n").unwrap();

    let agent = cas_types::Agent::new_with_role(
        "codex-session".to_string(),
        "codex-editor".to_string(),
        AgentRole::Worker,
    );
    let worker_events: Vec<cas_types::Event> = Vec::new();
    assert!(
        worker_events.is_empty(),
        "fixture intentionally has no events"
    );

    let snapshot = collect_worker_activity_worktree_snapshot(&cas_root, &agent)
        .expect("dirty worktree must floor activity when there are no events");
    let rendered = format_worker_activity_worktree_snapshot(&snapshot);

    assert!(
        !worker_activity_has_no_rows(0, 0, 1, 0, 0),
        "the live floor must bypass worker_activity's empty response"
    );
    assert!(
        !worker_activity_has_no_rows(0, 0, 0, 0, 1),
        "a dead harness must bypass worker_activity's empty response"
    );
    assert!(
        !rendered.contains("No recent worker activity"),
        "a dirty zero-event worker must render as non-idle: {rendered}"
    );
    assert!(
        rendered.contains("1 dirty file"),
        "missing dirty count: {rendered}"
    );
    assert!(
        rendered.contains("diffstat:"),
        "missing diffstat: {rendered}"
    );
    assert!(
        rendered.contains("README"),
        "diffstat must name changed file: {rendered}"
    );
    assert!(
        rendered.contains("last commit:"),
        "missing last commit: {rendered}"
    );
}

#[test]
fn sync_skip_reason_is_retryable_when_metadata_missing_and_no_worktree() {
    let resolve = WorkerClonePathResolve::NotOnDisk {
        candidate: std::path::PathBuf::from("/proj/.cas/worktrees/w1"),
        had_metadata: false,
    };
    let msg = sync_skip_reason_for_clone_resolve("w1", &resolve).expect("skip reason");
    assert!(
        msg.contains("registration in progress") || msg.contains("retry"),
        "must be retryable, not silent missing-metadata: {msg}"
    );
    assert!(
        !msg.contains("missing clone_path metadata"),
        "old skip text must not return: {msg}"
    );
    assert!(
        sync_skip_reason_for_clone_resolve(
            "w1",
            &WorkerClonePathResolve::Ready(std::path::PathBuf::from("/x"))
        )
        .is_none()
    );
}

#[test]
fn worker_status_infers_missing_codex_clone_path_from_factory_worktree_layout() {
    let (_tmp, project) =
        setup_factory_project_with_worker_worktrees(&["claude-jester", "codex-jester"]);
    let cas_root = project.join(".cas");
    let claude_path = cas_root.join("worktrees/claude-jester");
    let codex_path = cas_root.join("worktrees/codex-jester");

    let mut claude = cas_types::Agent::new_with_role(
        "claude-session".to_string(),
        "claude-jester".to_string(),
        AgentRole::Worker,
    );
    claude.metadata.insert(
        "clone_path".to_string(),
        claude_path.to_string_lossy().to_string(),
    );
    let codex = cas_types::Agent::new_with_role(
        "codex-session".to_string(),
        "codex-jester".to_string(),
        AgentRole::Worker,
    );

    let claude_status = collect_worker_worktree_status(&cas_root, &claude, None);
    let codex_status = collect_worker_worktree_status(&cas_root, &codex, None);

    assert_eq!(
        codex_status.clone_path.as_deref(),
        Some(codex_path.to_string_lossy().as_ref()),
        "Codex worker must infer the on-disk worktree path when metadata is absent"
    );
    for (name, status) in [("claude", claude_status), ("codex", codex_status)] {
        assert!(
            status.clone_info.contains("Clone:"),
            "{name} record must include Clone info: {:?}",
            status
        );
        assert!(
            status.git_info.contains("git: factory/"),
            "{name} record must include git branch metadata: {:?}",
            status
        );
        assert!(
            status.git_info.contains("[clean]"),
            "{name} record must include cleanliness metadata: {:?}",
            status
        );
    }
}

#[test]
fn worker_status_reports_missing_worktree_instead_of_omitting_clone_metadata() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cas_root = tmp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let agent = cas_types::Agent::new_with_role(
        "codex-session".to_string(),
        "codex-jester".to_string(),
        AgentRole::Worker,
    );

    let status = collect_worker_worktree_status(&cas_root, &agent, None);
    let expected_path = cas_root.join("worktrees/codex-jester");
    let expected_path_str = expected_path.to_string_lossy().to_string();

    assert_eq!(
        status.clone_path.as_deref(),
        Some(expected_path_str.as_str())
    );
    assert!(
        status.clone_info.contains("[missing-worktree]"),
        "missing worktree state must be explicit: {:?}",
        status
    );
    assert!(
        status.clone_info.contains(&expected_path_str),
        "the expected worktree path must still be surfaced: {:?}",
        status
    );
    assert_eq!(status.git_info, "\n    git: missing-worktree");
}
