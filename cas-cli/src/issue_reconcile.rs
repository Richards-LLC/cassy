//! Reconcile tasks with the GitHub issues they fix (cas-dd56).
//!
//! On 2026-10-14, 12 issues (#1158–#1171) were still open although their fix
//! tasks had closed and shipped in v3.50.0 and v3.51.0. Tasks cited issues
//! only in prose, PRs carried no `Fixes #N`, and nothing compared shipped
//! tasks with open issues. This module gives three surfaces the comparison:
//!
//! - **Task create:** only an explicit `external_ref` or a closing reference
//!   (`Fixes #N` / `Closes #N`) records an issue as `external_ref`. Other
//!   citations get a hint to set it ([`external_ref_hint`]).
//! - **Epic close:** the receipt warns about issues its children reference
//!   that are still open ([`epic_open_issue_warning`]).
//! - **`cas doctor`:** a row lists issues that are still open although every
//!   task referencing them is closed and its delivery is in a release tag
//!   ([`shipped_open_issues`]).
//!
//! The issue *state* comes from `gh`, bounded and offline-tolerant: a failed
//! or slow `gh` is reported as "could not check", never as an empty list.
//! The release adapter closes complete issues after task reconciliation with
//! [`reconcile_release_issues`]; partials and transport failures stay explicit.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::sync::LazyLock;
use std::time::Duration;

use cas_types::{Task, TaskStatus};

use crate::bounded_process::{Deadline, run_command};
use crate::github_issue_attach::{GH_BIN_ENV, IssueRef, parse_issue_refs, task_brief_text};
use regex::Regex;

/// Total time one reconciliation may spend in `gh`.
pub const GH_BUDGET: Duration = Duration::from_secs(6);
/// Longest one `gh issue close` attempt may run.
const GH_CLOSE_CAP: Duration = Duration::from_secs(30);
/// Closes in flight at once; `gh` has no batch close.
const GH_CLOSE_WORKERS: usize = 4;
/// Attempts per issue, with a pause that grows by this step between them.
const GH_CLOSE_ATTEMPTS: u32 = 3;
const GH_CLOSE_BACKOFF: Duration = Duration::from_secs(2);

/// Fixture override for the close cap and backoff, in milliseconds.
fn env_millis(name: &str) -> Option<Duration> {
    std::env::var(name).ok()?.trim().parse().ok().map(Duration::from_millis)
}

/// Most repositories one reconciliation lists.
const MAX_REPOS: usize = 3;

/// `owner/repo` in lower case, the key issue states are grouped by.
fn repo_key(owner: &str, repo: &str) -> String {
    format!(
        "{}/{}",
        owner.to_ascii_lowercase(),
        repo.to_ascii_lowercase()
    )
}

fn issue_url(issue: &IssueRef) -> String {
    format!(
        "https://github.com/{}/{}/issues/{}",
        issue.owner, issue.repo, issue.number
    )
}

/// The open issue numbers of GitHub repositories. Production asks `gh`;
/// tests inject a fake.
pub trait IssueStates {
    /// Open issue numbers of `owner/repo`, or why they could not be read.
    fn open_issues(&self, repo: &str) -> Result<HashSet<u64>, String>;
}

/// `gh issue list` with the caller's credentials, under one deadline.
pub struct GhIssueStates {
    binary: PathBuf,
    deadline: Deadline,
}

impl GhIssueStates {
    pub fn new(budget: Duration) -> Self {
        let binary = std::env::var_os(GH_BIN_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("gh"));
        Self {
            binary,
            deadline: Deadline::after(budget),
        }
    }

    /// Close one issue. Each attempt gets its own deadline: sharing the list
    /// call's deadline let one slow `gh` time out every later close (v4.22:
    /// 22 of 22, v4.21: 5 of 6). A failed or hung attempt is retried with a
    /// growing pause, and the last error names the issue for the report.
    fn close_completed(&self, issue: &IssueRef, comment: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
        let repo = repo_key(&issue.owner, &issue.repo);
        let cap = env_millis("CAS_GH_CLOSE_CAP_MS").unwrap_or(GH_CLOSE_CAP);
        let backoff = env_millis("CAS_GH_CLOSE_BACKOFF_MS").unwrap_or(GH_CLOSE_BACKOFF);
        let mut last = String::new();
        for attempt in 0..GH_CLOSE_ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(backoff * attempt);
            }
            let mut command = Command::new(&self.binary);
            command.args(["issue", "close", &issue.number.to_string(), "--repo", &repo,
                "--reason", "completed", "--comment", comment]).env("GH_PROMPT_DISABLED", "1");
            last = match run_command(&mut command, Deadline::after(cap), cap) {
                Ok(output) if output.status.success() => return Ok(chrono::Utc::now()),
                Ok(output) => format!("gh issue close {} failed: {}", issue.display(),
                    String::from_utf8_lossy(&output.stderr).lines().next().unwrap_or("").trim()),
                Err(error) => format!("gh issue close {} did not complete: {error:?}", issue.display()),
            };
        }
        Err(format!("{last} (after {GH_CLOSE_ATTEMPTS} attempts)"))
    }
}

impl IssueStates for GhIssueStates {
    fn open_issues(&self, repo: &str) -> Result<HashSet<u64>, String> {
        let mut command = Command::new(&self.binary);
        command
            .args([
                "issue", "list", "--repo", repo, "--state", "open", "--limit", "1000", "--json",
                "number",
            ])
            .env("GH_PROMPT_DISABLED", "1");
        let output = run_command(&mut command, self.deadline, GH_BUDGET)
            .map_err(|error| format!("gh issue list --repo {repo} did not complete: {error:?}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "gh issue list --repo {repo} failed: {}",
                stderr.lines().next().unwrap_or("").trim()
            ));
        }
        let rows: Vec<serde_json::Value> =
            serde_json::from_slice(&output.stdout).map_err(|error| {
                format!("gh issue list --repo {repo} returned unreadable JSON: {error}")
            })?;
        Ok(rows
            .iter()
            .filter_map(|row| row.get("number").and_then(serde_json::Value::as_u64))
            .collect())
    }
}

/// Issues `task` references: its `external_ref` and its brief text.
pub fn task_issue_refs(task: &Task, default_repo: Option<&str>) -> Vec<IssueRef> {
    parse_issue_refs(&task_brief_text(task), default_repo)
}

/// What task create does about a task's cited issues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalRefHint {
    /// The brief binds exactly one issue: record it as `external_ref`.
    Set {
        url: String,
        issue: String,
        binding: IssueBinding,
    },
    /// Issues are cited, but none has one explicit closing binding: suggest setting it.
    Suggest {
        issues: Vec<String>,
    },
    None,
}

