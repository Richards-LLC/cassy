//! Scorecard slice 3: the seven time-sink items that need more than the slice 1-2 rows.
//! Every item reads rows other producers already keep. What no producer records is reported
//! as an explicit count or reason; it is never folded into a zero.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result};
use cas_store::{CheckOutcome, CheckStage, QualityEvent, QualityPayload};
use cas_types::{Agent, AgentRole};
use chrono::NaiveDateTime;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;

use super::delivery::{self, DeliveryWaterfall};
use super::{
    Distribution, Lease, Measure, Published, Span, Time, Waterfall, clipped, leases, measured,
    minutes, parse_time, release_members, sensors, task_states, turn_span, unknown,
};

#[derive(Serialize)]
pub(super) struct Detail {
    delivery_waterfall: Measure<DeliveryWaterfall>,
    phase_boundaries: Measure<Boundaries>,
    worker_states: Measure<WorkerStates>,
    reminders: Measure<Reminders>,
    ci_load: Measure<CiLoad>,
    review_deliveries: Measure<ReviewDeliveries>,
    peer_action: Measure<PeerAction>,
    model_cost: Measure<ModelCost>,
}

pub(super) fn build(
    root: &Path,
    db: &Connection,
    events: &[QualityEvent],
    window: Span,
    agents: &[Agent],
    waterfall: &Measure<Waterfall>,
) -> Detail {
    let delivery_waterfall = measured(delivery::build(root, db, window));
    Detail {
        phase_boundaries: measured(boundaries(db, events, window, agents, &delivery_waterfall)),
        delivery_waterfall,
        worker_states: measured(worker_states(root, db, events, window, agents)),
        reminders: measured(reminders(db, events, window, agents)),
        ci_load: measured(ci_load(root, window)),
        review_deliveries: measured(review_deliveries(db, events, window)),
        peer_action: measured(peer_action(db, events, window)),
        model_cost: measured(model_cost(db, events, window, waterfall)),
    }
}

