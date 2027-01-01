//! Measured ETA for `factory action=epic_status` (cas-da4b).
//!
//! Read-only and local: the steps of each open child come from its delivery
//! reasons and verification dispatches in `cas.db`. A step that was seen open
//! finishes at that observed time plus the median of the last seven days of
//! recorded `lane_ci` or `task_verifier` runs. A step that has not started,
//! has outlived that median or has too few samples is "unknown", never a guess.

use std::path::Path;

use cas_store::{DeliveryReason, QualityPayload};
use cas_types::{Task, TaskStatus};
use chrono::{DateTime, Duration, Utc};

use cas_runtime::fs_stamp::{eastern, eastern_time};
use crate::quality_ledger::estimates::{MIN_REFERENCES, percentile};

const WINDOW_DAYS: i64 = 7;

/// The measured median of one check over the window.
struct Median {
    check_id: &'static str,
    minutes: Option<f64>,
    samples: usize,
}

fn median(root: &Path, check_id: &'static str, now: DateTime<Utc>) -> Median {
    let since = now - Duration::days(WINDOW_DAYS);
    let mut minutes: Vec<f64> = cas_store::quality_check_samples_since(root, check_id, since)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|event| match event.payload {
            QualityPayload::CheckRun {
                minutes: Some(minutes),
                ..
            } if minutes.is_finite() && minutes > 0.0 => Some(minutes),
            _ => None,
        })
        .collect();
    minutes.sort_by(f64::total_cmp);
    Median {
        check_id,
        samples: minutes.len(),
        minutes: (minutes.len() >= MIN_REFERENCES).then(|| percentile(&minutes, 0.5)),
    }
}

/// One check an open child waits on, as the delivery record shows it.
enum Step {
    /// The CI round was first recorded pending at this time.
    Ci(DateTime<Utc>),
    /// A verifier claimed the review at this time; `None` while it is queued.
    Review(Option<DateTime<Utc>>),
}

enum Standing {
    Checking(Vec<Step>),
    /// Parked with no CI round or review open: the delivery reason it waits on.
    Waiting(String),
    /// Not parked and nothing open: its remaining work has no measured step.
    Working,
}

fn standing(root: &Path, task: &Task) -> Standing {
    let rows = cas_store::delivery_reasons_for_task(root, &task.id).unwrap_or_default();
    let latest = rows.last();
    let reason = latest.and_then(|row| DeliveryReason::parse(&row.reason));
    let mut steps = Vec::new();
    // G-178: a gate run is in flight on the merge target, which is a CI round.
    if let Some(row) = latest
        && (reason == Some(DeliveryReason::CiPending) || reason == Some(DeliveryReason::held("G-178")))
    {
        steps.push(Step::Ci(row.at));
    }
    // A merge held on a verification dispatch records `held:merge_stopped`, so
    // the dispatch itself says whether a review is still open.
    if matches!(
        reason,
        Some(
            DeliveryReason::VerifierQueued
                | DeliveryReason::VerifierRunning
                | DeliveryReason::CandidatePreparing
        )
    ) || cas_store::has_active_verification_dispatch(root, &task.id).unwrap_or(false)
    {
        // The newest review row decides: an earlier cycle's start is not this one's.
        let started = rows
            .iter()
            .rev()
            .find_map(|row| match DeliveryReason::parse(&row.reason) {
                Some(DeliveryReason::VerifierRunning) => Some(Some(row.at)),
                Some(DeliveryReason::VerifierQueued | DeliveryReason::CandidatePreparing) => Some(None),
                _ => None,
            })
            .flatten();
        steps.push(Step::Review(started));
    }
    if !steps.is_empty() {
        Standing::Checking(steps)
    } else if task.status == TaskStatus::AwaitingMerge {
        Standing::Waiting(latest.map_or_else(|| "parked".into(), |row| row.reason.clone()))
    } else {
        Standing::Working
    }
}

/// `14` or `3.2`: the median as measured, without a false decimal.
fn minutes_text(minutes: f64) -> String {
    format!("{minutes:.1}").trim_end_matches(".0").to_string()
}

