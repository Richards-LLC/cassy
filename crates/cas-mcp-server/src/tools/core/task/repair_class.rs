//! cas-bc25: a repair for failing tests must run the whole test class, not
//! just the tests CI named. The daemon records the failing tests it saw as
//! data; a verdict or repair spawn on that task then needs a class selector,
//! and park needs receipts that cover it.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cas_store::TaskStore;
use serde_json::json;

use cas_review_facts::failing_tests::state_list;

use crate::factory_worker_check::{TestTarget, named_filter, stability::rust::filter_matches};

pub static STAFFING_GATES: cas_workflow::start_advice::StaffingGates = cas_workflow::start_advice::StaffingGates {
    list_ready_tasks: cas_delivery::ready_tasks::list_ready_tasks,
    delivery_wait: cas_delivery::ready_tasks::delivery_wait,
    ensure_staffing_allowed: cas_delivery::epic_design_review::ensure_staffing_allowed,
    repair_refusal: |store, id| require_class(store, id, None).err(),
};

/// The recorded class selector for the task, if a verdict set one.
pub(crate) fn recorded_class(store: &dyn TaskStore, task_id: &str) -> Option<String> {
    let state = store.get_execution_state(task_id).ok()??;
    state.get("class_audit")?.as_str().map(str::to_owned)
}

/// Refuse a verdict or repair spawn that leaves recorded failing tests without
/// a class, and return the selector in force: the one offered now, else the
/// stored one. Callers persist exactly that, so a repeat verdict that omits the
/// class cannot erase the stored obligation.
pub(crate) fn require_class(store: &dyn TaskStore, task_id: &str, offered: Option<&str>) -> Result<Option<String>, String> {
    let state = store.get_execution_state(task_id).ok().flatten().unwrap_or_else(|| json!({}));
    let failing = state_list(&state, "failing_tests");
    let class = offered.map(str::trim).filter(|class| !class.is_empty())
        .map(str::to_owned).or_else(|| recorded_class(store, task_id));
    if failing.is_empty() {
        return Ok(class);
    }
    // Coverage understands `|` only, and an all-exact class is just the failing
    // names restated, so neither can name a class.
    let names_a_class = |class: &str| !class.contains('&')
        && class.split('|').any(|operand| !operand.trim().trim_start_matches("test(").starts_with('='));
    match class {
        Some(class) if named_filter(&class) && names_a_class(&class)
            && failing.iter().all(|name| filter_matches(&class, name)) => Ok(Some(class)),
        _ => Err(format!(
            "CLASS_AUDIT_REQUIRED: task {task_id} has recorded failing tests ({}); a repair that fixes only those leaves their class unrun. Name the whole class as a nextest filter that selects them using `|` and at least one substring operand (not only `test(=name)` and no `&`), e.g. class_audit=\"test(ui::) | test(gates::)\" on request_changes. Park will then require a passing capped receipt that runs it.",
            failing.join(", "),
        )),
    }
}

/// The CLASS_AUDIT_REQUIRED refusal a repair of this task would meet with no
/// class offered, or `None` when no failing tests are recorded or a recorded
/// class covers them. An unreadable store reads as no gap, as `require_class`.
pub(crate) fn class_audit_gap(root: &Path, task_id: &str) -> Option<String> {
    let store = crate::store::open_task_store(root).ok()?;
    require_class(store.as_ref(), task_id, None).err()
}

fn operand_covered(filter: &str, operand: &str) -> bool {
    let value = operand.trim_start_matches("test(").trim_end_matches(')');
    let probes = match value.strip_prefix('=') {
        Some(exact) => vec![exact.to_string()],
        None => vec![value.to_string(), format!("{value}_x"), format!("x_{value}")],
    };
    probes.iter().all(|probe| filter_matches(filter, probe))
}

/// Uncovered `(package, harness)` class targets and unresolved operands.
/// Matches exact package and Cargo target (`--lib` vs `--test <harness>`),
/// never `TestTarget::AllTargets` (widened runs).
pub(crate) fn uncovered_class_targets(
    receipts: &[(String, TestTarget, String)],
    targets: &BTreeMap<(String, Option<String>), Vec<String>>,
    class: &str,
) -> (BTreeMap<(String, Option<String>), Vec<String>>, Vec<String>) {
    let mut missing_targets: BTreeMap<(String, Option<String>), Vec<String>> = BTreeMap::new();
    let mut resolved_operands = BTreeSet::new();
    for ((package, harness), operands) in targets {
        let expected_target = match harness {
            Some(name) => TestTarget::Test(name.clone()),
            None => TestTarget::Lib,
        };
        for operand in operands {
            resolved_operands.insert(operand.as_str());
            let covered = receipts.iter().any(|(receipt_pkg, receipt_target, filter)| {
                receipt_pkg == package
                    && *receipt_target == expected_target
                    && operand_covered(filter, operand)
            });
            if !covered {
                missing_targets
                    .entry((package.clone(), harness.clone()))
                    .or_default()
                    .push(operand.clone());
            }
        }
    }
    let unresolved = class
        .split('|')
        .map(str::trim)
        .filter(|operand| !operand.is_empty() && !resolved_operands.contains(*operand))
        .filter(|operand| {
            !receipts.iter().any(|(_, receipt_target, filter)| {
                !matches!(receipt_target, TestTarget::AllTargets)
                    && operand_covered(filter, operand)
            })
        })
        .map(str::to_owned)
        .collect();
    (missing_targets, unresolved)
}

/// Whether non-widened passing receipts at the tip run every operand of the
/// class in the exact Cargo package and harness that owns it (cas-6803).
pub(crate) fn receipts_cover_class(
    receipts: &[(String, TestTarget, String)],
    targets: &BTreeMap<(String, Option<String>), Vec<String>>,
    class: &str,
) -> bool {
    let (missing_targets, unresolved) = uncovered_class_targets(receipts, targets, class);
    missing_targets.is_empty() && unresolved.is_empty()
}