fn time(value: &str) -> Option<Time> {
    parse_time(value).or_else(|| {
        NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
            .ok()
            .map(|at| at.and_utc())
    })
}
fn within(at: Time, (since, until): Span) -> bool {
    since <= at && at < until
}
fn covers(spans: &[Span], a: Time, b: Time) -> bool {
    spans.iter().any(|span| span.0 <= a && b <= span.1)
}
fn earliest(map: &mut BTreeMap<String, Time>, key: String, at: Time) {
    map.entry(key)
        .and_modify(|old| *old = (*old).min(at))
        .or_insert(at);
}
fn role(agents: &[Agent], id: Option<&String>) -> &'static str {
    match agents.iter().find(|a| Some(&a.id) == id).map(|a| a.role) {
        Some(AgentRole::Worker) => "worker",
        Some(AgentRole::Supervisor) => "supervisor",
        Some(_) => "other",
        None => "unknown",
    }
}
/// Every row of one observation kind, whatever its time.
fn recorded(db: &Connection, kind: &str) -> Result<Vec<(String, Time, Value)>> {
    let mut stmt = db.prepare(
        "SELECT observation_key,occurred_at,payload FROM efficiency_observations WHERE kind=?1",
    )?;
    let rows = stmt.query_map([kind], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    rows.map(|row| {
        let (key, at, payload) = row?;
        Ok((
            key,
            time(&at).context("invalid observation timestamp")?,
            serde_json::from_str(&payload)?,
        ))
    })
    .collect()
}

// 1. Phase waterfall by boundary -------------------------------------------------------

const BOUNDARIES: [&str; 11] = [
    "created",
    "assigned",
    "first_turn",
    "first_commit",
    "park",
    "review_start",
    "review_verdict",
    "queue_enter",
    "main",
    "tag",
    "issue_closed",
];

#[derive(Serialize, Default)]
struct PhaseStats {
    /// Phases whose end boundary fell in the window.
    completed_minutes: Distribution,
    /// Start known, end unrecorded, a later boundary recorded in the window.
    missing_boundary: usize,
    /// Start known, nothing later recorded, and the task closed in the window.
    ended_here: usize,
    /// Start known, nothing later recorded, task still open: minutes to window end.
    censored: usize,
    censored_minutes: f64,
    /// End recorded before start; excluded from the distribution.
    order_violations: usize,
}
#[derive(Serialize)]
struct Boundaries {
    tasks: usize,
    tasks_with_boundary: BTreeMap<&'static str, usize>,
    phases: BTreeMap<String, PhaseStats>,
    unavailable_sources: BTreeMap<&'static str, String>,
    coverage: &'static str,
}

fn boundaries(
    db: &Connection,
    events: &[QualityEvent],
    window: Span,
    agents: &[Agent],
    deliveries: &Measure<DeliveryWaterfall>,
) -> Result<Boundaries> {
    let mut tasks = BTreeMap::<String, [Option<Time>; 11]>::new();
    let mut closed = BTreeMap::<String, Time>::new();
    let mut stmt = db.prepare("SELECT id,created_at,closed_at FROM tasks")?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })? {
        let (id, created, done) = row?;
        let created = time(&created).context("invalid task creation")?;
        if created >= window.1 {
            continue;
        }
        tasks.entry(id.clone()).or_default()[0] = Some(created);
        if let Some(at) = done.as_deref().and_then(time) {
            closed.insert(id, at);
        }
    }
    let mut unavailable = BTreeMap::new();
    let mut fill = |index: usize, found: Result<BTreeMap<String, Time>>| match found {
        Ok(found) => {
            for (task, at) in found {
                if let Some(slots) = tasks.get_mut(&task) {
                    slots[index] = Some(at);
                }
            }
        }
        Err(error) => {
            unavailable.insert(BOUNDARIES[index], error.to_string());
        }
    };
    fill(
        1,
        (|| {
            let mut stmt = db.prepare(
                "SELECT summary,created_at FROM prompt_queue WHERE summary LIKE 'Assigned task: %'",
            )?;
            let mut out = BTreeMap::new();
            for row in stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                let (summary, at) = row?;
                if let (Some(task), Some(at)) =
                    (summary.strip_prefix("Assigned task: "), time(&at))
                {
                    earliest(&mut out, task.trim().into(), at);
                }
            }
            Ok(out)
        })(),
    );
    let workers: BTreeSet<_> = agents
        .iter()
        .filter(|a| a.role == AgentRole::Worker)
        .map(|a| &a.id)
        .collect();
    let mut first_turn = BTreeMap::new();
    for event in events {
        if let (QualityPayload::Turn { .. }, Some(task), Some(actor)) =
            (&event.payload, &event.task_id, &event.actor)
            && workers.contains(actor)
        {
            earliest(
                &mut first_turn,
                task.clone(),
                turn_span(event).map_or(event.occurred_at, |span| span.0),
            );
        }
    }
    fill(2, Ok(first_turn));
    fill(
        3,
        (|| {
            let (held, _) = leases(db, window.1)?;
            let mut commits = BTreeMap::<String, Vec<Time>>::new();
            let mut stmt = db.prepare("SELECT agent_id,committed_at FROM commit_links")?;
            for row in stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })? {
                let (agent, at) = row?;
                if let Some(at) = time(&at) {
                    commits.entry(agent).or_default().push(at);
                }
            }
            let mut out = BTreeMap::new();
            for Lease { task, agent, span } in held {
                if let Some(at) = commits
                    .get(&agent)
                    .into_iter()
                    .flatten()
                    .filter(|at| span.0 <= **at && **at <= span.1)
                    .min()
                {
                    earliest(&mut out, task, *at);
                }
            }
            Ok(out)
        })(),
    );
    let parks: Result<BTreeMap<String, Time>> = sensors::parks(db)
        .map(|rows| rows.into_iter().map(|p| (p.task_id, p.parked_at)).collect());
    let parked = parks.as_ref().ok().cloned().unwrap_or_default();
    fill(4, parks);
    // A verifier or QA run recorded after the park is the delivery's review; the verdict that
    // admits it is the last pass.
    let mut runs = BTreeMap::<&String, Vec<(Option<Time>, Time, bool)>>::new();
    for event in events {
        if let (
            QualityPayload::CheckRun {
                stage: CheckStage::Verifier | CheckStage::Qa,
                outcome,
                minutes,
                ..
            },
            Some(task),
        ) = (&event.payload, &event.task_id)
        {
            let start = minutes.filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| event.occurred_at - chrono::Duration::milliseconds((n * 60_000.0) as i64));
            runs.entry(task).or_default().push((
                start,
                event.occurred_at,
                *outcome == CheckOutcome::Pass,
            ));
        }
    }
    let (mut review_start, mut review_verdict) = (BTreeMap::new(), BTreeMap::new());
    for (task, rows) in runs {
        for (start, verdict, pass) in rows
            .into_iter()
            .filter(|(_, verdict, _)| parked.get(task).is_none_or(|park| verdict >= park))
        {
            if let Some(start) = start {
                earliest(&mut review_start, task.clone(), start);
            }
            if pass {
                review_verdict
                    .entry(task.clone())
                    .and_modify(|old: &mut Time| *old = (*old).max(verdict))
                    .or_insert(verdict);
            }
        }
    }
    fill(5, Ok(review_start));
    fill(6, Ok(review_verdict));
    fill(
        7,
        match deliveries {
            Measure::Known(rows) => {
                let mut entries = BTreeMap::new();
                for (task, at) in rows.queue_entries() {
                    earliest(&mut entries, task, at);
                }
                Ok(entries)
            }
            Measure::Unknown { unknown } => Err(anyhow::anyhow!(unknown.clone())),
        },
    );
    let released = release_members(db, events);
    let published: BTreeMap<String, Published> = released
        .as_ref()
        .map(|(members, _)| members.clone())
        .unwrap_or_default();
    let reason = |basis: &str| match &released {
        Err(error) => Err(anyhow::anyhow!(error.to_string())),
        Ok((_, false)) => Err(anyhow::anyhow!("{basis}: release membership not retained")),
        Ok(_) => Ok(()),
    };
    let mut main: BTreeMap<_, _> = published.iter().filter_map(|(task, p)| Some((task.clone(), p.main?))).collect();
    if let Measure::Known(rows) = deliveries {
        for (task, at) in rows.landings() {
            earliest(&mut main, task, at);
        }
    }
    fill(8, if main.is_empty() && matches!(deliveries, Measure::Unknown { .. }) {
        reason("main").map(|()| main)
    } else { Ok(main) });
    fill(
        9,
        reason("tag").map(|()| {
            published
                .iter()
                .map(|(task, p)| (task.clone(), p.published))
                .collect()
        }),
    );
    let closures = recorded(db, "issue_closed");
    fill(
        10,
        reason("issue_closed").and_then(|()| {
            let mut by_issue = BTreeMap::new();
            for (_, at, payload) in closures? {
                if let Some(issue) = payload["issue"].as_str() {
                    earliest(&mut by_issue, issue.to_lowercase(), at);
                }
            }
            let mut out = BTreeMap::new();
            for (task, p) in &published {
                for at in p.issues.iter().filter_map(|issue| by_issue.get(issue)) {
                    earliest(&mut out, task.clone(), *at);
                }
            }
            Ok(out)
        }),
    );
    let mut out = Boundaries {
        tasks: 0,
        tasks_with_boundary: BTreeMap::new(),
        phases: BTreeMap::new(),
        unavailable_sources: unavailable,
        coverage: "Phase = adjacent recorded boundaries. Queue entry and landing use retained GitHub evidence; release membership supplies earlier landing and tag/issue evidence. Samples count when their end falls in the window.",
    };
    let mut samples = BTreeMap::<String, Vec<f64>>::new();
    for (task, at) in &tasks {
        let done = closed.get(task).copied();
        if done.is_some()
            && at
                .iter()
                .flatten()
                .copied()
                .chain(done)
                .max()
                .is_none_or(|last| last < window.0)
        {
            continue;
        }
        out.tasks += 1;
        for (i, _) in at.iter().enumerate().filter(|(_, at)| at.is_some()) {
            *out.tasks_with_boundary.entry(BOUNDARIES[i]).or_default() += 1;
        }
        for i in 0..BOUNDARIES.len() - 1 {
            let Some(from) = at[i] else { continue };
            let name = format!("{}_to_{}", BOUNDARIES[i], BOUNDARIES[i + 1]);
            let stats = out.phases.entry(name.clone()).or_default();
            match (at[i + 1], at[i + 2..].iter().flatten().next()) {
                (Some(to), _) if to < from => {
                    stats.order_violations += usize::from(within(to, window));
                }
                (Some(to), _) => {
                    if within(to, window) {
                        samples.entry(name).or_default().push(minutes((from, to)));
                    }
                }
                (None, Some(later)) => stats.missing_boundary += usize::from(within(*later, window)),
                (None, None) => match done {
                    Some(end) if end < window.1 => stats.ended_here += usize::from(end >= window.0),
                    _ => {
                        if let Some(span) = clipped((from, window.1), window) {
                            stats.censored += 1;
                            stats.censored_minutes += minutes(span);
                        }
                    }
                },
            }
        }
    }
    for (name, values) in samples {
        out.phases.entry(name).or_default().completed_minutes = Distribution::from(values);
    }
    Ok(out)
}

