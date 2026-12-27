//! Weekly supervisor-slip tally per project, from stored rows (cas-4f05).
//!
//! Each slip is counted once, in the week it was detected, with the minutes it cost. A slip
//! needs stored evidence; whatever cannot be read, correlated or timed is reported as such
//! (`unread`, `unmeasured`), never as zero.
//! - `rejected_after_merge`: an independent verifier rejection of a delivery (cycle) the
//!   supervisor had already moved to merge, shown by a verification dispatch bound to that
//!   cycle and recorded before the verdict. Minutes run from the latest such dispatch.
//! - `override_proved_wrong`: the same CI check failed on the overridden tip and passed on a
//!   later tip of that cycle with a code change. Minutes run from the override to that pass.
//! - `repeated_operator_ask`: an operator prompt sent again unchanged in one session.
//! - `repeated_supervisor_ask`: the same decision request sent again in a session and task context.
//!   Minutes for both run from the previous identical send.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use cas_store::{CheckOutcome, InterventionKind, QualityEvent, QualityPayload};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::scorers::sqlite_time;
use super::{minutes_between, project_name};

#[derive(Debug, Default, Serialize)]
pub(super) struct Slips {
    weeks: Vec<Week>,
    /// What could not be counted, and why. Each is unknown, never a silent zero.
    unread: Vec<String>,
}

#[derive(Debug, Serialize)]
struct Week {
    project: String,
    /// Monday (UTC) of the week the slips were detected.
    week_of: NaiveDate,
    rejected_after_merge: Tally,
    override_proved_wrong: Tally,
    repeated_operator_ask: Tally,
    repeated_supervisor_ask: Tally,
}

#[derive(Debug, Default, Serialize)]
struct Tally {
    count: usize,
    /// Minutes of the slips that have a recorded duration.
    minutes: f64,
    /// Slips whose duration is not recorded; they add no minutes.
    unmeasured: usize,
    subjects: Vec<String>,
}

/// A prompt row: an operator ask, or a supervisor message to the operator.
pub(super) struct Message {
    id: i64,
    session: String,
    task: Option<String>,
    text: String,
    at: DateTime<Utc>,
}

struct Cycle { task: String, anchors: Vec<String> }

/// A verification dispatch bound to a delivery cycle: the supervisor's pre-merge request.
struct Dispatch { cycle: String, at: Option<DateTime<Utc>> }

struct Deliveries {
    cycles: Vec<Cycle>,
    dispatches: Vec<Dispatch>,
    merged_sources: BTreeMap<(String, String), String>,
}

/// Everything the tally reads outside the quality events, each source on its own.
pub(super) struct Stored<F> {
    deliveries: Result<Deliveries, String>,
    operator: Result<Vec<Message>, String>,
    supervisor: Result<Vec<Message>, String>,
    check_runs: F,
}

pub(super) fn read(root: &Path) -> Stored<impl Fn(&str) -> Option<Vec<u8>> + '_> {
    let slug = OnceLock::new();
    let check_runs = move |sha: &str| {
        let repo = slug.get_or_init(|| {
            crate::github_repo::origin_slug(root.parent()?, std::time::Duration::from_secs(2)).ok().flatten()
        });
        crate::gh_budget::stored_check_runs(repo.as_deref()?, sha)
    };
    let db = match Connection::open_with_flags(root.join("cas.db"), OpenFlags::SQLITE_OPEN_READ_ONLY).context("cas.db unreadable") {
        Ok(db) => db,
        Err(error) => {
            let why = format!("{error:#}");
            return Stored { deliveries: Err(why.clone()), operator: Err(why.clone()), supervisor: Err(why), check_runs };
        }
    };
    let text = |error: anyhow::Error| format!("{error:#}");
    Stored {
        deliveries: deliveries(&db).map_err(text),
        operator: messages(&db, "origin_kind='paired_device' AND operator_verified=1", false).map_err(text),
        supervisor: messages(&db, "source='supervisor' AND lower(target)='operator'", true).map_err(text),
        check_runs,
    }
}

