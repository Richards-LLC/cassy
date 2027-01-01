use super::*;
use crate::test_support::agent_in_session;
use cas_store::{AgentStore, PromptQueueStore, SqliteAgentStore, SqlitePromptQueueStore};
use cas_types::AgentRole;

#[test]
fn a_streak_notifies_its_own_supervisor_once_until_it_expires() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path();
    let agents = SqliteAgentStore::open(root).unwrap();
    agents.init().unwrap();
    for (id, session) in [("own-id", "own"), ("other-id", "other")] {
        agents.register(&agent_in_session(id, session, AgentRole::Supervisor, session)).unwrap();
    }
    let queue = SqlitePromptQueueStore::open(root).unwrap();
    queue.init().unwrap();
    std::fs::create_dir_all(root.join("logs")).unwrap();
    let start = Utc::now();
    let refuse = |seconds: i64, session: &str, worker: &str, event: &str, enforced: &str| {
        let at = start + Duration::seconds(seconds);
        let row = serde_json::json!({
            "timestamp": at.to_rfc3339(), "event": event, "factory_session": session, "agent_id": worker,
            "role": "worker", "matched_rule": "unresolved shell variable",
            "evaluated_path": format!("$TMPDIR/{seconds}"), "enforced": enforced,
        });
        let path = root.join("logs").join(format!("factory-session-{}.log", at.date_naive()));
        let mut text = std::fs::read_to_string(&path).unwrap_or_default();
        text.push_str(&format!("{row}\n"));
        std::fs::write(path, text).unwrap();
        notify(root, session, worker, "robin", at);
        queue.peek_all(20).unwrap()
    };
    let (write, git) = ("workspace_contract_rejection", "workspace_contract_git_rejection");

    refuse(0, "own", "robin", write, "true");
    refuse(1, "own", "robin", git, "true");
    // None of these is robin's third refusal in this session.
    refuse(2, "own", "hawk", write, "true");
    refuse(3, "other", "robin", write, "true");
    assert!(refuse(4, "own", "robin", write, "false").is_empty());

    let sent = refuse(60, "own", "robin", write, "true");
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].target.as_str(), sent[0].factory_session.as_deref()), ("own", Some("own")));
    assert!(sent[0].prompt.contains("robin") && sent[0].prompt.contains("unresolved shell variable")
        && sent[0].prompt.contains("$TMPDIR/60"), "{}", sent[0].prompt);

    for seconds in [130, 200, 270, 340, 410, 480] {
        assert_eq!(refuse(seconds, "own", "robin", write, "true").len(), 1, "{seconds}");
    }
    let at = |seconds| active(root, "own", "robin", start + Duration::seconds(seconds)).map(|streak| streak.count);
    assert_eq!(at(639), Some(3));
    assert_eq!(at(640), None, "two refusals left in the window");
    assert_eq!(refuse(640, "own", "robin", write, "true").len(), 2, "the next arrival crosses again");
}
