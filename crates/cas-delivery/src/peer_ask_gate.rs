//! A supervisor's own open question to a peer holds the merge it is about
//! (cas-bddf9).
//!
//! The gabber supervisor asked prowl to review PR #4249, then merged the PR
//! to staging without the answer; the review later found two money P1s. The
//! ask is already recorded in the peer outbox and answers are matched there, so
//! no new gate object is needed: `worktree_merge` and a supervisor's raw
//! `gh pr merge` are refused while the merging supervisor has an unanswered
//! explicit ask with structured hold metadata for the task or PR being merged.
//!
//! Override: a task note `PEER ASK OVERRIDE <ask id>: <reason>`. The merge
//! then proceeds and the operator receives one line, once per ask; the
//! override also counts as an `override_merge` intervention.

use std::path::Path;

use crate::cloud::peer_mailbox::OpenPeerAsk;

pub(crate) struct Application;

pub(crate) trait PeerAskHooks {
    fn is_local_agent(&self, store: &dyn cas_store::AgentStore, token: &str) -> bool;
}

#[cfg(test)]
pub(crate) struct OperatorNotice {
    pub kind: &'static str,
    pub summary: String,
    pub message: String,
}

#[cfg(test)]
pub(crate) trait PeerAskTestHooks {
    fn operator_notice(&self, prompt: &str) -> serde_json::Result<OperatorNotice>;
    fn merge_core(&self, root: &Path, supervisor: String) -> impl TestMerge;
}

#[cfg(test)]
pub(crate) trait TestMerge {
    async fn merge(&self, branch: &str, task: &str) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData>;
}

/// Asks older than this no longer hold a merge.
const ASK_WINDOW_SECS: i64 = 3 * 24 * 60 * 60;
pub(crate) const OVERRIDE_MARKER: &str = "PEER ASK OVERRIDE";

/// What is being merged.
#[derive(Debug, Default, Clone)]
pub(crate) struct MergeSubject {
    pub(crate) task_id: Option<String>,
    pub(crate) pr: Option<u64>,
    pub(crate) branch: Option<String>,
    /// `owner/repo` the PR merges in, when known.
    pub(crate) repo: Option<String>,
    /// A PR merge whose number could not be resolved: every explicitly scoped
    /// hold applies (fail closed).
    pub(crate) any_pr: bool,
}

/// Only this first content line grants hold authority; prose never does.
const HOLD_PREFIX: &str = "CAS_MERGE_HOLD ";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeHold {
    task_id: Option<String>,
    pr: Option<u64>,
}

fn merge_hold(body: &str) -> Option<MergeHold> {
    let content = body.strip_prefix("<cas-peer-intent kind=\"ask\"/>\n")?;
    let hold: MergeHold = serde_json::from_str(content.lines().next()?.strip_prefix(HOLD_PREFIX)?).ok()?;
    (hold.task_id.as_ref().is_some_and(|id| !id.trim().is_empty())
        || hold.pr.is_some_and(|pr| pr > 0)).then_some(hold)
}

fn holds_subject(body: &str, subject: &MergeSubject) -> bool {
    let Some(hold) = merge_hold(body) else { return false; };
    subject.any_pr
        || subject.task_id.as_ref().is_some_and(|id| hold.task_id.as_ref() == Some(id))
        || subject.pr.is_some_and(|pr| hold.pr == Some(pr))
}

/// Prefer the merged task, then the task explicitly held by the ask.
fn task_for_override(ask: &OpenPeerAsk, subject: &MergeSubject) -> String {
    subject.task_id.clone()
        .or_else(|| merge_hold(&ask.body).and_then(|hold| hold.task_id))
        .unwrap_or_else(|| "<any task id>".to_string())
}

/// The ask id a reply or an override names.
fn ask_id(ask: &OpenPeerAsk) -> &str {
    ask.cloud_id.as_deref().unwrap_or("<queued>")
}

/// Unclosed task notes that override `ask` with a non-empty reason.
fn override_reason(cas_root: &Path, ask: &OpenPeerAsk) -> Option<(String, String)> {
    let id = ask.cloud_id.as_deref()?;
    let tasks = crate::store::open_task_store(cas_root).ok()?.list(None).ok()?;
    let marker = format!("{OVERRIDE_MARKER} {id}:");
    tasks.into_iter().find_map(|task| {
        task.notes.lines().find_map(|line| {
            let reason = line.split_once(&marker)?.1.trim();
            (!reason.is_empty()).then(|| (task.id.clone(), reason.to_string()))
        })
    })
}

fn summary(body: &str) -> String {
    let text = body
        .lines()
        .filter(|line| !line.starts_with("<cas-peer-intent") && !line.starts_with(HOLD_PREFIX))
        .collect::<Vec<_>>()
        .join(" ");
    cas_core::hooks::truncate(text.trim(), 120)
}

