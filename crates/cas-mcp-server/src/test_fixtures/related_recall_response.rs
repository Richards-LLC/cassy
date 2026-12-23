//! Fixtures shared by `mcp_tests::related_recall_response` and `cas-cli/src/mcp_app_tests/related_recall_response.rs`.

use crate::tools::types::TaskCreateRequest;
use rmcp::model::CallToolResult;
use tempfile::TempDir;

pub fn text(result: CallToolResult) -> String {
    result
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn epic_request(title: &str, description: &str) -> TaskCreateRequest {
    TaskCreateRequest {
        title: title.to_string(),
        description: Some(description.to_string()),
        priority: 2,
        task_type: "epic".to_string(),
        risk: Some("none".to_string()),
        door: None,
        review_dispatch_id: None,
        proof_targets: None,
        supervisor_override: None,
        reason: None,
        labels: None,
        notes: None,
        blocked_by: None,
        design: None,
        acceptance_criteria: None,
        external_ref: None,
        assignee: None,
        demo_statement: None,
        execution_note: None,
        epic: None,
        depth: None,
    }
}

pub fn child_request(title: &str, epic: String) -> TaskCreateRequest {
    TaskCreateRequest {
        title: title.to_string(),
        description: Some("A child planned under the test epic.".to_string()),
        priority: 2,
        task_type: "task".to_string(),
        risk: Some("none".to_string()),
        door: None,
        review_dispatch_id: None,
        proof_targets: None,
        supervisor_override: None,
        reason: None,
        labels: None,
        notes: None,
        blocked_by: None,
        design: None,
        acceptance_criteria: None,
        external_ref: None,
        assignee: None,
        demo_statement: None,
        execution_note: None,
        epic: Some(epic),
        depth: None,
    }
}

pub fn plain_task_request(title: &str) -> TaskCreateRequest {
    TaskCreateRequest {
        title: title.to_string(),
        description: None,
        priority: 2,
        task_type: "task".to_string(),
        risk: Some("none".to_string()),
        door: None,
        review_dispatch_id: None,
        proof_targets: None,
        supervisor_override: None,
        reason: None,
        labels: None,
        notes: None,
        blocked_by: None,
        design: None,
        acceptance_criteria: None,
        external_ref: None,
        assignee: None,
        demo_statement: None,
        execution_note: None,
        epic: None,
        depth: None,
    }
}

pub fn described_task_request(title: &str, description: &str) -> TaskCreateRequest {
    let mut request = plain_task_request(title);
    request.description = Some(description.to_string());
    request.task_type = "bug".to_string();
    request
}

/// A repo with a commit on `main` and a bare `origin`, for epic-lane
/// tests. Returns the temp dir (keep it alive) and the repo path.
pub fn epic_lane_repo() -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().expect("temp project");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let origin = temp.path().join("origin.git");
    epic_lane_git(&repo, &["init", "-q", "-b", "main"]);
    epic_lane_git(&repo, &["config", "user.email", "test@cas.test"]);
    epic_lane_git(&repo, &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.join("seed.txt"), "seed\n").expect("seed");
    epic_lane_git(&repo, &["add", "seed.txt"]);
    epic_lane_git(&repo, &["commit", "-q", "-m", "seed"]);
    epic_lane_git(
        temp.path(),
        &["init", "-q", "--bare", origin.to_str().expect("utf-8 origin")],
    );
    epic_lane_git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    epic_lane_git(&repo, &["push", "-q", "-u", "origin", "main"]);
    (temp, repo)
}

/// The project's `.cas` inside the repo, so an epic created without a
/// target finds the repository as its project root, with a project id.
pub fn epic_lane_cas_root(repo: &std::path::Path) -> std::path::PathBuf {
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");
    // The origin is a local bare repo, which has no normalizable URL, so
    // name the project for the WorkTarget selector.
    std::fs::write(
        cas_root.join("config.toml"),
        "[project]\ncanonical_id = \"github.com/example/epic-lane\"\n",
    )
    .expect("project config");
    cas_root
}

pub fn epic_lane_git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}
