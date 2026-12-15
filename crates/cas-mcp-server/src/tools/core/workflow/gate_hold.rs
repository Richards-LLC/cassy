//! GH #2833: with GitHub's cancel-in-progress concurrency, any push to a branch
//! cancels the gate run on its main-bound PR. Merges into such a branch queue
//! while that run (or a QA walk bound to its head) is in flight.
use std::path::Path;
use crate::bounded_process::Command;
use std::time::Duration;

use crate::bounded_process::{Deadline, run_command};

const LOOKUP: Duration = Duration::from_secs(10);

/// Machine reason on a queued merge; automatic merges and the daemon read it.
pub(crate) const GATE_HOLD_QUEUED: &str = "gate_hold_queued";

pub(crate) struct InFlight {
    pub pr: String,
    pub head: String,
    pub cause: &'static str,
}

/// The open PR from `target` into the default branch whose head has a gate
/// run or QA walk in flight. An unreadable forge never holds: an outage must
/// not stop every merge into a branch.
pub(crate) fn in_flight(cas_root: &Path, repo: &Path, target: &str) -> Option<InFlight> {
    let trunk = crate::worktree::GitOperations::new(repo.to_path_buf()).detect_default_branch();
    if target == trunk {
        return None;
    }
    let binary = crate::github_repo::gh_binary();
    let slug = crate::github_repo::resolve_origin(repo, &binary, LOOKUP).ok()?.canonical;
    let mut command = Command::new(&binary);
    command.current_dir(repo).env("GH_HOST", "github.com").args([
        "pr", "list", "--repo", &slug, "--head", target, "--base", &trunk, "--state", "open",
        "--json", "url,headRefOid",
    ]);
    let output = run_command(&mut command, Deadline::after(LOOKUP), LOOKUP).ok()?;
    if !output.status.success() {
        return None;
    }
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let [row] = rows.as_array()?.as_slice() else { return None };
    let pr = row["url"].as_str()?.to_string();
    let head = row["headRefOid"].as_str().filter(|head| head.len() == 40)?.to_string();
    let cause = if cas_store::qa_walk_open_on_head(cas_root, &head, chrono::Utc::now()).unwrap_or(false) {
        "QA walk"
    } else if super::delivery_tip_ci_conclusion(&head, repo) == "pending" {
        "gate run"
    } else {
        return None;
    };
    Some(InFlight { pr, head, cause })
}