fn deliveries(db: &Connection) -> Result<Deliveries> {
    let mut stmt = db.prepare("SELECT task_id, anchors FROM delivery_cycles")?;
    let mut cycles = Vec::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (task, anchors) = row?;
        cycles.push(Cycle { task, anchors: serde_json::from_str(&anchors).context("delivery cycle anchors")? });
    }
    let mut stmt = db.prepare("SELECT receipt_id, requested_at FROM verification_dispatches WHERE receipt_id IS NOT NULL")?;
    let mut dispatches = Vec::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (cycle, at) = row?;
        dispatches.push(Dispatch { cycle, at: sqlite_time(&at) });
    }
    let mut stmt = db.prepare("SELECT task_id, merge_commit_sha, source_commit_sha FROM observed_delivery_merges")?;
    let merged_sources = stmt.query_map([], |row| Ok(((row.get(0)?, row.get(1)?), row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Deliveries { cycles, dispatches, merged_sources })
}

/// Prompts matching `filter`, oldest first. A supervisor message is JSON whose `message` is its text.
fn messages(db: &Connection, filter: &str, json_body: bool) -> Result<Vec<Message>> {
    let mut stmt = db.prepare(&format!("SELECT id, factory_session, prompt, created_at FROM prompt_queue
        WHERE {filter} AND factory_session IS NOT NULL ORDER BY id"))?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
    let mut found = Vec::new();
    for row in rows {
        let (id, session, prompt, at) = row?;
        let body = json_body.then(|| serde_json::from_str::<serde_json::Value>(&prompt).ok()).flatten();
        let task = body.as_ref().and_then(|body| body["task_id"].as_str()).map(str::to_string);
        let text = body.as_ref().and_then(|body| body["message"].as_str()).map(str::to_string).unwrap_or(prompt);
        if let Some(at) = sqlite_time(&at) { found.push(Message { id, session, task, text, at }); }
    }
    if found.is_empty() { bail!("no such messages are stored") }
    Ok(found)
}

fn normalized(text: &str) -> String {
    text.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>().join(" ")
}

fn operator_key(text: &str) -> BTreeSet<String> {
    let key = normalized(text);
    (!key.is_empty()).then_some(key).into_iter().collect()
}

fn supervisor_keys(text: &str) -> BTreeSet<String> {
    static CHOICE: OnceLock<Regex> = OnceLock::new();
    let choice = CHOICE.get_or_init(|| Regex::new(r#"(?i)["“][^"“”\n]+["”]\s+or\s+["“][^"“”\n]+["”]"#).expect("static pattern"));
    let framing = |ch: char| ch.is_whitespace() || matches!(ch, '*' | '_' | '>');
    let text = text.trim_matches(framing);
    let mut keys = BTreeSet::new();
    let mut chars = text.char_indices().chain(std::iter::once((text.len(), '\n'))).peekable();
    let mut start = 0;
    let mut previous_question = None;
    while let Some((index, character)) = chars.next() {
        let ends = matches!(character, '!' | '?' | '\n')
            || (character == '.' && chars.peek().is_none_or(|(_, next)| next.is_whitespace()));
        if !ends { continue }
        let sentence = text[start..index].trim_matches(framing);
        let question = character == '?' && sentence.split_whitespace().count() >= 2;
        if choice.is_match(sentence) {
            let ask_start = previous_question.unwrap_or(start);
            keys.insert(normalized(text[ask_start..index].trim_matches(framing)));
        } else if question {
            keys.insert(normalized(sentence));
        }
        previous_question = question.then_some(start);
        start = index + character.len_utf8();
    }
    keys
}

/// Sends that repeat an earlier one in the same session: id, time, the repeated key, minutes since it.
fn repeats(messages: &[Message], keys: fn(&str) -> BTreeSet<String>) -> Vec<(i64, DateTime<Utc>, String, f64)> {
    let mut last = BTreeMap::<(&str, Option<&str>, String), DateTime<Utc>>::new();
    let mut found = Vec::new();
    for message in messages {
        let keys = keys(&message.text);
        let context = |key| (message.session.as_str(), message.task.as_deref(), key);
        let before = |key: &String| last.get(&context(key.clone())).copied();
        if let Some(key) = keys.iter().find(|key| before(key).is_some()) {
            let previous = keys.iter().filter_map(before).max().unwrap_or(message.at);
            found.push((message.id, message.at, key.clone(), minutes_between(previous, message.at)));
        }
        for key in keys { last.insert(context(key), message.at); }
    }
    found
}

struct Verdict<'a> { event: &'a QualityEvent, task: &'a str, cycle: Option<&'a str>, fail: bool }

#[derive(Deserialize)]
struct CheckSnapshot {
    total_count: usize,
    check_runs: Vec<CiCheck>,
}

#[derive(Deserialize)]
struct CiCheck {
    id: u64,
    head_sha: String,
    name: String,
    app: CheckApp,
    conclusion: Option<String>,
    completed_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct CheckApp { id: u64 }

fn check_snapshot(sha: &str, read: &impl Fn(&str) -> Option<Vec<u8>>) -> Option<Vec<CiCheck>> {
    if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None }
    let snapshot: CheckSnapshot = serde_json::from_slice(&read(sha)?).ok()?;
    (snapshot.total_count == snapshot.check_runs.len()
        && snapshot.check_runs.iter().all(|check| check.head_sha == sha)).then_some(snapshot.check_runs)
}

fn same_check(left: &CiCheck, right: &CiCheck) -> bool {
    left.app.id == right.app.id && left.name == right.name
}

fn override_fix(
    repo: &Path,
    cycle: &Cycle,
    red_tip: &str,
    overridden: DateTime<Utc>,
    read: &impl Fn(&str) -> Option<Vec<u8>>,
) -> Option<DateTime<Utc>> {
    let (_, later) = cycle.anchors.split_at(cycle.anchors.iter().rposition(|tip| tip == red_tip)? + 1);
    if later.is_empty() { return None }
    let checks = check_snapshot(red_tip, read)?;
    let mut failed = checks.iter().filter(|check| check.conclusion.as_deref() == Some("failure")
        && check.completed_at.is_some_and(|at| at <= overridden));
    let failed_check = failed.next()?;
    if failed.next().is_some() || checks.iter().any(|check| check.id != failed_check.id && same_check(check, failed_check)) {
        return None;
    }

    later.iter().filter_map(|tip| {
        let checks = check_snapshot(tip, read)?;
        let mut matching = checks.iter().filter(|check| same_check(check, failed_check));
        let check = matching.next()?;
        let passed = check.completed_at.filter(|at| *at > overridden)?;
        if matching.next().is_some() || check.conclusion.as_deref() != Some("success") { return None }
        super::git_output(repo, &["merge-base", "--is-ancestor", red_tip, tip])?;
        let paths = super::git_output(repo, &["diff", "--name-only", "--no-renames", "-z", red_tip, tip])?;
        paths.split_terminator('\0').any(|path| {
            !path.starts_with("docs/") && ![".md", ".mdx", ".rst", ".adoc"].iter().any(|ext| path.ends_with(ext))
        }).then_some(passed)
    }).min()
}

/// `in_window` is asked about the moment each slip was detected.
pub(super) fn compute(
    history: &[QualityEvent],
    stored: Stored<impl Fn(&str) -> Option<Vec<u8>>>,
    repo: &Path,
    in_window: impl Fn(DateTime<Utc>) -> bool,
) -> Slips {
    let superseded: BTreeSet<_> = history.iter().filter_map(|e| match &e.payload {
        QualityPayload::CheckRun { review: Some(r), .. } => r.supersedes.as_deref().map(|id| (e.project_id.as_str(), id)),
        _ => None,
    }).collect();
    let mut weeks = BTreeMap::<(String, NaiveDate), Week>::new();
    let mut slip = |project: &str, at: DateTime<Utc>, pick: fn(&mut Week) -> &mut Tally, subject: String, minutes: Option<f64>| {
        if !in_window(at) { return }
        let week_of = at.date_naive() - Duration::days(i64::from(at.weekday().num_days_from_monday()));
        let week = weeks.entry((project.to_string(), week_of)).or_insert_with(|| Week {
            project: project.to_string(), week_of, rejected_after_merge: Tally::default(), override_proved_wrong: Tally::default(),
            repeated_operator_ask: Tally::default(), repeated_supervisor_ask: Tally::default(),
        });
        let tally = pick(week);
        tally.count += 1;
        match minutes { Some(minutes) => tally.minutes += minutes, None => tally.unmeasured += 1 }
        tally.subjects.push(subject);
    };

    let mut rows: Vec<&QualityEvent> = history.iter().filter(|e| e.task_id.is_some()).collect();
    rows.sort_by_key(|e| (e.occurred_at, e.seq));
    let (mut verdicts, mut refused, mut merged, mut overrides) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut seen = BTreeSet::new();
    let mut other_projects = 0;
    for event in rows {
        let task = event.task_id.as_deref().unwrap_or_default();
        match &event.payload {
            QualityPayload::CheckRun { check_id, review: Some(r), outcome, .. }
                if check_id == "task_verifier" && r.provenance == "independent"
                    && matches!(outcome, CheckOutcome::Pass | CheckOutcome::Fail)
                    && !superseded.contains(&(event.project_id.as_str(), event.id.as_str()))
                    && seen.insert((event.project_id.as_str(), r.verification_id.as_str())) =>
                verdicts.push(Verdict { event, task, cycle: r.cycle_id.as_deref(), fail: *outcome == CheckOutcome::Fail }),
            QualityPayload::CheckRun { check_id, outcome: CheckOutcome::Fail, sha: Some(sha), .. }
                if check_id == crate::quality_ledger::MERGE_GATE_CHECK => refused.push((event, task, sha.as_str())),
            QualityPayload::CheckRun { check_id, outcome: CheckOutcome::Pass, sha: Some(sha), .. }
                if check_id == crate::quality_ledger::MERGE_GATE_CHECK => merged.push((event, task, sha.as_str())),
            QualityPayload::Intervention { intervention: InterventionKind::OverrideMerge, .. } => overrides.push((event, task)),
            _ => {}
        }
    }

    let mut unread = Vec::new();
    match &stored.deliveries {
        Err(why) => unread.push(format!("rejections after merge and overrides proved wrong: {why}")),
        Ok(delivered) => {
            // Cycles and dispatches are this project's own; another project's rows cannot be correlated here.
            other_projects = verdicts.iter().filter(|v| v.fail && !v.event.project_id.is_empty()).count()
                + overrides.iter().filter(|(e, _)| !e.project_id.is_empty()).count();
            for v in verdicts.iter().filter(|v| v.fail && v.event.project_id.is_empty()) {
                let Some(cycle) = v.cycle else { continue };
                let intents: Vec<_> = delivered.dispatches.iter().filter(|d| d.cycle == cycle && d.at.is_none_or(|at| at <= v.event.occurred_at)).collect();
                if intents.is_empty() { continue }
                let moved = intents.iter().filter_map(|d| d.at).max();
                slip(&project_name(v.event), v.event.occurred_at, |w| &mut w.rejected_after_merge, v.task.to_string(),
                    moved.map(|moved| minutes_between(moved, v.event.occurred_at)));
            }
            for (event, task) in overrides.iter().filter(|(e, _)| e.project_id.is_empty()) {
                let before_override = |gate: &QualityEvent| gate.project_id.is_empty()
                    && (gate.occurred_at, gate.seq) < (event.occurred_at, event.seq);
                let repaired = (|| {
                    let (_, _, merge_sha) = merged.iter().rev().find(|(gate, gate_task, _)| gate_task == task && before_override(gate))?;
                    let (_, _, red_tip) = refused.iter().rev().find(|(gate, gate_task, _)| gate_task == task && before_override(gate))?;
                    let source = delivered.merged_sources.get(&(task.to_string(), merge_sha.to_string()))?;
                    if source.as_str() != *red_tip { return None }
                    let mut cycles = delivered.cycles.iter().filter(|cycle| cycle.task == *task && cycle.anchors.contains(source));
                    let cycle = cycles.next()?;
                    if cycles.next().is_some() { return None }
                    override_fix(repo, cycle, source, event.occurred_at, &stored.check_runs)
                })();
                if let Some(passed) = repaired {
                    slip(&project_name(event), passed, |w| &mut w.override_proved_wrong, (*task).to_string(),
                        Some(minutes_between(event.occurred_at, passed)));
                } else if in_window(event.occurred_at) {
                    unread.push(format!("{task}: override check repair not established"));
                }
            }
        }
    }
    if other_projects > 0 {
        unread.push(format!("{other_projects} rejection or override row(s) of other projects: their delivery evidence is not stored here"));
    }
    match &stored.operator {
        Ok(asks) => for (id, at, _, minutes) in repeats(asks, operator_key) {
            slip("this project", at, |w| &mut w.repeated_operator_ask, format!("ask #{id}"), Some(minutes));
        },
        Err(why) => unread.push(format!("repeated operator asks: {why}")),
    }
    match &stored.supervisor {
        Ok(sent) => for (id, at, key, minutes) in repeats(sent, supervisor_keys) {
            slip("this project", at, |w| &mut w.repeated_supervisor_ask, format!("ask #{id}: {}", key.chars().take(40).collect::<String>()), Some(minutes));
        },
        Err(why) => unread.push(format!("repeated supervisor asks: {why}")),
    }
    Slips { weeks: weeks.into_values().collect(), unread }
}

pub(super) fn render(out: &mut String, slips: &Slips) {
    let _ = writeln!(out, "\nSupervisor slips (weekly, minutes lost)");
    if slips.weeks.is_empty() { let _ = writeln!(out, "  none recorded"); }
    let part = |label: &str, tally: &Tally| format!("{label} {} ({:.0} min{}{}{})", tally.count, tally.minutes,
        if tally.unmeasured > 0 { format!(", {} unmeasured", tally.unmeasured) } else { String::new() },
        if tally.subjects.is_empty() { "" } else { ": " }, tally.subjects.join(", "));
    for week in &slips.weeks {
        let _ = writeln!(out, "  {} week of {}: {}; {}; {}; {}", week.project, week.week_of,
            part("rejected after merge", &week.rejected_after_merge),
            part("override proved wrong", &week.override_proved_wrong),
            part("repeated operator ask", &week.repeated_operator_ask),
            part("repeated supervisor ask", &week.repeated_supervisor_ask));
    }
    for reason in &slips.unread {
        let _ = writeln!(out, "  unknown, not zero: {reason}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Nov 29 incidents as stored, plus the boundary cases the first version got wrong:
    /// cas-c454 merged over red CI then rejected (its red test was fixed under another task, so
    /// the override is not proved wrong), cas-28f7 rejected twice after the supervisor's
    /// pre-merge dispatches, the operator repeating "update please", and the supervisor
    /// repeatedly asking the operator to hold or cut.
    #[test]
    fn nov_29_slips_are_tallied_only_with_delivery_evidence_and_unknowns_stay_unknown() {
        use super::super::tests::git_in;

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git_in(repo, &["init", "-q"]);
        let commit = |path: &str, contents: &str| {
            std::fs::write(repo.join(path), contents).unwrap();
            git_in(repo, &["add", "--", path]);
            git_in(repo, &["commit", "-qm", path]);
            super::super::git_output(repo, &["rev-parse", "HEAD"]).unwrap()
        };
        let red = commit("main.rs", "fn broken() {}\n");
        let docs = commit("README.md", "# Docs\n");
        let different = commit("main.rs", "fn unchanged_failure() {}\n");
        let fixed = commit("main.rs", "fn repaired() {}\n");
        let incident_red = "47fb41e613eb8177452f911f96383f56b8700ea1";
        let incident_merge = "50482c0d07921d5fd2195a530630c9c91354e19c";
        let at = |t: &str| DateTime::parse_from_rfc3339(&format!("2026-11-29T{t}Z")).unwrap().with_timezone(&Utc);
        let mut seq = 0;
        let mut row = |t: &str, task: &str, payload: serde_json::Value| {
            seq += 1;
            QualityEvent { seq, id: format!("e{seq}"), occurred_at: at(t), task_id: Some(task.into()), release_version: None,
                actor: None, title: None, link: None, local_note: None, from_cloud: false, project_id: String::new(),
                payload: serde_json::from_value(payload).unwrap() }
        };
        let verdict = |outcome: &str, id: &str, cycle: &str, provenance: &str, minutes: Option<f64>| serde_json::json!({"kind": "check_run",
            "check_id": "task_verifier", "stage": "verifier", "outcome": outcome, "minutes": minutes,
            "review": {"verification_id": id, "cycle_id": cycle, "provenance": provenance}});
        let gate = |outcome: &str, sha: &str| serde_json::json!({"kind": "check_run", "check_id": "worktree_merge", "stage": "lane", "outcome": outcome, "sha": sha});
        let override_merge = || serde_json::json!({"kind": "intervention", "intervention": "override_merge"});
        let mut other = row("19:20:00", "cas-elsewhere", verdict("fail", "ver-9", "dc-elsewhere", "independent", Some(1.0)));
        other.project_id = "other-project".into();
        let history = vec![
            // cas-c454 as stored: approved, refused on red CI, merged over it, then rejected in the same cycle.
            row("16:58:15", "cas-c454", verdict("pass", "ver-1", "dc-c454", "independent", Some(3.0))),
            row("16:58:24", "cas-c454", gate("fail", incident_red)),
            row("17:49:26", "cas-c454", gate("pass", incident_merge)),
            row("17:49:26", "cas-c454", override_merge()),
            row("17:51:39", "cas-c454", verdict("fail", "ver-2", "dc-c454", "independent", Some(2.7))),
            row("18:31:23", "cas-28f7", verdict("fail", "ver-3", "dc-28f7", "independent", Some(3.1))),
            row("19:02:09", "cas-28f7", verdict("fail", "ver-4", "dc-28f7", "independent", Some(2.8))),
            // A cycle with no supervisor dispatch, a supervisor-direct verdict and another project's row never count.
            row("19:05:00", "cas-parked", verdict("fail", "ver-5", "dc-parked", "independent", Some(1.0))),
            row("19:10:00", "cas-direct", verdict("fail", "ver-6", "dc-direct", "supervisor_direct", Some(1.0))),
            other,
            // A rejection whose dispatch time and own duration were never recorded stays unmeasured.
            row("19:30:00", "cas-untimed", verdict("fail", "ver-7", "dc-untimed", "independent", None)),
            row("15:00:00", "cas-fixed", gate("fail", &red)),
            row("15:10:00", "cas-fixed", gate("pass", &red)),
            row("15:10:00", "cas-fixed", override_merge()),
            row("15:40:00", "cas-fixed", verdict("pass", "ver-8", "dc-fixed", "independent", Some(2.0))),
            row("15:00:00", "cas-docs", gate("fail", &red)),
            row("15:10:00", "cas-docs", gate("pass", &red)),
            row("15:10:00", "cas-docs", override_merge()),
            row("15:40:00", "cas-docs", verdict("pass", "ver-12", "dc-docs", "independent", Some(2.0))),
            row("15:00:00", "cas-other-check", gate("fail", &red)),
            row("15:10:00", "cas-other-check", gate("pass", &red)),
            row("15:10:00", "cas-other-check", override_merge()),
            // Overridden, then a reopened delivery got rejected and approved: a different cycle, so unrelated.
            row("14:00:00", "cas-reopened", gate("fail", &red)),
            row("14:10:00", "cas-reopened", gate("pass", &red)),
            row("14:10:00", "cas-reopened", override_merge()),
            row("14:20:00", "cas-reopened", verdict("fail", "ver-10", "dc-reopened-2", "independent", Some(2.0))),
            row("14:50:00", "cas-reopened", verdict("pass", "ver-11", "dc-reopened-2", "independent", Some(2.0))),
        ];
        let cycle = |task: &str, anchors: &[&str]| Cycle { task: task.into(), anchors: anchors.iter().map(|a| a.to_string()).collect() };
        let dispatch = |cycle: &str, t: Option<&str>| Dispatch { cycle: cycle.into(), at: t.map(at) };
        let check_runs = |sha: &str| {
            let (id, conclusion, completed_at) = if sha == red {
                (101, "failure", "13:59:00")
            } else if sha == incident_red {
                (141430337185_u64, "failure", "17:42:04")
            } else if sha == docs {
                (102, "success", "15:20:00")
            } else if sha == different {
                (104, "success", "15:30:00")
            } else if sha == fixed {
                (103, "success", "15:35:00")
            } else {
                return None;
            };
            serde_json::to_vec(&serde_json::json!({"total_count": 1, "check_runs": [{
                "id": id, "head_sha": sha, "name": if sha == different { "Other tests" } else { "Scoped Validation — impact ring 3/3" },
                "app": {"id": 15368}, "conclusion": conclusion, "completed_at": at(completed_at)
            }]})).ok()
        };
        let stored = |deliveries, operator, supervisor| Stored { deliveries, operator, supervisor, check_runs };
        let ask = |id, session: &str, at_: &str, text: &str| Message { id, session: session.into(), task: None, text: text.into(), at: at(at_) };
        let delivered = || Deliveries {
            cycles: vec![
                cycle("cas-c454", &[incident_red]), cycle("cas-fixed", &[&red, &different, &fixed]),
                cycle("cas-docs", &[&red, &docs]), cycle("cas-other-check", &[&red, &different]),
                cycle("cas-reopened", &[&red]), cycle("cas-reopened", &[&fixed]),
            ],
            dispatches: vec![
                dispatch("dc-c454", Some("16:55:04")), dispatch("dc-28f7", Some("18:28:11")), dispatch("dc-28f7", Some("18:59:20")),
                dispatch("dc-untimed", None),
            ],
            merged_sources: [
                (("cas-c454".into(), incident_merge.into()), incident_red.into()),
                (("cas-fixed".into(), red.clone()), red.clone()),
                (("cas-docs".into(), red.clone()), red.clone()),
                (("cas-other-check".into(), red.clone()), red.clone()),
                (("cas-reopened".into(), red.clone()), red.clone()),
            ].into(),
        };
        let operator = vec![
            ask(1, "ready-jay-58", "14:47:44", "update please"), ask(2, "ready-jay-58", "18:15:11", "Update  please"),
            ask(3, "ready-jay-58", "19:41:20", "again"), ask(4, "ready-jay-58", "19:41:30", "again"),
            ask(5, "other-session", "19:50:00", "update please"),
        ];
        let questions = [
            ask(10, "ready-jay-58", "17:33:22", r#"Deploy production? Say "yes" or "no"."#),
            ask(11, "ready-jay-58", "17:34:52", r#"Delete backups? Say "yes" or "no"."#),
            ask(12, "ready-jay-58", "17:35:04", "**Deploy  production?**"),
        ];
        assert!(repeats(&questions[..2], supervisor_keys).is_empty());
        let question_repeats = repeats(&questions, supervisor_keys);
        assert_eq!(question_repeats.len(), 1);
        assert_eq!(question_repeats[0].3, 102.0 / 60.0);

        let hold_cut = r#"**still waiting on you: "hold" or "cut".**"#;
        let supervisor = vec![
            ask(13, "ready-jay-58", "17:43:00", hold_cut),
            ask(14, "ready-jay-58", "17:44:00", hold_cut),
            ask(15, "ready-jay-58", "17:46:00", hold_cut),
            ask(16, "ready-jay-58", "17:49:00", hold_cut),
            ask(17, "ready-jay-58", "17:53:00", hold_cut),
            ask(18, "other-session", "17:54:00", hold_cut),
            Message { task: Some("cas-elsewhere".into()), ..ask(19, "ready-jay-58", "17:55:00", hold_cut) },
        ];
        let slips = serde_json::to_value(compute(&history, stored(Ok(delivered()), Ok(operator), Ok(supervisor)), repo, |_| true)).unwrap();
        let week = &slips["weeks"][0];
        let minutes = |kind: &str| week[kind]["minutes"].as_f64().unwrap();
        let near = |got: f64, secs: f64| assert!((got - secs / 60.0).abs() < 1e-9, "{got} minutes, wanted {secs} seconds");
        assert_eq!(slips["weeks"].as_array().map(Vec::len), Some(1));
        assert_eq!((week["project"].as_str(), week["week_of"].as_str()), (Some("this project"), Some("2026-11-23")));

        // Rejections: c454 counts from its dispatch (56m35s), 28f7 from each of its two (3m12s, 2m49s), the
        // untimed one is counted but unmeasured; no dispatch, supervisor_direct and another project are out.
        assert_eq!(week["rejected_after_merge"]["subjects"], serde_json::json!(["cas-c454", "cas-28f7", "cas-28f7", "cas-untimed"]));
        near(minutes("rejected_after_merge"), 56.0 * 60.0 + 35.0 + 192.0 + 169.0);
        assert_eq!(week["rejected_after_merge"]["unmeasured"], 1);

        assert_eq!(week["override_proved_wrong"]["subjects"], serde_json::json!(["cas-fixed"]));
        near(minutes("override_proved_wrong"), 25.0 * 60.0);

        // Operator asks: the real two-word "update please" and a spaced, re-cased repeat count; another session does not.
        assert_eq!(week["repeated_operator_ask"]["subjects"], serde_json::json!(["ask #2", "ask #4"]));
        near(minutes("repeated_operator_ask"), (3.0 * 3600.0 + 27.0 * 60.0 + 27.0) + 10.0);

        assert_eq!(week["repeated_supervisor_ask"]["count"], 4);
        near(minutes("repeated_supervisor_ask"), 600.0);

        assert_eq!(slips["unread"].as_array().map(Vec::len), Some(5));

        // Unreadable evidence is reported, and none of the counters that need it reads as zero.
        let unread = compute(&history, stored(Err("no table".into()), Err("no table".into()), Err("none stored".into())), repo, |_| true);
        assert!(unread.weeks.is_empty());
        assert_eq!(unread.unread.len(), 3);
    }
}
