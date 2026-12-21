//! QA pass tests, moved from `cas_factory_ops::qa_pass`: merge detection
//! parses shell commands, and follow-up tasks name their origin, through
//! the application host.

use cas_types::{QaPass, Task, TaskType};

use crate::qa_pass::github_gate::{GH_BIN_ENV, GithubMerge, MergeSelector, github_merges_in};
use crate::qa_pass::{
    PreExistingIssue, follow_up_description, follow_up_epic, follow_up_task, follow_up_title,
    github_merge_refusal,
};

fn only(command: &str) -> GithubMerge {
    let merges = github_merges_in(command);
    assert_eq!(merges.len(), 1, "{command}: {merges:?}");
    merges.into_iter().next().unwrap()
}

#[test]
fn gh_pr_merge_selectors_are_recognised() {
    assert_eq!(
        only("gh pr merge 2546 --squash").selector,
        MergeSelector::Number(2546)
    );
    assert_eq!(
        only("gh pr merge '#2546' -s -d").selector,
        MergeSelector::Number(2546)
    );
    assert_eq!(
        only("gh pr merge --auto --merge").selector,
        MergeSelector::CurrentBranch
    );
    assert_eq!(
        only("gh pr merge factory/zealous-cheetah-52 --rebase").selector,
        MergeSelector::Branch("factory/zealous-cheetah-52".to_string())
    );
    assert_eq!(
        only("gh pr merge acme:factory/w-1").selector,
        MergeSelector::Branch("factory/w-1".to_string())
    );
    let url = only("gh pr merge https://github.com/acme/gabber/pull/2546 --squash");
    assert_eq!(url.selector, MergeSelector::Number(2546));
    assert_eq!(url.repo.as_deref(), Some("acme/gabber"));
    let flagged = only(
        "cd /repo && /usr/bin/gh pr merge -R acme/gabber --body 'x' --match-head-commit abc123 77",
    );
    assert_eq!(flagged.selector, MergeSelector::Number(77));
    assert_eq!(flagged.repo.as_deref(), Some("acme/gabber"));
    assert_eq!(flagged.match_head.as_deref(), Some("abc123"));
}

#[test]
fn rest_and_graphql_merges_are_recognised() {
    let rest = only("gh api -X PUT repos/acme/gabber/pulls/2546/merge -f merge_method=squash");
    assert_eq!(rest.selector, MergeSelector::Number(2546));
    assert_eq!(rest.repo.as_deref(), Some("acme/gabber"));
    let templated = only("gh api --method PUT repos/{owner}/{repo}/pulls/12/merge");
    assert_eq!(templated.selector, MergeSelector::Number(12));
    assert_eq!(templated.repo, None);
    let curl = only(
        "curl -sS -X PUT -H 'Authorization: token t' https://api.github.com/repos/acme/gabber/pulls/9/merge",
    );
    assert_eq!(curl.selector, MergeSelector::Number(9));
    for prefix in [
        "",
        "--hostname github.com ",
        "--hostname=github.com -iX POST ",
        "-HAccept:application/json ",
    ] {
        let command = format!(
            "gh api {prefix}graphql -f query='mutation {{ mergePullRequest(input: {{pullRequestId: \"PR_x\"}}) {{ clientMutationId }} }}'"
        );
        assert!(matches!(only(&command).selector, MergeSelector::Unresolvable(_)));
    }
    assert!(matches!(
        only("curl https://api.github.com/graphql --json '{\"query\":\"mutation { enablePullRequestAutoMerge }\"}'").selector,
        MergeSelector::Unresolvable(_)
    ));
}

#[test]
fn non_merges_are_ignored() {
    for command in [
        "gh pr merge 12 --disable-auto",
        "gh pr view 2546",
        "gh pr checks 2546",
        "gh api repos/acme/gabber/pulls/2546/merge",
        "gh api repos/acme/gabber/pulls/2546",
        "gh api -X PUT repos/acme/gabber/pulls/2546/requested_reviewers",
        "gh api --template graphql /rate_limit -f query=mergePullRequest",
        "git merge factory/w",
        "echo 'gh pr merge 7; gh pr merge 8' > notes.md",
        "echo '$(gh pr merge 7)' | pbcopy",
        "echo 'gh api -X PUT repos/acme/gabber/pulls/7/merge' | pbcopy",
        "gh issue create --title repro --body 'mergePullRequest is a mutation'",
        "bash -c 'printf %s \"$1\"' -- 'gh pr merge 7'",
    ] {
        let merges = github_merges_in(command);
        assert!(merges.is_empty(), "{command}: {merges:?}");
    }
}

