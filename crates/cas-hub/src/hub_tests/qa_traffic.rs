//! `qa_traffic` tests that need nothing from the `cas` application.

use chrono::NaiveDate;
use crate::hub::usage::{UsageCount, UsageLedger, journey_totals};
use cas_delivery::qa_traffic::*;

fn totals(ledger: &UsageLedger, today: NaiveDate) -> JourneyTotals {
    JourneyTotals { today, window_days: 30, counts: journey_totals(ledger, today, 30) }
}

fn record_usage(ledger: &mut UsageLedger, device: &str, day: &str, counts: &[(&str, &str, u64)]) {
    let actions = counts
        .iter()
        .map(|&(action, journey, count)| {
            (
                action.to_owned(),
                UsageCount {
                    journey: journey.to_owned(),
                    count,
                },
            )
        })
        .collect();
    ledger
        .devices
        .insert(device.to_owned(), [(day.to_owned(), actions)].into());
}

#[test]
fn shares_rank_journeys_and_write_only_traffic_lines() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let text = "version: 1\nupdated: '2026-10-21'\njourneys:\n- id: HUB-J1\n  name: Pair\n  status: live\n  traffic:\n    share_pct: null\n    basis: 'Accepted debt: not instrumented.'\n  spec: a.ts\n- id: HUB-J5\n  name: Reply\n  status: live\n  # kept comment\n  traffic: {share_pct: null}\n- id: OLD\n  status: dead\n  status_reason: gone\n";
    let registry = cas_factory_ops::qa_registry::parse(text).unwrap();
    let mut ledger = UsageLedger::default();
    record_usage(&mut ledger, "a", "2026-10-26", &[("reply.typed", "HUB-J5", 3), ("pair.code", "HUB-J1", 1)]);
    record_usage(&mut ledger, "b", "2026-10-26", &[("reply.typed", "HUB-J5", 4), ("other.thing", "HUB-J99", 2)]);
    let today = NaiveDate::from_ymd_opt(2026, 10, 26).unwrap();
    let report = report(&registry, totals(&ledger, today));
    assert_eq!(report.actions, 8);
    assert_eq!(report.journeys.iter().map(|j| (j.id.as_str(), j.share_pct)).collect::<Vec<_>>(), vec![("HUB-J5", 87.5), ("HUB-J1", 12.5)]);
    assert_eq!(report.unregistered.get("HUB-J99"), Some(&2));
    let written = apply(text, &report).unwrap();
    assert!(written.contains("updated: '2026-10-26'\ntraffic_snapshot: {as_of: '2026-10-26', window_days: 30, actions: 8, source: Commander usage counter}\n"));
    assert!(written.contains("  traffic:\n    share_pct: 12.5\n    basis: 1 of 8 counted Commander actions in the 30 days to 2026-10-26\n    source: Commander usage counter\n  spec: a.ts\n"));
    assert!(written.contains("  # kept comment\n  traffic:\n    share_pct: 87.5\n"));
    let rewritten = cas_factory_ops::qa_registry::parse(&written).unwrap();
    assert!(rewritten.traffic_snapshot.is_some());
    let empty = cas_delivery::qa_traffic::report(&registry, totals(&UsageLedger::default(), today));
    assert!(apply(text, &empty).is_err());
}