// 2. Cause-level worker states -----------------------------------------------------------

#[derive(Serialize, Default)]
struct StateMinutes {
    observed_alive: f64,
    compiling: f64,
    thinking: f64,
    tool_running: f64,
    thinking_or_tool_unsplit: f64,
    waiting_on_ci: f64,
    waiting_on_review: f64,
    waiting_on_supervisor: f64,
    /// Leased, out of turn, and no recorded cause.
    leased_unattributed: f64,
    idle_with_ready_work: f64,
    idle_nothing_ready: f64,
}
impl StateMinutes {
    fn add(&mut self, other: &Self) {
        self.observed_alive += other.observed_alive;
        self.compiling += other.compiling;
        self.thinking += other.thinking;
        self.tool_running += other.tool_running;
        self.thinking_or_tool_unsplit += other.thinking_or_tool_unsplit;
        self.waiting_on_ci += other.waiting_on_ci;
        self.waiting_on_review += other.waiting_on_review;
        self.waiting_on_supervisor += other.waiting_on_supervisor;
        self.leased_unattributed += other.leased_unattributed;
        self.idle_with_ready_work += other.idle_with_ready_work;
        self.idle_nothing_ready += other.idle_nothing_ready;
    }
}
#[derive(Serialize)]
struct WorkerStates {
    by_worker: BTreeMap<String, StateMinutes>,
    fleet: StateMinutes,
    checks_without_duration: usize,
    coverage: &'static str,
}

/// Spans in which some startable task sat unclaimed: created (or its last `requires-start`
/// prerequisite closed) until first claim, first start or close. Epics and gates are not worker work.
fn ready_spans(db: &Connection, until: Time) -> Result<Vec<Span>> {
    let mut closed = BTreeMap::<String, Time>::new();
    let mut startable = vec![];
    let mut stmt = db.prepare("SELECT id,created_at,closed_at,task_type FROM tasks")?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (id, created, done, kind) = row?;
        if let Some(at) = done.as_deref().and_then(time) {
            closed.insert(id.clone(), at);
        }
        if !matches!(kind.as_str(), "epic" | "gate") {
            startable.push((id, time(&created).context("invalid task creation")?));
        }
    }
    let mut gates = BTreeMap::<String, Vec<String>>::new();
    let mut stmt = db.prepare("SELECT from_id,to_id FROM dependencies WHERE dep_type='requires-start'")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (task, prerequisite) = row?;
        gates.entry(task).or_default().push(prerequisite);
    }
    let mut taken = BTreeMap::<String, Time>::new();
    let mut stmt = db.prepare("SELECT task_id,timestamp FROM task_lease_history WHERE event_type='claimed'")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (task, at) = row?;
        earliest(&mut taken, task, time(&at).context("invalid lease timestamp")?);
    }
    let mut stmt = db.prepare("SELECT entity_id,created_at FROM events WHERE event_type='task_started'")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (task, at) = row?;
        earliest(&mut taken, task, time(&at).context("invalid task start")?);
    }
    let mut spans: Vec<Span> = vec![];
    for (id, created) in startable {
        let mut from = created;
        let mut gated = false;
        for prerequisite in gates.get(&id).into_iter().flatten() {
            match closed.get(prerequisite) {
                Some(at) => from = from.max(*at),
                None => gated = true,
            }
        }
        let to = [taken.get(&id), closed.get(&id)]
            .into_iter()
            .flatten()
            .min()
            .map_or(until, |at| (*at).min(until));
        if !gated && from < to {
            spans.push((from, to));
        }
    }
    spans.sort();
    let mut merged: Vec<Span> = vec![];
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.0 <= last.1 => last.1 = last.1.max(span.1),
            _ => merged.push(span),
        }
    }
    Ok(merged)
}

