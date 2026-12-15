//! `cas task`: operator-only task decisions taken at the operator's own terminal.

use std::path::Path;

use cas_types::{QaWalkCadence, TaskType};
use clap::Subcommand;

use crate::config::operator_policy::{InvocationContext, operator_action_refusal};

#[derive(Subcommand)]
pub enum TaskCommands {
    /// Operator-only: authorize closing an epic's historical deliveries already contained in their target
    RecoveryDecision {
        /// Epic whose contained historical deliveries this decision covers
        #[arg(long)]
        scope: String,
        /// What you decided and why; recorded on the epic
        #[arg(long)]
        note: String,
    },
    /// Operator-only: set the timing of an epic's discretionary QA walks
    QaWalk {
        /// Epic whose walks this setting covers
        epic_id: String,
        /// Cadence: per_release (default) or final_only
        cadence: QaWalkCadence,
    },
}

pub fn execute(command: &TaskCommands, cas_root: Option<&Path>) -> anyhow::Result<()> {
    match command {
        TaskCommands::RecoveryDecision { scope, note } => {
            if let Some(refusal) = operator_action_refusal(
                "Authorizing recovery of contained historical deliveries",
                "run `cas task recovery-decision` yourself from your own terminal",
                &InvocationContext::from_process(),
            ) {
                anyhow::bail!(refusal);
            }
            let root =
                cas_root.ok_or_else(|| anyhow::anyhow!("No Cassy project; run cas init first"))?;
            let store = crate::store::open_task_store(root)?;
            let decision =
                crate::recovery_decision::record(root, store.as_ref(), scope, note, chrono::Utc::now())?;
            println!(
                "Recovery decision {} recorded for {}. For each delivery in {} already contained in its target, except Tier 2 (guard, hook, CI, release or close-gate) deliveries, it waives:",
                decision.id, decision.scope, decision.scope
            );
            for (code, what) in crate::recovery_decision::WAIVES {
                println!("  {code}: {what}");
            }
            println!(
                "A live supervisor closes each one with operator_decision={} and commit_receipt=<containment commit>.",
                decision.id
            );
            Ok(())
        }
        TaskCommands::QaWalk { epic_id, cadence } => {
            record_qa_walk(
                cas_root,
                epic_id,
                *cadence,
                &InvocationContext::from_process(),
            )?;
            println!("Epic {epic_id} QA walk cadence: {cadence}");
            Ok(())
        }
    }
}

fn record_qa_walk(
    cas_root: Option<&Path>,
    epic_id: &str,
    cadence: QaWalkCadence,
    context: &InvocationContext,
) -> anyhow::Result<()> {
    if let Some(refusal) = operator_action_refusal(
        "Setting an epic's QA walk cadence",
        "run `cas task qa-walk` yourself from your own terminal",
        context,
    ) {
        anyhow::bail!(refusal);
    }
    let root = cas_root.ok_or_else(|| anyhow::anyhow!("No Cassy project; run cas init first"))?;
    let store = crate::store::open_task_store(root)?;
    let epic = store.get(epic_id)?;
    anyhow::ensure!(
        epic.task_type == TaskType::Epic,
        "Task {epic_id} is not an epic"
    );
    if epic.epic_qa_walk_cadence() == Some(cadence) {
        return Ok(());
    }
    let mut updated = epic.clone();
    updated.deliverables.qa_walk_cadence = Some(cadence);
    store.update_if_current(&updated, &epic)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::CasCore;
    use rmcp::handler::server::wrapper::Parameters;

    #[tokio::test]
    async fn qa_walk_cadence_follows_the_epic_to_a_peer() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let local = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(local.path()).unwrap();
        let peer_root = crate::store::init_cas_dir(remote.path()).unwrap();
        let store = crate::store::open_task_store(&root).unwrap();
        let peer_store = crate::store::open_task_store(&peer_root).unwrap();
        let peer = CasCore::with_daemon(peer_root, None, None);
        let operator = InvocationContext {
            stdin_is_terminal: true,
            stdout_is_terminal: true,
            ..Default::default()
        };
        let mut epic = cas_types::Task::new("cas-ep1c".into(), "Fixture epic".into());
        epic.task_type = TaskType::Epic;
        store.add(&epic).unwrap();
        assert_eq!(
            store.get(&epic.id).unwrap().epic_qa_walk_cadence(),
            Some(QaWalkCadence::PerRelease)
        );

        record_qa_walk(Some(&root), &epic.id, QaWalkCadence::FinalOnly, &operator).unwrap();
        let agent = InvocationContext {
            env_names: ["CAS_AGENT_ROLE".into()].into(),
            ..operator.clone()
        };
        assert!(record_qa_walk(Some(&root), &epic.id, QaWalkCadence::PerRelease, &agent).is_err());

        let payload = serde_json::to_string(&store.get(&epic.id).unwrap()).unwrap();
        peer_store
            .add(&serde_json::from_str(&payload).unwrap())
            .unwrap();
        let read = serde_json::from_value(serde_json::json!({"id": &epic.id, "full": true})).unwrap();
        let result = peer.cas_task_show(Parameters(read)).await.unwrap();
        assert_eq!(
            result.structured_content.unwrap()["qa_walk_cadence"],
            "final_only"
        );

        record_qa_walk(Some(&root), &epic.id, QaWalkCadence::PerRelease, &operator).unwrap();
        assert_eq!(
            store.get(&epic.id).unwrap().epic_qa_walk_cadence(),
            Some(QaWalkCadence::PerRelease)
        );
    }
}
