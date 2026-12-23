//! `factory_autostaff` tests that need nothing from the `cas` application.

use chrono::{DateTime, Local, Utc};
use cas_delivery::factory_autostaff::*;
use crate::test_fixtures::factory_autostaff::*;

struct FakeGithub;

impl GithubCounts for FakeGithub {
    fn merged_prs(&self, _since: DateTime<Utc>) -> Option<u64> {
        Some(4)
    }
    fn closed_issues(&self, _since: DateTime<Utc>) -> Option<u64> {
        Some(3)
    }
}

/// AC4: once a local day at 7 AM, the operator gets the four numbers.
#[tokio::test]
async fn morning_report_carries_the_four_numbers_once_a_day() {
    let fx = fixture();
    fx.policy(true, 6);
    let today = Local::now().date_naive();
    let at = |hour, minute| {
        today.and_hms_opt(hour, minute, 0).unwrap().and_local_timezone(Local).unwrap().with_timezone(&Utc)
    };
    let mut state = State::default();
    state.sample(at(1, 0), 2);
    state.sample(at(4, 0), 4);
    state.staffed.insert("cas-overnight".into(), at(4, 0));
    save_state_for_test(&fx.root, SESSION, &state);

    assert_eq!(morning_report_with(&fx.root, SESSION, at(6, 59), &FakeGithub), None);
    let report = morning_report_with(&fx.root, SESSION, at(7, 0), &FakeGithub).unwrap();
    assert_eq!((report.since, report.cap), (at(1, 0), 6));
    assert!((report.average_live - 3.0).abs() < 1e-9, "{report:?}");
    assert_eq!((report.merged_prs, report.closed_issues, report.auto_spawns), (Some(4), Some(3), 1));
    assert_eq!(morning_report_with(&fx.root, SESSION, at(7, 30), &FakeGithub), None);
}
