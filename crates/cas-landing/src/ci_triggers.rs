//! What a repository's GitHub Actions workflows run on a push or a delivery,
//! read from the files at a commit.

use std::path::Path;

use serde_yaml::Value;

/// Whether a GitHub Actions workflow at `tip` may run on a push to `branch`.
/// Only a readable workflow set that provably lacks a matching push trigger
/// answers false. An unreadable file, an empty set (an external CI app may
/// still post checks) or a filter this cannot evaluate counts as covered.
pub fn push_ci_may_cover(repo: &Path, tip: &str, branch: &str) -> bool {
    let Some(listing) = crate::git_evidence::git_text(repo, &["ls-tree", "--name-only", tip, ".github/workflows/"])
    else { return true; };
    let files: Vec<&str> = listing.lines().filter(|path| path.ends_with(".yml") || path.ends_with(".yaml")).collect();
    files.is_empty() || files.iter().any(|path| {
        crate::git_evidence::git_text(repo, &["show", &format!("{tip}:{path}")])
            .and_then(|text| serde_yaml::from_str::<Value>(&text).ok())
            .and_then(|workflow| workflow_push_covers(&workflow, branch))
            .unwrap_or(true)
    })
}

fn workflow_push_covers(workflow: &Value, branch: &str) -> Option<bool> {
    let on = workflow.get("on").or_else(|| workflow.as_mapping()?.get(Value::Bool(true)))?;
    match on {
        Value::String(event) => Some(event == "push"),
        Value::Sequence(events) => Some(events.iter().any(|event| event.as_str() == Some("push"))),
        Value::Mapping(events) => match events.get("push") {
            None => Some(false),
            Some(Value::Null) => Some(true),
            Some(Value::Mapping(filters)) => {
                let patterns = |key: &str| filters.get(key).map(|value| value.as_sequence()?
                    .iter().map(|pattern| pattern.as_str()).collect::<Option<Vec<_>>>());
                if let Some(patterns) = patterns("branches") {
                    // Ordered filters: a later `!pattern` excludes an earlier match.
                    let mut matched = false;
                    for pattern in patterns? {
                        match pattern.strip_prefix('!') {
                            Some(negated) => if branch_glob(negated, branch)? { matched = false },
                            None => if branch_glob(pattern, branch)? { matched = true },
                        }
                    }
                    Some(matched)
                } else if let Some(patterns) = patterns("branches-ignore") {
                    let mut ignored = false;
                    for pattern in patterns? { ignored |= branch_glob(pattern, branch)?; }
                    Some(!ignored)
                } else {
                    // Tag-only push filters never run for a branch push.
                    Some(!(filters.contains_key("tags") || filters.contains_key("tags-ignore")))
                }
            }
            Some(_) => None,
        },
        _ => None,
    }
}

/// GitHub's `*` and `**` branch globs; other operators are not evaluated.
fn branch_glob(pattern: &str, branch: &str) -> Option<bool> {
    if pattern.contains(['?', '+', '[', ']', '\\']) || pattern.contains("**/") { return None; }
    let regex = pattern.split("**").map(|part| part.split('*').map(regex::escape)
        .collect::<Vec<_>>().join("[^/]*")).collect::<Vec<_>>().join(".*");
    regex::Regex::new(&format!("^{regex}$")).ok().map(|regex| regex.is_match(branch))
}

/// The one repository whose deliveries need no CI, and its workflows. They
/// build and publish releases and validate no delivery.
const CASSY: &str = "Richards-LLC/cassy";
const PUBLICATION: [&str; 3] = ["install-path-proof.yml", "release-prebuild.yml", "release.yml"];

/// Where the first commit of a delivery stands.
#[derive(Clone, Copy)]
pub enum Landing<'a> {
    /// Not on the default branch.
    Ahead,
    /// On the default branch. `squash` is the landing commit GitHub's merged
    /// pull request names, when a squash landed it.
    Landed { squash: Option<&'a str> },
}

/// No CI can appear on `commits`, a delivery of Cassy itself from `branch`
/// bound for `target`: its tree holds only the publication workflows, GitHub
/// requires no check on the target or default branch, and it lists neither a
/// check run nor a commit status on any of the commits. Every other repository,
/// and any unread, unknown or contrary answer, is false.
pub fn runs_no_ci(repo: &Path, commits: &[&str], branch: &str, target: &str, default: &str, landing: Landing) -> bool {
    let Some(tip) = commits.first() else { return false };
    if matches!(landing, Landing::Ahead) && branch == default { return false; }
    let binary = crate::github_repo::gh_binary();
    let Ok(origin) = crate::github_repo::resolve_origin(repo, &binary, crate::branch_ci::BRANCH_CI_LOOKUP_TIMEOUT) else { return false };
    let unrequired = |name: &str| crate::required_checks::required_checks(&origin.canonical, name, repo, &binary)
        .is_ok_and(|checks| checks.is_empty());
    origin.canonical.eq_ignore_ascii_case(CASSY)
        && only_publishes(repo, tip, default, landing).is_some()
        && unrequired(default)
        && (target == default || unrequired(target))
        && commits.iter().all(|sha| crate::branch_ci::lists_no_ci(sha, repo, &origin.canonical, &binary))
}

/// Every workflow at `sha` is a known publication that starts on request, on a
/// release or on a push to `default` changing a listed file, and no such push
/// run is owed for a landed `sha`.
fn only_publishes(repo: &Path, sha: &str, default: &str, landing: Landing) -> Option<()> {
    let changed = match landing {
        Landing::Ahead => String::new(),
        Landing::Landed { squash } => {
            // A merge, or the squash GitHub recorded, is the whole push. Any
            // other commit may have landed with earlier ones this cannot see.
            if squash != Some(sha) {
                crate::git_evidence::git_text(repo, &["rev-parse", "--verify", "--quiet", &format!("{sha}^2")])?;
            }
            crate::git_evidence::git_text(repo, &["diff", "--name-only", "--no-renames", "-z", &format!("{sha}^1"), sha])?
        }
    };
    let listing = crate::git_evidence::git_text(repo, &["ls-tree", "--name-only", sha, ".github/workflows/"])?;
    let mut files = listing.lines().peekable();
    files.peek()?;
    for path in files {
        if !PUBLICATION.contains(&path.strip_prefix(".github/workflows/")?) { return None; }
        let text = crate::git_evidence::git_text(repo, &["show", &format!("{sha}:{path}")])?;
        let workflow = serde_yaml::from_str::<Value>(&text).ok()?;
        let Value::Mapping(events) = workflow.get("on")? else { return None };
        for (event, filters) in events {
            match event.as_str()? {
                "workflow_dispatch" | "workflow_call" | "release" => {}
                "push" => {
                    let literals = |key: &str| filters.get(key)?.as_sequence()?.iter()
                        .map(|item| item.as_str().filter(|item| !item.contains(['*', '?', '+', '[', ']', '!', '\\'])))
                        .collect::<Option<Vec<_>>>();
                    if filters.as_mapping()?.len() != 2 || literals("branches")? != [default] { return None; }
                    let paths = literals("paths")?;
                    if changed.split('\0').any(|file| paths.contains(&file)) { return None; }
                }
                _ => return None,
            }
        }
    }
    Some(())
}
