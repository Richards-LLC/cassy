//! The release-prep polish sweep: every non-blocking review remark in a release.
//!
//! Remarks stay in their verdicts rather than becoming tasks. At release prep a
//! supervisor reads them here once, most serious first, and may batch some into
//! one polish task or drop them.

use super::Cli;
use anyhow::{Result, ensure};
use cas_types::{DependencyType, FindingReach, FindingSeverity, IssueSeverity, TaskStatus, Verification, VerificationStatus};
use clap::Args;
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct PolishArgs {
    /// Read the tasks named in this commit range's subjects, e.g. v9.98.0..HEAD
    #[arg(long)]
    range: Option<String>,
    /// Read this epic's closed tasks
    #[arg(long)]
    epic: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Remark {
    severity: FindingSeverity,
    reach: FindingReach,
    task: String,
    location: String,
    problem: String,
    suggestion: Option<String>,
    /// A later review approved the delivery, so this may be fixed already.
    earlier_review: bool,
}

#[derive(Debug, Default, Serialize)]
struct Sweep {
    scope: String,
    deliveries: usize,
    /// Named in the scope, but no review approved them.
    unreviewed: Vec<String>,
    remarks: Vec<Remark>,
}

/// A repair review reads only the repair and does not repeat earlier remarks,
/// so every round counts. A rejection's blockers were its repair, not remarks.
fn sweep(scope: &str, deliveries: Vec<(String, Vec<Verification>)>) -> Sweep {
    let mut sweep = Sweep { scope: scope.to_string(), deliveries: deliveries.len(), ..Sweep::default() };
    for (task, verdicts) in deliveries {
        let newest = verdicts
            .iter()
            .filter(|verdict| verdict.status == VerificationStatus::Approved)
            .max_by_key(|verdict| verdict.created_at)
            .map(|verdict| verdict.id.clone());
        if newest.is_none() {
            sweep.unreviewed.push(task.clone());
        }
        for verdict in &verdicts {
            for issue in &verdict.issues {
                let remark = match verdict.status {
                    VerificationStatus::Approved => true,
                    VerificationStatus::Rejected => issue.severity == IssueSeverity::Warning,
                    _ => false,
                };
                if remark {
                    sweep.remarks.push(Remark {
                        severity: issue.triage.severity,
                        reach: issue.triage.reach,
                        task: task.clone(),
                        location: issue.location(),
                        problem: issue.problem.clone(),
                        suggestion: issue.suggestion.clone(),
                        earlier_review: newest.as_ref().is_some_and(|newest| *newest != verdict.id),
                    });
                }
            }
        }
    }
    sweep.remarks.sort_by_key(|remark| (remark.severity as u8, remark.reach as u8, remark.earlier_review));
    sweep
}

fn word(value: impl Serialize) -> String {
    serde_json::to_value(value).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()
}

fn render(sweep: &Sweep) -> String {
    let mut output = format!(
        "Review remarks for {}: {} from {} deliveries, most serious first\n",
        sweep.scope,
        sweep.remarks.len(),
        sweep.deliveries
    );
    let mut heading = None;
    for remark in &sweep.remarks {
        if heading.replace((remark.severity, remark.reach)) != Some((remark.severity, remark.reach)) {
            output.push_str(&format!("\n{}, {} reach\n", word(remark.severity), word(remark.reach)));
        }
        let earlier = if remark.earlier_review { " (earlier review, may be fixed)" } else { "" };
        output.push_str(&format!("- {} {}{earlier}\n  {}\n", remark.location, remark.task, remark.problem));
    }
    if !sweep.unreviewed.is_empty() {
        output.push_str(&format!("\nNo approved review: {}\n", sweep.unreviewed.join(", ")));
    }
    output
}

/// Task ids that commit subjects carry as `(cas-1234)`, the merge and commit form.
fn tasks_in(subjects: &str) -> BTreeSet<String> {
    let id = regex::Regex::new(r"\((cas-[0-9a-f]+(?:-[a-z0-9]+)*)").expect("static pattern");
    id.captures_iter(subjects).map(|found| found[1].to_string()).collect()
}

pub fn execute(args: &PolishArgs, cli: &Cli, cas_root: Option<&Path>) -> Result<()> {
    let root = crate::store::detect::find_git_toplevel(&std::env::current_dir()?)?;
    let local_cas = root.join(".cas");
    let cas_root = cas_root.unwrap_or(&local_cas);
    let tasks = crate::store::open_task_store(cas_root)?;
    let verifications = crate::store::open_verification_store(cas_root)?;
    let mut ids = BTreeSet::new();
    if let Some(range) = &args.range {
        ensure!(range.contains(".."), "--range takes <last release>..HEAD, got {range}");
        ids = tasks_in(&super::qa::git_text(&root, &["log", "--format=%s", "--end-of-options", range, "--"])?);
    }
    if let Some(epic) = &args.epic {
        for dependency in tasks.get_dependents(epic)? {
            if dependency.dep_type == DependencyType::ParentChild
                && tasks.get(&dependency.from_id)?.status == TaskStatus::Closed
            {
                ids.insert(dependency.from_id);
            }
        }
    }
    let mut deliveries = Vec::new();
    for id in ids {
        let verdicts = verifications.get_for_task(&id)?;
        deliveries.push((id, verdicts));
    }
    let scope = args.range.as_deref().or(args.epic.as_deref()).unwrap_or_default();
    let sweep = sweep(scope, deliveries);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&sweep)?);
    } else {
        print!("{}", render(&sweep));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_types::VerificationIssue;

    fn verdict(id: &str, status: VerificationStatus, age: i64, issues: &[(&str, IssueSeverity, FindingSeverity)]) -> Verification {
        let mut verdict = Verification::new(id.to_string(), "cas-01b4".to_string());
        verdict.status = status;
        verdict.created_at = chrono::Utc::now() - chrono::Duration::hours(age);
        verdict.issues = issues
            .iter()
            .map(|(file, blocking, severity)| {
                let mut issue = VerificationIssue::new(file.to_string(), "polish".to_string(), format!("problem in {file}"));
                issue.line = Some(7);
                issue.severity = *blocking;
                issue.triage.severity = *severity;
                issue
            })
            .collect();
        verdict
    }

    /// cas-01b4 carried remarks over three approvals; the newest repeated none.
    #[test]
    fn release_lists_every_rounds_remarks_most_serious_first() {
        use FindingSeverity::{Awkward, Broken, DataLoss};
        use IssueSeverity::{Blocking, Warning};
        use VerificationStatus::{Approved, Rejected};
        let ids = tasks_in("Merge factory/jolly-kestrel-77 (cas-01b4) into main\nfix(cas-9d54): keep cas-dead out\nfix(cas-575b-improvements): keep the marker");
        assert_eq!(ids.into_iter().collect::<Vec<_>>(), ["cas-01b4", "cas-575b-improvements", "cas-9d54"]);

        let result = sweep(
            "v9.98.0..v9.99.0",
            vec![
                (
                    "cas-01b4".into(),
                    vec![
                        verdict("ver-1", Rejected, 9, &[("fixed.rs", Blocking, DataLoss), ("a.rs", Warning, Awkward)]),
                        verdict("ver-2", Approved, 5, &[("b.rs", Warning, DataLoss)]),
                        verdict("ver-3", Approved, 1, &[("c.rs", Warning, Broken)]),
                    ],
                ),
                ("cas-9d54".into(), vec![]),
            ],
        );
        let text = render(&result);
        let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle} missing from {text}"));
        assert!(at("b.rs:7 cas-01b4 (earlier review") < at("c.rs:7 cas-01b4\n"));
        assert!(at("c.rs:7") < at("a.rs:7"));
        assert!(!text.contains("fixed.rs"), "{text}");
        at("No approved review: cas-9d54");
    }
}
