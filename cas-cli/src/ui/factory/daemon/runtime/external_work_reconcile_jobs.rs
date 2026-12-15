//! Bounded off-loop reconciliation for journaled external thread work.

#[cfg(feature = "mcp-proxy")]
use crate::ui::factory::daemon::mcp_hooks::{Application, DaemonMcpHooks};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::coordination::external_work::{
    ExternalWorkService, HttpCloudCoordinationPort, OperationContext, RemoteError,
    SqliteRequestJournal, VioletThreadResolver,
};

const RENEW_CHECK_EVERY_MS: i64 = 5_000;
static NEXT_RENEW_CHECK_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

fn renew_check_due(now_ms: i64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let due = now_ms >= NEXT_RENEW_CHECK_MS.load(Relaxed);
    if due {
        NEXT_RENEW_CHECK_MS.store(now_ms + RENEW_CHECK_EVERY_MS, Relaxed);
    }
    due
}

// gate[W-67 watchdog]: External-work reconcile against Cloud and Violet
pub(crate) fn reconcile_due(cas_dir: &Path, supervisor_name: &str) -> Result<usize, String> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let journal = SqliteRequestJournal::open(cas_dir).map_err(|error| error.to_string())?;
    let reconcile = journal.has_due(now_ms).map_err(|error| error.to_string())?;
    let renew = renew_check_due(now_ms)
        && !journal
            .claims_due_for_renewal(None, chrono::Utc::now())
            .map_err(|error| error.to_string())?
            .is_empty();
    if !reconcile && !renew {
        return Ok(0);
    }

    use crate::store::AgentStore;
    let Some(presence) = super::violet_activity::supervisor_presence(cas_dir, supervisor_name) else {
        return Ok(0);
    };
    let agents = crate::store::open_agent_store(cas_dir).map_err(|error| error.to_string())?;
    let agent = agents.get(&presence.agent_id).map_err(|error| error.to_string())?;
    if agent.status == crate::types::AgentStatus::Shutdown {
        return Ok(0);
    }
    let project_id = crate::cloud::resolve_canonical_id(cas_dir)
        .ok_or_else(|| "project has no canonical Cloud identity".to_string())?;
    let cloud = crate::cloud::CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_dir)
        .map_err(|error| error.to_string())?;
    let token = cloud
        .token
        .clone()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "external-work reconciliation requires Cassy Cloud login".to_string())?;
    let mut service = ExternalWorkService::new(
        journal,
        Arc::new(HttpCloudCoordinationPort::new(cloud.endpoint, token)),
        Arc::new(NoViolet("a claim renewal does not resolve Slack threads")),
        OperationContext {
            project_id,
            registration_id: agent.id.clone(),
        },
    );
    let renewed = if renew { renew_service_due(&service)? } else { 0 };
    if renewed > 0 || !reconcile {
        return Ok(renewed);
    }
    service.violet = build_violet(cas_dir, &agents, &agent)?;
    reconcile_service_due(&service, now_ms)
}

fn renew_service_due(service: &ExternalWorkService) -> Result<usize, String> {
    let results = service.renew_due().map_err(|error| error.to_string())?;
    for result in &results {
        if result["code"] != "completed" {
            tracing::warn!(code = %result["code"], reason = %result["reason"], "held thread claim was not renewed");
        }
    }
    Ok(results.len())
}

struct NoViolet(&'static str);

impl VioletThreadResolver for NoViolet {
    fn resolve(&self, _external_ref: &str, _timeout: Duration) -> Result<Value, RemoteError> {
        Err(RemoteError::unavailable(self.0))
    }
}

pub(crate) fn reconcile_service_due(
    service: &ExternalWorkService,
    now_ms: i64,
) -> Result<usize, String> {
    service
        .reconcile_due(now_ms)
        .map(|results| results.len())
        .map_err(|error| error.to_string())
}

#[cfg(feature = "mcp-proxy")]
struct DaemonVioletResolver {
    runtime: std::sync::Mutex<tokio::runtime::Runtime>,
    proxy: Arc<cmcp_core::ProxyEngine>,
    caller: cmcp_core::ProxyCaller,
}

#[cfg(feature = "mcp-proxy")]
impl VioletThreadResolver for DaemonVioletResolver {
    fn resolve(&self, external_ref: &str, timeout: Duration) -> Result<Value, RemoteError> {
        let args = crate::coordination::external_work::violet_identity_read_args(external_ref);
        let runtime = self
            .runtime
            .lock()
            .map_err(|_| RemoteError::unavailable("Violet runtime lock poisoned"))?;
        let result = runtime.block_on(async {
            tokio::time::timeout(
                timeout,
                self.proxy.call_tool(
                    &self.caller,
                    cmcp_core::config::VIOLET_SERVER,
                    "violet_read",
                    Some(args),
                ),
            )
            .await
        });
        // cas-85c1: the MCP resolver's classification, so a daemon reconcile
        // retries a reconnecting drop exactly as a supervisor's claim does.
        crate::coordination::external_work::violet_proxy_outcome(result)
    }

    fn reconcile_reply(&self, intent_id: &str, timeout: Duration) -> Result<Value, RemoteError> {
        let args = serde_json::Map::from_iter([("coordination_operation_id".into(), json!(intent_id))]);
        let runtime = self.runtime.lock()
            .map_err(|_| RemoteError::unavailable("Violet runtime lock poisoned"))?;
        let result = runtime.block_on(async {
            tokio::time::timeout(timeout, self.proxy.call_tool(
                &self.caller, cmcp_core::config::VIOLET_SERVER, "violet_reconcile_reply", Some(args),
            )).await
        });
        crate::coordination::external_work::violet_proxy_payload(result)
    }
}

#[cfg(feature = "mcp-proxy")]
fn build_violet(
    cas_dir: &Path,
    agents: &Arc<dyn crate::store::AgentStore>,
    agent: &crate::types::Agent,
) -> Result<Arc<dyn VioletThreadResolver>, String> {
    let config =
        Application::load_proxy_config_for_process(cas_dir).map_err(|error| error.to_string())?;
    let mut active_task_ids = agents
        .list_agent_leases(&agent.id)
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|lease| lease.task_id)
        .collect::<Vec<_>>();
    active_task_ids.sort();
    let caller = cmcp_core::ProxyCaller {
        agent_id: agent.id.clone(),
        role: agent.role,
        session_id: agent.id.clone(),
        factory_session: agent.factory_session.clone(),
        active_task_ids,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let proxy = Arc::new(
        runtime
            .block_on(cmcp_core::ProxyEngine::from_configs(config.servers.clone()))
            .map_err(|error| error.to_string())?,
    );
    runtime.block_on(Application::install_proxy_policy(&proxy, &config));
    Ok(Arc::new(DaemonVioletResolver {
        runtime: std::sync::Mutex::new(runtime),
        proxy,
        caller,
    }))
}

#[cfg(not(feature = "mcp-proxy"))]
fn build_violet(
    _cas_dir: &Path,
    _agents: &Arc<dyn crate::store::AgentStore>,
    _agent: &crate::types::Agent,
) -> Result<Arc<dyn VioletThreadResolver>, String> {
    Ok(Arc::new(NoViolet("this build has no MCP proxy for Violet resolution")))
}
