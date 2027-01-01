//! Measured ETA for `factory action=epic_status` (cas-da4b).
//!
//! Read-only and local. A review finishes at the live verifier claim's start
//! plus the median of the last seven days of recorded `task_verifier` runs.
//! No local record says when a CI run started, so pending CI has no finish
//! time; nor does a review that is unclaimed, past its median or short of
//! samples. Those are "unknown", never a guess.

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
    let mut reviews = std::collections::HashSet::new();
    let mut minutes: Vec<f64> = cas_store::quality_check_samples_since(root, check_id, since)
        .unwrap_or_default()
        .into_iter()
        .filter(|event| match &event.payload {
            QualityPayload::CheckRun { review: Some(review), .. } => reviews.insert(review.verification_id.clone()),
            _ => true,
        })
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

/// A check an open child waits on: when it typically finishes, if that is
/// known, and the evidence either way.
struct Check {
    finish: Option<DateTime<Utc>>,
    evidence: String,
}

enum Standing {
    Checking(Vec<Check>),
    /// Parked on a recorded reason that does not say which check, if any, is open.
    Waiting(String),
    /// Not parked and nothing open: its remaining work has no measured step.
    Working,
}

fn standing(root: &Path, task: &Task, ci: &Median, review: &Median, now: DateTime<Utc>) -> Standing {
    let latest = cas_store::delivery_reasons_for_task(root, &task.id)
        .ok()
        .and_then(|rows| rows.into_iter().last())
        .map(|row| row.reason);
    let reason = latest.as_deref().and_then(DeliveryReason::parse);
    let mut checks = Vec::new();
    // The row records when a merge was refused, not when the run started.
    if reason == Some(DeliveryReason::CiPending) {
        checks.push(Check { finish: None, evidence: format!("CI pending, start not observed; {}", ci.text()) });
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
        let since = cas_store::live_review_started_at(root, &task.id, now).ok().flatten();
        checks.push(review_check(since, review, now));
    }
    if !checks.is_empty() {
        Standing::Checking(checks)
    } else if task.status == TaskStatus::AwaitingMerge {
        Standing::Waiting(latest.unwrap_or_else(|| "parked".into()))
    } else {
        Standing::Working
    }
}

/// `14` or `3.2`: the median as measured, without a false decimal.
fn minutes_text(minutes: f64) -> String {
    format!("{minutes:.1}").trim_end_matches(".0").to_string()
}

impl Median {
    fn text(&self) -> String {
        match self.minutes {
            Some(minutes) => format!(
                "{} min median of {} {} runs",
                minutes_text(minutes),
                self.samples,
                self.check_id
            ),
            None => format!(
                "{} median needs {MIN_REFERENCES} samples in the last {WINDOW_DAYS} days, have {}",
                self.check_id, self.samples
            ),
        }
    }
}

