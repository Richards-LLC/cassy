//! Workers whose tool calls the workspace contract keeps refusing, read from
//! the factory session log the PreToolUse hook writes.

use std::path::Path;

use chrono::{DateTime, Duration, Utc};

use crate::supervisor_notices::{Recipient, enqueue_once};

#[cfg(test)]
mod tests;

const THRESHOLD: usize = 3;
const WINDOW: Duration = Duration::minutes(5);
/// Long enough to tell a streak that began inside the window from an older one.
const LOOKBACK: Duration = Duration::minutes(15);
const LOG_TAIL_BYTES: u64 = 1024 * 1024;

struct Refusal {
    at: DateTime<Utc>,
    rule: String,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusalStreak {
    pub count: usize,
    pub rule: String,
    pub path: String,
    first: DateTime<Utc>,
    crossed: DateTime<Utc>,
}

impl RefusalStreak {
    pub fn render(&self) -> String {
        format!(
            "⚠ REFUSED {} tool calls in 5m; rule: {}; last path: {}",
            self.count, self.rule, self.path
        )
    }
}

fn refusals(cas_root: &Path, session: &str, agent_id: &str, now: DateTime<Utc>) -> Vec<Refusal> {
    let since = now - LOOKBACK;
    let mut dates = vec![since.date_naive(), now.date_naive()];
    dates.dedup();
    let mut rows = Vec::new();
    for date in dates {
        let path = cas_root.join("logs").join(format!("factory-session-{date}.log"));
        let Ok(text) = cas_types::fs_stamp::read_cached_tail_lines(&path, LOG_TAIL_BYTES) else { continue };
        for line in text.lines().filter(|line| line.contains("workspace_contract_")) {
            let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            if !matches!(row["event"].as_str(), Some("workspace_contract_rejection" | "workspace_contract_git_rejection"))
                || row["factory_session"] != session
                || row["agent_id"] != agent_id
                || row["role"] != "worker"
                || row["enforced"] == "false"
            {
                continue;
            }
            let Some(at) = row["timestamp"].as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok()) else { continue };
            let at = at.with_timezone(&Utc);
            if at > since && at <= now {
                rows.push(Refusal { at, rule: field(&row["matched_rule"]), path: field(&row["evaluated_path"]) });
            }
        }
    }
    rows.sort_by_key(|row| row.at);
    rows
}

/// One bounded line that cannot close the notice envelope it is quoted in.
fn field(value: &serde_json::Value) -> String {
    match value.as_str().unwrap_or("unknown") {
        "none" => "outside every allowed root".into(),
        text => text.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>')).take(200).collect(),
    }
}

pub fn active(cas_root: &Path, session: &str, agent_id: &str, now: DateTime<Utc>) -> Option<RefusalStreak> {
    let rows = refusals(cas_root, session, agent_id, now);
    let count = rows.iter().filter(|row| row.at > now - WINDOW).count();
    if count < THRESHOLD {
        return None;
    }
    let last = rows.len() - 1;
    // An arrival continues the streak only if the window before it still held the threshold.
    let mut crossed = last;
    while crossed >= THRESHOLD && rows[crossed].at - rows[crossed - THRESHOLD].at < WINDOW {
        crossed -= 1;
    }
    Some(RefusalStreak {
        count,
        rule: rows[last].rule.clone(),
        path: rows[last].path.clone(),
        first: rows[crossed + 1 - THRESHOLD].at,
        crossed: rows[crossed].at,
    })
}

/// Without a live supervisor, the next refusal in the window tries again.
pub fn notify(cas_root: &Path, session: &str, agent_id: &str, worker: &str, now: DateTime<Utc>) {
    let Some(streak) = active(cas_root, session, agent_id, now) else { return };
    if streak.crossed <= now - WINDOW {
        return;
    }
    let sent = crate::store::open_agent_store(cas_root).and_then(|agents| {
        let Some(owner) = crate::supervisors::resolve_owning_supervisor(agents.as_ref(), Some(session)) else {
            return Ok(());
        };
        enqueue_once(
            cas_root,
            &Recipient { id: owner.agent_id, name: owner.name, session: Some(session.to_string()) },
            "worker_refusal_streak",
            &format!("{worker}: {}. It may be looping: read its pane and send the allowed form.", streak.render()),
            &format!("{session}:{agent_id}:{}", streak.first.to_rfc3339()),
            None,
        )
    });
    if let Err(error) = sent {
        tracing::warn!(%error, worker, "refusal streak notice not queued");
    }
}