/// When a step typically finishes, with its evidence; or the evidence for why
/// that is not known.
fn finish(
    step: &Step,
    ci: &Median,
    review: &Median,
    now: DateTime<Utc>,
) -> (Option<DateTime<Utc>>, String) {
    let (name, median, since, seen) = match step {
        Step::Ci(seen_at) => ("CI round", ci, Some(*seen_at), format!("CI pending since {}", at(*seen_at, now))),
        Step::Review(Some(seen_at)) => {
            ("review", review, Some(*seen_at), format!("review running since {}", at(*seen_at, now)))
        }
        Step::Review(None) => ("review", review, None, "review queued, not started".to_string()),
    };
    let Some(minutes) = median.minutes else {
        return (
            None,
            format!(
                "{seen}; {name} median needs {MIN_REFERENCES} samples in the last {WINDOW_DAYS} days, have {}",
                median.samples
            ),
        );
    };
    let measured = format!(
        "{} min median of {} {} runs",
        minutes_text(minutes),
        median.samples,
        median.check_id
    );
    let Some(since) = since else {
        return (None, format!("{seen}; {measured}"));
    };
    let finish = since + Duration::seconds((minutes * 60.0).round() as i64);
    if finish <= now {
        return (None, format!("{seen}, past the {measured}; no finish recorded"));
    }
    (Some(finish), format!("{seen}, {measured}"))
}

/// Eastern 12-hour time; the date joins it when it is not today.
fn at(instant: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let local = eastern(instant);
    if local.date_naive() == eastern(now).date_naive() {
        eastern_time(instant)
    } else {
        local.format("%a %b %-d %-I:%M %p ET").to_string()
    }
}