#[test]
fn data_heredoc_bodies_are_not_merges_but_shell_heredocs_are() {
    // cas-0169: a file written through a data heredoc whose body quotes a
    // merge command.
    let edit =
        "cat > fixture.rs <<'EOF'\nrefusal = run(\"gh pr merge 77 --squash\")\nEOF\necho done";
    assert!(github_merges_in(edit).is_empty(), "{edit}");
    let tabbed = "cat > notes.md <<-EOF\n\tgh pr merge 12 --squash\n\tEOF\n";
    assert!(github_merges_in(tabbed).is_empty());
    let two = "git commit -F - <<A && cat <<B\ngh pr merge 1\nA\ngh pr merge 2\nB\n";
    assert!(github_merges_in(two).is_empty());
    for quote in ['\'', '"'] {
        let clipboard =
            format!("printf {quote}snippet\nbash <<EOF\ngh pr merge 7\nEOF{quote} | wl-copy");
        assert!(github_merges_in(&clipboard).is_empty());
    }

    // A merge after the body, a shell-fed body, an interpreter's body
    // (code, not data), an unknown consumer, and an unterminated body are
    // still merges (fail closed).
    let after = "cat > notes.md <<'EOF'\nnotes\nEOF\ngh pr merge 5 --squash";
    assert_eq!(only(after).selector, MergeSelector::Number(5));
    for command in [
        "bash <<'EOF'\ngh pr merge 6 --squash\nEOF",
        "bash <<'EOF' -s -- 'first\nsecond'\ngh pr merge 6 --squash\nEOF",
        "ssh host <<EOF\ngh pr merge 6 --squash\nEOF",
        "sudo tee x <<EOF\ngh pr merge 6 --squash\nEOF",
        "python3 - <<'EOF'\nimport subprocess\nsubprocess.run([\"sh\", \"-c\", \"gh pr merge 6 --squash\"])\nEOF",
        "python3 <<EOF\ncmd = \"gh pr merge 6 --squash\"\nEOF",
        "node <<'EOF'\nconst merge = \"gh pr merge 6 --squash\";\nEOF",
        "cat <<'EOF'\ngh pr merge 6 --squash\n",
    ] {
        assert_eq!(
            only(command).selector,
            MergeSelector::Number(6),
            "{command}"
        );
    }
    // A here-string opens no body.
    assert_eq!(
        only("cat <<< x\ngh pr merge 7").selector,
        MergeSelector::Number(7)
    );
}

#[test]
fn raw_merge_warns_while_the_verifier_has_not_approved_the_pr_head_gh2461() {
    use cas_types::{VerificationDispatchState, VerificationProofBoundary, VerificationStatus};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let head = "a".repeat(40);
    let gh = dir.path().join("gh");
    crate::test_paths::warm_stub(
        &gh,
        &format!(
            r#"#!/bin/sh
checks='[]'
case "$3" in
    72|75|76) checks='[{{"name":"build","status":"IN_PROGRESS"}}]' ;;
    77) checks='[{{"name":"build","status":"COMPLETED","conclusion":"FAILURE"}}]' ;;
esac
draft=''
case "$*" in
    *isDraft*)
        case "$3" in
            72|74|77) draft=',"isDraft":true' ;;
            75) draft=',"isDraft":false' ;;
        esac ;;