/// Why a brief binds an issue to its task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueBinding {
    /// The title names the issue as the task's intake; the brief may only investigate it.
    Title,
    /// The brief says `Fixes #N` or `Closes #N`.
    ClosingKeyword,
}

/// The `external_ref` a new task should carry. Ownership comes from an
/// explicit external ref, an issue-owning title boundary, or `Fixes`/`Closes`.
/// Other title and description citations are context and only produce a hint.
pub fn external_ref_hint(
    title: &str,
    description: &str,
    external_ref: Option<&str>,
    default_repo: Option<&str>,
) -> ExternalRefHint {
    if external_ref.is_some_and(|value| !value.trim().is_empty()) {
        return ExternalRefHint::None;
    }
    let mut cited = parse_issue_refs(title, default_repo);
    for issue in parse_issue_refs(description, default_repo) {
        if !cited.contains(&issue) {
            cited.push(issue);
        }
    }

    let title_refs = title_binding_refs(title, default_repo);
    let mut keyword_refs = closing_issue_refs(title, default_repo);
    for issue in closing_issue_refs(description, default_repo) {
        if !keyword_refs.contains(&issue) {
            keyword_refs.push(issue);
        }
    }
    let mut closing_refs = title_refs;
    for issue in &keyword_refs {
        if !closing_refs.contains(issue) {
            closing_refs.push(issue.clone());
        }
    }
    if let [issue] = closing_refs.as_slice() {
        return ExternalRefHint::Set {
            url: issue_url(issue),
            issue: issue.display(),
            binding: if keyword_refs.contains(issue) {
                IssueBinding::ClosingKeyword
            } else {
                IssueBinding::Title
            },
        };
    }
    for issue in closing_refs {
        if !cited.contains(&issue) {
            cited.push(issue);
        }
    }
    if cited.is_empty() {
        ExternalRefHint::None
    } else {
        ExternalRefHint::Suggest {
            issues: cited.iter().map(IssueRef::display).collect(),
        }
    }
}

static CLOSING_ISSUE_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:fixes|closes)\s+(?:GH\s*)?#([0-9]+)\b")
        .expect("valid explicit GitHub issue closing reference regex")
});

static ISSUE_TITLE_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)/([A-Za-z0-9._-]+))?#([0-9]+):")
        .expect("valid issue title prefix regex")
});
static ISSUE_TITLE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\(GH\s*#([0-9]+)\)\s*$")
        .expect("valid issue title suffix regex")
});

/// Issue references at the title boundary that represent intake ownership.
/// Ordinary mentions elsewhere in a brief remain citations only.
fn title_binding_refs(title: &str, default_repo: Option<&str>) -> Vec<IssueRef> {
    let default = default_repo.and_then(|repo| {
        let (owner, name) = repo.trim().split_once('/')?;
        (!owner.is_empty() && !name.is_empty()).then(|| (owner.to_string(), name.to_string()))
    });
    let mut refs = Vec::new();
    let mut add = |owner: String, repo: String, number: &str| {
        if let Ok(number) = number.parse::<u64>()
            && number > 0
        {
            let issue = IssueRef { owner, repo, number };
            if !refs.contains(&issue) {
                refs.push(issue);
            }
        }
    };
    if let Some(captures) = ISSUE_TITLE_PREFIX.captures(title) {
        if let Some(owner) = captures.get(1) {
            add(owner.as_str().to_string(), captures[2].to_string(), &captures[3]);
        } else if let Some((owner, repo)) = &default {
            add(owner.clone(), repo.clone(), &captures[3]);
        }
    }
    if let Some(captures) = ISSUE_TITLE_SUFFIX.captures(title)
        && let Some((owner, repo)) = &default
    {
        add(owner.clone(), repo.clone(), &captures[1]);
    }
    drop(add);
    refs
}

/// Issue references explicitly attached to a supported closing keyword.
/// Bare `#N` is accepted here because the keyword makes its issue meaning
/// unambiguous; elsewhere callers still need an explicit issue reference.
fn closing_issue_refs(text: &str, default_repo: Option<&str>) -> Vec<IssueRef> {
    let Some((owner, repo)) = default_repo
        .map(str::trim)
        .and_then(|repo| repo.split_once('/'))
        .filter(|(owner, repo)| !owner.is_empty() && !repo.is_empty())
    else {
        return Vec::new();
    };
    CLOSING_ISSUE_REF
        .captures_iter(text)
        .filter_map(|captures| captures[1].parse::<u64>().ok())
        .filter(|number| *number > 0)
        .map(|number| IssueRef {
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        })
        .fold(Vec::new(), |mut issues, issue| {
            if !issues.contains(&issue) {
                issues.push(issue);
            }
            issues
        })
}

/// The receipt line for an [`ExternalRefHint`], empty for none.
pub fn external_ref_hint_note(hint: &ExternalRefHint) -> String {
    match hint {
        ExternalRefHint::Set { url, issue, binding: IssueBinding::ClosingKeyword } => format!(
            "\n\n🔗 external_ref set to {url}: the brief explicitly marks {issue} as fixed. Release and doctor \
             issue checks use it to tell when the issue has shipped."
        ),
        ExternalRefHint::Set { url, issue, binding: IssueBinding::Title } => format!(
            "\n\n🔗 external_ref set to {url}: the title names {issue} as this task's issue; the brief does not \
             say it is fixed. Release and doctor issue checks use it to tell when the issue has shipped."
        ),
        ExternalRefHint::Suggest { issues } => format!(
            "\n\n🔗 This task cites {} but has no external_ref. If it fixes one of them, set \
             `external_ref=<issue URL>` so release and doctor issue checks can find it.",
            issues.join(", ")
        ),
        ExternalRefHint::None => String::new(),
    }
}

/// Open state of every issue in `issues`, grouped by repository. A
/// repository whose state could not be read maps to its error.
fn open_states(
    issues: &[IssueRef],
    states: &dyn IssueStates,
    default_repo: Option<&str>,
) -> BTreeMap<String, Result<HashSet<u64>, String>> {
    let repos: BTreeSet<String> = issues
        .iter()
        .map(|issue| repo_key(&issue.owner, &issue.repo))
        .collect();
    let mut repos: Vec<_> = repos.into_iter().collect();
    let default_repo = default_repo.map(|repo| repo.trim().to_ascii_lowercase());
    // Spend the bounded budget on this project's issues before foreign refs.
    // Stable sorting preserves alphabetical order for the remaining repos.
    repos.sort_by_key(|repo| Some(repo.as_str()) != default_repo.as_deref());
    repos
        .into_iter()
        .take(MAX_REPOS)
        .map(|repo| {
            let open = states.open_issues(&repo);
            (repo, open)
        })
        .collect()
}

