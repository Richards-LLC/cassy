//! Estimate only reviews with a live claim and a matching observed start.

use std::path::Path;

use cas_store::{DeliveryReason, QualityPayload};
use cas_types::Task;
use chrono::{DateTime, Duration, Utc};

use crate::quality_ledger::estimates::{MIN_REFERENCES, percentile};
use cas_runtime::fs_stamp::{eastern, eastern_time};

const WINDOW_DAYS: i64 = 7;

/// The measured median of one check over the window.
struct Median {
    minutes: Option<f64>,
    samples: usize,
}

const CHECK: &str = "task_verifier";

fn median(root: &Path, now: DateTime<Utc>) -> Median {
    // Provenance upgrades append a companion to the same verification.
    let mut seen = std::collections::HashSet::new();
    let events =
        cas_store::quality_check_samples_since(root, CHECK, now - Duration::days(WINDOW_DAYS))
            .unwrap_or_default();
    let superseded: std::collections::HashSet<_> = events
        .iter()
        .filter(|event| event.occurred_at <= now)
        .filter_map(|event| match &event.payload {
            QualityPayload::CheckRun {
                review: Some(review),
                ..
            } => review.supersedes.clone(),
            _ => None,
        })
        .collect();
    let mut minutes: Vec<f64> = events
        .into_iter()
        .filter(|event| event.occurred_at <= now && !superseded.contains(&event.id))
        .filter_map(|event| match event.payload {
            QualityPayload::CheckRun {
                review,
                minutes: Some(minutes),
                ..
            } if minutes.is_finite() && minutes > 0.0 => {
                let id = review.map_or(event.id, |review| review.verification_id);
                seen.insert(id).then_some(minutes)
            }
            _ => None,
        })
        .collect();
    minutes.sort_by(f64::total_cmp);
    Median {
        samples: minutes.len(),
        minutes: (minutes.len() >= MIN_REFERENCES).then(|| percentile(&minutes, 0.5)),
    }
}