esac
printf '{{"headRefName":"factory/w-%s","headRefOid":"{head}","statusCheckRollup":%s%s}}' "$3" "$checks" "$draft"
"#
        ),
    );
    env.set(GH_BIN_ENV, &gh);
    let tasks = crate::store::open_task_store(&root).unwrap();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for (pr, verdict, expected) in [
        (71, None, Some("pending")),
        (72, Some(VerificationStatus::Rejected), Some("rejected")),
        (73, Some(VerificationStatus::Approved), None),
    ] {
        let mut task = Task::new(format!("cas-gh2461-{pr}"), "Delivery".into());
        task.assignee = Some(format!("factory/w-{pr}"));
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.delivery_pr_number = Some(pr);
        tasks.add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root,
            &task.id,
            "worker",
            "supervisor",
            &VerificationProofBoundary::task_at(cas_types::RepositoryProofBoundary {
                peer_premerge: None,
                repository_root: dir.path().display().to_string(),
                worktree_root: dir.path().display().to_string(),
                head_commit: head.clone(),
                state_digest: String::new(),
                target_branch: None,
                anchor_commits: vec![head.clone()],
            }),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        if let Some(status) = verdict {
            let mut review = cas_types::Verification::new(format!("ver-{pr}"), task.id.clone());
            review.status = status;
            review.dispatch_id = Some(dispatch.id.clone());
            review.provenance = cas_types::VerificationProvenance::System;
            cas_store::add_system_verification(&root, &review).unwrap();
            db.execute(
                "UPDATE verification_dispatches SET state = ?1 WHERE id = ?2",
                rusqlite::params![VerificationDispatchState::Resolved.to_string(), dispatch.id],
            )
            .unwrap();
        }
        let command = format!("gh pr merge {pr} --squash --auto");
        let warning = github_merge_refusal(&root, dir.path(), &command);
        match expected {
            Some(state) => {
                let warning = warning.unwrap_or_else(|| panic!("{state}: no warning"));
                let heading = warning.lines().find(|line| !line.trim().is_empty()).unwrap();
                for part in [task.id.as_str(), dispatch.id.as_str(), state, head.as_str()] {
                    assert!(heading.contains(part), "{state}: {part} missing from {heading}");
                }
                if pr == 72 {
                    assert!(heading.contains("PR_CI_PENDING"), "{heading}");
                    assert!(heading.contains("PR_DRAFT"), "{heading}");
                }
            }
            None => assert_eq!(warning, None, "approved verdict"),
        }
    }
    assert_eq!(
        github_merge_refusal(&root, dir.path(), "gh pr merge 74 --squash --auto"),
        None,
        "draft without CI issues"
    );
    for (pr, ci, draft) in [
        (75, "PR_CI_PENDING", false),
        (76, "PR_CI_PENDING", false),
        (77, "PR_CI_FAILED", true),
    ] {
        let command = format!("gh pr merge {pr} --squash --auto");
        let warning = github_merge_refusal(&root, dir.path(), &command).unwrap();
        assert!(warning.contains(ci), "PR {pr}: {warning}");
        assert!(warning.contains(&head), "{warning}");
        assert_eq!(warning.contains("PR_DRAFT"), draft, "PR {pr}: {warning}");
    }
}

fn task() -> Task {
    Task::new("cas-ui1".to_string(), "Reply composer".to_string())
}

fn pass(head: &str, state: cas_types::QaPassState) -> QaPass {
    let now = chrono::Utc::now();
    QaPass {
        id: format!("qapass-{head}"),
        task_id: "cas-ui1".to_string(),
        round: 1,
        implementer_agent_id: "impl".to_string(),
        branch: "factory/impl".to_string(),
        bound_head: head.to_string(),
        qa_task_id: Some("cas-qa1".to_string()),
        reviewer_agent_id: None,
        state,
        summary: None,
        issues_json: None,
        ledger_path: None,
        issuer_agent_id: None,
        requested_at: now,
        deadline_at: now,
        resolved_at: None,
    }
}

/// cas-1980: a delivery under epic E that once also hung under a closed
/// epic C (cas-9ebd's double parent). Returns the store, E and the delivery.
fn delivery_under_epic() -> (
    tempfile::TempDir,
    std::sync::Arc<dyn cas_store::TaskStore>,
    Task,
    Task,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(dir.path()).unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    let mut closed = Task::new("cas-c10d".to_string(), "Finished epic".to_string());
    closed.task_type = TaskType::Epic;
    closed.status = cas_types::TaskStatus::Closed;
    closed.branch = Some("epic/finished".to_string());
    store.add(&closed).unwrap();
    let mut epic = Task::new("cas-e9e1".to_string(), "Live epic".to_string());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/live".to_string());
    epic.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:cas-src".to_string(),
        target_branch: "main".to_string(),
    });
    store.add(&epic).unwrap();
    let delivery = task();
    store.add(&delivery).unwrap();
    for parent in [&closed.id, &epic.id] {
        store
            .add_dependency(&cas_types::Dependency::new(
                delivery.id.clone(),
                parent.clone(),
                cas_types::DependencyType::ParentChild,
            ))
            .unwrap();
    }
    (dir, store, epic, delivery)
}