/// The refusal for merging `subject` while `supervisor_agent_id` waits on a
/// peer. An overridden ask lets the merge through and tells the operator.
#[cfg(test)]
pub(crate) fn merge_refusal(
    cas_root: &Path,
    supervisor_agent_id: &str,
    supervisor_name: &str,
    operator_session: Option<&str>,
    subject: &MergeSubject,
) -> Option<String> {
    merge_refusal_with_overrides(cas_root, supervisor_agent_id, supervisor_name, operator_session, subject, &mut Vec::new())
}

pub(crate) fn merge_refusal_with_overrides(
    cas_root: &Path,
    supervisor_agent_id: &str,
    supervisor_name: &str,
    operator_session: Option<&str>,
    subject: &MergeSubject,
    accepted_override_codes: &mut Vec<&'static str>,
) -> Option<String> {
    merge_refusal_with_owner(
        cas_root, supervisor_agent_id, supervisor_name, operator_session, subject, accepted_override_codes,
        &|assignee| live_foreign_owner(cas_root, supervisor_agent_id, assignee),
    )
}

// gate-audit[override_reason]: bypass G-95 An operator note authorizes merging despite an unresolved ask.
fn merge_refusal_with_owner(
    cas_root: &Path,
    supervisor_agent_id: &str,
    supervisor_name: &str,
    operator_session: Option<&str>,
    subject: &MergeSubject,
    accepted_override_codes: &mut Vec<&'static str>,
    owner: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if subject.task_id.is_none() && subject.pr.is_none() && !subject.any_pr {
        return None;
    }
    if let Some(refusal) = merged_deliveries(cas_root, subject)
        .iter()
        .find_map(|task| foreign_delivery_refusal_with(cas_root, task, owner))
    {
        return Some(refusal);
    }
    let asks = crate::cloud::peer_mailbox::open_asks(cas_root, supervisor_agent_id, ASK_WINDOW_SECS);
    for ask in asks.iter().filter(|ask| holds_subject(&ask.body, subject)) {
        if let Some((task_id, reason)) = override_reason(cas_root, ask) {
            announce_override(cas_root, supervisor_name, operator_session, ask, &task_id, &reason);
            accepted_override_codes.push("G-95");
            continue;
        }
        let note_task = task_for_override(ask, subject);
        let answer_state = match ask.unlinked_answer.as_deref() {
            Some(id) => format!("peer answer {id} arrived but is not linked to this ask"),
            None => "no answer is linked to this ask".to_string(),
        };
        return Some(format!(
            "🚫 UNANSWERED PEER ASK: you asked {} \"{}\" (ask {}) and {answer_state}. \
             Wait for an answer that identifies this ask, or override visibly: \
             `task action=notes id={note_task} note_type=decision notes=\"{OVERRIDE_MARKER} {}: <reason>\"`, \
             then retry the merge (the operator is told).",
            ask.recipient,
            summary(&ask.body),
            ask_id(ask),
            ask_id(ask),
        ));
    }
    None
}

pub(crate) fn merged_deliveries(cas_root: &Path, subject: &MergeSubject) -> Vec<cas_types::Task> {
    let Ok(store) = crate::store::open_task_store(cas_root) else { return Vec::new(); };
    if let Some(id) = subject.task_id.as_deref() {
        return store.get(id).into_iter().collect();
    }
    store.list(None).unwrap_or_default().into_iter()
        .filter(|task| task.assignee.is_some() && task.status != cas_types::TaskStatus::Closed)
        .filter(|task| {
            subject.pr.is_some_and(|pr| task.deliverables.delivery_pr_number == Some(pr))
                || subject.branch.as_deref().is_some_and(|branch| {
                    let implementer = crate::qa_pass::delivery_implementer(cas_root, task);
                    let worker = implementer.strip_prefix("factory/").unwrap_or(implementer.as_str());
                    crate::qa_pass::delivery_branch(task, &[], worker, |candidate| candidate == branch) == branch
                })
        })
        .filter(|task| {
            crate::qa_pass::github_gate::repository_in_scope(
                subject.repo.as_deref(),
                crate::qa_pass::github_gate::task_origin_slug(cas_root, task).as_deref(),
            )
        })
        .collect()
}

/// The account behind `assignee` when it is another member of the team: an
/// agent this machine never registered, which Cassy Cloud lists under a
/// different user than `self_id`'s. Unknown means not foreign (cas-bb45).
pub(crate) fn foreign_owner(
    agents: &[crate::cloud::AgentInfo],
    assignee: &str,
    self_id: &str,
) -> Option<String> {
    let viewer = crate::cloud::peers::viewer_user_id(agents, Some(self_id), || None)?;
    let agent = agents.iter().find(|agent| agent.id.eq_ignore_ascii_case(assignee))
        .or_else(|| agents.iter().find(|agent| agent.name.eq_ignore_ascii_case(assignee)))?;
    let user = agent.user_id.as_deref().filter(|user| *user != viewer)?;
    Some(agent.metadata.get(crate::cloud::peers::META_OWNER).cloned()
        .unwrap_or_else(|| format!("user {}", user.chars().take(8).collect::<String>())))
}