/// cas-dd56 item 3: the epic-close receipt warning about issues the epic's
/// children reference that are still open, or `None` when there are none.
pub fn epic_open_issue_warning(
    children: &[Task],
    default_repo: Option<&str>,
    states: &dyn IssueStates,
) -> Option<String> {
    let mut referenced: Vec<(IssueRef, Vec<String>)> = Vec::new();
    for child in children {
        for issue in task_issue_refs(child, default_repo) {
            match referenced.iter_mut().find(|(seen, _)| *seen == issue) {
                Some((_, tasks)) => tasks.push(child.id.clone()),
                None => referenced.push((issue, vec![child.id.clone()])),
            }
        }
    }
    if referenced.is_empty() {
        return None;
    }
    let issues: Vec<IssueRef> = referenced.iter().map(|(issue, _)| issue.clone()).collect();
    let states = open_states(&issues, states, default_repo);
    let mut open = Vec::new();
    let mut unchecked = Vec::new();
    for (issue, tasks) in &referenced {
        match states.get(&repo_key(&issue.owner, &issue.repo)) {
            Some(Ok(numbers)) if numbers.contains(&issue.number) => {
                open.push(format!("{} ({})", issue.display(), tasks.join(", ")));
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => unchecked.push(format!("{} ({error})", issue.display())),
            None => unchecked.push(format!("{} (repository limit reached)", issue.display())),
        }
    }
    if open.is_empty() && unchecked.is_empty() {
        return None;
    }
    let mut warning = String::new();
    if !open.is_empty() {
        warning.push_str(&format!(
            "\n\n⚠️ {} issue(s) this epic's children reference are still open:\n  - {}\n\
             Close each one whose fix has shipped, with the release version (`gh issue close \
             <N> --comment ...`), or keep it open if work remains.",
            open.len(),
            open.join("\n  - ")
        ));
    }
    if !unchecked.is_empty() {
        warning.push_str(&format!(
            "\n\nCould not check whether {} referenced issue(s) are still open:\n  - {}",
            unchecked.len(),
            unchecked.join("\n  - ")
        ));
    }
    Some(warning)
}

/// An open issue whose every referencing task has shipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShippedOpenIssue {
    pub issue: String,
    /// `(task id, release tag containing its delivery)`.
    pub tasks: Vec<(String, String)>,
}

/// Successful shipped-issue findings, plus references that could not be checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShippedIssueReport {
    pub shipped: Vec<ShippedOpenIssue>,
    pub unchecked: Vec<String>,
}

/// The delivery commits recorded on `task`, most specific first.
pub(crate) fn delivery_commits(task: &Task) -> Vec<&str> {
    let deliverables = &task.deliverables;
    [
        deliverables.delivery_pr_merge_commit.as_deref(),
        deliverables.merge_commit.as_deref(),
        deliverables.factory_branch_anchor.as_deref(),
        deliverables.commit_hash.as_deref(),
        deliverables
            .integration_batch
            .as_ref()
            .map(|batch| batch.tip.as_str()),
    ]
    .into_iter()
    .flatten()
    .filter(|sha| !sha.trim().is_empty())
    .collect()
}

/// The earliest `v*` release tag in `repo_root` that contains `commit`.
pub fn release_tag_containing(repo_root: &Path, commit: &str) -> Option<String> {
    if commit.starts_with('-') || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let output = Command::new("git")
        .args([
            "tag",
            "--contains",
            commit,
            "--list",
            "v*",
            "--sort=v:refname",
        ])
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|tag| !tag.is_empty())
        .map(str::to_string)
}

/// cas-dd56 item 4: open issues whose every referencing task is closed with
/// a delivery that a release tag contains. A task with no recorded delivery
/// commit, or one no tag contains, keeps its issue out of the list.
/// Failed repositories are listed alongside successful results; only a check
/// with no successful repository lookup returns an error.
pub fn shipped_open_issues(
    tasks: &[Task],
    default_repo: Option<&str>,
    states: &dyn IssueStates,
    tag_containing: &dyn Fn(&str) -> Option<String>,
) -> Result<ShippedIssueReport, String> {
    let mut referenced: Vec<(IssueRef, Vec<&Task>)> = Vec::new();
    for task in tasks {
        if task.status == TaskStatus::Cancelled {
            continue;
        }
        for issue in task_issue_refs(task, default_repo) {
            match referenced.iter_mut().find(|(seen, _)| *seen == issue) {
                Some((_, linked)) => linked.push(task),
                None => referenced.push((issue, vec![task])),
            }
        }
    }
    let issues: Vec<IssueRef> = referenced.iter().map(|(issue, _)| issue.clone()).collect();
    let states = open_states(&issues, states, default_repo);
    let mut by_repo: BTreeMap<String, Vec<&IssueRef>> = BTreeMap::new();
    for issue in &issues {
        by_repo
            .entry(repo_key(&issue.owner, &issue.repo))
            .or_default()
            .push(issue);
    }
    let mut unchecked = Vec::new();
    let (mut omitted_repos, mut omitted_refs) = (0, 0);
    let mut by_repo: Vec<_> = by_repo.into_iter().collect();
    let default_key = default_repo.map(|repo| repo.trim().to_ascii_lowercase());
    by_repo.sort_by_key(|(repo, _)| Some(repo.as_str()) != default_key.as_deref());
    for (repo, refs) in by_repo {
        let error = match states.get(&repo) {
            Some(Ok(_)) => continue,
            Some(Err(error)) => error.as_str(),
            None => "repository limit reached",
        };
        // One representative ref per repository, under the same row bound as
        // lookups. Keep omitted counts rather than dumping every task citation.
        if unchecked.len() == MAX_REPOS {
            omitted_repos += 1;
            omitted_refs += refs.len();
            continue;
        }
        let more = if refs.len() > 1 {
            format!(" (+{} more)", refs.len() - 1)
        } else {
            String::new()
        };
        unchecked.push(format!("{}{more} ({error})", refs[0].display()));
    }
    if omitted_repos > 0 {
        let repo_label = if omitted_repos == 1 {
            "repository"
        } else {
            "repositories"
        };
        let ref_label = if omitted_refs == 1 {
            "reference"
        } else {
            "references"
        };
        unchecked.push(format!(
            "{omitted_repos} more unchecked {repo_label} ({omitted_refs} {ref_label})"
        ));
    }
    if !unchecked.is_empty() && !states.values().any(Result::is_ok) {
        return Err(unchecked.join("; "));
    }
    let mut shipped = Vec::new();
    for (issue, linked) in referenced {
        let open = states
            .get(&repo_key(&issue.owner, &issue.repo))
            .and_then(|state| state.as_ref().ok())
            .is_some_and(|numbers| numbers.contains(&issue.number));
        if !open {
            continue;
        }
        let releases: Option<Vec<(String, String)>> = linked
            .iter()
            .map(|task| {
                (task.status == TaskStatus::Closed)
                    .then(|| delivery_commits(task).into_iter().find_map(tag_containing))
                    .flatten()
                    .map(|tag| (task.id.clone(), tag))
            })
            .collect();
        if let Some(tasks) = releases {
            shipped.push(ShippedOpenIssue {
                issue: issue.display(),
                tasks,
            });
        }
    }
    Ok(ShippedIssueReport { shipped, unchecked })
}

