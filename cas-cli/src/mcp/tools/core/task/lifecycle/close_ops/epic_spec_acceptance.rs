//! GH #2377: an epic that implements a source spec should close with every
//! acceptance criterion of that spec bound to a delivering child lane or to
//! a supervisor's ruling on the epic; an unbound criterion warns, and the
//! close proceeds. Criteria are numbered `SC<n>` in the
//! order the linked live specs list them; a delivered child names the id in
//! its title, description or acceptance criteria, or a supervisor decision note
//! on the epic names it with the disposition (delivered elsewhere, or unresolved).
use cas_types::{Spec, Task};
use regex::Regex;
use std::path::Path;
use std::sync::LazyLock;

use crate::mcp::tools::core::task::supervisor_decisions;

static CRITERION_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bSC\d+\b").unwrap());

fn names(text: &str, id: &str) -> bool {
    CRITERION_ID.find_iter(text).any(|found| found.as_str().eq_ignore_ascii_case(id))
}

/// The epic's live specs, and `(SC<n>, text)` for each of their acceptance criteria.
fn criteria(cas_root: &Path, epic: &Task) -> Option<(Vec<String>, Vec<(String, String)>)> {
    let mut linked: Vec<Spec> = crate::store::open_spec_store(cas_root).ok()?
        .get_for_task(&epic.id).ok()?.into_iter().filter(Spec::is_active).collect();
    linked.sort_by(|a, b| a.id.cmp(&b.id));
    let ids = linked.iter().map(|spec| spec.id.clone()).collect();
    let criteria = linked.into_iter().flat_map(|spec| spec.acceptance_criteria).enumerate()
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(index, text)| (format!("SC{}", index + 1), text.trim().to_string()))
        .collect();
    Some((ids, criteria))
}

/// The live source specs and the criteria no delivered child and no supervisor decision names.
fn unbound(cas_root: &Path, epic: &Task, children: &[Task]) -> Option<(Vec<String>, usize, Vec<(String, String)>)> {
    let (specs, criteria) = criteria(cas_root, epic)?;
    let total = criteria.len();
    let decisions = supervisor_decisions(cas_root, &epic.id);
    let open: Vec<_> = criteria.into_iter().filter(|(id, _)| {
        let delivered = children.iter().filter(|child| child.counts_as_delivered()).any(|child| {
            [&child.title, &child.description, &child.acceptance_criteria].into_iter().any(|text| names(text, id))
        });
        !delivered && !decisions.iter().any(|note| names(note, id))
    }).collect();
    (!open.is_empty()).then_some((specs, total, open))
}

/// The close warning for an epic whose source spec still has unbound criteria. The close
/// proceeds. A spec store that cannot be read yields no warning: there is no spec to compare.
// gate[G-175 epic-close as-of]: Epic close warns when a source-spec acceptance criterion is bound to neither a delivered child nor a supervisor ruling
pub(super) fn at_close(cas_root: &Path, epic: &Task, children: &[Task]) -> Option<String> {
    let (specs, total, open) = unbound(cas_root, epic, children)?;
    let listing = open.iter().map(|(id, text)| format!("- {id}: {text}")).collect::<Vec<_>>().join("\n");
    Some(crate::gates::tag("G-175", format!(
        "⚠️ SPEC ACCEPTANCE UNBOUND\n\n\
         Epic {epic_id} implements spec {specs}, and {count} of {total} acceptance criteria have neither a delivered child task nor a supervisor ruling:\n{listing}\n\n\
         The close proceeds. Do not tell a stakeholder the epic is done or clear; state the unresolved criteria to them. \
         To bind one: a closed child task names its id (for example `{first}`) in its title, description or acceptance criteria, \
         or record a decision note on the epic that names the id and says where it was delivered or that it stays unresolved \
         (`task action=notes id={epic_id} note_type=decision`).",
        epic_id = epic.id, specs = specs.join(", "), count = open.len(), first = open[0].0,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::{EventStore, SpecStore, SqliteEventStore, SqliteSpecStore};
    use cas_types::{Event, EventEntityType, EventType, SpecStatus, TaskStatus, TaskType};

    fn epic(root: &Path, criteria: &[&str]) -> Task {
        let mut epic = Task::new("cas-ep01".into(), "naming refactor".into());
        epic.task_type = TaskType::Epic;
        let specs = SqliteSpecStore::open(root).unwrap();
        specs.init().unwrap();
        let mut spec = Spec::epic("spec-0001".into(), "naming spec".into());
        spec.task_id = Some(epic.id.clone());
        spec.acceptance_criteria = criteria.iter().map(ToString::to_string).collect();
        specs.add(&spec).unwrap();
        epic
    }

    fn lane(id: &str, text: &str, status: TaskStatus) -> Task {
        let mut lane = Task::new(id.into(), format!("{id} lane"));
        lane.description = text.into();
        lane.status = status;
        lane
    }

    fn supervisor_ruling(root: &Path, epic: &Task, note: &str) {
        let events = SqliteEventStore::open(root).unwrap();
        events.init().unwrap();
        events.record(&Event::new(EventType::TaskNoteAdded, EventEntityType::Task, &epic.id, "decision")
            .with_metadata(serde_json::json!({"note_type": "decision", "supervisor_decision": note}))).unwrap();
    }

    fn open_ids(root: &Path, epic: &Task, lanes: &[Task]) -> Vec<String> {
        unbound(root, epic, lanes).map(|(_, _, open)| open.into_iter().map(|(id, _)| id).collect()).unwrap_or_default()
    }

    #[test]
    fn a_spec_criterion_closes_only_through_a_delivered_lane_or_a_supervisor_ruling() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let epic = epic(root, &["code uses the new names", "prompts and notepads use them", "events are normalized"]);
        let lanes = [
            lane("cas-l1", "Renames code. Delivers SC1.", TaskStatus::Closed),
            lane("cas-l5", "Prompt and notepad pass. Delivers SC2.", TaskStatus::Open),
            lane("cas-l6", "Event tagging. Delivers SC3.", TaskStatus::Cancelled),
        ];
        assert_eq!(open_ids(root, &epic, &lanes), ["SC2", "SC3"]);
        assert!(at_close(root, &epic, &lanes).is_some_and(|warning| warning.contains("G-175")));

        supervisor_ruling(root, &epic, "SC2 stays unresolved: the stakeholder has not approved the wording.");
        assert_eq!(open_ids(root, &epic, &lanes), ["SC3"]);

        supervisor_ruling(root, &epic, "SC3 delivered by cas-l9 on another epic.");
        assert_eq!(at_close(root, &epic, &lanes), None);
    }

    #[test]
    fn an_epic_without_a_live_source_spec_is_not_held() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let epic = epic(root, &["a criterion"]);
        assert_eq!(open_ids(root, &epic, &[]), ["SC1"]);

        let specs = SqliteSpecStore::open(root).unwrap();
        let mut spec = specs.get("spec-0001").unwrap();
        spec.status = SpecStatus::Superseded;
        specs.update(&spec).unwrap();
        assert_eq!(at_close(root, &epic, &[]), None);
        assert_eq!(at_close(root, &Task::new("cas-ep02".into(), "no spec".into()), &[]), None);
    }
}