fn worker_states(
    root: &Path,
    db: &Connection,
    events: &[QualityEvent],
    window: Span,
    agents: &[Agent],
) -> Result<WorkerStates> {
    let (held_all, _) = leases(db, window.1)?;
    let states = task_states(db)?;
    let parked: BTreeMap<String, Time> = sensors::parks(db)?
        .into_iter()
        .map(|p| (p.task_id, p.parked_at))
        .collect();
    let ready = ready_spans(db, window.1)?;
    let runs = crate::factory_worker_runs::spans(root)?;
    let (mut ci, mut review) = (BTreeMap::<&String, Vec<Span>>::new(), BTreeMap::<&String, Vec<Span>>::new());
    let mut checks_without_duration = 0;
    for event in events {
        let (
            QualityPayload::CheckRun {
                stage, minutes, ..
            },
            Some(task),
        ) = (&event.payload, &event.task_id)
        else {
            continue;
        };
        let into = match stage {
            CheckStage::Lane => &mut ci,
            CheckStage::Verifier | CheckStage::Qa => &mut review,
            _ => continue,
        };
        match minutes.filter(|n| n.is_finite() && *n >= 0.0) {
            Some(n) => into.entry(task).or_default().push((
                event.occurred_at - chrono::Duration::milliseconds((n * 60_000.0) as i64),
                event.occurred_at,
            )),
            None => checks_without_duration += 1,
        }
    }
    let mut out = WorkerStates {
        by_worker: BTreeMap::new(),
        fleet: StateMinutes::default(),
        checks_without_duration,
        coverage: "Partition of alive minutes: capped run, recorded tool call, unsplit turn, thinking (a timed turn outside paired calls), blocker, review or CI, lease without a cause, then idle. Incomplete call records and older turns stay unsplit. Ready work is rebuilt from creation, requires-start closure, first claim or start and close; a reopened task is not re-added.",
    };
    for agent in agents.iter().filter(|a| a.role == AgentRole::Worker) {
        let Some(alive) = clipped((agent.registered_at, agent.last_heartbeat), window) else {
            continue;
        };
        let held: Vec<&Lease> = held_all.iter().filter(|l| l.agent == agent.id).collect();
        let (mut timed, mut tools, mut unsplit) = (Vec::new(), Vec::new(), Vec::new());
        for event in events.iter().filter(|e| e.actor.as_ref() == Some(&agent.id)) {
            let Some(span) = turn_span(event) else { continue };
            let Some(visible) = clipped(span, alive) else { continue };
            if let QualityPayload::Turn { spend: Some(spend), .. } = &event.payload
                && let Some(windows) = &spend.tool_windows_ms
            {
                timed.push(visible);
                let at = |ms: u64| span.0 + chrono::Duration::milliseconds(ms as i64);
                tools.extend(windows.iter().filter_map(|&(start, end)| clipped((at(start), at(end)), visible)));
            } else {
                unsplit.push(visible);
            }
        }
        let compiling: Vec<Span> = runs
            .iter()
            .filter(|(id, name, _, _)| *id == agent.id || *name == agent.name)
            .filter_map(|(_, _, start, end)| clipped((*start, end.unwrap_or(window.1)), alive))
            .collect();
        let mut cuts = BTreeSet::from([alive.0, alive.1]);
        let mut cut = |span: Span| {
            if let Some((a, b)) = clipped(span, alive) {
                cuts.extend([a, b]);
            }
        };
        for span in timed.iter().chain(&tools).chain(&unsplit).chain(&compiling).chain(&ready) {
            cut(*span);
        }
        for lease in &held {
            cut(lease.span);
            for span in ci.get(&lease.task).into_iter().chain(review.get(&lease.task)).flatten() {
                cut(*span);
            }
            for (at, _) in states.get(&lease.task).into_iter().flatten() {
                cut((*at, *at + chrono::Duration::milliseconds(1)));
            }
            if let Some(at) = parked.get(&lease.task) {
                cut((*at, *at + chrono::Duration::milliseconds(1)));
            }
        }
        let cuts: Vec<_> = cuts.into_iter().collect();
        let mut row = StateMinutes {
            observed_alive: minutes(alive),
            ..Default::default()
        };
        for pair in cuts.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let n = minutes((a, b));
            let current: Vec<_> = held
                .iter()
                .filter(|l| l.span.0 <= a && b <= l.span.1)
                .map(|l| &l.task)
                .collect();
            let blocked = current.iter().any(|task| {
                states
                    .get(*task)
                    .and_then(|s| s.iter().rev().find(|(at, _)| *at <= a))
                    .is_some_and(|(_, blocked)| *blocked)
            });
            let waiting_on = |spans: &BTreeMap<&String, Vec<Span>>| {
                current
                    .iter()
                    .any(|task| spans.get(*task).is_some_and(|s| covers(s, a, b)))
            };
            if covers(&compiling, a, b) {
                row.compiling += n;
            } else if covers(&tools, a, b) {
                row.tool_running += n;
            } else if covers(&unsplit, a, b) {
                row.thinking_or_tool_unsplit += n;
            } else if covers(&timed, a, b) {
                row.thinking += n;
            } else if blocked && current.iter().any(|t| parked.get(*t).is_some_and(|p| *p <= a)) {
                row.waiting_on_review += n;
            } else if blocked {
                row.waiting_on_supervisor += n;
            } else if waiting_on(&review) {
                row.waiting_on_review += n;
            } else if waiting_on(&ci) {
                row.waiting_on_ci += n;
            } else if !current.is_empty() {
                row.leased_unattributed += n;
            } else if covers(&ready, a, b) {
                row.idle_with_ready_work += n;
            } else {
                row.idle_nothing_ready += n;
            }
        }
        out.fleet.add(&row);
        out.by_worker.insert(agent.id.clone(), row);
    }
    Ok(out)
}

// 3. Reminders fired vs acted -------------------------------------------------------------

/// How a turn a wake started ended. Turns are matched to wakes first and
/// classified after, so a refused turn answers its own wake and no later one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TurnEnd {
    Acted,
    NoOp,
    /// The provider refused the turn before it ran.
    Failed,
}

impl TurnEnd {
    fn of(no_op: bool, failed: bool) -> Self {
        match (failed, no_op) {
            (true, _) => Self::Failed,
            (false, true) => Self::NoOp,
            (false, false) => Self::Acted,
        }
    }
}

#[derive(Serialize, Default)]
struct RoleReminders {
    fired: usize,
    woke_turn: usize,
    acted: usize,
    no_op: usize,
    /// Woke a turn the provider refused before it ran.
    failed: usize,
    /// Fired, but no reminder-woken turn by the recipient followed.
    no_turn: usize,
}
#[derive(Serialize)]
struct Reminders {
    by_recipient_role: BTreeMap<&'static str, RoleReminders>,
    fired_to_turn_minutes: Distribution,
    /// Reminder-woken turns with no fired row left to explain them.
    turns_without_fired_row: usize,
    coverage: &'static str,
}

fn reminders(
    db: &Connection,
    events: &[QualityEvent],
    window: Span,
    agents: &[Agent],
) -> Result<Reminders> {
    let mut stmt = db.prepare("SELECT COALESCE(NULLIF(target_id,''),supervisor_id),fired_at FROM reminders WHERE fired_at IS NOT NULL ORDER BY fired_at,id")?;
    let mut fired = BTreeMap::<String, Vec<Time>>::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (recipient, at) = row?;
        let at = time(&at).context("invalid reminder timestamp")?;
        if within(at, window) {
            fired.entry(recipient).or_default().push(at);
        }
    }
    let mut woken = BTreeMap::<&String, Vec<(Time, TurnEnd)>>::new();
    for event in events.iter().filter(|e| within(e.occurred_at, window)) {
        if let (
            QualityPayload::Turn {
                notice_kind: Some(kind),
                no_op,
                failure,
                ..
            },
            Some(actor),
        ) = (&event.payload, &event.actor)
            && kind == "reminder_fired"
        {
            woken.entry(actor).or_default().push((event.occurred_at, TurnEnd::of(*no_op, failure.is_some())));
        }
    }
    let mut out = Reminders {
        by_recipient_role: BTreeMap::new(),
        fired_to_turn_minutes: Distribution::default(),
        turns_without_fired_row: 0,
        coverage: "A fired reminder matches the recipient's first unmatched reminder-woken turn ending at or after it; acted = that turn was not a no-op; failed = the provider refused that turn before it ran. Reminders carry no delivery receipt.",
    };
    let mut latency = vec![];
    for (recipient, times) in &fired {
        let row = out
            .by_recipient_role
            .entry(role(agents, Some(recipient)))
            .or_default();
        let mut turns = woken.remove(recipient).unwrap_or_default();
        turns.sort_by_key(|(at, _)| *at);
        let mut used = vec![false; turns.len()];
        for at in times {
            row.fired += 1;
            match (0..turns.len()).find(|i| !used[*i] && turns[*i].0 >= *at) {
                Some(i) => {
                    used[i] = true;
                    row.woke_turn += 1;
                    match turns[i].1 {
                        TurnEnd::Acted => row.acted += 1,
                        TurnEnd::NoOp => row.no_op += 1,
                        TurnEnd::Failed => row.failed += 1,
                    }
                    latency.push(minutes((*at, turns[i].0)));
                }
                None => row.no_turn += 1,
            }
        }
        out.turns_without_fired_row += used.iter().filter(|used| !**used).count();
    }
    out.turns_without_fired_row += woken.values().map(Vec::len).sum::<usize>();
    out.fired_to_turn_minutes = Distribution::from(latency);
    Ok(out)
}

