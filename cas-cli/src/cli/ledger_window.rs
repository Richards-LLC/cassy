use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use cas_store::{EventStore, FrictionSource, QualityEvent, QualityPayload, SqliteAgentStore};
use cas_types::{Agent, AgentRole, EventType};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;

use super::{LedgerReport, Measure, aggregate, health, median, sensors, unknown};

#[derive(Serialize)]
pub(super) struct WindowReport {
    #[serde(flatten)]
    pub(super) ledger: LedgerReport,
    pub(super) efficiency: Efficiency,
}

#[derive(Serialize)]
pub(super) struct Efficiency {
    interval: &'static str,
    refusals: Measure<Refusals>,
    supervisor_wakes_by_harness: Measure<BTreeMap<String, WakeLatency>>,
    issues: Issues,
    time_sinks: Measure<super::time_sinks::TimeSinks>,
}

#[derive(Serialize, Default)]
struct Refusals {
    calls: usize,
    facts: usize,
    by_code: BTreeMap<String, usize>,
    by_actor: BTreeMap<String, usize>,
    missing_actor: usize,
    missing_harness: usize,
    legacy_facts_without_call_id: usize,
    /// Guard warnings whose call proceeded; in none of the counts above.
    allowed_warnings_by_code: BTreeMap<String, usize>,
    observed_merges: usize,
    per_observed_merge: Option<f64>,
}

#[derive(Serialize)]
struct Latency {
    samples: usize,
    median_seconds: Option<f64>,
    p90_seconds: Option<f64>,
}

impl Latency {
    fn from(mut values: Vec<f64>) -> Self {
        values.sort_by(f64::total_cmp);
        Self {
            samples: values.len(),
            median_seconds: median(values.clone()),
            p90_seconds: (!values.is_empty()).then(|| values[(values.len() * 9).div_ceil(10) - 1]),
        }
    }
}

#[derive(Serialize)]
struct WakeLatency {
    wakes: usize,
    created_to_injected: Latency,
    created_to_started: Latency,
    missing_start: usize,
    invalid_timestamps: usize,
}

#[derive(Serialize)]
struct Issues {
    recorded_filed: usize,
    agent_filed: usize,
    unattributed_filed: usize,
    closed_in_window: Measure<usize>,
    closures_in_reconcile_receipts: Measure<usize>,
}

pub(super) fn build(root: &Path, since: DateTime<Utc>, until: DateTime<Utc>) -> Result<WindowReport> {
    ensure!(since < until, "--since must precede --until");
    let db = super::open_report_db(root)?;
    let history = cas_store::quality_report_history(&db)?;
    let events: Vec<_> = history.iter()
        .filter(|row| row.occurred_at >= since && row.occurred_at < until)
        .collect();
    let mut ledger = aggregate("window".into(), false, Some(since), Some(until), &events);
    let conn = Arc::new(Mutex::new(db));
    ledger.wake_classification_missing_inputs = super::missing_wake_reasons(&conn, &events);
    let retired = retired_agents(&conn);
    let db = conn.lock().map_err(|_| anyhow::anyhow!("scorecard database lock poisoned"))?;
    ledger.inbox_notices_by_kind = super::inbox_notices_by_kind(&db, Some(since), Some(until), true)?;
    ledger.slips = super::slips::compute(&history, super::slips::read(root), root.parent().unwrap_or(root),
        |at| at >= since && at < until);
    ledger.sensors = sensors::local(root, Some(since), Some(until));
    ledger.health = health::assess(&ledger);
    let merges = cas_store::observed_delivery_merges_with_conn(&db).map(|rows| rows.into_iter()
        .filter(|row| row.created_at >= since && row.created_at < until).count());
    let refusals = match merges {
        Ok(merges) => measured(refusals(&db, since, until, merges)),
        Err(error) => unknown(format!("merge record unreadable: {error}")),
    };
    let filed: BTreeMap<_, _> = events.iter().filter_map(|row| match &row.payload {
        QualityPayload::Friction { source: FrictionSource::Issue, reference, .. } => Some((reference.to_lowercase(), row.actor.is_some())),
        _ => None,
    }).fold(BTreeMap::new(), |mut rows, (reference, actor)| {
        rows.entry(reference).and_modify(|known| *known |= actor).or_insert(actor);
        rows
    });
    let agent_filed = filed.values().filter(|known| **known).count();
    let agents = if db.table_exists(None, "agents")? {
        SqliteAgentStore::list_with_conn(&db, None)
    } else {
        Ok(Vec::new())
    };
    let (wakes, time_sinks) = match agents {
        Ok(agents) => (
            measured(wakes(&agents, &retired, &turn_harnesses(&history), &db, since, until)),
            measured(super::time_sinks::build(root, &db, history, &agents, &identities(&agents, &retired), (since, until))),
        ),
        Err(error) => (unknown(error.to_string()), unknown(error.to_string())),
    };
    let issues = Issues {
        recorded_filed: filed.len(), agent_filed, unattributed_filed: filed.len() - agent_filed,
        closed_in_window: measured(super::time_sinks::issue_closures(&db, (since, until))),
        closures_in_reconcile_receipts: measured(closures(&db, since, until)),
    };
    Ok(WindowReport { ledger, efficiency: Efficiency {
        interval: "[since, until)", refusals,
        supervisor_wakes_by_harness: wakes, issues, time_sinks,
    } })
}

