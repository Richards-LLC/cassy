//! Bind the daemon's host callbacks at the factory boundary.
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