/// Result included in a release receipt; a GitHub failure never hides a task close.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct IssueOutcome {
    pub issue: String,
    pub action: IssueAction,
    pub comment_or_error: String,
    pub task_ids: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IssueAction {
    Closed,
    Partial,
    Failed,
    Skipped,
}

pub(crate) struct Application;

pub(crate) trait IssueReconcileHooks {
    type DeliveryClose;

    fn blocks_issue_close(&self, close: &Self::DeliveryClose) -> bool;
}

type DeliveryClose = <Application as IssueReconcileHooks>::DeliveryClose;

/// Called after release task closes. Re-read status and membership before any
/// GitHub write; close results alone never prove shipping or current task state.
pub(crate) fn reconcile_release_issues(
    root: &Path,
    repo: &Path,
    inventory: &crate::qa_batch::ReleaseInventory,
    close_results: &BTreeMap<String, DeliveryClose>,
) -> Vec<IssueOutcome> {
    let failed = |error: String| vec![IssueOutcome {
        issue: inventory.scope.repository.clone(), action: IssueAction::Failed,
        comment_or_error: error,
        task_ids: inventory.deliveries.iter().map(|d| d.task_id.clone()).collect(),
    }];
    let (tasks, purged) = match release_issue_tasks(root) {
        Ok(read) => read,
        Err(error) => return failed(error),
    };
    // GH #1792: a purged task's quarantine marker outlives it. Only a delivery
    // of this release that is gone matters, and it fails on its own.
    let missing: Vec<String> = inventory.deliveries.iter()
        .map(|d| d.task_id.clone()).filter(|id| purged.contains(id)).collect();
    let mut outcomes: Vec<IssueOutcome> = (!missing.is_empty()).then(|| IssueOutcome {
        issue: inventory.scope.repository.clone(), action: IssueAction::Failed,
        comment_or_error: format!("Delivered task rows are gone, so their issues cannot be read: {}", missing.join(", ")),
        task_ids: missing,
    }).into_iter().collect();
    outcomes.extend(reconcile_issues(root, repo, inventory, close_results, &tasks));
    outcomes
}

fn reconcile_issues(
    root: &Path,
    repo: &Path,
    inventory: &crate::qa_batch::ReleaseInventory,
    close_results: &BTreeMap<String, DeliveryClose>,
    tasks: &BTreeMap<String, Task>,
) -> Vec<IssueOutcome> {
    let default_repo = Some(inventory.scope.repository.as_str());
    let mut issues = BTreeMap::new();
    for delivery in &inventory.deliveries {
        if let Some(task) = tasks.get(&delivery.task_id) {
            for issue in task_issue_refs(task, default_repo) {
                issues.entry(issue_key(&issue)).or_insert(issue);
            }
        }
    }
    if issues.is_empty() {
        return Vec::new();
    }
    // GH #1830: a reference is context, not ownership. Only the configured
    // project and component repositories may receive a GitHub write.
    let owned = match crate::config::Config::load(root) {
        Ok(config) => owned_issue_repos(&config.issue_repo_registry()),
        Err(error) => return issues.into_values().map(|issue| IssueOutcome {
            issue: issue.display(), action: IssueAction::Failed,
            comment_or_error: format!("Issue repositories could not be read from config: {error}"),
            task_ids: tasks.values().filter(|t| references_issue(t, &issue, default_repo)).map(|t| t.id.clone()).collect(),
        }).collect(),
    };
    let (issues, foreign): (BTreeMap<_, _>, BTreeMap<_, _>) =
        issues.into_iter().partition(|((repo, _), _)| owned.contains(repo));
    let mut outcomes: Vec<IssueOutcome> = foreign.into_values().map(|issue| IssueOutcome {
        issue: issue.display(), action: IssueAction::Skipped,
        comment_or_error: "Not in a configured issue repository (issues.repo or issues.components); left untouched.".into(),
        task_ids: tasks.values().filter(|t| references_issue(t, &issue, default_repo)).map(|t| t.id.clone()).collect(),
    }).collect();
    if issues.is_empty() {
        return outcomes;
    }
    outcomes.extend(reconcile_owned_issues(root, repo, inventory, close_results, tasks, issues));
    outcomes
}

/// Lower-case `owner/repo` keys of the project's configured issue destinations.
fn owned_issue_repos(registry: &crate::config::IssueRepoRegistry) -> BTreeSet<String> {
    registry.project.iter().chain([&registry.cassy, &registry.violet, &registry.cloud])
        .filter_map(|repo| repo.trim().split_once('/'))
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty())
        .map(|(owner, name)| repo_key(owner, name))
        .collect()
}