fn review_check(since: Option<DateTime<Utc>>, median: &Median, now: DateTime<Utc>) -> Check {
    let measured = median.text();
    let Some(since) = since else {
        return Check { finish: None, evidence: format!("review pending, no live verifier claim; {measured}") };
    };
    let seen = format!("review running since {}", at(since, now));
    let finish = median
        .minutes
        .map(|minutes| since + Duration::seconds((minutes * 60.0).round() as i64));
    match finish {
        Some(finish) if finish > now => Check { finish: Some(finish), evidence: format!("{seen}, {measured}") },
        Some(_) => Check { finish: None, evidence: format!("{seen}, past the {measured}; no finish recorded") },
        None => Check { finish: None, evidence: format!("{seen}; {measured}") },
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
        match standing(root, task, &ci, &review, now) {
            Standing::Working => working += 1,
            Standing::Waiting(reason) => {
                waiting += 1;
                lines.push(format!(
                    "- {}: unknown (waiting on {reason}; no running check observed)\n",
                    task.id
                ));
            }
            Standing::Checking(checks) => {
                // Open checks run side by side, so the last one decides.
                let done = checks
                    .iter()
                    .map(|check| check.finish)
                    .collect::<Option<Vec<_>>>()
                    .and_then(|times| times.into_iter().max());
                let when = done.map_or_else(|| "unknown".to_string(), |done| at(done, now));
                let evidence: Vec<_> = checks.into_iter().map(|check| check.evidence).collect();
                let line = format!("{}: {when} ({})", task.id, evidence.join("; "));
                lines.push(format!("- {line}\n"));
                match done {
                    Some(done) => finishes.push((done, line)),
                    None => unknown += 1,
                }
            }
        }
    }

    let mut out = format!(
        "\nETA for open checks (live claim start + {WINDOW_DAYS}-day median of passing runs in the local quality ledger):\n"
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
        (waiting, "waiting with no running check observed"),
        (unknown, "with an unknown check finish"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, state)| format!("{count} {state}"))
    .collect();
    match finishes.into_iter().max() {
        Some((_, line)) if unmeasured.is_empty() => out.push_str(&format!(
            "Epic: last open check is {line}; the steps after it are not estimated\n"
        )),
        _ => out.push_str(&format!("Epic: unknown ({})\n", unmeasured.join(", "))),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality_ledger::emit;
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

    fn parked(id: &str, reason: DeliveryReason, root: &Path) -> Task {
        let mut task = Task::new(id.into(), id.into());
        task.status = TaskStatus::AwaitingMerge;
        crate::store::open_task_store(root).unwrap().add(&task).unwrap();
        cas_store::note_delivery_reason(root, id, &reason, None, "test");
        task
    }

    /// A parked child whose review a verifier has claimed, with its dispatch and start.
    fn reviewing(id: &str, root: &Path) -> (Task, String, DateTime<Utc>) {
        let task = parked(id, DeliveryReason::VerifierRunning, root);
        let owner = format!("owner-{id}");
        let deadline = Utc::now() + Duration::hours(1);
        let dispatch = cas_store::create_verification_dispatch(root, id, &owner, &owner, deadline).unwrap();
        cas_store::issue_server_verifier_handoff(root, id, &dispatch.id, &owner, id).unwrap();
        let claim = cas_store::bind_server_verifier_handoff(root, &owner, &format!("verifier-{id}")).unwrap();
        (task, dispatch.id, claim.bound_at.unwrap())
    }

    fn review_event(key: String, minutes: f64, at: DateTime<Utc>) -> NewQualityEvent {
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
        event
    }

    fn review_sample(root: &Path, key: String, minutes: f64, at: DateTime<Utc>) {
        assert!(emit(root, &review_event(key, minutes, at)));
    }

    #[test]
    fn only_a_live_review_claim_within_its_median_gets_a_finish_time() {
        let (_temp, root, _env) = fixture();
        let start = Utc::now();
        for minutes in [7.0, 9.0, 11.0, 13.0, 15.0] {
            review_sample(&root, format!("new|{minutes}"), minutes, start - Duration::hours(1));
            review_sample(&root, format!("old|{minutes}"), 40.0, start - Duration::days(8));
        }
        let (slow, dispatch, since) = reviewing("cas-slow", &root);
        let now = since + Duration::minutes(5);
        let line = format!(
            "cas-slow: {} (review running since {}, 11 min median of 5 task_verifier runs)",
            at(since + Duration::minutes(11), now),
            at(since, now)
        );
        let eta = |tasks: &[Task], now, max| render_epic_eta(&root, tasks, now, max);

        // The deciding child's evidence stays when its own row is cut.
        let cut = eta(std::slice::from_ref(&slow), now, 0);
        assert!(!cut.contains("- cas-slow"), "{cut}");
        assert!(cut.contains(&format!("Epic: last open check is {line};")), "{cut}");

        let stalled = eta(std::slice::from_ref(&slow), since + Duration::minutes(50), 10);
        assert!(stalled.contains("- cas-slow: unknown (review running since"), "{stalled}");
        assert!(stalled.contains("past the 11 min median of 5 task_verifier runs; no finish recorded"), "{stalled}");

        // Refusal rows for CI and a gate hold carry no run start.
        let children = [
            slow.clone(),
            parked("cas-ci", DeliveryReason::CiPending, &root),
            parked("cas-gate", DeliveryReason::held("G-178"), &root),
            Task::new("cas-wip".into(), "still working".into()),
        ];
        let mixed = eta(&children, now, 10);
        for expected in [
            format!("- {line}\n"),
            "- cas-ci: unknown (CI pending, start not observed; lane_ci median needs 5 samples in the last 7 days, have 0)\n".into(),
            "- cas-gate: unknown (waiting on held:G-178; no running check observed)\n".into(),
            "Epic: unknown (1 not in a measured check, 1 waiting with no running check observed, 1 with an unknown check finish)\n".into(),
        ] {
            assert!(mixed.contains(&expected), "{expected}{mixed}");
        }

        assert!(cas_store::release_failed_verifier_dispatch(&root, &dispatch, "verifier-cas-slow", "exit 1").unwrap());
        let released = eta(&[slow], now, 10);
        assert!(released.contains("- cas-slow: unknown (review pending, no live verifier claim;"), "{released}");
    }

    #[test]
    fn a_superseded_review_row_is_not_a_second_sample() {
        let (_temp, root, _env) = fixture();
        let now = Utc::now();
        for index in 0..4 {
            review_sample(&root, format!("review|{index}"), 9.0, now);
        }
        let original = cas_store::quality_events_between(&root, None, None).unwrap()[0].id.clone();
        let mut companion = review_event("companion".into(), 9.0, now);
        if let QualityPayload::CheckRun { review, .. } = &mut companion.payload {
            *review = Some(cas_store::ReviewEvidence {
                verification_id: "ver-1".into(),
                cycle_id: None,
                provenance: "independent".into(),
                supersedes: Some(original),
            });
        }
        assert!(emit(&root, &companion));
        let (task, _, since) = reviewing("cas-review", &root);
        let eta = render_epic_eta(&root, &[task], since, 10);
        assert!(eta.contains("- cas-review: unknown (review running since"), "{eta}");
        assert!(eta.contains("task_verifier median needs 5 samples in the last 7 days, have 4)"), "{eta}");
    }
}
