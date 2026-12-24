//! Application services the delivery modules call back into.
//!
//! The `cas` application owns MCP handlers, hooks, the factory UI and the
//! CLI, which all depend on this crate. It installs one [`DeliveryHost`] when
//! its library loads; each delivery module reaches those services through
//! [`Application`], which dereferences to the installed host.
//!
//! A unit test here has no `cas` application. A path that reaches the host
//! panics; test it from `cas-cli/src/delivery_app_tests` instead.

use std::sync::OnceLock;

/// Every hook the delivery modules call, one supertrait per module.
pub trait DeliveryHost:
    Send
    + Sync
    + crate::factory_autostaff::AutostaffHooks
    + crate::factory_candidate_queue::CandidateQueueHooks
    + crate::factory_context_reset::TranscriptReader
    + crate::factory_permission_relay::PermissionRelayHooks
    + crate::factory_standby::StandbyResumer
    + crate::fast_lane_walk::FastLaneWalkHooks
    + crate::pending_delivery::DeliveryHooks
    + crate::retrieval_eval::RetrievalHooks
    + crate::rule_refs::SpawnBrief
    + crate::sentry::SentryHooks
    + crate::supervisor_branch_recovery::RecoveryHooks
    + crate::theme::ops::ThemeFixyHost
{
}

/// The installed application. Each module's `Application` is this handle;
/// method calls on it reach the host's hooks. It stays inside this crate,
/// so only the delivery module that owns a hook calls it, after its checks.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Application;

impl std::ops::Deref for Application {
    type Target = dyn DeliveryHost;

    fn deref(&self) -> &Self::Target {
        host()
    }
}

static HOST: OnceLock<&'static dyn DeliveryHost> = OnceLock::new();

/// Install the application's host. The first install wins.
pub fn install(host: &'static dyn DeliveryHost) {
    let _ = HOST.set(host);
}

/// The installed host, when the application has registered one.
pub(crate) fn try_host() -> Option<&'static dyn DeliveryHost> {
    HOST.get().copied()
}

/// The installed host.
///
/// # Panics
///
/// When no host is installed: a `cas_delivery` unit test reached an
/// application service.
pub(crate) fn host() -> &'static dyn DeliveryHost {
    match HOST.get() {
        Some(host) => *host,
        None => panic!(
            "cas-delivery host not installed; call cas_delivery::host::install first \
             (a unit test that reaches it belongs in cas-cli/src/delivery_app_tests)"
        ),
    }
}
