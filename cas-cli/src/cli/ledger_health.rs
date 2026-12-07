//! Sensor health: every measurement the report relies on, classified once.
//! OK means it measured something; EMPTY means zero samples in the window (so a
//! zero is not a finding); BROKEN means the input is missing, unattributable or
//! impossible, so the number beside it cannot be trusted.
use std::fmt::Write;

use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;

use super::sensors::Sensors;
use super::{LedgerReport, Measure};

/// Longest a measured process (CI job, merge queue, verifier, release step) may
/// run before its sample is a sensor fault.
const IMPOSSIBLE_PROCESS_MINUTES: f64 = 7.0 * 24.0 * 60.0;

/// A task's duration runs from its first claim to its close on the wall clock,
/// so a task parked for weeks is a real span of any type. The only impossible
/// one is longer than the product has existed (Cassy's first commit), which is
/// what a default or zero timestamp produces.
const TASK_DURATION_PREFIX: &str = "task_duration:";

fn product_age_minutes(now: DateTime<Utc>) -> f64 {
    let first_commit = Utc.with_ymd_and_hms(2026, 3, 11, 14, 0, 40).single();
    first_commit.map_or(f64::INFINITY, |at| (now - at).num_seconds() as f64 / 60.0)
}

/// A wake whose actor is in neither the agent store nor a retirement event has
/// no retained input the replay could read, so its gap is history, not a fault.
pub(super) const UNRECOVERABLE_WAKE: &str = "actor_identity_not_retained";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Health {
    Ok,
    Empty,
    Broken,
}

impl Health {
    fn label(self) -> &'static str {
        match self {
            Health::Ok => "OK",
            Health::Empty => "EMPTY",
            Health::Broken => "BROKEN",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct SensorHealth {
    pub sensor: &'static str,
    pub state: Health,
    pub reason: String,
}

fn row(sensor: &'static str, state: Health, reason: impl Into<String>) -> SensorHealth {
    SensorHealth { sensor, state, reason: reason.into() }
}

fn parks(sensors: &Sensors) -> SensorHealth {
    match &sensors.park_to_train_merge {
        Measure::Unknown { unknown } if unknown.contains("no retained first parks") => row("park_to_train_merge", Health::Empty, unknown.clone()),
        Measure::Unknown { unknown } => row("park_to_train_merge", Health::Broken, unknown.clone()),
        Measure::Known(p) if p.first_parks == 0 => row("park_to_train_merge", Health::Empty, "no first parks in the window"),
        Measure::Known(p) if p.merged == 0 => row("park_to_train_merge", Health::Broken, format!("0 of {} first parks merged", p.first_parks)),
        Measure::Known(p) => row("park_to_train_merge", Health::Ok, format!("{} of {} first parks merged", p.merged, p.first_parks)),
    }
}

pub(super) fn assess(report: &LedgerReport) -> Vec<SensorHealth> {
    let mut rows = vec![parks(&report.sensors)];

    let t = &report.turns;
    rows.push(if t.wakes == 0 {
        row("turn_usage", Health::Empty, "no model turns in the window")
    } else if t.missing_tokens > 0 || t.missing_minutes > 0 {
        row("turn_usage", Health::Broken, format!("{} turn(s) without tokens, {} without minutes", t.missing_tokens, t.missing_minutes))
    } else {
        row("turn_usage", Health::Ok, format!("{} turns measured", t.wakes))
    });

    let (history, faults): (Vec<_>, Vec<_>) = report.wake_classification_missing_inputs.iter().partition(|(why, _)| why.as_str() == UNRECOVERABLE_WAKE);
    let unknown_wakes: usize = faults.iter().map(|(_, n)| **n).sum();
    let history_wakes: usize = history.iter().map(|(_, n)| **n).sum();
    rows.push(if unknown_wakes > 0 {
        row(
            "wake_classification",
            Health::Broken,
            format!(
                "{unknown_wakes} wake(s) without a notice kind ({})",
                faults.iter().map(|(why, n)| format!("{why} {n}")).collect::<Vec<_>>().join(", ")
            ),
        )
    } else if history_wakes > 0 {
        row("wake_classification", Health::Ok, format!("{history_wakes} earlier wake(s) cannot be classified: {UNRECOVERABLE_WAKE}"))
    } else {
        row("wake_classification", Health::Ok, "every wake has a notice kind")
    });

    let c = &report.spend_coverage;
    rows.push(if c.turns == 0 {
        row("turn_spend", Health::Empty, "no model turns in the window")
    } else {
        let state = if c.with_model < c.turns.div_ceil(2) { Health::Broken } else { Health::Ok };
        row("turn_spend", state, format!("{} of {} turns carry model identity, {} carry a task", c.with_model, c.turns, c.with_task))
    });

    for scorer in &report.scorers {
        if let Some(why) = &scorer.unavailable {
            rows.push(row(scorer.name, Health::Broken, why.clone()));
        } else if scorer.scored == 0 {
            rows.push(row(scorer.name, Health::Empty, "0 subjects scored in the window"));
        } else {
            rows.push(row(scorer.name, Health::Ok, format!("{} scored, {} hit(s)", scorer.scored, scorer.hits.len())));
        }
    }

    rows.push(if report.features.is_empty() {
        row("feature_feedback", Health::Empty, format!("no feedback rows with known scope ({} unscoped excluded)", report.excluded_unscoped_measurements))
    } else {
        row("feature_feedback", Health::Ok, format!("{} feature(s) with verdicts", report.features.len()))
    });

    let task_limit = product_age_minutes(report.to.unwrap_or_else(Utc::now));
    let impossible: Vec<String> = report
        .check_cohorts
        .iter()
        .filter_map(|c| {
            let (limit, bound) = if c.check_id.starts_with(TASK_DURATION_PREFIX) {
                (task_limit, "older than the product")
            } else {
                (IMPOSSIBLE_PROCESS_MINUTES, "over a week")
            };
            let longest = c.row.max_minutes.filter(|m| !m.is_finite() || *m > limit)?;
            Some(format!("{} {}: one sample of {longest:.0} min ({bound})", c.project, c.check_id))
        })
        .collect();
    rows.push(if impossible.is_empty() {
        row("durations", Health::Ok, "no sample longer than its process or the product allows")
    } else {
        row("durations", Health::Broken, impossible.join("; "))
    });
    rows
}

/// Anything that is not OK, then the OK rows, one line each.
pub(super) fn render(out: &mut String, health: &[SensorHealth]) {
    let bad = health.iter().filter(|h| h.state != Health::Ok).count();
    let _ = writeln!(out, "\nSensor health: {bad} of {} need attention", health.len());
    for state in [Health::Broken, Health::Empty, Health::Ok] {
        for h in health.iter().filter(|h| h.state == state) {
            let _ = writeln!(out, "  {:<6} {}: {}", state.label(), h.sensor, h.reason);
        }
    }
}