// 4. CI reruns and runner-pool saturation --------------------------------------------------

#[derive(Serialize)]
struct CiLoad {
    jobs: usize,
    rerun_attempts: usize,
    rerun_jobs: usize,
    rerun_run_minutes: f64,
    missing_identity: usize,
    jobs_without_runner_pool: usize,
    by_runner_pool: BTreeMap<String, Occupancy>,
    #[serde(flatten)]
    overall: Occupancy,
    exact_saturation: Measure<f64>,
    coverage: &'static str,
}

#[derive(Serialize)]
struct Occupancy {
    jobs_without_queue_or_run_span: usize,
    peak_running: usize,
    peak_queued: usize,
    minutes_with_queue: f64,
    /// Minutes with a queue while running jobs equalled the observed peak.
    minutes_queued_at_peak_running: f64,
}

fn ci_load(root: &Path, window: Span) -> Result<CiLoad> {
    let capture = sensors::recorded_ci(root, window.0, window.1)?;
    let jobs: Vec<_> = capture
        .jobs
        .iter()
        .filter(|job| job.run_created_at.is_some_and(|at| within(at, window)))
        .collect();
    let run_minutes = |job: &sensors::JobTiming| {
        job.started_at
            .zip(job.completed_at)
            .filter(|(a, b)| b >= a)
            .map(minutes)
    };
    let mut reruns = BTreeSet::new();
    let mut pools = BTreeMap::<String, Vec<&sensors::JobTiming>>::new();
    let mut jobs_without_runner_pool = 0;
    let (mut missing_identity, mut rerun_jobs, mut rerun_run_minutes) = (0, 0, 0.0);
    for job in jobs.iter().copied() {
        if let Some(pool) = &job.runner_pool {
            pools.entry(pool.clone()).or_default().push(job);
        } else {
            jobs_without_runner_pool += 1;
        }
        match job.run_attempt {
            Some(attempt) if attempt > 1 => {
                reruns.insert((job.run_id, attempt));
                rerun_jobs += 1;
                rerun_run_minutes += run_minutes(job).unwrap_or(0.0);
            }
            Some(1) => {}
            _ => missing_identity += 1,
        }
    }
    Ok(CiLoad {
        jobs: jobs.len(), rerun_attempts: reruns.len(), rerun_jobs, rerun_run_minutes,
        missing_identity, jobs_without_runner_pool,
        by_runner_pool: pools.into_iter().map(|(pool, jobs)| (pool, occupancy(&jobs, window))).collect(),
        overall: occupancy(&jobs, window),
        exact_saturation: unknown("no historical runner inventory in the job rows"),
        coverage: "Reruns are later attempts of the same workflow run ID. Time queued at observed peak occupancy measures pressure, not confirmed capacity exhaustion.",
    })
}

fn occupancy(jobs: &[&sensors::JobTiming], window: Span) -> Occupancy {
    let mut edges: Vec<(Time, i64, i64)> = vec![];
    let mut missing_span = 0;
    for job in jobs {
        let queued = job.created_at.zip(job.started_at).filter(|(a, b)| a <= b);
        let running = job.started_at.zip(job.completed_at).filter(|(a, b)| a <= b);
        if let Some(span) = queued.and_then(|span| clipped(span, window)) {
            edges.extend([(span.0, 1, 0), (span.1, -1, 0)]);
        }
        if let Some(span) = running.and_then(|span| clipped(span, window)) {
            edges.extend([(span.0, 0, 1), (span.1, 0, -1)]);
        }
        missing_span += usize::from(queued.is_none() || running.is_none());
    }
    edges.sort();
    let (mut queued, mut running) = (0_i64, 0_i64);
    let mut segments = vec![];
    for (i, (at, dq, dr)) in edges.iter().enumerate() {
        queued += dq;
        running += dr;
        if let Some(next) = edges.get(i + 1)
            && next.0 > *at
        {
            segments.push((minutes((*at, next.0)), queued, running));
        }
    }
    let peak_running = segments.iter().map(|s| s.2).max().unwrap_or(0);
    Occupancy {
        jobs_without_queue_or_run_span: missing_span,
        peak_running: peak_running as usize,
        peak_queued: segments.iter().map(|s| s.1).max().unwrap_or(0) as usize,
        minutes_with_queue: segments.iter().filter(|s| s.1 > 0).map(|s| s.0).sum(),
        minutes_queued_at_peak_running: segments
            .iter()
            .filter(|s| s.1 > 0 && s.2 == peak_running)
            .map(|s| s.0)
            .sum(),
    }
}

// 5. Per-delivery review ---------------------------------------------------------------------

#[derive(Serialize, Default)]
struct Findings {
    total: usize,
    by_reach: BTreeMap<String, usize>,
    judged_theoretical: Option<usize>,
    by_delivery_task: BTreeMap<String, usize>,
    unattributed: usize,
}
#[derive(Serialize)]
struct ReviewDeliveries {
    deliveries: usize,
    rounds_by_delivery: Vec<DeliveryRounds>,
    rounds_per_delivery: Distribution,
    minutes_per_round: Distribution,
    missing_duration: usize,
    rounds_without_cycle: usize,
    outcomes: BTreeMap<String, usize>,
    provenance: BTreeMap<String, usize>,
    findings: Findings,
    coverage: &'static str,
}

#[derive(Serialize)]
struct DeliveryRounds {
    task: Option<String>,
    cycle: Option<String>,
    round_minutes: Vec<Option<f64>>,
}

