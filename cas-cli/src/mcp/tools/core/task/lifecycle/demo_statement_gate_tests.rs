use super::validate_demo_statement_requirement;
use crate::types::TaskType;

fn labels(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn user_facing_label_requires_non_empty_demo_statement() {
    let error = validate_demo_statement_requirement(
        TaskType::Feature,
        &labels(&["ui"]),
        None,
        false,
        false,
        &labels(&["ui", "frontend"]),
    )
    .unwrap_err();
}

#[test]
fn user_facing_label_accepts_non_empty_demo_statement() {
    validate_demo_statement_requirement(
        TaskType::Feature,
        &labels(&["UI"]),
        Some(" As a reader, I open the page and see the result. "),
        false,
        false,
        &labels(&["ui"]),
    )
    .unwrap();
}

#[test]
fn epics_and_unlabeled_tasks_are_unaffected() {
    validate_demo_statement_requirement(
        TaskType::Epic,
        &labels(&["frontend"]),
        None,
        false,
        false,
        &labels(&["frontend"]),
    )
    .unwrap();
    validate_demo_statement_requirement(
        TaskType::Task,
        &labels(&["internal"]),
        None,
        false,
        false,
        &labels(&["ui"]),
    )
    .unwrap();
}

#[test]
fn supervisor_override_bypasses_gate_but_not_role_check() {
    validate_demo_statement_requirement(
        TaskType::Task,
        &labels(&["commander"]),
        None,
        true,
        true,
        &labels(&["commander"]),
    )
    .unwrap();
    let error = validate_demo_statement_requirement(
        TaskType::Task,
        &labels(&["commander"]),
        None,
        true,
        false,
        &labels(&["commander"]),
    )
    .unwrap_err();
}

#[test]
fn configured_label_list_controls_the_gate() {
    validate_demo_statement_requirement(
        TaskType::Task,
        &labels(&["mobile"]),
        None,
        false,
        false,
        &labels(&["mobile"]),
    )
    .unwrap_err();
    validate_demo_statement_requirement(
        TaskType::Task,
        &labels(&["mobile"]),
        None,
        false,
        false,
        &labels(&["ui"]),
    )
    .unwrap();
}
