//! Severity × reach on the existing finding, task-label and spawn paths.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cas_types::{FindingReach, FindingSeverity, FindingTriage, Priority, Task};

pub(crate) struct Application;

pub(crate) trait FindingTriageHooks {
    fn task_metadata_repo(&self, root: &Path, task: &Task) -> Result<PathBuf, String>;
}

fn main_journeys(root: &Path, task: Option<&Task>) -> BTreeSet<String> {
    let path = crate::config::Config::load(root)
        .map(|c| c.qa().registry.path).unwrap_or_else(|_| crate::qa_registry::DEFAULT_PATH.into());
    let repo = match task {
        Some(task) => match Application.task_metadata_repo(root, task) {
            Ok(repo) => repo,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "task journey registry could not be resolved");
                return BTreeSet::new();
            }
        },
        None => if root.file_name().is_some_and(|name| name == ".cas") {
            root.parent().unwrap_or(root).to_path_buf()
        } else { root.to_path_buf() },
    };
    crate::qa_registry::load(&repo.join(path)).ok().map(|registry| {
        registry.main_journeys.into_iter().filter(|id| registry.journeys.iter().any(|journey| {
            journey.id == *id && matches!(journey.status.as_str(), "live" | "active")
        })).collect()
    }).unwrap_or_default()
}

pub(crate) fn normalize_finding(root: &Path, triage: &mut FindingTriage) -> bool {
    let main = triage.journey.as_ref().is_some_and(|id| main_journeys(root, None).contains(id));
    triage.normalize(main);
    main
}

fn label_value(labels: &[String], key: &str) -> Option<String> {
    labels.iter().rev().find_map(|label| label.strip_prefix(key).map(str::to_owned))
}

/// Resolve declared main journeys from the same checkout used for task impact.
pub(crate) fn main_journeys_for_task(root: &Path, task: &Task) -> BTreeSet<String> {
    main_journeys(root, Some(task))
}

/// Validate merged axes before normalization could discard requested main reach.
pub(crate) fn has_undeclared_main_reach(main: &BTreeSet<String>, labels: &[String]) -> bool {
    label_value(labels, "reach:").as_deref() == Some("main")
        && label_value(labels, "journey:").is_none_or(|id| !main.contains(&id))
}

pub(crate) fn finding_labels(labels: &mut Vec<String>, triage: &FindingTriage) {
    labels.retain(|l| !l.starts_with("severity:") && !l.starts_with("reach:") && !l.starts_with("journey:"));
    let severity = serde_json::to_value(triage.severity).expect("severity serializes");
    let reach = serde_json::to_value(triage.reach).expect("reach serializes");
    labels.push(format!("severity:{}", severity.as_str().unwrap()));
    labels.push(format!("reach:{}", reach.as_str().unwrap()));
    if let Some(id) = &triage.journey { labels.push(format!("journey:{id}")); }
    if triage.repro.as_deref().is_some_and(|s| !s.trim().is_empty())
        && !labels.iter().any(|l| l == "runtime-repro")
    { labels.push("runtime-repro".into()); }
}

/// Unclassified legacy findings are theoretical too. Ordinary untriaged work
/// retains its existing priority. A caller's manual priority never wins over axes.
pub(crate) fn normalize_labels(main_journeys: &BTreeSet<String>, labels: &mut Vec<String>, notes: &str) -> Option<Priority> {
    if !labels.iter().any(|l| l == "from-finding" || l.starts_with("severity:") || l.starts_with("reach:")) {
        return None;
    }
    let repro = notes.lines().filter_map(|line| line.split_once("Repro:").map(|(_, text)| text.trim()))
        .find(|text| !text.is_empty()).map(str::to_owned);
    labels.retain(|label| label != "runtime-repro");
    let reproduced = repro.is_some();
    let mut triage = FindingTriage {
        severity: label_value(labels, "severity:").and_then(|s| serde_json::from_value(serde_json::json!(s)).ok()).unwrap_or(FindingSeverity::Broken),
        reach: label_value(labels, "reach:").and_then(|s| serde_json::from_value(serde_json::json!(s)).ok())
            .unwrap_or(if reproduced { FindingReach::Secondary } else { FindingReach::Theoretical }),
        journey: label_value(labels, "journey:"),
        repro,
    };
    let main = triage.journey.as_ref().is_some_and(|id| main_journeys.contains(id));
    triage.normalize(main);
    let priority = triage.priority(main);
    finding_labels(labels, &triage);
    labels.retain(|l| l != "triage-backlog");
    if priority.0 == 4 && triage.reach == FindingReach::Theoretical { labels.push("triage-backlog".into()); }
    Some(priority)
}

/// GH #1636: a requested priority that the axes override is reported, never
/// claimed as applied.
pub(crate) fn priority_not_applied(labels: &[String], requested: Priority, derived: Priority, current: Priority) -> Option<String> {
    (requested != derived).then(|| format!(
        "{}: derived from severity:{} × reach:{}; change the labels to change it",
        if derived == current { format!("priority unchanged (P{})", derived.0) }
        else { format!("priority P{}, not the requested P{}", derived.0, requested.0) },
        label_value(labels, "severity:").unwrap_or_default(),
        label_value(labels, "reach:").unwrap_or_default(),
    ))
}

pub(crate) fn apply(root: &Path, task: &mut Task) {
    if !task.labels.iter().any(|l| l == "from-finding" || l.starts_with("severity:") || l.starts_with("reach:")) {
        return;
    }
    let main = main_journeys_for_task(root, task);
    if let Some(priority) = normalize_labels(&main, &mut task.labels, &task.notes) { task.priority = priority; }
}

pub(crate) fn focus_brief(root: &Path) -> String {
    crate::config::Config::load(root).ok().and_then(|c| c.factory().focus_mode)
        .filter(|s| !s.trim().is_empty()).map(|s| format!("\n\nOperator focus: {}", s.trim())).unwrap_or_default()
}

/// Advisory on the existing spawn receipt: it does not hold the spawn.
pub(crate) fn staffing_notice(root: &Path, ids: &[String]) -> String {
    let Ok(store) = crate::store::open_task_store_cached(root) else { return String::new(); };
    let Ok(mut tasks) = store.list(None) else { return String::new(); };
    for task in &mut tasks { apply(root, task); }
    let theoretical: Vec<_> = tasks.iter().filter(|t| ids.contains(&t.id)
        && t.labels.iter().any(|l| l == "reach:theoretical")).map(|t| t.id.as_str()).collect();
    if theoretical.is_empty() { return String::new(); }
    let project = crate::cloud::resolve_canonical_id(root);
    let unowned: Vec<_> = tasks.iter().filter(|t| !t.is_terminal() && t.assignee.is_none()
        && (t.origin_project.is_none() || t.origin_project == project)
        && t.labels.iter().any(|l| l == "reach:main")
        && t.labels.iter().any(|l| matches!(l.as_str(), "severity:broken" | "severity:money" | "severity:data_loss")))
        .map(|t| t.id.as_str()).collect();
    if unowned.is_empty() { return String::new(); }
    format!("\nTRIAGE: staffing theoretical {} while main-journey FAIL {} is unowned. Staff the visible failure first.", theoretical.join(", "), unowned.join(", "))
}