fn review_deliveries(db: &Connection, events: &[QualityEvent], window: Span) -> Result<ReviewDeliveries> {
    let mut deliveries = BTreeMap::<_, Vec<_>>::new();
    let mut out = ReviewDeliveries {
        deliveries: 0,
        rounds_by_delivery: vec![],
        rounds_per_delivery: Distribution::default(),
        minutes_per_round: Distribution::default(),
        missing_duration: 0,
        rounds_without_cycle: 0,
        outcomes: BTreeMap::new(),
        provenance: BTreeMap::new(),
        findings: Findings::default(),
        coverage: "A delivery is one task and review cycle; rounds without a cycle id group by task. New findings use their recorded origin and current reach. Later judgments count distinct findings reclassified to theoretical by a recorded update in the window; legacy changes are not inferred.",
    };
    let mut rounds = vec![];
    for event in events.iter().filter(|e| within(e.occurred_at, window)) {
        let QualityPayload::CheckRun {
            stage: CheckStage::Verifier | CheckStage::Qa,
            outcome,
            minutes,
            review,
            ..
        } = &event.payload
        else {
            continue;
        };
        let cycle = review.as_ref().and_then(|r| r.cycle_id.clone());
        out.rounds_without_cycle += usize::from(cycle.is_none());
        deliveries.entry((event.task_id.clone(), cycle)).or_default().push(*minutes);
        *out.outcomes.entry(format!("{outcome:?}").to_lowercase()).or_default() += 1;
        *out.provenance
            .entry(review.as_ref().map_or("unknown", |r| r.provenance.as_str()).into())
            .or_default() += 1;
        match minutes {
            Some(n) => rounds.push(*n),
            None => out.missing_duration += 1,
        }
    }
    out.deliveries = deliveries.len();
    out.rounds_per_delivery = Distribution::from(deliveries.values().map(|rounds| rounds.len() as f64).collect());
    out.rounds_by_delivery = deliveries.into_iter().map(|((task, cycle), round_minutes)| DeliveryRounds {
        task, cycle, round_minutes,
    }).collect();
    out.minutes_per_round = Distribution::from(rounds);
    out.findings.judged_theoretical = recorded(db, "finding_judged_theoretical").ok().map(|rows| {
        rows.iter().filter(|(_, at, _)| within(*at, window))
            .filter_map(|(_, _, payload)| payload["task_id"].as_str())
            .collect::<BTreeSet<_>>().len()
    });
    let mut stmt = db.prepare("SELECT labels,notes,created_at FROM tasks WHERE labels LIKE '%from-finding%'")?;
    let mut verification = db.prepare("SELECT task_id FROM verifications WHERE id=?1")?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (labels, notes, created) = row?;
        if !time(&created).is_some_and(|at| within(at, window)) {
            continue;
        }
        let labels: Vec<String> = serde_json::from_str(&labels).unwrap_or_default();
        if !labels.iter().any(|l| l == "from-finding") {
            continue;
        }
        let findings = &mut out.findings;
        findings.total += 1;
        let reach = labels
            .iter()
            .find_map(|l| l.strip_prefix("reach:"))
            .unwrap_or("unlabelled");
        *findings.by_reach.entry(reach.into()).or_default() += 1;
        let origin = notes
            .lines()
            .find_map(|line| line.strip_prefix("Finding origin: "))
            .map(str::trim);
        let delivery = match origin.and_then(|o| o.split_once(':')) {
            Some(("qa", task)) => Some(task.to_string()),
            Some(("verification", id)) => verification
                .query_row([id], |r| r.get::<_, String>(0))
                .ok(),
            _ => None,
        };
        match delivery {
            Some(task) => *findings.by_delivery_task.entry(task).or_default() += 1,
            None => findings.unattributed += 1,
        }
    }
    Ok(out)
}

// 6. Peer message to action, and idle peer capacity while this machine was capped ------------

#[derive(Serialize, Default)]
struct PeerCapacity {
    samples: usize,
    /// Samples where at least one other machine advertised a free worker slot.
    samples_with_free_peer_slots: usize,
    /// Peer observations without a fresh capacity sample.
    peer_observations_without_sample: usize,
    free_slot_samples_by_machine: BTreeMap<String, usize>,
    idle_worker_slots_by_machine: BTreeMap<String, Distribution>,
    peer_observations_without_worker_census: usize,
    coverage: &'static str,
}
#[derive(Serialize)]
struct PeerAction {
    admitted: usize,
    acted: usize,
    no_op_only: usize,
    /// Answered by a turn the provider refused before it ran.
    failed: usize,
    no_turn: usize,
    admitted_to_action_minutes: Distribution,
    created_to_action_minutes: Distribution,
    capped_capacity: PeerCapacity,
}

