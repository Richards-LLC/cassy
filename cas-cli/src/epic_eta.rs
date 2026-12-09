//! Measured ETA for `factory action=epic_status` (cas-da4b).
//!
//! Read-only and local: the queued steps of each parked child come from its
//! delivery reasons and verification dispatches in `cas.db`, and each step is
//! priced at the median of the last seven days of recorded `lane_ci` and
//! `task_verifier` runs. Too few samples print "unknown", never a guess.

use std::path::Path;

use cas_store::{DeliveryReason, QualityPayload};
use cas_types::{Task, TaskStatus};
use chrono::{DateTime, Duration, Utc};

use crate::cli::release_report::{eastern, eastern_time};
use crate::quality_ledger::estimates::{MIN_REFERENCES, percentile};

const WINDOW_DAYS: i64 = 7;
const SAMPLE_LIMIT: usize = 200;

/// The measured median of one check over the window.
struct Median {
    minutes: Option<f64>,
    samples: usize,
}

fn median(root: &Path, check_id: &str, now: DateTime<Utc>) -> Median {
    let since = now - Duration::days(WINDOW_DAYS);
    let mut minutes: Vec<f64> = cas_store::quality_check_samples(root, check_id, SAMPLE_LIMIT)
        .unwrap_or_default()
        .into_iter()
        .filter(|event| event.occurred_at >= since)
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
        samples: minutes.len(),
        minutes: (minutes.len() >= MIN_REFERENCES).then(|| percentile(&minutes, 0.5)),
    }
}

/// The queued steps one parked delivery still waits on.
#[derive(Clone, Copy, Default)]
struct Steps {
    ci_rounds: usize,
    reviews: usize,
}

impl Steps {
    fn is_empty(self) -> bool {
        self.ci_rounds == 0 && self.reviews == 0
    }
}

enum Standing {
    Queued(Steps),
    /// Parked with no queued CI round or review: the delivery reason it waits on.
    Waiting(String),
}

fn standing(root: &Path, task: &Task) -> Standing {
    let latest = cas_store::delivery_reasons_for_task(root, &task.id)
        .ok()
        .and_then(|rows| rows.into_iter().last())
        .map(|row| row.reason);
    let reason = latest.as_deref().and_then(DeliveryReason::parse);
    let mut steps = Steps::default();
    // G-178: a gate run is in flight on the merge target, which is a CI round.
    if reason == Some(DeliveryReason::CiPending) || reason == Some(DeliveryReason::held("G-178")) {
        steps.ci_rounds = 1;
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
        steps.reviews = 1;
    }
    if steps.is_empty() {
        Standing::Waiting(latest.unwrap_or_else(|| "parked".into()))
    } else {
        Standing::Queued(steps)
    }
}

/// `14` or `3.2`: the median as measured, without a false decimal.
fn minutes_text(minutes: f64) -> String {
    format!("{minutes:.1}").trim_end_matches(".0").to_string()
}