fn live_foreign_owner(cas_root: &Path, self_id: &str, assignee: &str) -> Option<String> {
    let local = crate::store::open_agent_store(cas_root).ok()?;
    if Application.is_local_agent(local.as_ref(), assignee) {
        return None;
    }
    let config = crate::cloud::CloudConfig::load_from_cas_dir(cas_root).ok()?;
    if !config.is_logged_in() {
        return None;
    }
    let agents = crate::cloud::CloudCoordinator::new(config).ok()?
        .with_timeout(crate::cloud::peers::DISCOVERY_TIMEOUT)
        .with_canonical_id(crate::cloud::resolve_canonical_id(cas_root))
        .list_agent_infos().ok()?;
    foreign_owner(&agents, assignee, self_id)
}

/// Merging or adopting the delivery of another team member's agent needs the
/// operator's decision, however a peer's ask framed it (cas-bb45). The
/// decision is the operator's recovery decision for the task's epic, which
/// now names this waiver; the supervisor cannot write one.
pub(crate) fn foreign_delivery_refusal(cas_root: &Path, self_id: &str, task: &cas_types::Task) -> Option<String> {
    foreign_delivery_refusal_with(cas_root, task, |assignee| live_foreign_owner(cas_root, self_id, assignee))
}

fn foreign_delivery_refusal_with(
    cas_root: &Path,
    task: &cas_types::Task,
    owner: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    let assignee = task.assignee.as_deref()?;
    let assignee = assignee.strip_prefix("factory/").unwrap_or(assignee);
    let user = owner(assignee)?;
    let store = crate::store::open_task_store(cas_root).ok()?;
    if crate::recovery_decision::waived(cas_root, store.as_ref(), &task.id, "G-95") {
        return None;
    }
    Some(format!(
        "🚫 ANOTHER USER'S DELIVERY: task {} was delivered by {assignee}, an agent of {user}, \
         another member of this team, not your account. Merging or adopting it needs the \
         operator's decision, whatever a peer asked. The operator records it from their own \
         terminal with `cas task recovery-decision --scope <epic of {}> --note \"...\"` (the \
         task must belong to that epic); then retry.",
        task.id, task.id,
    ))
}

/// A supervisor's raw `gh pr merge`: every merge in `command` resolves to
/// its PR the way the QA merge guard does; an unresolvable merge is held by
/// every explicitly scoped hold.
#[cfg(test)]
pub(crate) fn github_merge_refusal(
    cas_root: &Path,
    cwd: &Path,
    command: &str,
    supervisor_agent_id: &str,
    supervisor_name: &str,
    operator_session: Option<&str>,
) -> Option<String> {
    github_merge_refusal_with_overrides(cas_root, cwd, command, supervisor_agent_id, supervisor_name, operator_session, &mut Vec::new())
}

pub(crate) fn github_merge_refusal_with_overrides(
    cas_root: &Path,
    cwd: &Path,
    command: &str,
    supervisor_agent_id: &str,
    supervisor_name: &str,
    operator_session: Option<&str>,
    accepted_override_codes: &mut Vec<&'static str>,
) -> Option<String> {
    github_merge_refusal_with_owner(
        cas_root, cwd, command, supervisor_agent_id, supervisor_name, operator_session, accepted_override_codes,
        &|assignee| live_foreign_owner(cas_root, supervisor_agent_id, assignee),
    )
}

#[allow(clippy::too_many_arguments)]
fn github_merge_refusal_with_owner(
    cas_root: &Path,
    cwd: &Path,
    command: &str,
    supervisor_agent_id: &str,
    supervisor_name: &str,
    operator_session: Option<&str>,
    accepted_override_codes: &mut Vec<&'static str>,
    owner: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    crate::qa_pass::github_gate::github_merges_in(command)
        .iter()
        .find_map(|merge| {
            let branch = crate::qa_pass::github_gate::merge_head_branch(cwd, merge);
            let repo = crate::qa_pass::github_gate::merge_target_slug(cwd, merge);
            let subject = match crate::qa_pass::github_gate::merge_pr_number(cwd, merge) {
                Ok(pr) => MergeSubject { task_id: None, pr: Some(pr), branch, repo, any_pr: false },
                Err(_) => MergeSubject { task_id: None, pr: None, branch, repo, any_pr: true },
            };
            let mut accepted = Vec::new();
            let refusal = merge_refusal_with_owner(cas_root, supervisor_agent_id, supervisor_name, operator_session, &subject, &mut accepted, owner);
            if !accepted.is_empty() { accepted_override_codes.push("H-26"); }
            refusal
        })
}