fn measured<T>(result: Result<T>) -> Measure<T> {
    result.map_or_else(|error| unknown(error.to_string()), Measure::Known)
}

fn refusals(db: &Connection, since: DateTime<Utc>, until: DateTime<Utc>, merges: usize) -> Result<Refusals> {
    let mut stmt = db.prepare("SELECT id, entity_id, metadata FROM events WHERE event_type='gate_refused'
        AND julianday(created_at)>=julianday(?1) AND julianday(created_at)<julianday(?2)")?;
    let mut found = Refusals { observed_merges: merges, ..Default::default() };
    let mut calls = BTreeSet::new();
    let mut actor_calls = BTreeMap::<String, BTreeSet<String>>::new();
    for row in stmt.query_map([since.to_rfc3339(), until.to_rfc3339()], |r|
        Ok((r.get::<_, i64>(0)?.to_string(), r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))? {
        let (id, code, metadata) = row?;
        let metadata: Value = metadata.and_then(|m| serde_json::from_str(&m).ok()).unwrap_or_default();
        if crate::gates::facts::was_allowed(&metadata) {
            *found.allowed_warnings_by_code.entry(code).or_default() += 1;
            continue;
        }
        *found.by_code.entry(code).or_default() += 1;
        found.facts += 1;
        found.missing_actor += usize::from(metadata["actor"].as_str().is_none());
        found.missing_harness += usize::from(metadata["harness"].as_str().is_none());
        found.legacy_facts_without_call_id += usize::from(metadata["fact_id"].as_str().is_none());
        let call = metadata["fact_id"].as_str().unwrap_or(&id).to_owned();
        actor_calls.entry(metadata["actor"].as_str().unwrap_or("unknown").to_owned()).or_default().insert(call.clone());
        calls.insert(call);
    }
    found.by_actor = actor_calls.into_iter().map(|(actor, calls)| (actor, calls.len())).collect();
    found.calls = calls.len();
    found.per_observed_merge = (merges > 0).then(|| found.calls as f64 / merges as f64);
    Ok(found)
}

/// Identities kept by retirement events; `last_heartbeat` holds the retirement time.
fn retired_agents(conn: &Arc<Mutex<Connection>>) -> Vec<Agent> {
    cas_store::SqliteEventStore::with_connection(Arc::clone(conn))
        .list_by_type(EventType::AgentShutdown, i64::MAX as usize).unwrap_or_default().iter()
        .filter_map(|event| {
            let mut agent = crate::ui::factory::daemon::runtime::retired_identity(event)?;
            agent.last_heartbeat = event.created_at;
            Some(agent)
        }).collect()
}

/// Live agents plus retired ones whose retirements all record the same role.
fn identities(live: &[Agent], retired: &[Agent]) -> Vec<Agent> {
    let mut by_id = BTreeMap::<&str, Vec<&Agent>>::new();
    for agent in retired {
        by_id.entry(&agent.id).or_default().push(agent);
    }
    let known: BTreeSet<_> = live.iter().map(|a| a.id.as_str()).collect();
    live.iter().chain(by_id.into_iter()
        .filter(|(id, rows)| !known.contains(id) && rows.iter().all(|a| a.role == rows[0].role))
        .map(|(_, rows)| rows[0])).cloned().collect()
}

/// Harnesses each local actor's turns recorded; a retirement event keeps none.
fn turn_harnesses(history: &[QualityEvent]) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut found = BTreeMap::<_, BTreeSet<_>>::new();
    for event in history.iter().filter(|e| e.project_id.is_empty()) {
        if let (Some(actor), QualityPayload::Turn { spend: Some(spend), .. }) = (&event.actor, &event.payload)
            && let Some(harness) = &spend.harness {
            found.entry(actor.as_str()).or_default().insert(harness.as_str());
        }
    }
    found
}

/// The retired supervisor alive at `at`. One supervisor can reconnect under several
/// IDs, so its session identifies it; two sessions or two harnesses stay unknown.
fn retired_harness(recipient: &str, at: DateTime<Utc>, retired: &[Agent], harnesses: &BTreeMap<&str, BTreeSet<&str>>) -> Option<String> {
    let alive: Vec<_> = retired.iter().filter(|a| a.role == AgentRole::Supervisor
        && (a.name == recipient || a.id == recipient) && a.registered_at <= at && at <= a.last_heartbeat).collect();
    let first = alive.first()?;
    let same = alive.iter().all(|a| a.id == first.id || (a.factory_session.is_some() && a.factory_session == first.factory_session));
    let found: BTreeSet<_> = alive.iter().filter_map(|a| harnesses.get(a.id.as_str())).flatten().collect();
    (same && found.len() == 1).then(|| found.first().map(|h| h.to_string())).flatten()
}

fn wakes(agents: &[Agent], retired: &[Agent], harnesses: &BTreeMap<&str, BTreeSet<&str>>, db: &Connection, since: DateTime<Utc>, until: DateTime<Utc>) -> Result<BTreeMap<String, WakeLatency>> {
    let mut stmt = db.prepare("SELECT recipient,created_at,injected_at,started_at FROM supervisor_message_wakes
        WHERE julianday(created_at)>=julianday(?1) AND julianday(created_at)<julianday(?2)")?;
    let mut samples = BTreeMap::<String, (usize, Vec<f64>, Vec<f64>, usize, usize)>::new();
    for row in stmt.query_map([since.to_rfc3339(), until.to_rfc3339()], |r| Ok((
        r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))? {
        let (recipient, created, injected, started) = row?;
        let created = super::parse_time(&created);
        let injected = super::parse_time(&injected);
        let live = agents.iter().filter(|a| (a.name == recipient || a.id == recipient)
            && injected.is_some_and(|at| a.registered_at <= at)).max_by_key(|a| a.registered_at);
        let harness = match live {
            Some(agent) => crate::agent_model::AgentModel::from_agent(agent).harness,
            None => injected.and_then(|at| retired_harness(&recipient, at, retired, harnesses)),
        }.unwrap_or_else(|| "unknown".into());
        let sample = samples.entry(harness).or_default();
        sample.0 += 1;
        let elapsed = |end: Option<DateTime<Utc>>| created.zip(end).filter(|(a, b)| b >= a)
            .map(|(a, b)| (b - a).num_milliseconds() as f64 / 1000.0);
        match elapsed(injected) { Some(seconds) => sample.1.push(seconds), None => sample.4 += 1 }
        match elapsed(started.as_deref().and_then(super::parse_time)) {
            Some(seconds) => sample.2.push(seconds),
            None if started.is_none() => sample.3 += 1,
            None => sample.4 += 1,
        }
    }
    Ok(samples.into_iter().map(|(harness, (count, injected, started, missing, invalid))| (harness, WakeLatency {
        wakes: count, created_to_injected: Latency::from(injected), created_to_started: Latency::from(started),
        missing_start: missing, invalid_timestamps: invalid,
    })).collect())
}

fn closures(db: &Connection, since: DateTime<Utc>, until: DateTime<Utc>) -> Result<usize> {
    let mut stmt = db.prepare("SELECT receipt_json FROM release_reconcile_operations")?;
    let mut issues = BTreeSet::new();
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let receipt: Value = serde_json::from_str(&row?)?;
        if receipt["updated_at"].as_str().and_then(super::parse_time).is_some_and(|at| since <= at && at < until) {
            for issue in receipt["issue_outcomes"].as_array().into_iter().flatten() {
                if issue["action"] == "closed" && let Some(url) = issue["issue"].as_str() {
                    issues.insert(url.to_lowercase());
                }
            }
        }
    }
    Ok(issues.len())
}

pub(super) fn render(efficiency: &Efficiency) -> String {
    let mut out = String::new();
    let seconds = |n: Option<f64>| n.map_or_else(|| "unknown".into(), |n| format!("{n:.2}"));
    let _ = writeln!(out, "\nRecorded factory window {} (local rows only)", efficiency.interval);
    let _ = writeln!(out, "  Refusals: {}", efficiency.refusals.render(|r| format!(
        "{} calls / {} observed merges; {} per merge; calls by actor {:?}; {} code facts ({:?}); {} without actor, {} without harness, {} legacy facts without a call id; {} allowed warnings not counted ({:?})",
        r.calls, r.observed_merges, r.per_observed_merge.map_or_else(|| "unknown".into(), |n| format!("{n:.2}")),
        r.by_actor, r.facts, r.by_code, r.missing_actor, r.missing_harness, r.legacy_facts_without_call_id,
        r.allowed_warnings_by_code.values().sum::<usize>(), r.allowed_warnings_by_code)));
    let _ = writeln!(out, "  Supervisor wake latency: {}", efficiency.supervisor_wakes_by_harness.render(|rows| {
        rows.iter().map(|(h, r)| format!("{h}: {} wakes; injection median/p90 {}/{} s; start median/p90 {}/{} s ({} starts, {} missing, {} invalid)",
            r.wakes, seconds(r.created_to_injected.median_seconds), seconds(r.created_to_injected.p90_seconds),
            seconds(r.created_to_started.median_seconds), seconds(r.created_to_started.p90_seconds),
            r.created_to_started.samples, r.missing_start, r.invalid_timestamps)).collect::<Vec<_>>().join("; ")
    }));
    let i = &efficiency.issues;
    let _ = writeln!(out, "  Issues: {} recorded filed; {} agent-filed, {} unattributed; closed: {}; closure receipts updated in window: {}",
        i.recorded_filed, i.agent_filed, i.unattributed_filed, i.closed_in_window.render(|n| n.to_string()),
        i.closures_in_reconcile_receipts.render(|n| n.to_string()));
    super::time_sinks::render(&mut out, &efficiency.time_sinks);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::{AgentStore, SqliteAgentStore};
    use cas_store::release_reconcile_store::{ReleaseOperation, ReleaseOperationKey};
    use crate::issue_reconcile::{IssueAction, IssueOutcome};
    use crate::qa_batch::ReleaseScope;
    use crate::release_reconcile::ReleaseReconcileReceipt;
    use chrono::Duration;
    use clap::Parser;
    use serde_json::json;

    #[test]
    fn window_matches_the_release_wake_verdict_and_attributes_retired_supervisors() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let now = Utc::now();
        let (since, until) = (now - Duration::hours(1), now + Duration::hours(1));
        let retire = |id: &str, name: &str, role, session: &str| {
            let mut agent = Agent::new_with_role(id.into(), name.into(), role);
            agent.registered_at = since;
            agent.factory_session = Some(session.into());
            agents.register(&agent).unwrap();
            agents.unregister(id).unwrap();
        };
        // One supervisor reconnected under a second ID; "twin" ran in two sessions at once.
        retire("lead-1", "lead", AgentRole::Supervisor, "one");
        retire("lead-2", "lead", AgentRole::Supervisor, "one");
        retire("twin-1", "twin", AgentRole::Supervisor, "one");
        retire("twin-2", "twin", AgentRole::Supervisor, "two");
        // This ID retired once in each role, so neither role is provable.
        retire("reused", "reused", AgentRole::Supervisor, "one");
        retire("reused", "reused", AgentRole::Worker, "two");
        let emit = |key: &str, actor: &str, notice: Option<&str>, supersedes: Option<String>| {
            let mut event = cas_store::NewQualityEvent::new(key, serde_json::from_value(json!({
                "kind": "turn", "woken_by": "daemon", "notice_kind": notice, "supersedes": supersedes, "actions": ["answer"],
                "no_op": false, "input_tokens": 1, "output_tokens": 1, "minutes": 1.0, "spend": {"harness": "codex"},
            })).unwrap());
            event.actor = Some(actor.into());
            event.occurred_at = now;
            crate::quality_ledger::emit_checked(&root, &event).unwrap();
            cas_store::quality_events_between(&root, None, None).unwrap().into_iter().max_by_key(|e| e.seq).unwrap().id
        };
        let replaced = emit("replaced", "lead-1", None, None);
        emit("replacement", "lead-1", Some("ci_completed"), Some(replaced));
        emit("missing", "lead-1", None, None);
        emit("second-id", "lead-2", Some("ci_completed"), None);
        emit("twin", "twin-1", Some("ci_completed"), None);
        emit("reused", "reused", Some("ci_completed"), None);
        let db = Connection::open(root.join("cas.db")).unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS supervisor_message_wakes (lead_id INTEGER PRIMARY KEY, recipient TEXT, created_at TEXT, injected_at TEXT, started_at TEXT);").unwrap();
        for (id, recipient) in [(1, "lead"), (2, "twin")] {
            db.execute("INSERT INTO supervisor_message_wakes(lead_id,recipient,created_at,injected_at) VALUES (?1,?2,?3,?3)",
                rusqlite::params![id, recipient, (now - Duration::minutes(1)).to_rfc3339()]).unwrap();
        }

        let mut release = super::super::build_report(&root, temp.path(), None).unwrap();
        release.health = health::assess(&release);
        let release = serde_json::to_value(&release).unwrap();
        let window = serde_json::to_value(build(&root, since, until).unwrap()).unwrap();
        let wake_health = |report: &Value| report["health"].as_array().unwrap().iter()
            .find(|h| h["sensor"] == "wake_classification").cloned().unwrap();
        assert_eq!(window["wake_classification_missing_inputs"], json!({"notice_kind_not_recovered_from_retained_inputs": 1}));
        assert_eq!(window["wake_classification_missing_inputs"], release["wake_classification_missing_inputs"]);
        assert_eq!(wake_health(&window)["state"], "broken");
        assert_eq!(wake_health(&window), wake_health(&release));
        let supervisor = &window["efficiency"]["time_sinks"]["supervisor"];
        assert_eq!((&supervisor["turns"], &supervisor["unknown_actor_turns"]), (&json!(4), &json!(1)));
        let wakes = &window["efficiency"]["supervisor_wakes_by_harness"];
        assert_eq!((&wakes["codex"]["wakes"], &wakes["unknown"]["wakes"]), (&json!(1), &json!(1)));
    }

    #[test]
    fn scorecard_window_reads_recorded_rows_and_preserves_missing_measurements() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let since = super::super::parse_time("2026-11-27T04:00:00Z").unwrap();
        let until = since + Duration::hours(1);
        let agents = SqliteAgentStore::open(root).unwrap();
        agents.init().unwrap();
        let mut agent = Agent::new_with_role("actor".into(), "lead".into(), AgentRole::Supervisor);
        agent.registered_at = since - Duration::hours(1);
        agent.metadata.insert("supervisor_cli".into(), "codex".into());
        agents.register(&agent).unwrap();
        let store = crate::store::open_event_store(root).unwrap();
        store.init().unwrap();
        let db = Connection::open(root.join("cas.db")).unwrap();
        for (at, code, metadata) in [
            (since - Duration::seconds(1), "G-61", json!({})),
            (since, "G-61", json!({"fact_id":"call-1", "actor":"actor", "harness":"codex"})),
            (since, "G-68", json!({"fact_id":"call-1", "actor":"actor", "harness":"codex"})),
            (since + Duration::minutes(1), "UNCODED", json!({})),
            (since + Duration::minutes(2), "G-61", json!({"fact_id":"call-2", "actor":"other-actor", "harness":"claude"})),
            (since + Duration::minutes(3), "H-05", json!({"fact_id":"call-3", "actor":"actor", "harness":"codex", "outcome":"allowed"})),
            (until, "G-61", json!({})),
        ] {
            db.execute("INSERT INTO events(event_type,entity_type,entity_id,summary,metadata,created_at) VALUES ('gate_refused','gate',?1,'',?2,?3)",
                rusqlite::params![code, metadata.to_string(), at.to_rfc3339()]).unwrap();
        }
        cas_store::observed_delivery_merges(root).unwrap();
        for n in 0..2 {
            db.execute("INSERT INTO observed_delivery_merges(task_id,source_branch,target_branch,source_commit_sha,merge_commit_sha,actor_agent_id,created_at)
                VALUES (?1,'factory/test','epic/test',?2,?3,'actor',?4)", rusqlite::params![
                format!("cas-{n}"), format!("source-{n}"), format!("merge-{n}"), since.to_rfc3339()]).unwrap();
        }
        for (n, at, actor) in [(1, since, Some("actor")), (2, since + Duration::minutes(2), None), (3, until, Some("actor"))] {
            assert!(crate::quality_ledger::issue_filed(root, &format!("https://github.com/org/repo/issues/{n}"), "issue", at, actor));
        }
        db.execute_batch("CREATE TABLE supervisor_message_wakes (lead_id INTEGER,recipient TEXT,created_at TEXT,injected_at TEXT,started_at TEXT);").unwrap();
        for (id, created, injected, started, recipient) in [
            (1, since, since + Duration::seconds(10), Some(since + Duration::seconds(20)), "lead"),
            (2, since, since + Duration::seconds(30), None, "lead"),
            (3, until, until, Some(until), "lead"),
            (4, since, since, Some(since), "missing-agent"),
        ] {
            db.execute("INSERT INTO supervisor_message_wakes VALUES (?1,?2,?3,?4,?5)", rusqlite::params![
                id, recipient, created.to_rfc3339(), injected.to_rfc3339(), started.map(|t| t.to_rfc3339())]).unwrap();
        }
        for (n, at) in [since, until].into_iter().enumerate() {
            let key = ReleaseOperationKey {
                project_id: "scorecard-fixture".into(), release_id: format!("v1.0.{n}"), final_release_sha: "a".repeat(40),
            };
            let receipt = ReleaseReconcileReceipt {
                scope: ReleaseScope {
                    project_id: key.project_id.clone(), repository: "org/repo".into(), release_id: key.release_id.clone(),
                    reviewed_sha: key.final_release_sha.clone(), final_release_sha: key.final_release_sha.clone(),
                    promotion_pr: None, release_tag: Some(key.release_id.clone()), constituent_epic_ids: vec![],
                    included_task_ids: vec![], no_code_members: BTreeMap::new(), proof_refs: vec![],
                },
                key: key.clone(), reconciler_version: Some(env!("CARGO_PKG_VERSION").into()), reconciler_stale: false,
                preview: None, triggers: vec![], members: BTreeMap::new(), close_intents: BTreeMap::new(),
                issue_outcomes: vec![
                    IssueOutcome { issue: format!("org/repo/issues/{}", n * 2 + 1), action: IssueAction::Closed,
                        comment_or_error: String::new(), task_ids: vec![] },
                    IssueOutcome { issue: "org/repo/issues/2".into(), action: IssueAction::Partial,
                        comment_or_error: String::new(), task_ids: vec![] },
                ],
                parents: BTreeMap::new(), exceptions: vec![], started_at: at.to_rfc3339(), updated_at: at.to_rfc3339(),
                complete: true, sync_pending: vec![], residuals: vec![], notice_intent: None,
            };
            ReleaseOperation::open(root, key).unwrap().save(&serde_json::to_value(receipt).unwrap()).unwrap();
        }
        let report = build(root, since, until).unwrap();
        assert_eq!(serde_json::to_value(&report).unwrap()["efficiency"]["refusals"]["by_actor"],
            json!({"actor":1,"other-actor":1,"unknown":1}));
        let text = render(&report.efficiency);
        assert!(text.contains("other-actor"));
        let Measure::Known(r) = report.efficiency.refusals else { panic!("refusals unavailable") };
        assert_eq!((r.calls, r.facts, r.observed_merges), (3, 4, 2));
        assert_eq!(r.by_code, BTreeMap::from([("G-61".into(), 2), ("G-68".into(), 1), ("UNCODED".into(), 1)]));
        assert_eq!(r.allowed_warnings_by_code, BTreeMap::from([("H-05".into(), 1)]));
        assert_eq!(r.per_observed_merge, Some(1.5));
        assert_eq!((r.missing_actor, r.missing_harness, r.legacy_facts_without_call_id), (1, 1, 1));
        let Measure::Known(w) = report.efficiency.supervisor_wakes_by_harness else { panic!("wakes unavailable") };
        assert_eq!((w["codex"].wakes, w["codex"].missing_start), (2, 1));
        assert_eq!(w["codex"].created_to_injected.median_seconds, Some(20.0));
        assert_eq!(w["codex"].created_to_injected.p90_seconds, Some(30.0));
        assert_eq!(w["codex"].created_to_started.median_seconds, Some(20.0));
        assert_eq!(w["unknown"].wakes, 1);
        let i = report.efficiency.issues;
        assert_eq!((i.recorded_filed, i.agent_filed, i.unattributed_filed), (2, 1, 1));
        assert_eq!(i.closures_in_reconcile_receipts, Measure::Known(1));
        assert!(matches!(i.closed_in_window, Measure::Unknown { .. }));
        assert_eq!(report.ledger.events, 2);
        assert!(build(root, until, since).is_err());
        db.execute_batch("DROP TABLE supervisor_message_wakes; DROP TABLE release_reconcile_operations; DROP TABLE events;").unwrap();
        let missing = build(root, since, until).unwrap();
        assert!(matches!(missing.efficiency.refusals, Measure::Unknown { .. }));
        assert!(matches!(missing.efficiency.supervisor_wakes_by_harness, Measure::Unknown { .. }));
        assert!(matches!(missing.efficiency.issues.closures_in_reconcile_receipts, Measure::Unknown { .. }));
        for prefix in [vec!["cas", "scorecard"], vec!["cas", "ledger", "report"]] {
            let mut args = prefix.clone();
            args.extend(["--since", "2026-11-27T04:00:00Z", "--until", "2026-11-27T05:00:00Z"]);
            assert!(crate::cli::Cli::try_parse_from(&args).is_ok());
            args.extend(["--release", "v1.0.0"]);
            assert!(crate::cli::Cli::try_parse_from(args).is_err());
            let mut args = prefix;
            args.extend(["--since", "2026-11-27T04:00:00Z"]);
            assert!(crate::cli::Cli::try_parse_from(args).is_err());
        }
    }
}