/// The minutes the steps take at the measured medians, with the inputs
/// labelled; or why a needed median is not known yet.
fn price(steps: Steps, ci: &Median, review: &Median) -> Result<(f64, String), String> {
    let mut minutes = 0.0;
    let mut inputs = Vec::new();
    let mut missing = Vec::new();
    for (count, one, many, median) in [
        (steps.ci_rounds, "CI round", "CI rounds", ci),
        (steps.reviews, "review", "reviews", review),
    ] {
        if count == 0 {
            continue;
        }
        match median.minutes {
            Some(each) => {
                minutes += count as f64 * each;
                inputs.push(format!(
                    "{count} {} at {} min median",
                    if count == 1 { one } else { many },
                    minutes_text(each)
                ));
            }
            None => missing.push(format!(
                "{one} median needs {MIN_REFERENCES} samples in the last {WINDOW_DAYS} days, have {}",
                median.samples
            )),
        }
    }
    if missing.is_empty() {
        Ok((minutes, inputs.join(", ")))
    } else {
        Err(missing.join("; "))
    }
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

fn eta_text(steps: Steps, ci: &Median, review: &Median, now: DateTime<Utc>) -> String {
    match price(steps, ci, review) {
        Ok((minutes, inputs)) => {
            format!(
                "{} ({inputs})",
                at(
                    now + Duration::seconds((minutes * 60.0).round() as i64),
                    now
                )
            )
        }
        Err(missing) => format!("unknown ({missing})"),
    }
}

/// The `epic_status` ETA block: one line per parked child (at most
/// `max_children`), then the epic's. Empty when no child is open.
pub(crate) fn render_epic_eta(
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
    let parked: Vec<(&Task, Standing)> = open
        .iter()
        .filter(|task| task.status == TaskStatus::AwaitingMerge)
        .map(|task| (*task, standing(root, task)))
        .collect();
    let working = open.len() - parked.len();

    let mut out =
        format!("\nETA (measured medians of the last {WINDOW_DAYS} days, steps summed):\n");
    let mut total = Steps::default();
    for (task, standing) in parked.iter().take(max_children) {
        match standing {
            Standing::Queued(steps) => {
                out.push_str(&format!(
                    "- {}: {}\n",
                    task.id,
                    eta_text(*steps, &ci, &review, now)
                ));
            }
            Standing::Waiting(reason) => {
                out.push_str(&format!(
                    "- {}: no CI round or review queued; waiting on {reason}\n",
                    task.id
                ));
            }
        }
    }
    if parked.len() > max_children {
        out.push_str(&format!(
            "- +{} more parked (factory action=epic_status full=true)\n",
            parked.len() - max_children
        ));
    }
    for (_, standing) in &parked {
        if let Standing::Queued(steps) = standing {
            total.ci_rounds += steps.ci_rounds;
            total.reviews += steps.reviews;
        }
    }
    let tail = if working > 0 {
        format!("; {working} not parked yet, not estimated")
    } else {
        String::new()
    };
    if total.is_empty() {
        if working > 0 {
            out.push_str(&format!("Epic: unknown ({working} not parked yet)\n"));
        } else {
            out.push_str("Epic: no CI round or review queued\n");
        }
    } else {
        out.push_str(&format!(
            "Epic: {}{tail}\n",
            eta_text(total, &ci, &review, now)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality_ledger::{Check, check_run, estimates::record_pipeline_completion};
    use cas_store::{CheckOutcome, CheckStage};

    fn fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        crate::test_support::TestEnvGuard,
    ) {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        env.set("CAS_ROOT", &root);
        (temp, root, env)
    }

    fn parked(id: &str, reason: DeliveryReason, root: &Path) -> Task {
        let mut task = Task::new(id.into(), id.into());
        task.status = TaskStatus::AwaitingMerge;
        cas_store::note_delivery_reason(root, id, &reason, None, "test");
        task
    }

    #[test]
    fn a_child_in_ci_and_a_pending_review_are_priced_at_the_measured_medians() {
        let (_temp, root, _env) = fixture();
        let now = Utc::now();
        // Five lane CI runs (median 14 min) and five reviews (median 9 min).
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
        for (index, minutes) in [7.0, 8.0, 9.0, 10.0, 11.0].into_iter().enumerate() {
            check_run(
                &root,
                Check {
                    natural_key: format!("review-sample|{index}"),
                    check_id: "task_verifier",
                    stage: CheckStage::Verifier,
                    outcome: CheckOutcome::Pass,
                    task_id: None,
                    sha: None,
                    minutes: Some(minutes),
                    link: None,
                    actor: None,
                },
            );
        }
        let children = [
            parked("cas-ci", DeliveryReason::CiPending, &root),
            parked("cas-review", DeliveryReason::VerifierRunning, &root),
            parked("cas-merge", DeliveryReason::AwaitingMergeOwner, &root),
            Task::new("cas-wip".into(), "still working".into()),
        ];

        let eta = render_epic_eta(&root, &children, now, 10);
        let when = |minutes| at(now + Duration::minutes(minutes), now);
        assert!(
            eta.contains(&format!(
                "- cas-ci: {} (1 CI round at 14 min median)",
                when(14)
            )),
            "{eta}"
        );
        assert!(
            eta.contains(&format!(
                "- cas-review: {} (1 review at 9 min median)",
                when(9)
            )),
            "{eta}"
        );
        assert!(
            eta.contains(
                "- cas-merge: no CI round or review queued; waiting on awaiting_merge_owner"
            ),
            "{eta}"
        );
        assert!(
            eta.contains(&format!(
                "Epic: {} (1 CI round at 14 min median, 1 review at 9 min median); 1 not parked yet, not estimated",
                when(23)
            )),
            "{eta}"
        );
    }

    #[test]
    fn too_few_samples_print_unknown_instead_of_a_guess() {
        let (_temp, root, _env) = fixture();
        let child = parked("cas-ci", DeliveryReason::CiPending, &root);
        let eta = render_epic_eta(&root, &[child], Utc::now(), 10);
        assert!(
            eta.contains(
                "- cas-ci: unknown (CI round median needs 5 samples in the last 7 days, have 0)"
            ),
            "{eta}"
        );
        assert!(
            eta.contains("Epic: unknown (CI round median needs 5 samples"),
            "{eta}"
        );
    }
}
