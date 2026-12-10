use super::*;
use sha2::{Digest, Sha256};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

const MAX_ATTEMPTS: usize = 16;
const MAX_ELAPSED: Duration = Duration::from_secs(40);

enum EpicSelfClose {
    Closed,
    Waiting,
    Held(String),
}

impl CasCore {
    /// Why `owner` is gone: its supervisor session ended on the caller's
    /// machine and nothing registered answers to it now. The registry drops an
    /// ended session's row, so `dead_owner_adoption` cannot see it (cas-3472).
    pub(super) fn ended_owner_evidence(
        &self,
        caller: &cas_types::Agent,
        owner: &str,
    ) -> Option<String> {
        let end = cas_store::SqliteAgentStore::open(&self.cas_root)
            .ok()?
            .ended_supervisor_session(owner.trim(), caller.machine_id.as_deref())
            .ok()??;
        Some(format!(
            "`{}` ({}) ended its session ({}) and no live supervisor answers to it",
            end.name, end.agent_id, end.reason
        ))
    }

    pub(super) fn acting_supervisor(&self) -> Option<cas_types::Agent> {
        let agent = self.open_agent_store().ok()?.get(&verdict_close_owner()?).ok()?;
        (agent.role == cas_types::AgentRole::Supervisor && agent.is_alive()).then_some(agent)
    }

    fn epic_close_authority(&self, epic: &Task, child_id: &str) -> Option<String> {
        let agents = self.open_agent_store().ok()?.list(None).ok()?;
        let child_dispatch_owner = cas_store::get_latest_verification_dispatch(&self.cas_root, child_id)
            .ok()
            .flatten()
            .map(|dispatch| dispatch.owner_agent_id);
        let recipient = crate::supervisor_notices::resolve(
            &agents,
            epic.epic_verification_owner.as_deref().or(child_dispatch_owner.as_deref()),
            None,
        );
        (recipient.id != "operator").then_some(recipient.id)
    }

    pub(crate) fn autoclose_parent_epic<'a>(
        &'a self,
        child_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let Ok(store) = self.open_task_store() else { return };
            let Ok(Some(epic)) = store.get_parent_epic(child_id) else { return };
            if epic.task_type != TaskType::Epic
                || epic.is_terminal()
                || crate::qa_batch::release_close::parent_authority(&self.cas_root, &epic.id).is_some()
                || !store.get(child_id).is_ok_and(|child| child.status == TaskStatus::Closed)
                || !store
                    .get_subtasks(&epic.id)
                    .is_ok_and(|children| !children.is_empty() && children.iter().all(Task::is_terminal))
            {
                return;
            }
            let owner = if self.resolve_live_supervisor_authority().is_ok() {
                None
            } else {
                match self.epic_close_authority(&epic, child_id) {
                    Some(owner) => Some(owner),
                    None => return,
                }
            };
            if let EpicSelfClose::Held(gap) = self.close_epic_as_cassy(&epic, owner.as_deref()).await {
                self.notify_epic_close_held(&epic, &gap);
            }
        })
    }

    pub(crate) async fn close_epic_after_verdict(&self, epic_id: &str, owner: &str) -> String {
        let Some(epic) = self.open_task_store().ok().and_then(|store| store.get(epic_id).ok()) else {
            return String::new();
        };
        if epic.task_type != TaskType::Epic || epic.is_terminal() {
            return String::new();
        }
        match self.close_epic_as_cassy(&epic, Some(owner)).await {
            EpicSelfClose::Closed => format!("\nCassy closed epic {epic_id} on its approved verdict."),
            EpicSelfClose::Waiting => String::new(),
            EpicSelfClose::Held(gap) => {
                self.notify_epic_close_held(&epic, &gap);
                format!("\nEpic {epic_id} stays open after its approved verdict; the supervisor was sent the gate that holds it.")
            }
        }
    }

    async fn close_epic_as_cassy(&self, epic: &Task, owner: Option<&str>) -> EpicSelfClose {
        let Ok(store) = self.open_task_store() else { return EpicSelfClose::Waiting };
        let started = Instant::now();
        let mut previous: Option<String> = None;
        for _ in 0..MAX_ATTEMPTS {
            let request = TaskCloseRequest {
                id: epic.id.clone(),
                reason: Some("Every child task is closed and its delivery is on the default branch.".into()),
                commit_receipt: None,
                supervisor_override: None,
                no_delivery: None,
                stranded_branch_override: None,
                search_manifest: None,
            };
            let close = crate::async_runtime::heap_future(|| self.cas_task_close(Parameters(request)));
            let response = match owner {
                Some(owner) => as_verdict_owner_close(owner.to_string(), close).await,
                None => as_cassy_merge_close(close).await,
            };
            let (refused, text) = match response {
                Ok(response) => (
                    response.is_error == Some(true),
                    response
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                Err(error) => (true, error.message.to_string()),
            };
            if store.get(&epic.id).is_ok_and(|current| current.is_terminal()) {
                return EpicSelfClose::Closed;
            }
            let waiting_on_review = cas_store::get_latest_verification_dispatch(&self.cas_root, &epic.id)
                .ok()
                .flatten()
                .is_some_and(|dispatch| {
                    matches!(
                        dispatch.state,
                        cas_types::VerificationDispatchState::Pending
                            | cas_types::VerificationDispatchState::Claimed
                    )
                });
            if !refused || waiting_on_review {
                return EpicSelfClose::Waiting;
            }
            if previous.as_deref() == Some(text.as_str()) || started.elapsed() >= MAX_ELAPSED {
                previous = Some(text);
                break;
            }
            previous = Some(text);
        }
        EpicSelfClose::Held(previous.unwrap_or_default())
    }

    fn notify_epic_close_held(&self, epic: &Task, gap: &str) {
        let Ok(agents) = self.open_agent_store().and_then(|store| {
            store.list(None).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))
        }) else {
            return;
        };
        let gap: String = gap.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(900).collect();
        let digest = Sha256::digest(gap.as_bytes());
        let occurrence = format!(
            "{}:{}",
            epic.id,
            digest.iter().take(6).map(|byte| format!("{byte:02x}")).collect::<String>()
        );
        let recipient =
            crate::supervisor_notices::resolve(&agents, epic.epic_verification_owner.as_deref(), None);
        if let Err(error) = crate::supervisor_notices::enqueue_once(
            &self.cas_root,
            &recipient,
            "epic_close_held",
            &format!("Epic {} did not close itself: {gap}", epic.id),
            &occurrence,
            Some(serde_json::json!({ "task_id": epic.id })),
        ) {
            tracing::warn!(task_id = %epic.id, %error, "epic close notice not queued");
        }
    }
}