fn review_finish(
    root: &Path,
    task: &Task,
    now: DateTime<Utc>,
    median: &Median,
) -> Result<DateTime<Utc>, String> {
    let row = cas_store::delivery_reasons_for_task(root, &task.id)
        .ok()
        .and_then(|mut rows| rows.pop())
        .ok_or_else(|| task.status.to_string())?;
    if row.reason != DeliveryReason::VerifierRunning.code() {
        return Err(row.reason);
    }
    let claimed = cas_store::get_latest_verification_dispatch(root, &task.id)
        .ok()
        .flatten()
        .is_some_and(|dispatch| {
            dispatch.state == cas_types::VerificationDispatchState::Claimed
                && dispatch.is_live_at(now)
                && row.detail.as_deref() == Some(dispatch.id.as_str())
                && dispatch.verifier_agent_id.as_deref() == Some(row.actor.as_str())
                && dispatch.requested_at <= row.at
                && row.at <= now
        });
    if !claimed {
        return Err("verifier_running without a current matching claim".into());
    }
    let minutes = median.minutes.ok_or_else(|| {
        format!(
            "{CHECK} median needs {MIN_REFERENCES} samples in the last {WINDOW_DAYS} days, have {}",
            median.samples
        )
    })?;
    Duration::try_seconds((minutes * 60.0).round() as i64)
        .and_then(|duration| row.at.checked_add_signed(duration))
        .filter(|finish| *finish > now)
        .ok_or_else(|| "review reached its typical duration".into())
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

/// Concurrent reviews finish at the latest measured time. One unknown child
/// makes the whole epic unknown, even if that child is outside the displayed page.
pub fn render_epic_eta(
    root: &Path,
    subtasks: &[Task],
    now: DateTime<Utc>,
    max_children: usize,
) -> String {
    let open: Vec<_> = subtasks.iter().filter(|task| !task.is_terminal()).collect();
    if open.is_empty() {
        return String::new();
    }
    let review = median(root, now);
    let mut out = format!(
        "\nETA (local quality ledger, {CHECK}, {} distinct samples in {WINDOW_DAYS} days):\n",
        review.samples
    );
    let render = |result: &Result<DateTime<Utc>, String>| match result {
        Ok(finish) => format!(
            "{} ({:.1} min median)",
            at(*finish, now),
            review.minutes.unwrap()
        ),
        Err(reason) => format!("unknown ({reason})"),
    };
    let mut epic = Ok(now);
    for (index, task) in open.iter().enumerate() {
        let finish = review_finish(root, task, now, &review);
        if index < max_children {
            out.push_str(&format!("- {}: {}\n", task.id, render(&finish)));
        }
        epic = epic.and_then(|latest| finish.map(|time| latest.max(time)));
    }
    if open.len() > max_children {
        out.push_str(&format!(
            "- +{} more (factory action=epic_status full=true)\n",
            open.len() - max_children
        ));
    }
    out.push_str(&format!("Epic: {}\n", render(&epic)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality_ledger::emit;
    use cas_store::{CheckOutcome, CheckStage, NewQualityEvent};
    use cas_types::TaskStatus;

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

    fn child(id: &str, status: TaskStatus, reason: DeliveryReason, root: &Path) -> Task {
        let mut task = Task::new(id.into(), id.into());
        task.status = status;
        cas_store::note_delivery_reason(root, id, &reason, None, "test");
        task
    }

    fn review_sample(root: &Path, key: String, minutes: f64, at: DateTime<Utc>) {
        let mut event = NewQualityEvent::new(
            key.clone(),
            QualityPayload::CheckRun {
                review: Some(cas_store::ReviewEvidence {
                    verification_id: key.split('|').next().unwrap().into(),
                    cycle_id: None,
                    provenance: "independent".into(),
                    supersedes: None,
                }),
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
    fn only_live_reviews_with_distinct_samples_have_a_finish() {
        let (_temp, root, _env) = fixture();
        let mut task = Task::new("cas-review".into(), "Review".into());
        task.status = TaskStatus::AwaitingMerge;
        task.pending_verification = true;
        crate::store::open_task_store(&root)
            .unwrap()
            .add(&task)
            .unwrap();
        let dispatch = cas_store::create_verification_dispatch(
            &root,
            &task.id,
            "worker",
            "owner",
            Utc::now() + Duration::hours(1),
        )
        .unwrap();
        cas_store::claim_verification_dispatch(&root, &task.id, "owner", "verifier", "capability")
            .unwrap();
        cas_store::note_delivery_reason(
            &root,
            &task.id,
            &DeliveryReason::VerifierRunning,
            Some(&dispatch.id),
            "verifier",
        );
        let start = cas_store::delivery_reasons_for_task(&root, &task.id)
            .unwrap()
            .pop()
            .unwrap()
            .at;
        let now = start + Duration::minutes(2);
        let eta = |when| render_epic_eta(&root, std::slice::from_ref(&task), when, 1);
        for index in 0..4 {
            review_sample(&root, format!("review-{index}"), 11.0, start);
        }
        review_sample(&root, "review-0|upgrade".into(), 11.0, start);
        review_sample(&root, "old".into(), 9.0, start - Duration::days(8));
        assert!(eta(now).contains(
            "Epic: unknown (task_verifier median needs 5 samples in the last 7 days, have 4)"
        ));
        review_sample(&root, "review-4".into(), 11.0, start);
        let measured = eta(now);
        assert!(
            measured.contains("local quality ledger, task_verifier, 5 distinct samples"),
            "{measured}"
        );
        assert!(
            measured.contains(&format!("Epic: {}", at(start + Duration::minutes(11), now))),
            "{measured}"
        );
        assert!(
            eta(start + Duration::minutes(11))
                .contains("Epic: unknown (review reached its typical duration)")
        );
        assert!(
            cas_store::release_failed_verifier_dispatch(&root, &dispatch.id, "verifier", "failed")
                .unwrap()
        );
        assert!(
            eta(now).contains("Epic: unknown (verifier_running without a current matching claim)")
        );
    }

    #[test]
    fn pending_and_ambiguous_holds_keep_their_reason() {
        let (_temp, root, _env) = fixture();
        let children = [
            child(
                "cas-ci",
                TaskStatus::AwaitingMerge,
                DeliveryReason::CiPending,
                &root,
            ),
            child(
                "cas-hold",
                TaskStatus::AwaitingMerge,
                DeliveryReason::held("G-178"),
                &root,
            ),
        ];
        let eta = render_epic_eta(&root, &children, Utc::now(), 10);
        assert!(
            eta.contains("- cas-ci: unknown (ci_pending)")
                && eta.contains("- cas-hold: unknown (held:G-178)")
                && eta.contains("Epic: unknown"),
            "{eta}"
        );
    }
}
