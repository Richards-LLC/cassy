//! Bounded authenticated Violet calls from the existing blocking Slack tick.
#[cfg(feature = "mcp-proxy")]
pub(crate) fn reconcile(root: &std::path::Path, registration: &str, session: &str) {
    use super::violet_activity::ProxyChannelReader;
    use crate::ui::factory::daemon::{hooks, services::VioletFailure};
    let deadline =
        crate::bounded_process::Deadline::after(crate::coordination::source_reactions::PASS_BUDGET);
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let mut connection = None;
    let result = hooks().reconcile_source_reactions(
        root,
        registration,
        session,
        deadline,
        &mut |tool, args| {
            runtime.block_on(async {
                let unavailable = || VioletFailure {
                    code: "violet_unavailable",
                    message: "Violet source status call failed or timed out",
                    retryable: true,
                };
                if deadline.remaining().is_zero() {
                    return Err(unavailable());
                }
                if connection.is_none() {
                    let caller = cmcp_core::ProxyCaller {
                        agent_id: registration.into(),
                        role: cas_types::AgentRole::Supervisor,
                        session_id: registration.into(),
                        factory_session: Some(session.into()),
                        active_task_ids: Vec::new(),
                    };
                    connection = Some(
                        tokio::time::timeout(
                            deadline.remaining(),
                            ProxyChannelReader::connect(root, caller),
                        )
                        .await
                        .map_err(|_| unavailable())?
                        .map_err(|_| unavailable())?,
                    );
                }
                let reader = connection.as_ref().expect("connected above");
                if deadline.remaining().is_zero() {
                    return Err(unavailable());
                }
                tokio::time::timeout(deadline.remaining(), reader.source_status(tool, args))
                    .await
                    .map_err(|_| unavailable())?
            })
        },
    );
    if let Some(reader) = connection
        && !deadline.remaining().is_zero()
    {
        runtime.block_on(async {
            let _ = tokio::time::timeout(deadline.remaining(), reader.shutdown()).await;
        });
    }
    if let Err(error) = result {
        tracing::warn!(%error, "source reaction reconciliation failed");
    }
}

#[cfg(not(feature = "mcp-proxy"))]
pub(crate) fn reconcile(_: &std::path::Path, _: &str, _: &str) {}