/// The `epic_status` ETA block: one line per child with an open check or a
/// parked wait (at most `max_children`), then the epic's. Empty when no child
/// is open.
pub fn render_epic_eta(
    root: &Path,
    subtasks: &[Task],
    now: DateTime<Utc>,
    max_children: usize,
) -> String {
    let open: Vec<&Task> = subtasks.iter().filter(|task| !task.is_terminal()).collect();
    if open.is_empty() {
        return String::new();
    }
    let ci = median(root, "lane_ci", now);
    let review = median(root, "task_verifier", now);
    let mut lines = Vec::new();
    let mut finishes = Vec::new();
    let (mut working, mut waiting, mut unknown) = (0, 0, 0);
    for task in open {
        match standing(root, task) {
            Standing::Working => working += 1,
            Standing::Waiting(reason) => {
                waiting += 1;
                lines.push(format!(
                    "- {}: no CI round or review open; waiting on {reason}\n",
                    task.id
                ));
            }
            Standing::Checking(steps) => {
                let (times, evidence): (Vec<_>, Vec<_>) =
                    steps.iter().map(|step| finish(step, &ci, &review, now)).unzip();
                // Open checks run side by side, so the last one decides.
                let done = times
                    .into_iter()
                    .collect::<Option<Vec<_>>>()
                    .and_then(|times| times.into_iter().max());
                let when = done.map_or_else(|| "unknown".to_string(), |done| at(done, now));
                lines.push(format!("- {}: {when} ({})\n", task.id, evidence.join("; ")));
                match done {
                    Some(done) => finishes.push(done),
                    None => unknown += 1,
                }
            }
        }
    }

    let mut out = format!(
        "\nETA for open checks (observed start + {WINDOW_DAYS}-day median of passing runs in the local quality ledger):\n"
    );
    out.extend(lines.iter().take(max_children).map(String::as_str));
    if lines.len() > max_children {
        out.push_str(&format!(
            "- +{} more (factory action=epic_status full=true)\n",
            lines.len() - max_children
        ));
    }
    let unmeasured: Vec<String> = [
        (working, "not in a measured check"),
        (waiting, "waiting with no open check"),
        (unknown, "with an unknown check finish"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, state)| format!("{count} {state}"))
    .collect();
    match finishes.into_iter().max() {
        Some(done) if unmeasured.is_empty() => out.push_str(&format!(
            "Epic: open checks typically done by {}; the steps after them are not estimated\n",
            at(done, now)
        )),
        _ => out.push_str(&format!("Epic: unknown ({})\n", unmeasured.join(", "))),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality_ledger::{emit, estimates::record_pipeline_completion};
    use cas_store::{CheckOutcome, CheckStage, NewQualityEvent};

    fn fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        crate::test_env_guard::TestEnvGuard,
    ) {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT", &root);
        (temp, root, env)
    }

    /// A parked child whose delivery record is `reasons`, each with its age in minutes.
    fn parked(id: &str, reasons: &[(DeliveryReason, i64)], now: DateTime<Utc>, root: &Path) -> Task {
        let mut task = Task::new(id.into(), id.into());
        task.status = TaskStatus::AwaitingMerge;
        let conn = cas_store::shared_db::open_writable(&root.join("cas.db")).unwrap();
        for (reason, age) in reasons {
            let at = now - Duration::minutes(*age);
            cas_store::record_delivery_reason_with_conn(&conn, id, reason, None, "test", at).unwrap();
        }
        task
    }

    fn review_sample(root: &Path, key: String, minutes: f64, at: DateTime<Utc>) {
        let mut event = NewQualityEvent::new(
            key,
            QualityPayload::CheckRun {
                review: None,
                check_id: "task_verifier".into(),
                stage: CheckStage::Verifier,
                outcome: CheckOutcome::Pass,
                sha: None,
                minutes: Some(minutes),
            },
        );
        event.occurred_at = at;
        assert!(emit(root, &event));
    }

    #[test]
    fn only_a_check_seen_open_within_its_median_gets_a_finish_time() {
        let (_temp, root, _env) = fixture();
        let now = Utc::now();
        // Lane CI: five runs in the window (median 14 min) and six older than
        // seven days that would drag the median to 40 min if they counted.
        for (index, minutes) in [10, 12, 14, 16, 18].into_iter().enumerate() {
            let end = now - Duration::hours(2);
            record_pipeline_completion(
                &root,
                "lane_ci",
                100 + index as u64,
                None,
                end - Duration::minutes(minutes),
                end,
                None,
            );
        }
        for index in 0..6 {
            let end = now - Duration::days(8);
            record_pipeline_completion(
                &root,
                "lane_ci",
                200 + index,
                None,
                end - Duration::minutes(40),
                end,
                None,
            );
        }
        // Reviews: the newest 200 take 9 min, the 201 before them 11 min, so
        // the whole window's median is 11 and a newest-200 cut would say 9.
        for index in 0..200 {
            review_sample(
                &root,
                format!("review-new|{index}"),
                9.0,
                now - Duration::hours(1),
            );
        }
        for index in 0..201 {
            review_sample(
                &root,
                format!("review-old|{index}"),
                11.0,
                now - Duration::days(3),
            );
        }
        use DeliveryReason as Reason;
        let parked = |id, reasons: &[(Reason, i64)]| parked(id, reasons, now, &root);
        let when = |minutes| at(now + Duration::minutes(minutes), now);
        let ci = parked("cas-ci", &[(Reason::CiPending, 4)]);
        let review = parked("cas-review", &[(Reason::VerifierQueued, 6), (Reason::VerifierRunning, 5)]);

        let eta = render_epic_eta(&root, &[ci.clone(), review.clone()], now, 10);
        for line in [
            format!("- cas-ci: {} (CI pending since {}, 14 min median of 5 lane_ci runs)\n", when(10), when(-4)),
            format!("- cas-review: {} (review running since {}, 11 min median of 401 task_verifier runs)\n", when(6), when(-5)),
            format!("Epic: open checks typically done by {}; the steps after them are not estimated\n", when(10)),
        ] {
            assert!(eta.contains(&line), "{line}{eta}");
        }

        // An unparked task whose merge retry is armed behind a stalled gate run.
        let mut stalled = parked("cas-stalled", &[(Reason::held("G-178"), 50)]);
        stalled.status = TaskStatus::InProgress;
        let children = [
            ci,
            review,
            // A second review cycle: the first one's start is not this one's.
            parked("cas-queued", &[(Reason::VerifierRunning, 30), (Reason::VerifierRejected, 20), (Reason::VerifierQueued, 2)]),
            stalled,
            parked("cas-merge", &[(Reason::AwaitingMergeOwner, 1)]),
            Task::new("cas-wip".into(), "still working".into()),
        ];
        let eta = render_epic_eta(&root, &children, now, 10);
        for line in [
            "- cas-queued: unknown (review queued, not started; 11 min median of 401 task_verifier runs)\n".to_string(),
            format!("- cas-stalled: unknown (CI pending since {}, past the 14 min median of 5 lane_ci runs; no finish recorded)\n", when(-50)),
            "- cas-merge: no CI round or review open; waiting on awaiting_merge_owner\n".to_string(),
            "Epic: unknown (1 not in a measured check, 1 waiting with no open check, 2 with an unknown check finish)\n".to_string(),
        ] {
            assert!(eta.contains(&line), "{line}{eta}");
        }
    }

    #[test]
    fn too_few_samples_print_unknown_instead_of_a_guess() {
        let (_temp, root, _env) = fixture();
        let now = Utc::now();
        let task = parked("cas-ci", &[(DeliveryReason::CiPending, 1)], now, &root);
        let eta = render_epic_eta(&root, &[task], now, 10);
        assert!(eta.contains("- cas-ci: unknown (CI pending since "), "{eta}");
        assert!(eta.contains("; CI round median needs 5 samples in the last 7 days, have 0)"), "{eta}");
        assert!(eta.contains("Epic: unknown (1 with an unknown check finish)"), "{eta}");
    }
}
