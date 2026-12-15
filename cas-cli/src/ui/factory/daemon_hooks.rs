//! Bind the daemon's host callbacks at the factory boundary.
use std::path::Path;

use super::MessageAttribution;
use super::daemon::runtime::delivery::DeliveryHost;
use super::daemon::services::{DaemonRuntimeHooks, Host};
use crate::cli::{self, factory::wedged};
use crate::hooks::{
    delivery_provenance,
    handlers::{
        handlers_events::message_display,
        handlers_middle::{self, factory_inbox},
    },
};
use crate::hub;
use crate::ops::fleet;

pub(crate) struct CliHost;

impl Host for CliHost {
    #[cfg(feature = "mcp-proxy")]
    type VioletError = cli::violet_hub::VioletError;

    const HOOKS: DaemonRuntimeHooks = DaemonRuntimeHooks {
        supervise_spawned_daemon: |session, child| {
            if let Some(store) = hub::DaemonExitEvidenceStore::default_for_user() {
                let _ = hub::supervise_spawned_daemon(session, child, store);
            }
        },
        hub_root: || {
            hub::HubRuntimePaths::default_for_user().map(|paths| paths.root().to_path_buf())
        },
        released_requests: hub::secret_auto_delete::released_requests,

        preferred_worker_registration: wedged::preferred_worker_registration,
        transcript_has_in_flight_tool_call: wedged::transcript_has_in_flight_tool_call,
        promotion_from_reminder: cli::release_adapters::promotion_from_reminder,
        record_grok_usage: cli::limits::record_grok_usage,
        #[cfg(feature = "mcp-proxy")]
        violet_credentials: || {
            cli::integrate::violet::machine_credential_values().unwrap_or_default()
        },
        #[cfg(feature = "mcp-proxy")]
        violet_error: |code, message, retryable| {
            let mut error = Self::VioletError::local(code, message);
            error.retryable = retryable;
            error
        },

        redact_secrets: |text| message_display::redact_secrets(text).0,
        is_harness_prompt: handlers_middle::is_harness_prompt,
        envelope_ids: factory_inbox::envelope_ids,
        wake_named_ids: factory_inbox::wake_named_ids,
        inbox_label: |row, senders, aliases| {
            factory_inbox::inbox_lane(row, senders, aliases).label()
        },
        register_provenance: |root, recipient, payload, source, id| {
            delivery_provenance::register(
                root,
                recipient,
                payload,
                delivery_provenance::origin_for_source(source),
                id,
            )
        },
    };
}

impl DeliveryHost for CliHost {
    type ReplyQueuedAskUnconfirmed = fleet::ReplyQueuedAskUnconfirmed;

    fn enqueue_commander_message_with_client_ref(
        cas_dir: &Path,
        factory_session: &str,
        target: &str,
        text: &str,
        summary: Option<&str>,
        urgent: bool,
        in_reply_to: Option<i64>,
        client_ref: Option<&str>,
        attribution: &MessageAttribution,
    ) -> anyhow::Result<cas_store::EnqueueOutcome> {
        fleet::enqueue_commander_message_with_client_ref(
            cas_dir, factory_session, target, text, summary, urgent, in_reply_to, client_ref,
            attribution,
        )
    }

    fn operator_stamp(attribution: &MessageAttribution) -> cas_store::OperatorStamp {
        fleet::operator_stamp(attribution)
    }

    fn resume_standby_as_operator(
        cas_dir: &Path,
        session: &str,
    ) -> crate::factory_standby::ResumeFuture<'static> {
        let (root, session) = (cas_dir.to_path_buf(), session.to_owned());
        Box::pin(async move {
            let ctx = fleet::FleetContext::operator(&session);
            let core = crate::mcp::CasCore::with_daemon(root, None, None);
            crate::mcp::CasService::new(
                core,
                #[cfg(feature = "mcp-proxy")]
                None,
            )
            .standby_resume(&ctx, &session, None)
            .await
        })
    }

    #[cfg(test)]
    type BridgeStatus = crate::bridge::server::types::StatusJson;

    #[cfg(test)]
    fn build_bridge_status(
        session: &super::SessionInfo,
        cas_dir: &Path,
        activity_limit: usize,
    ) -> anyhow::Result<Self::BridgeStatus> {
        crate::bridge::server::session::build_status_json(session, cas_dir, activity_limit)
    }
}