fn reconcile_owned_issues(
    root: &Path,
    repo: &Path,
    inventory: &crate::qa_batch::ReleaseInventory,
    close_results: &BTreeMap<String, DeliveryClose>,
    tasks: &BTreeMap<String, Task>,
    issues: BTreeMap<(String, u64), IssueRef>,
) -> Vec<IssueOutcome> {
    let default_repo = Some(inventory.scope.repository.as_str());
    // Terminal fixes from older releases may be outside the incoming scope;
    // include every referencing task before asking the same resolver again.
    let mut scope = inventory.scope.clone();
    for task in tasks.values().filter(|t| t.status != TaskStatus::Cancelled) {
        if task_issue_refs(task, default_repo).iter().any(|i| issues.contains_key(&issue_key(i))) {
            scope.included_task_ids.push(task.id.clone());
        }
    }
    scope.included_task_ids.sort();
    scope.included_task_ids.dedup();
    let refreshed = match crate::qa_batch::resolve_release_inventory(root, repo, &scope) {
        Ok(inventory) => inventory,
        Err(error) => return issues.into_values().map(|issue| IssueOutcome {
            issue: issue.display(), action: IssueAction::Failed, comment_or_error: error.clone(),
            task_ids: tasks.values().filter(|t| references_issue(t, &issue, default_repo)).map(|t| t.id.clone()).collect(),
        }).collect(),
    };
    let shipped: BTreeSet<_> = refreshed.deliveries.iter().map(|d| d.task_id.as_str()).collect();
    let quarantined: BTreeSet<_> = refreshed.exceptions.iter()
        .filter(|e| e.code == crate::qa_batch::ReleaseInventoryCode::Quarantined)
        .map(|e| e.task_id.as_str()).collect();
    let gh = GhIssueStates::new(GH_BUDGET);
    let states = open_states(&issues.values().cloned().collect::<Vec<_>>(), &gh, default_repo);
    // Every ownership and task-state check runs per issue, in order, before any
    // GitHub write. The closes that pass them are then issued by a small fixed
    // pool, each under its own deadline (cas-f162).
    let mut ready: Vec<(usize, IssueRef, String)> = Vec::new();
    let mut outcomes: Vec<IssueOutcome> = issues.into_values().enumerate().map(|(index, issue)| {
        let linked: Vec<_> = tasks.values().filter(|t| references_issue(t, &issue, default_repo)).collect();
        let mut outcome = IssueOutcome {
            issue: issue.display(), action: IssueAction::Skipped, comment_or_error: String::new(),
            task_ids: linked.iter().map(|t| t.id.clone()).collect(),
        };
        match states.get(&repo_key(&issue.owner, &issue.repo)) {
            Some(Ok(open)) if !open.contains(&issue.number) => {
                outcome.comment_or_error = "GitHub issue is already closed.".into();
                return outcome;
            }
            Some(Ok(_)) => {},
            state => {
                outcome.action = IssueAction::Failed;
                outcome.comment_or_error = match state {
                    Some(Err(error)) => error.clone(),
                    _ => "repository limit reached".into(),
                };
                return outcome;
            }
        }
        let remaining: Vec<_> = linked.iter().filter(|t| {
            t.status != TaskStatus::Closed || !shipped.contains(t.id.as_str())
                || quarantined.contains(t.id.as_str())
                || close_results.get(&t.id)
                    .is_some_and(|close| Application.blocks_issue_close(close))
        }).map(|t| t.id.as_str()).collect();
        if !remaining.is_empty() {
            outcome.action = IssueAction::Partial;
            outcome.comment_or_error = format!("Tasks not both closed and shipped, or independently held: {}", remaining.join(", "));
            return outcome;
        }
        // GitHub reads may take seconds. A changed or newly linked task must
        // not inherit the old snapshot's permission to close this issue.
        let current = match release_issue_tasks(root) {
            Ok((tasks, _)) => tasks,
            Err(error) => {
                outcome.action = IssueAction::Failed;
                outcome.comment_or_error = error;
                return outcome;
            }
        };
        let versions = |tasks: &BTreeMap<String, Task>| tasks.values()
            .filter(|t| references_issue(t, &issue, default_repo))
            .map(|t| (t.id.clone(), t.updated_at)).collect::<BTreeMap<_, _>>();
        if versions(tasks) != versions(&current) {
            outcome.action = IssueAction::Partial;
            outcome.comment_or_error = "Referencing tasks changed during reconciliation; retry with a fresh inventory.".into();
            outcome.task_ids = versions(&current).into_keys().collect();
            return outcome;
        }
        outcome.comment_or_error = format!("Released in {} at commit {}.\n\nShipped tasks: {}.",
            scope.release_id, scope.final_release_sha, outcome.task_ids.join(", "));
        ready.push((index, issue, outcome.comment_or_error.clone()));
        outcome
    }).collect();
    let closed = close_in_pool(&gh, &ready);
    for ((index, _, _), result) in ready.iter().zip(closed) {
        match result {
            Ok(closed_at) => {
                outcomes[*index].action = IssueAction::Closed;
                crate::efficiency_facts::issue_closed(root, &outcomes[*index].issue, closed_at);
            }
            Err(error) => {
                outcomes[*index].action = IssueAction::Failed;
                outcomes[*index].comment_or_error = error;
            }
        }
    }
    outcomes
}

/// Close `ready` issues with at most [`GH_CLOSE_WORKERS`] calls in flight.
/// Results come back in input order, so a report never depends on which close
/// finished first.
fn close_in_pool(gh: &GhIssueStates, ready: &[(usize, IssueRef, String)]) -> Vec<Result<chrono::DateTime<chrono::Utc>, String>> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<chrono::DateTime<chrono::Utc>, String>>>> = Mutex::new(vec![None; ready.len()]);
    std::thread::scope(|scope| {
        for _ in 0..GH_CLOSE_WORKERS.min(ready.len()) {
            scope.spawn(|| loop {
                let slot = next.fetch_add(1, Ordering::SeqCst);
                let Some((_, issue, comment)) = ready.get(slot) else { break };
                let result = gh.close_completed(issue, comment);
                results.lock().expect("close results")[slot] = Some(result);
            });
        }
    });
    results.into_inner().expect("close results").into_iter()
        .map(|result| result.unwrap_or_else(|| Err("close was not attempted".into())))
        .collect()
}

fn issue_key(issue: &IssueRef) -> (String, u64) {
    (repo_key(&issue.owner, &issue.repo), issue.number)
}

fn references_issue(task: &Task, issue: &IssueRef, default_repo: Option<&str>) -> bool {
    task.status != TaskStatus::Cancelled
        && task_issue_refs(task, default_repo).iter().any(|i| issue_key(i) == issue_key(issue))
}