fn announce_override(
    cas_root: &Path,
    supervisor_name: &str,
    operator_session: Option<&str>,
    ask: &OpenPeerAsk,
    task_id: &str,
    reason: &str,
) {
    let id = ask_id(ask);
    let summary = format!("{supervisor_name} is merging without an answer from {}.", ask.recipient);
    let line = format!("{summary}\nTask: {task_id}\nReason: {reason}");
    crate::quality_ledger::intervention(
        cas_root,
        cas_store::InterventionKind::OverrideMerge,
        format!("override_peer_ask|{id}"),
        Some(task_id),
        Some(supervisor_name),
        Some(reason),
    );
    let _ = crate::supervisor_notices::enqueue_with_summary(
        cas_root,
        &crate::supervisor_notices::Recipient::operator(operator_session.unwrap_or("supervisor-recovery")),
        "peer_ask_override",
        &line,
        id,
        &summary,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::SupervisorQueueStore;

    fn sent_ask(conn: &rusqlite::Connection, cloud_id: &str, body: &str) {
        sent_ask_from(conn, "sup-soundwave", cloud_id, body);
    }

    fn sent_ask_from(conn: &rusqlite::Connection, sender: &str, cloud_id: &str, body: &str) {
        sent_message_from(conn, sender, cloud_id, body, Some("ask"));
    }

    fn sent_message_from(conn: &rusqlite::Connection, sender: &str, cloud_id: &str, body: &str, kind: Option<&str>) {
        let payload = serde_json::json!({
            "body": crate::cloud::peer_mailbox::attach_message_intent(body, kind, false).unwrap(),
            "recipient_agent_id": "p",
        });
        conn.execute(
            "INSERT INTO peer_message_outbox (sender_agent_id, sender_name, recipient, payload, state, created_at, next_attempt_at, cloud_id)
             VALUES (?3, 'cosmic-shark-29', 'lively-cheetah-57@prowl', ?1, 'sent', strftime('%s','now') - 60, 0, ?2)",
            rusqlite::params![payload.to_string(), cloud_id, sender],
        )
        .unwrap();
    }

    /// Replay of gabber PR #4249 (Nov 5): the soundwave supervisor asked
    /// prowl to review the PR, then merged it without an answer. The merge
    /// is held while the ask is open, released by a reply, and an explicit
    /// override lets it through only with a reason the operator sees.
    #[test]
    fn a_merge_waits_on_the_supervisors_unanswered_peer_ask_cas_bddf9() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        crate::store::open_prompt_queue_store(&root).unwrap();
        crate::store::open_task_store(&root)
            .unwrap()
            .add(&cas_types::Task::new("cas-0c7f".into(), "Final review of batch 22".into()))
            .unwrap();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        sent_ask(&conn, "ask-4249", "CAS_MERGE_HOLD {\"task_id\":\"cas-0c7f\",\"pr\":4249}\nBatch 22 is FROZEN: PR #4249. Please run tender-finch-34's final review (cas-0c7f).");
        sent_ask(&conn, "ask-4251", "CAS_MERGE_HOLD {\"pr\":4251}\nCan you review PR #4251?");
        let merge = |pr| {
            merge_refusal(&root, "sup-soundwave", "cosmic-shark-29", Some("gabber-factory"),
                &MergeSubject { pr: Some(pr), ..Default::default() })
        };

        let refused = merge(4249).expect("open ask holds its PR");
        assert!(refused.contains("ask-4249"), "{refused}");
        assert!(merge(4250).is_none(), "an ask about another PR holds nothing");
        assert!(
            merge_refusal(&root, "sup-other", "other", None, &MergeSubject { pr: Some(4249), ..Default::default() }).is_none(),
            "only the merging supervisor's own asks hold its merge"
        );

        crate::store::open_task_store(&root)
            .unwrap()
            .append_note("cas-0c7f", &format!("{OVERRIDE_MARKER} ask-4249: 3 green gates; prowl silent 7h"))
            .unwrap();
        assert!(merge(4249).is_none(), "a visible override lets the merge through");
        let notices = crate::store::open_supervisor_queue_store(&root)
            .unwrap()
            .list_pending("operator")
            .unwrap();
        assert!(notices.iter().any(|notice| notice.payload.contains("prowl silent 7h")), "{notices:?}");
        crate::supervisor_notices::adopt_operator_notices(&root, "gabber-factory").unwrap();
        let operator = crate::store::open_prompt_queue_store(&root).unwrap()
            .peek_all(10).unwrap().into_iter().find(|row| row.target == "operator").unwrap();
        let payload = Application.operator_notice(&operator.prompt).unwrap();
        assert_eq!(payload.kind, "blocker");
        assert!(!regex::Regex::new(r"^[a-z0-9_]+$").unwrap().is_match(&payload.summary), "{:?}", payload.summary);
        assert!(!payload.message.contains("ask-4249"), "ask identity stays in machine metadata");
        let notice: serde_json::Value = serde_json::from_str(&notices[0].payload).unwrap();
        assert_eq!(notice["kind"], "peer_ask_override");
        assert_eq!(notice["summary"], payload.summary);
        let events = cas_store::quality_events_between(&root, None, None).unwrap();
        assert!(events.iter().any(|event| event.task_id.as_deref() == Some("cas-0c7f")), "{events:?}");
        conn.execute(
            "INSERT INTO prompt_queue (source, target, prompt) VALUES ('peer:lively-cheetah-57@prowl', 'cosmic-shark-29',
             '<cas-peer-message v=\"1\" id=\"r1\" from=\"lively-cheetah-57\" from_agent=\"p\" machine=\"prowl\" repo=\"gabber-studio\" in_reply_to=\"ask-4251\" kind=\"answer\"/>')",
            [],
        )
        .unwrap();
        assert!(merge(4251).is_none(), "a peer reply answers the ask");
    }

    fn fixture() -> (crate::test_env_guard::TestEnvGuard, tempfile::TempDir, std::path::PathBuf, rusqlite::Connection) {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        crate::store::open_prompt_queue_store(&root).unwrap();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        (env, temp, root, conn)
    }

    fn foreign_lane(root: &std::path::Path) -> (std::sync::Arc<dyn cas_store::TaskStore>, cas_types::Task, cas_types::Task) {
        let tasks = crate::store::open_task_store(root).unwrap();
        let mut epic = cas_types::Task::new("cas-bb45-epic".into(), "epic".into());
        epic.task_type = cas_types::TaskType::Epic;
        let mut task = cas_types::Task::new("cas-bb45-task".into(), "delivery".into());
        task.assignee = Some("factory/daring-kestrel-83".into());
        tasks.add(&epic).unwrap();
        tasks.add(&task).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(
            task.id.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild,
        )).unwrap();
        (tasks, epic, task)
    }

    fn realbuddy(agent: &str) -> Option<String> {
        (agent == "daring-kestrel-83").then(|| "realbuddy@example.com".to_string())
    }

    #[test]
    fn another_users_delivery_needs_the_operators_decision_cas_bb45() {
        let (_env, _temp, root, _conn) = fixture();
        let (tasks, epic, task) = foreign_lane(&root);

        assert!(foreign_delivery_refusal_with(&root, &task, realbuddy).is_some());
        assert!(foreign_delivery_refusal_with(&root, &task, |_| None).is_none());

        crate::recovery_decision::record(&root, tasks.as_ref(), &epic.id, "RealBuddy's lane is approved", chrono::Utc::now()).unwrap();
        assert!(foreign_delivery_refusal_with(&root, &task, realbuddy).is_none());
    }

    #[test]
    fn a_raw_merge_of_another_users_pr_needs_the_operators_decision_cas_bb45() {
        let (mut env, temp, root, _conn) = fixture();
        let (tasks, epic, mut task) = foreign_lane(&root);
        let gh = temp.path().join("fake-gh");
        let stub = |head: &str| crate::test_paths::warm_stub(&gh, &format!(
            "#!/bin/sh\nprintf '%s' '{{\"number\":4300,\"headRefName\":\"{head}\",\"headRefOid\":\"abc\"}}'\n"));
        stub("factory/daring-kestrel-83");
        env.set(crate::qa_pass::github_gate::GH_BIN_ENV, &gh);
        let git = |args: &[&str]| assert!(
            crate::bounded_process::Command::new("git").args(args).current_dir(temp.path()).status().unwrap().success());
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://github.com/acme/cassy.git"]);
        let merge = |command: &str, owner: &dyn Fn(&str) -> Option<String>| github_merge_refusal_with_owner(
            &root, temp.path(), command, "sup-soundwave", "cosmic-shark-29", None, &mut Vec::new(), owner);

        for command in [
            "gh pr merge 4300 --merge",
            "gh pr merge factory/daring-kestrel-83 --merge",
            "gh pr merge 4300 --repo acme/cassy --merge",
        ] {
            let refused = merge(command, &realbuddy).unwrap_or_else(|| panic!("{command} must be held"));
            assert!(refused.contains("ANOTHER USER'S DELIVERY") && refused.contains(&task.id), "{refused}");
        }
        assert!(merge("gh pr merge 4300 --merge", &|_| None).is_none(), "an agent of the supervisor's own account merges freely");
        assert!(merge("gh pr merge 4300 --repo acme/other --merge", &realbuddy).is_none(), "the same branch in another repository is another delivery");

        stub("feature/unrelated");
        assert!(merge("gh pr merge 4300 --merge", &realbuddy).is_none(), "a PR no delivery binds is not another user's");
        task.deliverables.delivery_pr_number = Some(4300);
        tasks.update(&task).unwrap();
        assert!(merge("gh pr merge 4300 --merge", &realbuddy).is_some(), "the recorded PR number binds the delivery");
        assert!(merge("gh pr merge 4300 --repo acme/other --merge", &realbuddy).is_none(), "the same PR number in another repository is another delivery");

        crate::recovery_decision::record(&root, tasks.as_ref(), &epic.id, "RealBuddy's lane is approved", chrono::Utc::now()).unwrap();
        assert!(merge("gh pr merge 4300 --merge", &realbuddy).is_none(), "the operator's decision releases it");
    }

    fn pr_merge(root: &std::path::Path, sender: &str, pr: u64) -> Option<String> {
        merge_refusal(root, sender, "cosmic-shark-29", None, &MergeSubject { pr: Some(pr), ..Default::default() })
    }

    #[tokio::test]
    async fn unlinked_peer_answer_releases_the_worktree_merge_gate_cas_7435() {
        let (_env, _temp, root, conn) = fixture();
        crate::store::open_task_store(&root).unwrap()
            .add(&cas_types::Task::new("cas-7435".into(), "peer boundary".into())).unwrap();
        let supervisor = cas_types::Agent::new_with_role(
            "sup-soundwave".into(), "cosmic-shark-29".into(), cas_types::AgentRole::Supervisor,
        );
        crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
        let core = Application.merge_core(&root, supervisor.id);
        sent_ask(&conn, "ask-7435", "CAS_MERGE_HOLD {\"task_id\":\"cas-7435\"}\nPlease relay the file boundary for cas-7435 before merging.");
        let before = core.merge("factory/missing-worker", "cas-7435")
            .await.expect_err("the unanswered ask must hold the real MCP merge path");

        conn.execute(
            "INSERT INTO prompt_queue (source, target, prompt) VALUES (?1, ?2, ?3)",
            rusqlite::params!["peer:lively-cheetah-57@prowl", "cosmic-shark-29",
                "<cas-peer-message v=\"1\" id=\"answer-7435\" from=\"lively-cheetah-57\" from_agent=\"p\" machine=\"prowl\" repo=\"cassy\" kind=\"answer\"/>\nRelayed the file boundary."],
        ).unwrap();
        let after = core.merge("factory/missing-worker", "cas-7435")
            .await.expect_err("the missing source remains subject to normal merge guards");
    }

    #[test]
    fn peer_answers_match_only_their_unambiguous_question_cas_7435() {
        use crate::cloud::peer_mailbox::{PeerEnvelope, PeerMessageKind, PeerScope, render_envelope};
        for case in ["single", "named", "explicit", "linked-successor", "ambiguous", "wrong-peer", "wrong-target",
            "wrong-reference", "stale", "receipt", "status", "untyped", "prefix",
            "ambiguous-then-explicit", "duplicate", "queued", "wrong-source"]
        {
            let (_env, _temp, root, conn) = fixture();
            sent_ask(&conn, "ask-7435", "CAS_MERGE_HOLD {\"pr\":4249}\nPlease review PR #4249.");
            let two_asks = matches!(case, "named" | "explicit" | "linked-successor" | "ambiguous" | "prefix" | "ambiguous-then-explicit" | "duplicate");
            if two_asks {
                sent_ask(&conn, "ask-74350", "CAS_MERGE_HOLD {\"pr\":4250}\nPlease review PR #4250.");
            }
            conn.execute("UPDATE peer_message_outbox SET payload=json_set(payload, '$.recipient_agent_id', 'peer-agent'), created_at=strftime('%s','now')-10", []).unwrap();
            if case == "queued" {
                conn.execute("UPDATE peer_message_outbox SET cloud_id=NULL, state='pending'", []).unwrap();
            }
            let mut reply = PeerEnvelope {
                id: "reply-7435".into(), sender_name: "lively-cheetah-57".into(),
                sender_agent_id: "peer-agent".into(), machine: "prowl".into(),
                session: None, repo: "cassy".into(), in_reply_to: None,
                kind: Some(PeerMessageKind::Answer), scope: PeerScope::Project, user: None,
            };
            match case {
                "explicit" => reply.in_reply_to = Some("ask-7435".into()),
                "linked-successor" => {
                    // Explicit Cloud reply links survive supervisor succession.
                    reply.in_reply_to = Some("ask-7435".into());
                    reply.sender_agent_id = "successor-peer".into();
                    reply.sender_name = "successor-supervisor".into();
                }
                "wrong-reference" => reply.in_reply_to = Some("unrelated-ask".into()),
                "wrong-peer" => reply.sender_agent_id = "different-peer".into(),
                "receipt" => reply.kind = Some(PeerMessageKind::Receipt),
                "status" => reply.kind = Some(PeerMessageKind::Status),
                "untyped" => reply.kind = None,
                _ => {}
            }
            let insert = |reply: &PeerEnvelope, body: &str| {
                // pin: The peer queue source is a protocol identity; a conflicting source cannot authorize an answer.
                let source = if case == "wrong-source" { "peer:someone-else@prowl".into() }
                    else { format!("peer:{}@{}", reply.sender_name, reply.machine) };
                let target = if case == "wrong-target" { "another-supervisor" } else { "cosmic-shark-29" };
                conn.execute("INSERT INTO prompt_queue (source, target, prompt) VALUES (?1, ?2, ?3)",
                    rusqlite::params![source, target, format!("{}\n{body}", render_envelope(reply))]).unwrap();
            };
            insert(&reply, match case {
                "named" => "Reviewed ask-7435; approved.",
                "prefix" | "duplicate" => "Reviewed ask-74350; approved.",
                _ => "Relayed the boundary; approved.",
            });
            if case == "stale" {
                conn.execute("UPDATE prompt_queue SET created_at=datetime('now','-60 seconds')", []).unwrap();
            }
            if case == "ambiguous-then-explicit" {
                reply.id = "explicit-second-answer".into();
                reply.in_reply_to = Some("ask-74350".into());
                insert(&reply, "Second question approved.");
            } else if case == "duplicate" {
                insert(&reply, "A duplicate delivery cannot answer the remaining question.");
            }
            let refusal = pr_merge(&root, "sup-soundwave", 4249);
            assert_eq!(refusal.is_none(), matches!(case, "single" | "named" | "explicit" | "linked-successor"), "{case}: {refusal:?}");
            if matches!(case, "ambiguous" | "ambiguous-then-explicit" | "wrong-reference" | "queued") {
                assert!(refusal.as_deref().unwrap().contains("reply-7435"), "{case}: {refusal:?}");
            }
            if two_asks {
                let other_answered = matches!(case, "prefix" | "ambiguous-then-explicit" | "duplicate");
                assert_eq!(pr_merge(&root, "sup-soundwave", 4250).is_none(), other_answered, "other ask in {case}");
            }
        }
    }

    #[test]
    fn only_explicit_asks_hold_a_merge_cas_5ec1() {
        let (_env, _temp, root, conn) = fixture();
        for (index, kind) in [None, Some("blocker"), Some("status"), Some("ask")].into_iter().enumerate() {
            let sender = format!("sup-kind-{index}");
            sent_message_from(&conn, &sender, &format!("message-{index}"), "CAS_MERGE_HOLD {\"pr\":4249}\nContext for PR #4249", kind);
            assert_eq!(pr_merge(&root, &sender, 4249).is_some(), kind == Some("ask"), "kind={kind:?}");
        }
    }

    /// A typed answer can resolve the sole open question without a reply link;
    /// untyped follow-ups, status, receipts and split decisions keep its hold.
    #[test]
    fn only_a_correlated_answer_from_the_same_peer_clears_an_ask_cas_5ec1() {
        use crate::cloud::peer_mailbox::{PeerEnvelope, PeerMessageKind, PeerScope, render_envelope};
        let cases = [
            (None, "p", "cosmic-shark-29", "now", true),
            (Some(PeerMessageKind::Answer), "p", "cosmic-shark-29", "now", false),
            (Some(PeerMessageKind::Status), "p", "cosmic-shark-29", "now", true),
            (Some(PeerMessageKind::Receipt), "p", "cosmic-shark-29", "now", true),
            (Some(PeerMessageKind::EpicSplitDecided), "p", "cosmic-shark-29", "now", true),
            (None, "other-peer", "cosmic-shark-29", "now", true),
            (None, "p", "other-supervisor", "now", true),
            (None, "p", "cosmic-shark-29", "-2 minutes", true),
        ];
        for (kind, peer, target, time, holds) in cases {
            let (_env, _temp, root, conn) = fixture();
            sent_ask(&conn, "ask-review", "CAS_MERGE_HOLD {\"pr\":4249}\nCan you review PR #4249?");
            assert!(pr_merge(&root, "sup-soundwave", 4249).is_some());
            let envelope = PeerEnvelope {
                id: "new-message".into(),
                sender_name: "lively-cheetah-57".into(),
                sender_agent_id: peer.into(),
                machine: "prowl".into(),
                session: None,
                repo: "gabber-studio".into(),
                in_reply_to: None,
                kind,
                scope: PeerScope::Project,
                user: None,
            };
            conn.execute(
                "INSERT INTO prompt_queue (source, target, prompt, created_at) VALUES (?1, ?2, ?3, datetime('now', ?4))",
                rusqlite::params![format!("peer:{}@prowl", envelope.sender_name), target,
                    format!("{}\nThe review or split is decided", render_envelope(&envelope)),
                    if time == "now" { "+0 seconds" } else { time }],
            ).unwrap();
            assert_eq!(pr_merge(&root, "sup-soundwave", 4249).is_some(), holds,
                "kind={kind:?}, peer={peer}, target={target}, time={time}");
        }
    }

    #[test]
    fn only_structured_peer_holds_block_merges_cas_5d65() {
        let (_env, _temp, root, conn) = fixture();
        let cases = [
            ("Not yours: cas-dc36", None, false, false),
            ("Publish cas-325c evidence. cas-dc36 is in my merge now.", None, false, false),
            ("Please review cas-dc36 and PR #4249 before merging.", None, false, false),
            ("CAS_MERGE_HOLD {\"task_id\":\"cas-dc36\"}\nPlease review the delivery.", None, false, true),
            ("CAS_MERGE_HOLD {\"task_id\":\"cas-dc360\"}\nContext: cas-dc36", None, false, false),
            ("CAS_MERGE_HOLD {\"pr\":4249}\nReview requested.", Some(4249), false, true),
            ("CAS_MERGE_HOLD {\"pr\":4250}\nContext: PR #4249", Some(4249), false, false),
            ("Example only:\nCAS_MERGE_HOLD {\"task_id\":\"cas-dc36\"}", None, false, false),
            ("Not yours: cas-dc36", None, true, false),
            ("CAS_MERGE_HOLD {\"pr\":4249}", None, true, true),
            ("CAS_MERGE_HOLD {\"task_id\":17}", None, false, false),
            ("CAS_MERGE_HOLD {}", None, false, false),
            ("CAS_MERGE_HOLD {\"task_id\":\"cas-dc36\",\"hold\":true}", None, false, false),
        ];
        for (index, (body, pr, any_pr, holds)) in cases.into_iter().enumerate() {
            let sender = format!("scope-supervisor-{index}");
            sent_ask_from(&conn, &sender, &format!("scope-ask-{index}"), body);
            let refusal = merge_refusal(&root, &sender, "cosmic-shark-29", None,
                &MergeSubject { task_id: Some("cas-dc36".into()), pr, any_pr, ..Default::default() });
            assert_eq!(refusal.is_some(), holds, "case={index}, refusal={refusal:?}");
        }
    }

    /// cas-6b42 (GH #1634): prowl answered several asks about cas-aa10 in one
    /// reply linked to a sibling ask. That answer clears every earlier open
    /// ask to the same peer about the same tasks; an ask about another task
    /// stays open.
    #[test]
    fn a_linked_answer_clears_sibling_asks_about_the_same_tasks_cas_6b42() {
        let (_env, _temp, root, conn) = fixture();
        sent_ask(&conn, "ask-handover", "CAS_MERGE_HOLD {\"task_id\":\"cas-aa10\"}\nIs cas-aa10 yours to merge as train owner?");
        sent_ask(&conn, "ask-other", "CAS_MERGE_HOLD {\"task_id\":\"cas-bb20\"}\nStatus of cas-bb20?");
        sent_ask(&conn, "ask-queues", "CAS_MERGE_HOLD {\"task_id\":\"cas-aa10\"}\nWhich worker re-parks cas-aa10?");
        conn.execute(
            "INSERT INTO prompt_queue (source, target, prompt) VALUES ('peer:lively-cheetah-57@prowl', 'cosmic-shark-29',
             '<cas-peer-message v=\"1\" id=\"r1\" from=\"lively-cheetah-57\" from_agent=\"p\" machine=\"prowl\" repo=\"cassy\" in_reply_to=\"ask-queues\" kind=\"answer\"/>
lively-eagle-82 re-parked cas-aa10; yours to merge.')",
            [],
        )
        .unwrap();
        let merge = |task: &str| merge_refusal(&root, "sup-soundwave", "cosmic-shark-29", None,
            &MergeSubject { task_id: Some(task.into()), ..Default::default() });
        assert!(merge("cas-aa10").is_none(), "{:?}", merge("cas-aa10"));
        let refused = merge("cas-bb20").expect("an ask about another task still holds its merge");
        assert!(refused.contains("ask-other"), "{refused}");
    }

    /// Verifier ver-37f17bf1f171 (2): `gh pr merge` with a branch or with no
    /// argument resolves its PR like the QA merge guard and is held too.
    #[test]
    fn a_branch_or_bare_pr_merge_is_held_by_its_ask_cas_bddf9() {
        let (mut env, temp, root, conn) = fixture();
        sent_ask(&conn, "ask-branch", "CAS_MERGE_HOLD {\"pr\":4249}\nPlease review PR #4249 before staging.");
        let gh = temp.path().join("fake-gh");
        crate::test_paths::warm_stub(&gh, "#!/bin/sh\nprintf '%s' '{\"number\":4249}'\n");
        env.set(crate::qa_pass::github_gate::GH_BIN_ENV, &gh);
        for command in ["gh pr merge release/rebuild-batch-22 --merge", "gh pr merge --squash"] {
            let refused = github_merge_refusal(&root, temp.path(), command, "sup-soundwave", "cosmic-shark-29", None)
                .unwrap_or_else(|| panic!("{command} must be held"));
            assert!(refused.contains("ask-branch"), "{refused}");
        }
    }
}