fn peer_action(db: &Connection, events: &[QualityEvent], window: Span) -> Result<PeerAction> {
    let mut turns = BTreeMap::<&String, Vec<(Time, TurnEnd)>>::new();
    for event in events.iter().filter(|e| within(e.occurred_at, window)) {
        if let (QualityPayload::Turn { notice_kind: Some(kind), no_op, failure, .. }, Some(actor)) = (&event.payload, &event.actor)
            && kind == "peer_message"
        {
            turns.entry(actor).or_default().push((event.occurred_at, TurnEnd::of(*no_op, failure.is_some())));
        }
    }
    for rows in turns.values_mut() {
        rows.sort();
    }
    let mut out = PeerAction {
        admitted: 0,
        acted: 0,
        no_op_only: 0,
        failed: 0,
        no_turn: 0,
        admitted_to_action_minutes: Distribution::default(),
        created_to_action_minutes: Distribution::default(),
        capped_capacity: PeerCapacity {
            coverage: "Samples are routing attempts with this machine capped. Idle worker slots use the peer's recorded worker census (machine limit minus live workers); routable slots also require build headroom. No duration is inferred between samples.",
            ..Default::default()
        },
    };
    let (mut latency, mut end_to_end) = (vec![], vec![]);
    let mut admissions = recorded(db, "peer_admitted")?;
    admissions.sort_by_key(|(_, at, _)| *at);
    for (_, admitted, payload) in admissions.into_iter().filter(|(_, at, _)| within(*at, window)) {
        out.admitted += 1;
        let matched = payload["recipient"]
            .as_str()
            .and_then(|recipient| turns.get_mut(&recipient.to_string()))
            .and_then(|rows| rows.iter().position(|(at, _)| *at >= admitted).map(|idx| rows.remove(idx)));
        match matched {
            Some((at, TurnEnd::Acted)) => {
                out.acted += 1;
                latency.push(minutes((admitted, at)));
                if let Some(created) = payload["created_at"].as_str().and_then(time).filter(|at| *at <= admitted) {
                    end_to_end.push(minutes((created, at)));
                }
            }
            Some((_, TurnEnd::NoOp)) => out.no_op_only += 1,
            Some((_, TurnEnd::Failed)) => out.failed += 1,
            None => out.no_turn += 1,
        }
    }
    out.admitted_to_action_minutes = Distribution::from(latency);
    out.created_to_action_minutes = Distribution::from(end_to_end);
    let capacity = &mut out.capped_capacity;
    let mut idle = BTreeMap::<String, Vec<f64>>::new();
    for (_, _, payload) in recorded(db, "capped_capacity")?
        .into_iter()
        .filter(|(_, at, _)| within(*at, window))
    {
        capacity.samples += 1;
        let mut free = false;
        for peer in payload["peers"].as_array().into_iter().flatten() {
            let machine = peer["machine"].as_str().unwrap_or("unknown");
            match peer["max_workers"].as_u64().zip(peer["live_workers"].as_u64()) {
                Some((limit, running)) => idle.entry(machine.into()).or_default().push(limit.saturating_sub(running) as f64),
                None => capacity.peer_observations_without_worker_census += 1,
            }
            match peer["free_slots"].as_u64() {
                None => capacity.peer_observations_without_sample += 1,
                Some(n) if n > 0 => {
                    free = true;
                    *capacity
                        .free_slot_samples_by_machine
                        .entry(machine.into())
                        .or_default() += 1;
                }
                Some(_) => {}
            }
        }
        capacity.samples_with_free_peer_slots += usize::from(free);
    }
    capacity.idle_worker_slots_by_machine = idle.into_iter()
        .map(|(machine, samples)| (machine, Distribution::from(samples)))
        .collect();
    Ok(out)
}

// 7. Tokens and model-minutes by harness and model -------------------------------------------

#[derive(Serialize, Default)]
struct Spend {
    turns: usize,
    minutes: f64,
    input: u64,
    output: u64,
    cached_input: u64,
    missing_minutes: usize,
    missing_tokens: usize,
}
impl Spend {
    fn add(&mut self, event: &QualityEvent) {
        if let QualityPayload::Turn {
            input_tokens,
            output_tokens,
            minutes,
            spend,
            ..
        } = &event.payload
        {
            self.turns += 1;
            self.input += input_tokens.unwrap_or(0);
            self.output += output_tokens.unwrap_or(0);
            self.cached_input += spend.as_ref().and_then(|s| s.cached_input_tokens).unwrap_or(0);
            self.missing_tokens += usize::from(input_tokens.is_none() || output_tokens.is_none());
            match minutes.filter(|n| n.is_finite() && *n >= 0.0) {
                Some(n) => self.minutes += n,
                None => self.missing_minutes += 1,
            }
        }
    }
}
#[derive(Serialize)]
struct ModelCost {
    by_model: BTreeMap<String, Spend>,
    /// Phase (as in the phase waterfall) then model; turns outside every phase are `unattributed`.
    by_phase: BTreeMap<String, BTreeMap<String, Spend>>,
    shipped_fix_tasks: usize,
    shipped_fixes_by_model: BTreeMap<String, Spend>,
    by_shipped_fix: BTreeMap<String, BTreeMap<String, Spend>>,
    turns_without_model_identity: usize,
    coverage: &'static str,
}

fn model_cost(
    db: &Connection,
    events: &[QualityEvent],
    window: Span,
    waterfall: &Measure<Waterfall>,
) -> Result<ModelCost> {
    let (fixed, _) = super::fixed_tasks(db, events, window)?;
    let mut phases = BTreeMap::<&String, Vec<&super::Phase>>::new();
    if let Measure::Known(w) = waterfall {
        for phase in &w.tasks {
            phases.entry(&phase.task_id).or_default().push(phase);
        }
    }
    let mut out = ModelCost {
        by_model: BTreeMap::new(),
        by_phase: BTreeMap::new(),
        shipped_fix_tasks: fixed.len(),
        shipped_fixes_by_model: BTreeMap::new(),
        by_shipped_fix: fixed.iter().cloned().map(|task| (task, BTreeMap::new())).collect(),
        turns_without_model_identity: 0,
        coverage: "Model-minutes are completed-turn minutes; a turn is attributed to the phase that fully contains it, and shipped fixes count every retained turn of a bug that reached main or a release in the window. Costs are lower bounds when turns lack task attribution.",
    };
    for event in events {
        let QualityPayload::Turn { spend, .. } = &event.payload else {
            continue;
        };
        let part = |value: Option<&String>| value.map_or("unknown", String::as_str).to_string();
        let key = format!(
            "{}/{}",
            part(spend.as_ref().and_then(|s| s.harness.as_ref())),
            part(spend.as_ref().and_then(|s| s.model.as_ref()))
        );
        let identified = spend.as_ref().is_some_and(|s| s.harness.is_some() && s.model.is_some());
        if within(event.occurred_at, window) {
            out.turns_without_model_identity += usize::from(!identified);
            out.by_model.entry(key.clone()).or_default().add(event);
            let phase = event
                .task_id
                .as_ref()
                .and_then(|task| phases.get(task))
                .and_then(|list| {
                    let span = turn_span(event)?;
                    list.iter()
                        .find(|p| p.started_at <= span.0 && span.1 <= p.ended_at)
                })
                .map_or("unattributed", |p| p.phase);
            out.by_phase
                .entry(phase.into())
                .or_default()
                .entry(key.clone())
                .or_default()
                .add(event);
        }
        if let Some(models) = event.task_id.as_ref().and_then(|task| out.by_shipped_fix.get_mut(task)) {
            models.entry(key.clone()).or_default().add(event);
            out.shipped_fixes_by_model.entry(key).or_default().add(event);
        }
    }
    Ok(out)
}

// Rendering ---------------------------------------------------------------------------------

