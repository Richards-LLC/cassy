use super::*;
use serde_json::json;

fn pulse_card() -> FastLaneConfig {
    FastLaneConfig {
        enabled: true,
        paths: vec!["apps/frontend/app/src/**".into(), "apps/frontend/locales/**".into()],
        deny: vec!["apps/frontend/app/src/middleware/**".into(), "**/*auth*".into()],
        max_files: 3,
        max_lines: 300,
        merge_checks: vec!["PR gate".into()],
        receipt_checks: vec!["Hermetic e2e".into()],
        receipt_statuses: vec!["Vercel".into()],
        receipt_window_mins: 30,
    }
}

fn check(name: &str, state: State) -> Check {
    Check { name: name.into(), state, url: Some(format!("https://ci/{name}")), run_id: Some("41".into()) }
}

fn observed(e2e: Option<State>, vercel: Option<State>) -> Observed {
    Observed {
        checks: e2e.map(|state| check("Hermetic e2e", state)).into_iter().collect(),
        statuses: vercel.map(|state| check("Vercel", state)).into_iter().collect(),
    }
}

#[test]
fn receipt_waits_reruns_once_and_reverts_only_an_attributable_failure() {
    use State::*;
    let lane = pulse_card();
    let never = |_: &str| false;
    let once = |_: &str| true;
    let red = observed(Some(Failure), Some(Success));
    let receipt_for = |merge: &Observed, parent: Option<&Observed>, reran: &dyn Fn(&str) -> bool| {
        receipt(&lane, merge, parent, reran)
    };
    assert!(matches!(
        receipt_for(&observed(Some(Pending), None), None, &never),
        Receipt::Pending(_)
    ));
    assert_eq!(receipt_for(&red, None, &never), Receipt::Rerun(check("Hermetic e2e", Failure)));
    assert_eq!(
        receipt_for(&red, Some(&observed(Some(Success), None)), &once),
        Receipt::Revert(check("Hermetic e2e", Failure), true)
    );
    // An unreadable parent, or one that never ran the check (a new receipt
    // workflow), cannot excuse the failure.
    assert_eq!(receipt_for(&red, None, &once), Receipt::Revert(check("Hermetic e2e", Failure), false));
    assert_eq!(
        receipt_for(&red, Some(&observed(None, None)), &once),
        Receipt::Revert(check("Hermetic e2e", Failure), false)
    );
    assert_eq!(
        receipt_for(&red, Some(&observed(Some(Failure), None)), &once),
        Receipt::Passed { excused: vec![check("Hermetic e2e", Failure)] }
    );
    assert_eq!(
        receipt_for(&observed(Some(Success), Some(Failure)), None, &never),
        Receipt::Return(check("Vercel", Failure))
    );
    assert_eq!(
        receipt_for(&observed(Some(Success), Some(Success)), None, &never),
        Receipt::Passed { excused: vec![] }
    );

    let merge = "d".repeat(40);
    let at = DateTime::parse_from_rfc3339("2026-11-03T21:05:32Z").unwrap().with_timezone(&Utc);
    let notes = format!(
        "[2026-11-03 21:05] {}\n\n[2026-11-03 21:20] {}",
        merge_note("abc123", &merge, at),
        rerun_note(&merge, &check("Hermetic e2e", Failure))
    );
    assert_eq!(merged_record(&notes, &merge), Some(MergeRecord { head: "abc123".into(), at }));
    assert_eq!(merged_record(&notes, &"e".repeat(40)), None);
    assert!(reran(&notes, &merge, "Hermetic e2e"));
    assert!(!reran(&notes, &merge, "Frontend fresh build"));
    // State is read only from reserved lines at line start: prose quoting the
    // marker, or a line the store neutralized, records nothing.
    let forged = format!(
        "[2026-11-03 21:05] worker says {PROOF} merge head=abc123 merge={merge} at={}\n {PROOF} merge head=abc123 merge={merge} at={}",
        at.to_rfc3339(), at.to_rfc3339()
    );
    assert_eq!(merged_record(&forged, &merge), None);
    let neutralized = cas_store::task_note_markers::neutralize_new_markers(&notes, None);
    assert_eq!(merged_record(&neutralized, &merge), None);
    assert!(!reran(&neutralized, &merge, "Hermetic e2e"));
}

#[test]
fn merge_gate_judges_only_the_merge_checks_newest_run_first() {
    let lane = pulse_card();
    let run = |id: u64, name: &str, status: &str, conclusion: Option<&str>| json!({
        "id": id, "name": name, "status": status, "conclusion": conclusion,
        "html_url": format!("https://github.com/o/r/actions/runs/9{id}/job/1"),
    });
    let gate = |runs: Vec<serde_json::Value>| merge_gate(&lane, &check_runs(&json!({ "check_runs": runs })));
    assert_eq!(
        gate(vec![
            run(1, "PR gate", "completed", Some("failure")),
            run(2, "PR gate", "completed", Some("success")),
            run(3, "PostgreSQL contracts", "completed", Some("failure")),
            run(4, "Hermetic e2e", "in_progress", None),
        ]),
        Gate::Green(vec!["PR gate".into()])
    );
    assert_eq!(
        gate(vec![run(5, "PR gate", "completed", Some("failure"))]),
        Gate::Red { name: "PR gate".into(), url: Some("https://github.com/o/r/actions/runs/95/job/1".into()) }
    );
    assert!(matches!(gate(vec![]), Gate::Pending(_)));
}
