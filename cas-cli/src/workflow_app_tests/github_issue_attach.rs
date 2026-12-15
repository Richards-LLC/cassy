//! `github_issue_attach` through the `cas` application: rendering an issue
//! redacts credentials with the application's redactor.

use crate::github_issue_attach::*;
use cas_types::Task;

const GH_404_ERROR: &str = "gh api repos/o/r/issues/404 failed (exit status: 1): Not Found";

struct FakeSource;
impl IssueSource for FakeSource {
    fn fetch(&self, issue: &IssueRef) -> Result<String, String> {
        if issue.number == 404 {
            return Err(GH_404_ERROR.into());
        }
        let body = serde_json::json!({
            "title": "Workers cannot read issues",
            "body": "The worker could not run gh. token ghp_abcdef123456 leaked",
            "state": "open",
            "html_url": format!("https://github.com/{}/{}/issues/{}", issue.owner, issue.repo, issue.number),
            "user": {"login": "reporter"},
            "created_at": "2026-09-24T12:00:00Z",
        });
        let comments = vec![serde_json::json!({
            "body": "Real cause: Neon 64 MiB cap",
            "user": {"login": "operator"},
            "created_at": "2026-09-24T13:00:00Z",
        })];
        Ok(render_issue(issue, &body, &comments))
    }
}

fn task_citing(description: &str) -> Task {
    let mut task = Task::new("cas-ea9c".into(), "Attach cited issues (GH #1005)".into());
    task.description = description.to_string();
    task
}

#[test]
fn attach_writes_body_and_comments_and_states_failures() {
    let root = tempfile::tempdir().unwrap();
    let task = task_citing("Also blocked by GH #404.");
    let outcomes = attach_cited_issues_with(&FakeSource, root.path(), &task, Some("o/r"));
    assert_eq!(outcomes.len(), 2);
    let AttachOutcome::Attached { path, .. } = &outcomes[0] else {
        panic!("GH #1005 must attach: {outcomes:?}");
    };
    assert_eq!(path, &attachment_dir(root.path(), "cas-ea9c").join("o__r__1005.md"));
    let text = std::fs::read_to_string(path).unwrap();

    assert!(text.contains("The worker could not run gh."), "{text}");

    assert!(text.contains("Real cause: Neon 64 MiB cap"), "{text}");
    assert!(!text.contains("ghp_abcdef123456"), "credentials are redacted: {text}");

    let AttachOutcome::Unavailable { path, reason, .. } = &outcomes[1] else {
        panic!("GH #404 must be a stated failure: {outcomes:?}");
    };
    assert_eq!(reason, GH_404_ERROR);
    let stated = std::fs::read_to_string(path).unwrap();
    assert!(stated.contains(GH_404_ERROR), "{stated}");
}

#[test]
fn render_caps_a_runaway_thread() {
    let issue = IssueRef { owner: "o".into(), repo: "r".into(), number: 1 };
    let body = serde_json::json!({"title": "t", "body": "x".repeat(MAX_ATTACHMENT_BYTES * 2), "html_url": "https://github.com/o/r/issues/1"});
    let text = render_issue(&issue, &body, &[]);
    assert!(text.len() < MAX_ATTACHMENT_BYTES + 200);
    assert!(text.contains("[truncated at 256 KiB; read the rest at https://github.com/o/r/issues/1]"));
}