/// cas-1980: a QA follow-up joins the delivery's open epic and targets
/// its branch, so its close never targets main.
#[test]
fn a_qa_follow_up_joins_the_deliverys_open_epic_cas_1980() {
    let (_dir, store, epic, delivery) = delivery_under_epic();
    let parent = follow_up_epic(store.as_ref(), &delivery.id)
        .unwrap()
        .expect("the delivery has an open epic");
    assert_eq!(
        parent.id, epic.id,
        "the closed parent is never the follow-up's epic"
    );

    let issue = PreExistingIssue {
        severity: "normal".to_string(),
        problem: "Footer contrast 3.1:1".to_string(),
        suggestion: String::new(),
        evidence: String::new(),
        ..Default::default()
    };
    let round = pass("aaaa1111", cas_types::QaPassState::Passed);
    let follow_up = follow_up_task(
        "cas-f011",
        &delivery,
        &round,
        &issue,
        "/a/LEDGER.md",
        Some(&parent),
    );
    assert_eq!(
        follow_up
            .deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.as_str()),
        Some("epic/live"),
        "its close targets the epic's branch"
    );
    assert_eq!(follow_up.delivery_mode, cas_types::DeliveryMode::LocalMerge);
    store
        .create_atomic(&follow_up, &[], Some(&parent.id), Some("cas-qa-record"))
        .unwrap();
    assert_eq!(
        store
            .get_parent_epic("cas-f011")
            .unwrap()
            .map(|epic| epic.id),
        Some(epic.id.clone())
    );

    // Without a parent epic the follow-up keeps the old shape.
    let loose = follow_up_task("cas-f012", &delivery, &round, &issue, "/a/LEDGER.md", None);
    assert!(loose.deliverables.work_target.is_none());
}

#[test]
fn follow_up_preserves_explicit_targets_and_skips_terminal_parent_cas_1980() {
    let (_dir, store, epic, mut delivery) = delivery_under_epic();
    let issue = PreExistingIssue {
        severity: "normal".to_string(),
        problem: "contrast".to_string(),
        suggestion: String::new(),
        evidence: String::new(),
        ..Default::default()
    };
    let round = pass("aaaa1111", cas_types::QaPassState::Passed);
    // A child still targeted to the epic's base follows its live lane.
    delivery.deliverables.work_target = epic.deliverables.work_target.clone();
    let inherited = follow_up_task(
        "cas-f013",
        &delivery,
        &round,
        &issue,
        "/a/LEDGER.md",
        Some(&epic),
    );
    assert_eq!(
        inherited.deliverables.work_target.unwrap().target_branch,
        "epic/live"
    );
    // A distinct explicit repository/branch remains authoritative.
    for target in [
        cas_types::WorkTarget {
            repo_selector: "project:cas-src".into(),
            target_branch: "release/custom".into(),
        },
        cas_types::WorkTarget {
            repo_selector: "project:other".into(),
            target_branch: "main".into(),
        },
    ] {
        delivery.deliverables.work_target = Some(target.clone());
        let follow_up = follow_up_task(
            "cas-f014",
            &delivery,
            &round,
            &issue,
            "/a/LEDGER.md",
            Some(&epic),
        );
        assert_eq!(follow_up.deliverables.work_target, Some(target));
        assert!(follow_up.assignee.is_none());
    }
    store.remove_dependency(&delivery.id, &epic.id).unwrap();
    assert!(
        store
            .get_parent_epic(&delivery.id)
            .unwrap()
            .unwrap()
            .is_terminal()
    );
    assert!(
        follow_up_epic(store.as_ref(), &delivery.id)
            .unwrap()
            .is_none()
    );
    store.remove_dependency(&delivery.id, "cas-c10d").unwrap();
    assert!(
        follow_up_epic(store.as_ref(), &delivery.id)
            .unwrap()
            .is_none()
    );
}

#[test]
fn follow_up_task_names_the_defect_the_delivery_and_the_evidence() {
    let delivery = task();
    let round = pass("aaaa1111", cas_types::QaPassState::Passed);
    let issue = PreExistingIssue {
        severity: "normal".to_string(),
        problem: "Footer links fail contrast at 3.1:1. The base build too.".to_string(),
        suggestion: "use --ink-mid".to_string(),
        evidence: "F02.png".to_string(),
        ..Default::default()
    };
    assert_eq!(
        follow_up_title(&delivery, &issue),
        "Pre-existing: Footer links fail contrast at 3.1:1 (found in QA of cas-ui1)"
    );
    let body = follow_up_description(&delivery, &round, &issue, "/a/LEDGER.md");
    for pinned in [
        "Independent QA round 1 of cas-ui1 (Reply composer) @aaaa1111",
        "base build as well",
        "- Severity: normal",
        "- Suggested fix: use --ink-mid",
        "- Evidence: F02.png",
        "- Ledger: /a/LEDGER.md",
    ] {
        assert!(body.contains(pinned), "missing {pinned:?} in:\n{body}");
    }
    let long = PreExistingIssue {
        problem: "x".repeat(200),
        ..issue.clone()
    };
    assert!(follow_up_title(&delivery, &long).contains(&format!("{}...", "x".repeat(77))));
    let blank = PreExistingIssue {
        problem: String::new(),
        ..issue
    };

    let theoretical = follow_up_task("cas-theory", &delivery, &round, &blank, "/a/LEDGER.md", None);
    assert_eq!(theoretical.priority.0, 4, "code-read findings start in the backlog");
}