/// List suppression must never hide an unfinished part of a fix from closing.
/// Quarantine markers whose task row is gone come back separately: a purged
/// task links no issue, so it cannot fail the release on its own (GH #1792).
fn release_issue_tasks(root: &Path) -> Result<(BTreeMap<String, Task>, BTreeSet<String>), String> {
    let store = crate::store::open_task_store(root).map_err(|e| e.to_string())?;
    let mut tasks: BTreeMap<_, _> = store.list(None).map_err(|e| e.to_string())?
        .into_iter().map(|t| (t.id.clone(), t)).collect();
    let mut purged = BTreeSet::new();
    let queue = crate::cloud::SyncQueue::open_read_only(root).map_err(|e| e.to_string())?;
    for id in queue.quarantined_ids(crate::cloud::QUARANTINE_TASK).map_err(|e| e.to_string())? {
        match store.get(&id) {
            Ok(task) => { tasks.insert(id, task); }
            Err(cas_store::StoreError::TaskNotFound(_)) => { purged.insert(id); }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok((tasks, purged))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Open issues per repository; a repository missing from the map fails
    /// as if `gh` were offline.
    struct FakeStates {
        open: BTreeMap<String, HashSet<u64>>,
        calls: RefCell<Vec<String>>,
    }

    impl FakeStates {
        fn new(repo: &str, open: &[u64]) -> Self {
            Self {
                open: BTreeMap::from([(repo.to_string(), open.iter().copied().collect())]),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl IssueStates for FakeStates {
        fn open_issues(&self, repo: &str) -> Result<HashSet<u64>, String> {
            self.calls.borrow_mut().push(repo.to_string());
            self.open
                .get(repo)
                .cloned()
                .ok_or_else(|| "gh: could not resolve host github.com".to_string())
        }
    }

    const REPO: &str = "Richards-LLC/cassy";

    fn task(id: &str, status: TaskStatus, title: &str) -> Task {
        let mut task = Task::new(id.into(), title.into());
        task.status = status;
        task
    }

    #[test]
    fn only_explicit_fixing_references_set_external_ref() {
        assert_eq!(
            external_ref_hint("GH #1216: epic create ignores target", "", None, Some(REPO)),
            ExternalRefHint::Suggest {
                issues: vec!["Richards-LLC/cassy#1216".into()],
            }
        );
        assert_eq!(
            external_ref_hint(
                "Render scheduler",
                "Fixes GH #1210; see GH #1211.",
                None,
                Some(REPO)
            ),
            ExternalRefHint::Set {
                url: "https://github.com/Richards-LLC/cassy/issues/1210".into(),
                issue: "Richards-LLC/cassy#1210".into(),
                binding: IssueBinding::ClosingKeyword,
            }
        );
        assert_eq!(
            external_ref_hint("GH #1 and GH #2", "", None, Some(REPO)),
            ExternalRefHint::Suggest {
                issues: vec!["Richards-LLC/cassy#1".into(), "Richards-LLC/cassy#2".into()],
            },
            "two title issues are ambiguous"
        );
        assert_eq!(
            external_ref_hint("GH #5: x", "", Some("https://example/5"), Some(REPO)),
            ExternalRefHint::None,
            "an explicit external_ref wins"
        );
        assert_eq!(
            external_ref_hint("No issue", "none here", None, Some(REPO)),
            ExternalRefHint::None
        );
        assert!(external_ref_hint_note(&ExternalRefHint::None).is_empty());
    }

    #[test]
    fn issue_owning_title_boundaries_set_external_ref() {
        for (title, number) in [
            ("Richards-LLC/cassy#1216: epic create ignores target", 1216),
            ("#1217: epic create ignores target", 1217),
            ("Epic create ignores target (GH #1218)", 1218),
        ] {
            let expected = format!("https://github.com/Richards-LLC/cassy/issues/{number}");
            assert_eq!(
                external_ref_hint(title, "", None, Some(REPO)),
                ExternalRefHint::Set {
                    url: expected,
                    issue: format!("Richards-LLC/cassy#{number}"),
                    binding: IssueBinding::Title,
                },
                "{title}"
            );
        }
        let diagnosis = external_ref_hint(
            "Diagnose quiet-gated supervisor directives (GH #2582)",
            "Unresolved. Read-only diagnosis before any edit.",
            None,
            Some(REPO),
        );
        let fixing = external_ref_hint(
            "Diagnose quiet-gated supervisor directives (GH #2582)",
            "Fixes #2582.",
            None,
            Some(REPO),
        );
        assert!(matches!(
            (&diagnosis, &fixing),
            (
                ExternalRefHint::Set { binding: IssueBinding::Title, .. },
                ExternalRefHint::Set { binding: IssueBinding::ClosingKeyword, .. }
            )
        ));
        assert_ne!(external_ref_hint_note(&diagnosis), external_ref_hint_note(&fixing));
        assert!(matches!(
            external_ref_hint("Mention GH #1219 in the middle", "", None, Some(REPO)),
            ExternalRefHint::Suggest { .. }
        ));
    }

    #[test]
    fn task_issue_refs_resolves_task_gh_mentions_in_the_default_repo() {
        let task = task(
            "cas-8284",
            TaskStatus::Closed,
            "Fixed cas-397b/GH#188 and cas-cdb0/gh#195, cas-90541/GH#188; see cas-397b/actual#7",
        );
        let refs = task_issue_refs(&task, Some(REPO));
        assert_eq!(
            refs.iter().map(IssueRef::display).collect::<Vec<_>>(),
            [
                "Richards-LLC/cassy#188",
                "Richards-LLC/cassy#195",
                "cas-397b/actual#7"
            ]
        );
        assert_eq!(
            task_issue_refs(&task, None)
                .iter()
                .map(IssueRef::display)
                .collect::<Vec<_>>(),
            ["cas-397b/actual#7"],
            "unresolved task/GH shorthand must not invent a repository"
        );
    }

    #[test]
    fn epic_close_warns_about_open_referenced_issues_and_names_unchecked_ones() {
        let children = vec![
            task("cas-a", TaskStatus::Closed, "GH #1158: first"),
            task("cas-b", TaskStatus::Closed, "GH #1159: second"),
            task("cas-c", TaskStatus::Closed, "No issue"),
        ];
        let states = FakeStates::new("richards-llc/cassy", &[1158, 2000]);
        let warning = epic_open_issue_warning(&children, Some(REPO), &states).expect("one is open");

        assert!(
            warning.contains("Richards-LLC/cassy#1158 (cas-a)"),
            "{warning}"
        );
        assert!(!warning.contains("#1159"), "{warning}");
        assert_eq!(states.calls.borrow().len(), 1, "one gh call per repository");

        // Offline: say so, never claim the issues are closed.
        let offline = FakeStates::new("other/repo", &[]);
        let warning = epic_open_issue_warning(&children, Some(REPO), &offline).expect("unchecked");

        assert!(warning.contains("could not resolve host"), "{warning}");

        let quiet = vec![task("cas-c", TaskStatus::Closed, "No issue")];
        assert_eq!(epic_open_issue_warning(&quiet, Some(REPO), &states), None);
    }

    #[test]
    fn shipped_open_issues_require_every_referencing_task_shipped() {
        let mut shipped = task("cas-ship", TaskStatus::Closed, "GH #1158: shipped fix");
        shipped.deliverables.factory_branch_anchor = Some("aaa111".into());
        let mut shipped_too = task("cas-ship2", TaskStatus::Closed, "Follow-up");
        shipped_too.description = "Also for GH #1158.".into();
        shipped_too.deliverables.merge_commit = Some("bbb222".into());
        let mut unreleased = task(
            "cas-unrel",
            TaskStatus::Closed,
            "GH #1159: merged, not released",
        );
        unreleased.deliverables.factory_branch_anchor = Some("ccc333".into());
        let mut half = task("cas-half", TaskStatus::Closed, "GH #1160: part one");
        half.deliverables.factory_branch_anchor = Some("aaa111".into());
        let half_open = task("cas-half2", TaskStatus::InProgress, "GH #1160: part two");
        let no_commit = task(
            "cas-nocommit",
            TaskStatus::Closed,
            "GH #1161: closed, no commit",
        );
        let mut closed_issue = task("cas-closed", TaskStatus::Closed, "GH #1162: already closed");
        closed_issue.deliverables.factory_branch_anchor = Some("aaa111".into());
        let cancelled = task(
            "cas-cancel",
            TaskStatus::Cancelled,
            "GH #1158: abandoned try",
        );
        let tasks = vec![
            shipped,
            shipped_too,
            unreleased,
            half,
            half_open,
            no_commit,
            closed_issue,
            cancelled,
        ];

        let tags = |sha: &str| match sha {
            "aaa111" => Some("v3.50.0".to_string()),
            "bbb222" => Some("v3.51.0".to_string()),
            _ => None,
        };
        let states = FakeStates::new("richards-llc/cassy", &[1158, 1159, 1160, 1161]);
        let found = shipped_open_issues(&tasks, Some(REPO), &states, &tags).unwrap();
        assert!(found.unchecked.is_empty());
        assert_eq!(
            found.shipped,
            vec![ShippedOpenIssue {
                issue: "Richards-LLC/cassy#1158".into(),
                tasks: vec![
                    ("cas-ship".into(), "v3.50.0".into()),
                    ("cas-ship2".into(), "v3.51.0".into()),
                ],
            }],
            "#1159 is unreleased, #1160 has an open task, #1161 has no commit, #1162 is closed"
        );

        let offline = FakeStates::new("other/repo", &[]);
        let error = shipped_open_issues(&tasks, Some(REPO), &offline, &tags).unwrap_err();
    }

    /// GH #1792 (v4.14 closeout): one purged task's quarantine marker failed
    /// issue reconciliation for all 33 deliveries with "task not found".
    #[test]
    fn a_purged_quarantine_marker_fails_only_a_delivery_it_names() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let store = crate::store::open_task_store(&root).unwrap();
        store.add(&task("cas-ship", TaskStatus::Closed, "Shipped fix")).unwrap();
        store.add(&task("cas-quar", TaskStatus::InProgress, "GH #1792: quarantined part")).unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        for id in ["cas-quar", "cas-0019", "cas-gone"] {
            queue.quarantine_row(crate::cloud::QUARANTINE_TASK, id, "fixture").unwrap();
        }
        let (tasks, purged) = release_issue_tasks(&root).unwrap();
        assert!(tasks.contains_key("cas-quar"), "a present quarantined fix still links its issue");
        assert_eq!(purged.into_iter().collect::<Vec<_>>(), ["cas-0019", "cas-gone"]);

        let inventory = |deliveries: &[&str]| -> crate::qa_batch::ReleaseInventory {
            serde_json::from_value(serde_json::json!({
                "scope": {"project_id": "p", "repository": REPO, "release_id": "v9.99.0", "reviewed_sha": "a",
                          "final_release_sha": "a", "promotion_pr": null, "release_tag": "v9.99.0"},
                "deliveries": deliveries.iter().map(|id| serde_json::json!({"task_id": id, "generation": "1", "anchor": null,
                    "base_sha": null, "shipped_commit": "a", "membership": "ancestry", "proof_refs": []})).collect::<Vec<_>>(),
                "exceptions": [],
            })).unwrap()
        };
        let outcomes = reconcile_release_issues(&root, dir.path(), &inventory(&["cas-ship"]), &BTreeMap::new());
        assert!(outcomes.is_empty(), "an unrelated purged marker fails nothing: {outcomes:?}");
        let outcomes = reconcile_release_issues(&root, dir.path(), &inventory(&["cas-ship", "cas-gone"]), &BTreeMap::new());
        assert_eq!(outcomes.iter().map(|o| (&o.action, o.task_ids.clone())).collect::<Vec<_>>(),
            [(&IssueAction::Failed, vec!["cas-gone".to_string()])], "a gone delivery stays explicit, alone");
    }

    /// GH #1830 (v4.16 closeout): a task's contextual external_ref to a
    /// third-party issue reached `gh issue close actions/runner-images#15296`.
    #[test]
    fn release_closeout_writes_only_to_configured_issue_repositories() {
        use cas_types::{FactoryBranchStart, WorkTarget};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let repo = env.home().join("release");
        std::fs::create_dir_all(&repo).unwrap();
        let root = crate::store::init_cas_dir(&repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", &repo);
        std::fs::write(root.join("config.toml"),
            "[project]\ncanonical_id='issue-fixture'\n[issues]\nrepo='example/issue-fixture'\n").unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["remote", "add", "origin", "https://github.com/example/issue-fixture.git"]);
        std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-m", "release"]);
        let published = git(&["rev-parse", "HEAD"]);
        let log = env.home().join("gh.log");
        let gh = env.home().join("gh");
        // cas-f162: the first close of #7 hangs, as every close did on v4.22,
        // and #110 fails every attempt until the flag is lifted. The fake keeps
        // GitHub's state, so a second closeout pass sees what the first closed.
        let hung = env.home().join("close-7-hung");
        let broken = env.home().join("close-110-broken");
        let closed = env.home().join("closed-issues");
        std::fs::write(&broken, "").unwrap();
        let candidates: Vec<String> = [7, 9, 15296].into_iter().chain(101..=125).map(|n| n.to_string()).collect();
        let script = r#"#!/bin/sh
echo "$@" >> '@LOG@'
if [ "$2" = list ]; then
  out=""
  for n in @NUMBERS@; do grep -qx "$n" '@CLOSED@' 2>/dev/null || out="$out{\"number\":$n},"; done
  echo "[${out%,}]"
  exit 0
fi
if [ "$2" = close ]; then
  if [ "$3" = 7 ] && [ ! -e '@HUNG@' ]; then : > '@HUNG@'; sleep 30; fi
  if [ "$3" = 110 ] && [ -e '@BROKEN@' ]; then echo "HTTP 502" >&2; exit 1; fi
  echo "$3" >> '@CLOSED@'
fi
exit 0
"#
        .replace("@LOG@", &log.display().to_string())
        .replace("@CLOSED@", &closed.display().to_string())
        .replace("@HUNG@", &hung.display().to_string())
        .replace("@BROKEN@", &broken.display().to_string())
        .replace("@NUMBERS@", &candidates.join(" "));
        std::fs::write(&gh, script).unwrap();
        env.set("CAS_GH_CLOSE_CAP_MS", "300");
        env.set("CAS_GH_CLOSE_BACKOFF_MS", "0");
        std::fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        env.set(GH_BIN_ENV, &gh);

        let mut fix = task("cas-5eef", TaskStatus::Closed, "GH #7: release repair");
        fix.description = "Also routes Richards-LLC/violet_ps#9.".into();
        fix.external_ref = Some("https://github.com/actions/runner-images/issues/15296".into());
        fix.origin_project = Some("issue-fixture".into());
        fix.deliverables.factory_branch_anchor = Some(published.clone());
        fix.deliverables.factory_branch_start = Some(FactoryBranchStart {
            work_target: WorkTarget { repo_selector: "project:issue-fixture".into(), target_branch: "main".into() },
            branch: "factory/worker".into(), assignee: "worker".into(), base_sha: published.clone(),
        });
        let store = crate::store::open_task_store(&root).unwrap();
        store.add(&fix).unwrap();
        // One task cites at most five issues, so 25 more come from five tasks.
        let mut shipped = vec![fix.id.clone()];
        for (k, chunk) in (101..=125).collect::<Vec<u64>>().chunks(5).enumerate() {
            let mut bulk = task(&format!("cas-5ee{k}"), TaskStatus::Closed, &format!("GH #{}: bulk fix {k}", chunk[0]));
            bulk.description = format!("Also fixes {}.",
                chunk[1..].iter().map(|n| format!("example/issue-fixture#{n}")).collect::<Vec<_>>().join(", "));
            bulk.origin_project = fix.origin_project.clone();
            bulk.deliverables = fix.deliverables.clone();
            store.add(&bulk).unwrap();
            shipped.push(bulk.id.clone());
        }
        let scope = crate::qa_batch::ReleaseScope {
            project_id: "issue-fixture".into(), repository: "example/issue-fixture".into(),
            release_id: "v9.99.0".into(), reviewed_sha: published.clone(), final_release_sha: published,
            promotion_pr: None, release_tag: None, constituent_epic_ids: vec![],
            included_task_ids: shipped, no_code_members: BTreeMap::new(), proof_refs: vec![],
        };
        let inventory = crate::qa_batch::resolve_release_inventory(&root, &repo, &scope).unwrap();

        // Pass one: 28 referenced issues, one third-party. #110 exhausts its retries.
        let outcomes = reconcile_release_issues(&root, &repo, &inventory, &BTreeMap::new());
        let mut expected: BTreeMap<String, IssueAction> = BTreeMap::from([
            ("actions/runner-images#15296".into(), IssueAction::Skipped),
            ("Richards-LLC/violet_ps#9".into(), IssueAction::Closed),
            ("example/issue-fixture#7".into(), IssueAction::Closed),
        ]);
        expected.extend((101..=125).map(|n| (format!("example/issue-fixture#{n}"),
            if n == 110 { IssueAction::Failed } else { IssueAction::Closed })));
        let actions: BTreeMap<String, IssueAction> = outcomes.iter().map(|o| (o.issue.clone(), o.action.clone())).collect();
        assert_eq!(actions, expected, "{outcomes:?}");
        let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let observed_closures: i64 = db.query_row("SELECT count(DISTINCT json_extract(payload,'$.issue')) FROM efficiency_observations WHERE kind='issue_closed'", [], |r| r.get(0)).unwrap();
        assert_eq!(observed_closures, expected.values().filter(|a| **a == IssueAction::Closed).count() as i64);

        let pending: Vec<&IssueOutcome> = outcomes.iter().filter(|o| o.action == IssueAction::Failed).collect();
        assert_eq!(pending.len(), 1, "exactly the exhausted close is pending: {outcomes:?}");
        assert!(pending[0].comment_or_error.contains("example/issue-fixture#110"), "{}", pending[0].comment_or_error);
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(!calls.to_ascii_lowercase().contains("runner-images"), "{calls}");
        let attempts = |calls: &str, n: u32| calls.lines().filter(|line| line.starts_with(&format!("issue close {n} "))).count();
        assert_eq!(attempts(&calls, 7), 2, "the hung close is retried once and then succeeds: {calls}");
        assert_eq!(attempts(&calls, 110), 3, "a failing close is bounded at three attempts: {calls}");
        assert_eq!(attempts(&calls, 101), 1, "{calls}");

        // Pass two, after the fault is lifted: the pending issue closes, and
        // nothing already closed is touched again.
        std::fs::remove_file(&broken).unwrap();
        let outcomes = reconcile_release_issues(&root, &repo, &inventory, &BTreeMap::new());
        let actions: BTreeMap<String, IssueAction> = outcomes.iter().map(|o| (o.issue.clone(), o.action.clone())).collect();
        assert_eq!(actions.get("example/issue-fixture#110"), Some(&IssueAction::Closed), "{outcomes:?}");
        assert!(outcomes.iter().all(|o| o.action != IssueAction::Failed), "{outcomes:?}");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(attempts(&calls, 110), 4, "{calls}");
        assert_eq!(attempts(&calls, 101), 1, "closed issues are not closed again: {calls}");
        assert_eq!(attempts(&calls, 7), 2, "{calls}");
    }

    #[test]
    fn release_tag_containing_names_the_earliest_release() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "-q", "--allow-empty", "-m", "fix"]);
        let fix = git(&["rev-parse", "HEAD"]);
        git(&["tag", "v3.50.0"]);
        git(&["commit", "-q", "--allow-empty", "-m", "later"]);
        git(&["tag", "v3.51.0"]);
        git(&["commit", "-q", "--allow-empty", "-m", "unreleased"]);
        let unreleased = git(&["rev-parse", "HEAD"]);
        assert_eq!(
            release_tag_containing(dir.path(), &fix).as_deref(),
            Some("v3.50.0")
        );
        assert_eq!(release_tag_containing(dir.path(), &unreleased), None);
        assert_eq!(release_tag_containing(dir.path(), "--help"), None);
    }
}