pub(super) fn render(out: &mut String, detail: &Detail) {
    match &detail.delivery_waterfall {
        Measure::Known(waterfall) => waterfall.render(out),
        Measure::Unknown { unknown } => { let _ = writeln!(out, "  Park to main: unknown ({unknown})"); }
    }
    let number = |n: Option<f64>| n.map_or_else(|| "unknown".into(), |n| format!("{n:.2}"));
    let dist = |d: &Distribution| {
        format!(
            "n={} median/p90 {}/{}, total {:.2}",
            d.samples,
            number(d.median),
            number(d.p90),
            d.total
        )
    };
    let _ = writeln!(
        out,
        "  Phase boundaries (minutes, by end in window): {}",
        detail.phase_boundaries.render(|b| format!(
            "{} tasks; {}; unavailable sources {:?}",
            b.tasks,
            b.phases
                .iter()
                .map(|(name, p)| format!(
                    "{name} {} (missing boundary {}, ended {}, censored {} for {:.2} min, out of order {})",
                    dist(&p.completed_minutes),
                    p.missing_boundary,
                    p.ended_here,
                    p.censored,
                    p.censored_minutes,
                    p.order_violations
                ))
                .collect::<Vec<_>>()
                .join("; "),
            b.unavailable_sources
        ))
    );
    let state = |s: &StateMinutes| {
        format!(
            "alive {:.2}; compiling {:.2}; thinking {:.2}; tool running {:.2}; unsplit turn {:.2}; CI {:.2}; review {:.2}; supervisor {:.2}; leased, no cause {:.2}; idle with ready work {:.2}; idle, nothing ready {:.2}",
            s.observed_alive,
            s.compiling,
            s.thinking,
            s.tool_running,
            s.thinking_or_tool_unsplit,
            s.waiting_on_ci,
            s.waiting_on_review,
            s.waiting_on_supervisor,
            s.leased_unattributed,
            s.idle_with_ready_work,
            s.idle_nothing_ready
        )
    };
    let _ = writeln!(
        out,
        "  Worker states (minutes): {}",
        detail.worker_states.render(|w| format!(
            "fleet {}; {} checks without duration. {}",
            state(&w.fleet),
            w.checks_without_duration,
            w.coverage
        ))
    );
    let _ = writeln!(
        out,
        "  Reminders: {}",
        detail.reminders.render(|r| format!(
            "{:?}; fired to turn {}; {} woken turns without a fired row. {}",
            r.by_recipient_role
                .iter()
                .map(|(role, c)| format!(
                    "{role}: {} fired, {} woke a turn, {} acted, {} no-op, {} refused, {} no turn",
                    c.fired, c.woke_turn, c.acted, c.no_op, c.failed, c.no_turn
                ))
                .collect::<Vec<_>>(),
            dist(&r.fired_to_turn_minutes),
            r.turns_without_fired_row,
            r.coverage
        ))
    );
    let _ = writeln!(
        out,
        "  CI reruns and saturation: {}",
        detail.ci_load.render(|c| format!(
            "{} jobs; {} rerun attempts ({} jobs, {:.2} run minutes); {} without attempt identity; {} without full spans; peak running {}, peak queued {}; {:.2} min with a queue, {:.2} of them at peak running. Pools: {}; {} jobs without pool identity. Exact saturation: {}. {}",
            c.jobs,
            c.rerun_attempts,
            c.rerun_jobs,
            c.rerun_run_minutes,
            c.missing_identity,
            c.overall.jobs_without_queue_or_run_span,
            c.overall.peak_running,
            c.overall.peak_queued,
            c.overall.minutes_with_queue,
            c.overall.minutes_queued_at_peak_running,
            c.by_runner_pool.iter().map(|(pool, row)| format!("{pool}: peak running {}, queued {}; {:.2} min queued at peak", row.peak_running, row.peak_queued, row.minutes_queued_at_peak_running)).collect::<Vec<_>>().join("; "),
            c.jobs_without_runner_pool,
            match &c.exact_saturation {
                Measure::Known(minutes) => format!("{minutes:.2} min"),
                Measure::Unknown { unknown } => format!("unknown: {unknown}"),
            },
            c.coverage
        ))
    );
    let _ = writeln!(
        out,
        "  Review per delivery: {}",
        detail.review_deliveries.render(|r| format!(
            "{} deliveries; rounds {}; minutes per round {}; {} missing durations; {} rounds without a cycle; outcomes {:?}; provenance {:?}; {} new findings (current reach {:?}, {} unattributed, by delivery {:?}); later judged theoretical: {}",
            r.deliveries,
            dist(&r.rounds_per_delivery),
            dist(&r.minutes_per_round),
            r.missing_duration,
            r.rounds_without_cycle,
            r.outcomes,
            r.provenance,
            r.findings.total,
            r.findings.by_reach,
            r.findings.unattributed,
            r.findings.by_delivery_task,
            r.findings.judged_theoretical.map_or_else(|| "unavailable".into(), |n| n.to_string())
        ))
    );
    let _ = writeln!(
        out,
        "  Peer message to action: {}",
        detail.peer_action.render(|p| format!(
            "{} admitted; {} acted, {} no-op only, {} refused, {} no turn; admitted to action {}; created to action {}; while capped: {} samples, {} with routable slots {:?}, {} peers unsampled. Idle slots: {}; {} samples without census. {}",
            p.admitted,
            p.acted,
            p.no_op_only,
            p.failed,
            p.no_turn,
            dist(&p.admitted_to_action_minutes),
            dist(&p.created_to_action_minutes),
            p.capped_capacity.samples,
            p.capped_capacity.samples_with_free_peer_slots,
            p.capped_capacity.free_slot_samples_by_machine,
            p.capped_capacity.peer_observations_without_sample,
            p.capped_capacity.idle_worker_slots_by_machine.iter().map(|(machine, slots)| format!("{machine}: {}", dist(slots))).collect::<Vec<_>>().join("; "),
            p.capped_capacity.peer_observations_without_worker_census,
            p.capped_capacity.coverage
        ))
    );
    let spend = |m: &BTreeMap<String, Spend>| {
        m.iter()
            .map(|(model, s)| {
                format!(
                    "{model} {:.2} min, {}/{} input/output, {} turns ({} missing minutes, {} missing tokens)",
                    s.minutes, s.input, s.output, s.turns, s.missing_minutes, s.missing_tokens
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let _ = writeln!(
        out,
        "  Model cost: {}",
        detail.model_cost.render(|m| format!(
            "by model {}; by phase {}; {} shipped fixes: {}; {} turns without model identity",
            spend(&m.by_model),
            m.by_phase
                .iter()
                .map(|(phase, models)| format!("{phase} [{}]", spend(models)))
                .collect::<Vec<_>>()
                .join("; "),
            m.shipped_fix_tasks,
            spend(&m.shipped_fixes_by_model),
            m.turns_without_model_identity
        ))
    );
}
