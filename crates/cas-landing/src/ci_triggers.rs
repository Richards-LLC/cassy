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
    if pattern.contains(['?', '+', '[', ']', '\\']) { return None; }
    let regex = pattern.split("**").map(|part| part.split('*').map(regex::escape)
        .collect::<Vec<_>>().join("[^/]*")).collect::<Vec<_>>().join(".*");
    regex::Regex::new(&format!("^{regex}$")).ok().map(|regex| regex.is_match(branch))
}

/// Events that publish or run on request. Any other event, `push` aside, may
/// validate a delivery.
const ON_REQUEST: [&str; 4] = ["workflow_dispatch", "workflow_call", "repository_dispatch", "release"];

/// The workflows at `sha` validate neither a push to `branch` nor what lands
/// on `default`; they only publish. `landed` is set for a commit already on
/// `default`, where a path-filtered push workflow that matches it owes a run.
/// No workflow files, an unreadable one or a filter this cannot evaluate
/// answers false. The caller must also know that GitHub lists no check on
/// `sha`: an external CI app needs no workflow.
pub fn only_publishes(repo: &Path, sha: &str, branch: &str, default: &str, landed: bool) -> bool {
    let judge = || {
        let listing = crate::git_evidence::git_text(repo, &["ls-tree", "--name-only", sha, ".github/workflows/"])?;
        let changed = if landed {
            crate::git_evidence::git_text(repo, &["diff", "--name-only", &format!("{sha}^1"), sha])?
        } else {
            String::new()
        };
        let mut files = listing.lines().filter(|path| path.ends_with(".yml") || path.ends_with(".yaml")).peekable();
        files.peek()?;
        for path in files {
            let text = crate::git_evidence::git_text(repo, &["show", &format!("{sha}:{path}")])?;
            let workflow = serde_yaml::from_str::<Value>(&text).ok()?;
            let on_request = |event: &Value| event.as_str().is_some_and(|event| event == "push" || ON_REQUEST.contains(&event));
            let requested = match workflow.get("on")? {
                Value::Sequence(events) => events.iter().all(on_request),
                Value::Mapping(events) => events.keys().all(on_request),
                event => on_request(event),
            };
            if !requested
                || (branch != default && workflow_push_covers(&workflow, branch)?)
                || (workflow_push_covers(&workflow, default)? && paths_owe_a_run(&workflow, &changed)?)
            {
                return None;
            }
        }
        Some(())
    };
    judge().is_some()
}

/// A push workflow runs unless its `paths` filter misses every `changed` file.
fn paths_owe_a_run(workflow: &Value, changed: &str) -> Option<bool> {
    let Some(paths) = workflow.get("on")?.get("push").and_then(|push| push.get("paths")) else { return Some(true) };
    for pattern in paths.as_sequence()? {
        for file in changed.lines() {
            if branch_glob(pattern.as_str()?, file)? { return Some(true); }
        }
    }
    Some(false)
}
