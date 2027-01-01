//! Whether a commit has no CI because its repository runs none, as opposed to
//! CI that is late, failed or posted by something this cannot see.

use std::path::Path;

use serde_yaml::Value;

use crate::git_evidence::git_text;

/// Events that build or publish on request. Any other event, `push` aside,
/// may validate a delivery.
const ON_REQUEST: &[&str] = &["workflow_dispatch", "workflow_call", "repository_dispatch", "release"];

/// The workflows at `sha` only publish, and GitHub lists no check on it.
/// `landed` is set for a commit already on `default`, where a push that
/// matches a publishing workflow's `paths` does owe a run.
///
/// Anything uncertain answers false and keeps the caller's CI requirement: no
/// workflow files (an external CI app may still report), an unreadable
/// workflow, or a failed check-runs read.
pub fn runs_no_ci(repo: &Path, sha: &str, default: &str, landed: bool) -> bool {
    only_publishes(repo, sha, default, landed).unwrap_or(false)
        && crate::branch_ci::lists_no_checks(sha, repo)
}

fn only_publishes(repo: &Path, sha: &str, default: &str, landed: bool) -> Option<bool> {
    let listing = git_text(repo, &["ls-tree", "--name-only", sha, ".github/workflows/"])?;
    let workflows: Vec<&str> = listing.lines()
        .filter(|path| path.ends_with(".yml") || path.ends_with(".yaml")).collect();
    let changed = if landed {
        git_text(repo, &["diff", "--name-only", &format!("{sha}^1"), sha])?
    } else {
        String::new()
    };
    for path in &workflows {
        let text = git_text(repo, &["show", &format!("{sha}:{path}")])?;
        let workflow: Value = serde_yaml::from_str(&text).ok()?;
        if !publishes(workflow.get("on")?, default, &changed)? {
            return Some(false);
        }
    }
    Some(!workflows.is_empty())
}

fn publishes(on: &Value, default: &str, changed: &str) -> Option<bool> {
    let on_request = |event: &Value| event.as_str().is_some_and(|event| ON_REQUEST.contains(&event));
    Some(match on {
        Value::String(_) => on_request(on),
        Value::Sequence(events) => events.iter().all(on_request),
        Value::Mapping(events) => {
            for (event, filter) in events {
                if event.as_str() == Some("push") {
                    if !push_publishes(filter, default, changed)? { return Some(false); }
                } else if !on_request(event) {
                    return Some(false);
                }
            }
            true
        }
        _ => false,
    })
}

/// A push of tags only, or of named paths on the default branch alone, none
/// of them in `changed`.
fn push_publishes(filter: &Value, default: &str, changed: &str) -> Option<bool> {
    let names = |key: &str| filter.get(key).map(|value| value.as_sequence()?
        .iter().map(Value::as_str).collect::<Option<Vec<_>>>());
    if filter.get("branches-ignore").is_some() { return Some(false); }
    let Some(branches) = names("branches") else { return Some(filter.get("tags").is_some()); };
    let Some(paths) = names("paths") else { return Some(false); };
    let paths = paths?;
    Some(branches? == [default]
        && !changed.lines().any(|file| paths.iter().any(|pattern| may_match(pattern, file))))
}

/// A pattern this cannot evaluate counts as a match.
fn may_match(pattern: &str, file: &str) -> bool {
    match pattern.split_once(['*', '?', '+', '[', '!', '\\']) {
        None => pattern == file,
        Some((literal, _)) => file.starts_with(literal),
    }
}
