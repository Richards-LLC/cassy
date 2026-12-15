//! The application services `cas_delivery` calls back into: MCP handlers,
//! hooks, the factory UI and the CLI.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so no caller sees the delivery modules without
//! it. Each delivery module's hooks are implemented for [`Host`] next to the
//! services they call.

/// This application, as the delivery modules' host.
pub(crate) struct Host;

static HOST: Host = Host;

/// Install this application as the delivery modules' host. Loading the
/// library already did; `main` repeats it so the binary never depends on
/// the loader alone.
pub fn ensure_delivery_host_installed() {
    cas_delivery::host::install(&HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before `main` and before the test harness starts
    // any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::ensure_delivery_host_installed();
    }
}

impl cas_delivery::host::DeliveryHost for Host {}

impl cas_delivery::sentry::SentryHooks for Host {
    fn sentry_dsn(&self) -> Option<&'static str> {
        // `build.rs` forwards both keys from `.env` to this crate only.
        option_env!("SENTRY_DSN")
            .filter(|dsn| !dsn.is_empty())
            .or(option_env!("CAS_SENTRY_DSN"))
    }
}
